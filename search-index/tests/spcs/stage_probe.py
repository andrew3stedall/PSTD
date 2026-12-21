"""Measure read latency and throughput of index packs on one or more directories.

    python3 stage_probe.py MANIFEST DIR [DIR ...]

For each DIR (a stage mount or local disk holding manifests/ and packs/) this reports the
mount, sequential reads in 1 MiB blocks, 4 KiB and 64 KiB random preads (a first pass and
a repeat of the same offsets), random 4 KiB preads from 16 threads, and the time of
`mail-index query` over a small seeded mix, run twice. One JSON line per test, flushed.
"""
import concurrent.futures
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import time

from bench import queries

EXE = Path(__file__).resolve().parents[1] / "target" / "release" / "mail-index"
LIMIT_S = 60


def emit(**fields):
    print(json.dumps(fields), flush=True)


def stats(lat):
    lat = sorted(lat)
    pick = lambda p: round(lat[min(len(lat) - 1, int(len(lat) * p))] * 1000, 3)
    return {"n": len(lat), "p50_ms": pick(0.5), "p95_ms": pick(0.95), "p99_ms": pick(0.99),
            "max_ms": round(lat[-1] * 1000, 3), "mean_ms": round(sum(lat) / len(lat) * 1000, 3)}


def preads(path, offsets, size):
    fd = os.open(path, os.O_RDONLY)
    lat, started = [], time.monotonic()
    try:
        for off in offsets:
            t = time.perf_counter()
            os.pread(fd, size, off)
            lat.append(time.perf_counter() - t)
            if time.monotonic() - started > LIMIT_S:
                break
    finally:
        os.close(fd)
    return lat


def probe(root, manifest, query_file):
    mount = subprocess.run(["findmnt", "-no", "SOURCE,FSTYPE,OPTIONS", "--target", root],
                           capture_output=True, text=True).stdout.strip()
    emit(root=root, test="mount", mount=mount)
    packs = json.loads((Path(root) / "manifests" / f"{manifest}.json").read_bytes())["packs"]
    big = max(packs, key=lambda p: p["bytes"])
    path = os.path.join(root, big["path"])
    size = big["bytes"]

    for attempt in ("first", "repeat"):
        started, done = time.perf_counter(), 0
        with open(path, "rb", buffering=0) as f:
            while done < min(size, 256 << 20):
                block = f.read(1 << 20)
                if not block:
                    break
                done += len(block)
        seconds = time.perf_counter() - started
        emit(root=root, test="sequential_1MiB", attempt=attempt, bytes=done,
             seconds=round(seconds, 3), mib_per_s=round(done / seconds / (1 << 20), 1))

    # Random offsets in a different pack than the sequential test, so its cache does not help.
    other = sorted(packs, key=lambda p: -p["bytes"])[1]
    other_path = os.path.join(root, other["path"])
    rng = random.Random(1)
    for block in (4096, 65536):
        offsets = [rng.randrange(0, other["bytes"] - block) // 4096 * 4096 for _ in range(300)]
        for attempt in ("first", "repeat"):
            emit(root=root, test=f"random_{block}", attempt=attempt,
                 **stats(preads(other_path, offsets, block)))

    third = sorted(packs, key=lambda p: -p["bytes"])[2]
    third_path = os.path.join(root, third["path"])
    offsets = [rng.randrange(0, third["bytes"] - 4096) // 4096 * 4096 for _ in range(1600)]
    started = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        parts = list(pool.map(lambda i: preads(third_path, offsets[i::16], 4096), range(16)))
    seconds = time.perf_counter() - started
    lat = [x for part in parts for x in part]
    emit(root=root, test="random_4096_16_threads", seconds=round(seconds, 3),
         reads_per_s=round(len(lat) / seconds, 1), **stats(lat))

    for attempt in ("first", "repeat"):
        started = time.perf_counter()
        out = subprocess.run([EXE, "query", "--root", root, "--manifest", manifest,
                              "--queries", query_file], capture_output=True, text=True,
                             timeout=900)
        seconds = time.perf_counter() - started
        lines = out.stdout.splitlines()
        emit(root=root, test="mail_index_query", attempt=attempt, queries=len(lines),
             seconds=round(seconds, 3), exit=out.returncode,
             reads=sum(json.loads(l)["stats"]["reads"] for l in lines),
             bytes=sum(json.loads(l)["stats"]["bytes"] for l in lines))


def main():
    manifest, roots = sys.argv[1], sys.argv[2:]
    mix = [group[i] for group in queries().values() for i in (0, 1)]
    query_file = "/tmp/probe_queries.jsonl"
    Path(query_file).write_text("".join(json.dumps(q) + "\n" for q in mix))
    for root in roots:
        try:
            probe(root, manifest, query_file)
        except Exception as e:  # report and go on to the next root
            emit(root=root, test="error", error=repr(e))


if __name__ == "__main__":
    main()
