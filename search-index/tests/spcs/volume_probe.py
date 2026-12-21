"""Measure uncached reads of a hydrated index: random 4 KiB preads and sequential reads.

    python3 volume_probe.py ROOT MANIFEST [--seconds N]

Each test evicts every pack, then reads for N seconds. Random reads pick a pack by size and a
4 KiB page in it, with readahead off, from 1, 16 and 64 threads. The sequential test reads
whole packs in 1 MiB blocks from 8 threads. One JSON line per test.
"""
import argparse
import bisect
import itertools
import json
import os
from pathlib import Path
import random
import threading
import time

PAGE = 4096


def run(threads, seconds, work):
    """Calls work(thread, deadline) -> (latencies, bytes) on each thread."""
    results = [None] * threads
    started = time.perf_counter()

    def body(i):
        results[i] = work(i, started + seconds)

    pool = [threading.Thread(target=body, args=(i,)) for i in range(threads)]
    for t in pool:
        t.start()
    for t in pool:
        t.join()
    wall = time.perf_counter() - started
    return sorted(x for r in results for x in r[0]), sum(r[1] for r in results), wall


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("manifest")
    parser.add_argument("--seconds", type=float, default=6)
    args = parser.parse_args()
    packs = json.loads((args.root / "manifests" / f"{args.manifest}.json").read_bytes())["packs"]
    fds = [os.open(args.root / p["path"], os.O_RDONLY) for p in packs]
    ends = list(itertools.accumulate(p["bytes"] for p in packs))

    def evict(advice):
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            os.posix_fadvise(fd, 0, 0, advice)

    def scatter(i, deadline):
        rng, lat = random.Random(f"{threads}/{i}"), []
        while (t := time.perf_counter()) < deadline:
            pack = bisect.bisect_right(ends, rng.randrange(ends[-1]))
            os.pread(fds[pack], PAGE, rng.randrange(packs[pack]["bytes"] // PAGE) * PAGE)
            lat.append(time.perf_counter() - t)
        return lat, len(lat) * PAGE

    def scan(i, deadline):
        done = 0
        for pack in range(i, len(packs), 8):
            for off in range(0, packs[pack]["bytes"], 1 << 20):
                if time.perf_counter() >= deadline:
                    return [], done
                done += len(os.pread(fds[pack], 1 << 20, off))
        return [], done

    for threads in (1, 16, 64):
        evict(os.POSIX_FADV_RANDOM)
        lat, _, wall = run(threads, args.seconds, scatter)
        print(json.dumps({"test": "random_4k", "threads": threads, "reads": len(lat),
                          "reads_per_s": round(len(lat) / wall, 1),
                          **{f"p{p}_ms": round(1000 * lat[len(lat) * p // 100], 3)
                             for p in (50, 95, 99)}}), flush=True)
    evict(os.POSIX_FADV_SEQUENTIAL)
    _, done, wall = run(8, args.seconds, scan)
    print(json.dumps({"test": "sequential_1m", "threads": 8, "bytes": done,
                      "mib_per_s": round(done / wall / (1 << 20), 1)}), flush=True)


if __name__ == "__main__":
    main()
