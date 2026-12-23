"""Send searches to `mail-index serve` at a fixed average rate and record their latency.

Unlike `service_load.py`, whose clients wait for each response, requests start at random times
planned beforehand. Latency counts from the planned start, so a search that waits for a free
connection is charged for the wait. Every query is used once, so repeats do not come from the page
cache. The index is evicted from the page cache first, and every response is checked against
`mail-index query`.

    python3 tests/service_offered.py ROOT MANIFEST WORK [--rate 50] [--seconds 60]
        [--read-delay-us 500] [--serve "--read-ahead 32"]

`--read-delay-us` slows down each read that misses the page cache, to act like a network volume.
Reference answers are kept in WORK and used again.
"""
import argparse
import collections
import itertools
import json
import multiprocessing
import os
import queue
import random
import shutil
import subprocess
import threading
import time
from pathlib import Path

from bench import advanced, queries
from service_load import (EXE, HERE, TOKEN, Service, canonical, connect, cpu_seconds, evict, percentile,
                          proc_fields)

WORKERS, CONNECTIONS = 4, 24


def worker(sock, manifest, plan, start, conn):
    jobs, rows, lock = queue.Queue(), [], threading.Lock()

    def run():
        with connect(sock, 120) as s, s.makefile("rwb") as wire:
            while (job := jobs.get()) is not None:
                due, name, query, want = job
                stats = {"reads": 0, "bytes": 0}
                try:
                    wire.write(json.dumps({"search": {"token": TOKEN, "query": query}}).encode() + b"\n")
                    wire.flush()
                    line = wire.readline()
                    ms = 1000 * (time.monotonic() - start - due)
                    answer = json.loads(line)
                    if "error" in answer:
                        status = "error:" + answer["error"]["code"]
                    else:
                        stats = answer["page"]["stats"]
                        same = answer["generation"] == manifest and canonical(answer["page"]["hits"]) == want
                        status = "ok" if same else "mismatch"
                except (OSError, ValueError) as e:
                    ms, status = 1000 * (time.monotonic() - start - due), type(e).__name__
                with lock:
                    rows.append((name, ms, status, stats["reads"], stats["bytes"], due))
                if status not in ("ok", "mismatch") and not status.startswith("error:"):
                    return

    pool = [threading.Thread(target=run) for _ in range(CONNECTIONS)]
    for t in pool:
        t.start()
    for job in plan:
        time.sleep(max(0, start + job[0] - time.monotonic()))
        jobs.put(job)
    for _ in pool:
        jobs.put(None)
    for t in pool:
        t.join()
    conn.send(rows)


def arrivals(rate, seconds, source=queries):
    """Planned start times, and as many different queries in random order."""
    rng, at, dues = random.Random(701), 0.0, []
    while (at := at + rng.expovariate(rate)) < seconds:
        dues.append(at)
    seen, mix = set(), []
    for seed in itertools.count(1):
        fresh = [(name, q) for name, group in source(seed).items() for q in group
                 if (key := json.dumps(q)) not in seen and not seen.add(key)]
        rng.shuffle(fresh)
        mix += fresh
        if len(mix) >= len(dues):
            return dues, mix[:len(dues)]


def references(args, mix):
    """The digest of the expected hits of each query."""
    kind = "-advanced" if getattr(args, "mix", "") == "advanced" else ""
    path = args.work / f"reference-{args.manifest[:16]}-{len(mix)}{kind}.json"
    if not path.exists():
        source = args.work / "queries.jsonl"
        source.write_text("".join(json.dumps(q) + "\n" for _, q in mix))
        out = subprocess.check_output([args.binary, "query", "--root", args.root, "--manifest",
                                       args.manifest, "--queries", source])
        path.write_text(json.dumps([canonical(json.loads(line)["hits"]) for line in out.splitlines()]))
    want = json.loads(path.read_text())
    if len(want) != len(mix):
        raise SystemExit("reference answers are incomplete")
    return want


def program(args):
    """`Service` starts one program, so options and the library that counts and delays
    storage reads go into a script."""
    path, count, library = args.work / "serve", args.work / "count", EXE.with_name("slow_read.so")
    if not library.exists():
        library = args.work / "slow_read.so"
        subprocess.run(["cc", "-O2", "-shared", "-fPIC", "-o", library, HERE / "tests/slow_read.c"], check=True)
    count.write_bytes(bytes(8))
    path.write_text(f'#!/bin/sh\nSLOW_READ_US={args.read_delay_us} SLOW_READ_COUNT={count} '
                    f'LD_PRELOAD={library} exec {args.binary} "$@" {args.serve}\n')
    path.chmod(0o755)
    return path


