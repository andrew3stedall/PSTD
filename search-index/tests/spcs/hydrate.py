"""Copy one generation from a stage mount to fast local storage and verify it.

    python3 hydrate.py SRC DST MANIFEST [--threads N] [--spread DIR,DIR,...]

Copies the manifest and every pack it lists in parallel, checks each file's length and
SHA-256 against the manifest (and the manifest's digest against its name), then drops the
copies from the page cache so that the first queries read storage. Prints one JSON line.
A file that already matches is not copied again. With --spread, packs are dealt by size over
the given directories (one per volume) and DST/packs holds symbolic links to them.
"""
import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import time

BLOCK = 8 << 20


def copy(src, dst, size, sha):
    if dst.exists() and dst.stat().st_size == size:
        h = hashlib.sha256()
        with dst.open("rb") as f:
            while block := f.read(BLOCK):
                h.update(block)
        if h.hexdigest() == sha:
            return 0
    tmp = dst.with_name(dst.name + ".part")
    h, done = hashlib.sha256(), 0
    with src.open("rb", buffering=0) as fin, tmp.open("wb") as fout:
        while block := fin.read(BLOCK):
            h.update(block)
            fout.write(block)
            done += len(block)
        fout.flush()
        os.fsync(fout.fileno())
    if done != size or h.hexdigest() != sha:
        tmp.unlink()
        raise ValueError(f"{src} does not match the manifest")
    tmp.rename(dst)
    return done


def evict(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("src", type=Path)
    parser.add_argument("dst", type=Path)
    parser.add_argument("manifest")
    parser.add_argument("--threads", type=int, default=16)
    parser.add_argument("--spread", help="comma-separated directories that hold the packs")
    args = parser.parse_args()
    started = time.perf_counter()
    raw = (args.src / "manifests" / f"{args.manifest}.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != args.manifest:
        raise SystemExit("manifest digest mismatch")
    packs = json.loads(raw)["packs"]
    for sub in ("manifests", "packs", "tmp"):
        (args.dst / sub).mkdir(parents=True, exist_ok=True)
    packs.sort(key=lambda p: -p["bytes"])
    target = {p["path"]: args.dst / p["path"] for p in packs}
    for i, p in enumerate(packs if args.spread else []):
        dirs = args.spread.split(",")
        link = args.dst / p["path"]
        target[p["path"]] = Path(dirs[i % len(dirs)]).resolve() / link.name
        link.unlink(missing_ok=True)
        link.symlink_to(target[p["path"]])
    with concurrent.futures.ThreadPoolExecutor(args.threads) as pool:
        copied = sum(pool.map(lambda p: copy(args.src / p["path"], target[p["path"]],
                                             p["bytes"], p["sha256"]), packs))
    (args.dst / "manifests" / f"{args.manifest}.json").write_bytes(raw)
    seconds = time.perf_counter() - started
    for p in packs:
        evict(args.dst / p["path"])
    total = sum(p["bytes"] for p in packs)
    print(json.dumps({"test": "hydrate", "packs": len(packs), "bytes": total,
                      "copied_bytes": copied, "threads": args.threads,
                      "seconds": round(seconds, 3),
                      "mib_per_s": round(copied / seconds / (1 << 20), 1) if copied else None}),
          flush=True)


if __name__ == "__main__":
    main()
