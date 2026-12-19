"""Measure a synthetic bootstrap on Linux and verify the published index."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

from bench import queries

RELEASE = Path(__file__).resolve().parents[1] / "target" / "release"


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def fields(path):
    return dict(line.split(":", 1) for line in path.read_text().splitlines())


def measured(command, log, work, seconds, gib, disk_floor):
    started = time.monotonic()
    stop = None
    with log.open("wb") as output:
        process = subprocess.Popen(command, stdout=output)
        proc = Path(f"/proc/{process.pid}")
        try:
            while not os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT | os.WNOHANG):
                rss_kib = int(fields(proc / "status").get("VmRSS", "0 kB").split()[0])
                if time.monotonic() - started >= seconds:
                    stop = "runtime ceiling"
                elif rss_kib >= gib * 1024**2:
                    stop = "RSS ceiling"
                elif shutil.disk_usage(work).free < disk_floor * 1024**3:
                    stop = "free disk floor"
                if stop:
                    process.kill()
                    break
                time.sleep(0.1)
            os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
            elapsed = time.monotonic() - started
            io = fields(proc / "io")
            _, status, usage = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
        finally:
            if process.returncode is None:
                process.kill()
                process.wait()
    if stop or process.returncode:
        raise RuntimeError(f"{stop or process.returncode}: {command[0]}")
    return {"wall_seconds": round(elapsed, 3), "peak_rss_kib": usage.ru_maxrss,
            "cpu_seconds": round(usage.ru_utime + usage.ru_stime, 3),
            **{key: int(io[key]) for key in ("rchar", "wchar", "read_bytes", "write_bytes")}}


def validate(root, sha, count, query_file):
    path = root / "manifests" / f"{sha}.json"
    manifest = json.loads(path.read_bytes())
    if digest(path) != sha or manifest["counts"]["live_messages"] != count:
        raise ValueError("manifest digest or message count mismatch")
    size = path.stat().st_size
    for pack in manifest["packs"]:
        path = root / pack["path"]
        if path.stat().st_size != pack["bytes"] or digest(path) != pack["sha256"]:
            raise ValueError("pack length or digest mismatch")
        size += pack["bytes"]

    exe = RELEASE / "mail-index"
    listing = root.parent / f"{root.name}.list"
    with listing.open("wb") as out:
        subprocess.run([exe, "list", "--root", root, "--manifest", sha], stdout=out, check=True)
    seen = 0
    with listing.open("rb") as rows:
        for i, line in enumerate(rows):
            if json.loads(line) != {"key": f"msg-{i:010}", "rev": "1", "source_seq": 1}:
                raise ValueError(f"message identity mismatch at row {i}")
            seen += 1
    if seen != count:
        raise ValueError(f"expected {count} listing rows, received {seen}")

    result = subprocess.check_output(
        [exe, "query", "--root", root, "--manifest", sha, "--queries", query_file]
    )
    hits = [json.loads(line)["hits"] for line in result.splitlines()]
    if len(hits) != len(query_file.read_bytes().splitlines()) or not any(hits):
        raise ValueError("missing query results")
    return {"manifest": sha, "index_bytes": size, "pack_count": len(manifest["packs"]),
            "counts": manifest["counts"], "listing_sha256": digest(listing),
            "hits_sha256": hashlib.sha256(json.dumps(hits, sort_keys=True).encode()).hexdigest(),
            "queries": len(hits)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path, help="new directory for the run")
    parser.add_argument("--shards", type=int, default=100)
    parser.add_argument("--docs-per-shard", type=int, default=10_000)
    parser.add_argument("--threads", type=int, default=6)
    parser.add_argument("--memory-mb", type=int, default=2048)
    parser.add_argument("--stop-seconds", type=int, default=1200, help="per measured process")
    parser.add_argument("--stop-rss-gib", type=int, default=8)
    parser.add_argument("--min-free-gib", type=int, default=30)
    parser.add_argument("--single-build", action="store_true", help="skip the repeat build")
    args = parser.parse_args()
    work = args.work.resolve()
    work.mkdir()
    limits = (work, args.stop_seconds, args.stop_rss_gib, args.min_free_gib)
    count = args.shards * args.docs_per_shard
    source = work / "input"
    generation = measured([RELEASE / "examples/gen_corpus", "bootstrap", source,
                           str(args.shards), str(args.docs_per_shard)],
                          work / "generate.log", *limits)
    export = source / "export.json"
    spec = json.loads(export.read_bytes())
    if spec["work_count"] != count or len(spec["shards"]) != args.shards:
        raise ValueError("unexpected input size")
    input_rows = {}
    for shard in spec["shards"]:
        for table, entry in shard.items():
            input_rows[table] = input_rows.get(table, 0) + entry["rows"]
    result = {
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=RELEASE.parent.parent,
                                            text=True).strip(),
        "binary_sha256": digest(RELEASE / "mail-index"),
        "generator_sha256": digest(RELEASE / "examples/gen_corpus"),
        "shards": args.shards, "messages": count, "threads": args.threads,
        "memory_mb": args.memory_mb, "export_sha256": digest(export),
        "input_bytes": sum(p.stat().st_size for p in source.rglob("*") if p.is_file()),
        "input_rows": input_rows, "generation": generation,
    }
    print(json.dumps(result), flush=True)
    query_file = work / "queries.jsonl"
    query_file.write_text("".join(json.dumps(q) + "\n" for group in queries().values() for q in group))
    builds = ("first",) if args.single_build else ("first", "repeat")
    for name in builds:
        root = work / name
        root.mkdir()
        log = work / f"{name}.json"
        command = [RELEASE / "mail-index", "build", "--input", source, "--root", root,
                   "--threads", str(args.threads), "--memory-mb", str(args.memory_mb)]
        usage = measured(command, log, *limits)
        outcome = json.loads(log.read_bytes())
        if outcome["status"] != "built":
            raise ValueError("expected a fresh build")
        print(name, json.dumps(usage), flush=True)
        validation = validate(root, outcome["manifest"], count, query_file)
        result[name] = {"build": usage, "validation": validation}
        print(name, json.dumps(validation), flush=True)
    if not args.single_build and result["first"]["validation"] != result["repeat"]["validation"]:
        raise ValueError("repeat differs from first build")
    (work / "results.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