def summary(rows):
    ms = sorted(r[1] for r in rows)
    return {"n": len(rows), **{f"p{p}_ms": round(percentile(ms, p), 1) for p in (50, 95, 99)},
            "max_ms": round(ms[-1], 1), "over_1s": sum(x > 1000 for x in ms),
            "median_reads": sorted(r[3] for r in rows)[len(rows) // 2], "max_reads": max(r[3] for r in rows), "errors": sum(r[2] != "ok" for r in rows),
            "max_mib": round(max(r[4] for r in rows) / (1 << 20), 1)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("root", type=Path)
    parser.add_argument("manifest")
    parser.add_argument("work", type=Path, help="short path, for a Unix socket")
    parser.add_argument("--rate", type=float, default=50)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--read-delay-us", type=int, default=0)
    parser.add_argument("--keep-cache", action="store_true", help="do not evict the index first")
    parser.add_argument("--warm-up", type=int, default=0,
                        help="searches to send first, each looking for a phrase in every part")
    parser.add_argument("--mix", choices=("classic", "advanced"), default="classic",
                        help="`advanced` has the searches of `bench.advanced`")
    parser.add_argument("--serve", default="", help="more options for `mail-index serve`")
    parser.add_argument("--binary", type=Path, default=EXE)
    args = parser.parse_args()
    args.root, args.work = args.root.resolve(), args.work.resolve()
    (args.work / "state").mkdir(parents=True, exist_ok=True)
    manifest = json.loads((args.root / "manifests" / f"{args.manifest}.json").read_bytes())
    (args.work / "state/policy.json").write_text(json.dumps({
        "epoch": manifest["policy_epoch"], "source_watermark": manifest["source_watermark"], "deleted": [],
        "grants": {TOKEN: [f"scope-{i}" for i in range(5)]}, "expires_unix": int(time.time()) + 86400}))
    (args.work / "state/current").write_text(args.manifest)

    dues, mix = arrivals(args.rate, args.seconds, advanced if args.mix == "advanced" else queries)
    plan = [(due, name, q, want) for due, (name, q), want in zip(dues, mix, references(args, mix))]
    script = program(args)

    if not args.keep_cache:
        evict(args.root)
    started = time.monotonic()
    service = Service(args.root, args.work / "state", args.work / "s", script)
    try:
        start_s = time.monotonic() - started
        if service.call("health").get("status") != "ready":
            raise SystemExit("service not ready")
        started = time.monotonic()
        for query in queries(0)["no_phrase"][:args.warm_up]:
            if "page" not in service.call({"search": {"token": TOKEN, "query": query}}):
                raise SystemExit("a warm-up search failed")
        warm_up_s = time.monotonic() - started
        pid = service.process.pid
        before, cpu = int(proc_fields(pid, "io")["read_bytes"]), cpu_seconds(pid)
        count = args.work / "count"
        count_before = int.from_bytes(count.read_bytes(), "little")
        ctx = multiprocessing.get_context("fork")
        start, jobs = time.monotonic() + 1, []
        for k in range(WORKERS):
            mine, theirs = ctx.Pipe(duplex=False)
            p = ctx.Process(target=worker, args=(str(service.sock), args.manifest, plan[k::WORKERS], start, theirs))
            p.start()
            jobs.append((p, mine))
        rows = [r for _, pipe in jobs for r in pipe.recv()]
        for p, _ in jobs:
            p.join()
        read = int(proc_fields(pid, "io")["read_bytes"]) - before
        cpu = cpu_seconds(pid) - cpu
        storage_reads = int.from_bytes(count.read_bytes(), "little") - count_before
        status = proc_fields(pid, "status")
    finally:
        service.stop()
    result = {
        "serve": args.serve, "mix": args.mix, "read_delay_us": args.read_delay_us, "rate": args.rate, "seconds": args.seconds,
        "start_s": round(start_s, 2), "warm_up": args.warm_up, "warm_up_s": round(warm_up_s, 2), "planned": len(plan), "statuses": dict(collections.Counter(r[2] for r in rows)), **summary(rows),
        "second_half": summary([r for r in rows if r[5] > args.seconds / 2]),
        "storage_mb_per_search": round(read / 1e6 / len(rows), 2),
        "storage_reads_per_search": round(storage_reads / len(rows)),
        "cpu_ms_per_search": round(1000 * cpu / len(rows), 1), "cpus_busy": round(cpu / args.seconds, 2),
        "service_peak_rss_mib": int(status["VmHWM"]) // 1024, "loadavg": os.getloadavg(),
        "by_class": {n: {**summary(of := [r for r in rows if r[0] == n]), "all_ms": sorted(round(r[1], 1) for r in of)}
                     for n in sorted({r[0] for r in rows})}}
    shutil.rmtree(args.work / "state")
    print(json.dumps(result))
    if result["statuses"] != {"ok": len(plan)}:
        raise SystemExit("some searches did not return the expected page")


if __name__ == "__main__":
    main()
