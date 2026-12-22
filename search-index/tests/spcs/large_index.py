"""Build a large synthetic index on one node, then measure its start and its latency at a fixed
arrival rate. Runs as a long-running SPCS service so that its block volume survives a suspend.

    python3 large_index.py DATA

DATA is the block volume. The first start generates SHARDS x DOCS messages, builds and verifies
the index, deletes the input and runs the tests. A later start with a verified index loads it
into memory and runs the tests again: that measures a wake from sleep. After either, or after a
failure or DEADLINE_S seconds, the process logs `finished` and sleeps until it is suspended.
Every line printed is one JSON object with a UTC time.

Environment: SHARDS, DOCS, THREADS, MEMORY_MB, BUILD_ARGS (more options for `build`), DEADLINE_S, RATES (`rps:seconds,...`),
STARTED (label), LOAD_THREADS, WHILE_LOADING_S (0 skips that test), READ_BUDGET_MIB.
"""
import collections
import datetime
import hashlib
import itertools
import json
import multiprocessing
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import queue
import random
import shutil
import signal
import subprocess
import sys
import threading
import time

from bench import queries
from service_load import TOKEN, Service, canonical, connect, percentile

RELEASE = Path(__file__).resolve().parents[1] / "target" / "release"
EXE = RELEASE / "mail-index"
ENV = os.environ
THREADS = int(ENV.get("THREADS", os.cpu_count()))
LOAD_THREADS = int(ENV.get("LOAD_THREADS", 16))
MIX = [(name, q) for name, group in queries().items() for q in group]
BLOCK = 4 << 20


def log(test, **fields):
    now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    # One write, so that lines from two threads do not run together.
    sys.stdout.write(json.dumps({"t": now, "test": test, **fields}) + "\n")
    sys.stdout.flush()


def packs_of(root, manifest):
    raw = (root / "manifests" / f"{manifest}.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != manifest:
        raise ValueError("manifest digest mismatch")
    return json.loads(raw)


def evict(root):
    os.sync()
    for path in (root / "packs").iterdir():
        fd = os.open(path, os.O_RDONLY)
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        os.close(fd)


def cached_bytes(root):
    out = subprocess.run(["fincore", "-b", "-n", "-r", "-o", "RES", *(root / "packs").iterdir()],
                         capture_output=True, text=True, check=True).stdout
    return sum(map(int, out.split()))


def load(root, packs, verify=False):
    """Reads every pack into the page cache, and checks its digest if asked."""
    def read(p):
        h, done = hashlib.sha256(), 0
        with (root / p["path"]).open("rb", buffering=0) as f:
            buf = bytearray(BLOCK)
            while n := f.readinto(buf):
                done += n
                if verify:
                    h.update(memoryview(buf)[:n])
        if done != p["bytes"] or verify and h.hexdigest() != p["sha256"]:
            raise ValueError("pack length or digest mismatch")
        return done
    started = time.monotonic()
    with ThreadPoolExecutor(THREADS if verify else LOAD_THREADS) as pool:
        total = sum(pool.map(read, sorted(packs, key=lambda p: -p["bytes"])))
    seconds = time.monotonic() - started
    return {"bytes": total, "seconds": round(seconds, 1),
            "mib_per_s": round(total / seconds / (1 << 20), 1)}


def child(name, command):
    started = time.monotonic()
    before = os.times()
    out = subprocess.run(command, capture_output=True, text=True,
                         env={**ENV, "GEN_THREADS": str(THREADS)})
    after = os.times()
    log(name, seconds=round(time.monotonic() - started, 1), exit=out.returncode,
        cpu_seconds=round(after.children_user + after.children_system
                          - before.children_user - before.children_system, 1),
        out=out.stdout[-300:].strip(), err=out.stderr[-500:].strip())
    if out.returncode:
        raise RuntimeError(f"{name} failed")
    return out.stdout


def check_listing(root, manifest, count):
    started, seen = time.monotonic(), 0
    with subprocess.Popen([EXE, "list", "--root", root, "--manifest", manifest],
                          stdout=subprocess.PIPE, bufsize=1 << 20) as p:
        for line in p.stdout:
            if line != b'{"key":"msg-%010d","rev":"1","source_seq":1}\n' % seen:
                raise ValueError(f"message identity mismatch at row {seen}")
            seen += 1
    if p.returncode or seen != count:
        raise ValueError(f"expected {count} listing rows, received {seen}")
    log("listing", rows=seen, seconds=round(time.monotonic() - started, 1))


def worker(address, manifest, expected, plan, start, conn):
    """Sends each request at its planned time from a pool of connections. Latency counts from the
    planned time, so a request that waits for a free connection is charged for the wait."""
    jobs, rows, lock = queue.Queue(), [], threading.Lock()

    def run():
        with connect(address, 120) as s, s.makefile("rwb") as wire:
            while (job := jobs.get()) is not None:
                due, i = job
                read = 0
                try:
                    wire.write(json.dumps({"search": {"token": TOKEN, "query": MIX[i][1]}}).encode() + b"\n")
                    wire.flush()
                    line = wire.readline()
                    ms = 1000 * (time.monotonic() - start - due)
                    answer = json.loads(line)
                    if "error" in answer:
                        status = "error:" + answer["error"]["code"]
                    else:
                        read = answer["page"]["stats"]["bytes"]
                        same = (answer["generation"] == manifest
                                and canonical(answer["page"]["hits"]) == expected[i])
                        status = "ok" if same else "mismatch"
                except (OSError, ValueError) as e:
                    ms, status = 1000 * (time.monotonic() - start - due), type(e).__name__
                with lock:
                    rows.append((i, ms, status, read))
                if status not in ("ok", "mismatch") and not status.startswith("error:"):
                    return

    pool = [threading.Thread(target=run) for _ in range(16)]
    for t in pool:
        t.start()
    for due, i in plan:
        time.sleep(max(0, start + due - time.monotonic()))
        jobs.put((due, i))
    for _ in pool:
        jobs.put(None)
    for t in pool:
        t.join()
    conn.send((len(plan), rows))


def offer(service, manifest, expected, rate, seconds, label):
    """Poisson arrivals at `rate` for `seconds`, over shuffled passes of the query mix."""
    rng, at, plan = random.Random(f"{label}/{rate}"), 0.0, []
    order = itertools.chain.from_iterable(rng.sample(range(len(MIX)), len(MIX))
                                          for _ in itertools.count())
    while (at := at + rng.expovariate(rate)) < seconds:
        plan.append((at, next(order)))
    ctx = multiprocessing.get_context("fork")
    start, jobs = time.monotonic() + 1, []
    for k in range(8):
        mine, theirs = ctx.Pipe(duplex=False)
        p = ctx.Process(target=worker, args=(str(service.sock), manifest, expected, plan[k::8],
                                             start, theirs))
        p.start()
        jobs.append((p, mine))
    got = [pipe.recv() for _, pipe in jobs]
    for p, _ in jobs:
        p.join()
    rows = [r for _, part in got for r in part]
    if not rows:
        return log("offered", label=label, rate=rate, seconds=seconds, planned=len(plan), answered=0)
    ms = sorted(r[1] for r in rows)
    slow = sorted(rows, key=lambda r: -r[1])[:5]
    log("offered", label=label, rate=rate, seconds=seconds, planned=len(plan), answered=len(rows),
        statuses=dict(collections.Counter(r[2] for r in rows)),
        **{f"p{p}_ms": round(percentile(ms, p), 1) for p in (50, 95, 99)}, max_ms=round(ms[-1], 1),
        over_1s=sum(x > 1000 for x in ms),
        max_ms_by_class={name: round(max(r[1] for r in rows if MIX[r[0]][0] == name), 1)
                         for name in sorted({MIX[r[0]][0] for r in rows})},
        max_read_mib=round(max(r[3] for r in rows) / (1 << 20), 1),
        slowest=[(MIX[i][0], i, round(x, 1), s) for i, x, s, _ in slow])


def serve(root, manifest, work):
    m = packs_of(root, manifest)
    shutil.rmtree(work, ignore_errors=True)
    (work / "state").mkdir(parents=True)
    (work / "state/policy.json").write_text(json.dumps({
        "epoch": m["policy_epoch"], "source_watermark": m["source_watermark"], "deleted": [],
        "grants": {TOKEN: [f"scope-{i}" for i in range(5)]},
        "expires_unix": int(time.time()) + 86400}))
    (work / "state/current").write_text(manifest)
    started = time.monotonic()
    # Service() takes a program, so the option goes in through a wrapper.
    program = work / "serve"
    program.write_text(f'#!/bin/sh\nexec {EXE} "$@" --read-budget-mib {ENV.get("READ_BUDGET_MIB", 128)}\n')
    program.chmod(0o755)
    service = Service(root, work / "state", work / "s", program)
    health = service.call("health")
    if health.get("status") != "ready":
        raise RuntimeError(f"service not ready: {health}")
    log("service_ready", seconds=round(time.monotonic() - started, 2))
    return service


def measure(root, manifest, expected, label):
    packs = packs_of(root, manifest)["packs"]
    work = Path("/tmp/large")
    evict(root)
    log("evicted", label=label, cached_bytes=cached_bytes(root))
    log("load", label=label, threads=LOAD_THREADS, **load(root, packs))
    log("cached", label=label, cached_bytes=cached_bytes(root),
        index_bytes=sum(p["bytes"] for p in packs))
    service = serve(root, manifest, work)
    try:
        log("ready_to_search", label=label, since_container_start_s=round(time.monotonic() - T0, 1))
        for spec in ENV.get("RATES", "50:90,100:45,200:30").split(","):
            rate, seconds = map(float, spec.split(":"))
            offer(service, manifest, expected, rate, seconds, label)
        status = Path(f"/proc/{service.process.pid}/status").read_text()
        log("service_memory", rss_peak=[l for l in status.splitlines() if l.startswith("VmHWM")][0])
    finally:
        service.stop()
    if float(ENV.get("WHILE_LOADING_S", 60)) == 0:
        return
    # Searches that arrive while the index is still being read into memory.
    evict(root)
    service = serve(root, manifest, work)
    try:
        reader = threading.Thread(target=lambda: log("load_with_searches", label=label,
                                                     **load(root, packs)))
        reader.start()
        offer(service, manifest, expected, 1, float(ENV.get("WHILE_LOADING_S", 60)), label + "-while-loading")
        reader.join()
    finally:
        service.stop()


def build(data, count):
    source, root = data / "input", data / "index"
    for path in (source, root):
        shutil.rmtree(path, ignore_errors=True)
    root.mkdir()
    child("generate", [RELEASE / "examples/gen_corpus", "bootstrap", source, ENV["SHARDS"], ENV["DOCS"]])
    log("input", bytes=sum(p.stat().st_size for p in source.rglob("*") if p.is_file()))
    outcome = json.loads(child("build", [EXE, "build", "--input", source, "--root", root,
                                         "--threads", str(THREADS),
                                         "--memory-mb", ENV.get("MEMORY_MB", "2048"),
                                         *ENV.get("BUILD_ARGS", "").split()]))
    manifest = outcome["manifest"]
    shutil.rmtree(source)
    m = packs_of(root, manifest)
    if outcome["status"] != "built" or m["counts"]["live_messages"] != count:
        raise ValueError("unexpected build outcome")
    log("index", manifest=manifest, packs=len(m["packs"]), bytes=sum(p["bytes"] for p in m["packs"]),
        counts=m["counts"])
    evict(root)
    log("verified", **load(root, m["packs"], verify=True))
    check_listing(root, manifest, count)
    (data / "queries.jsonl").write_text("".join(json.dumps(q) + "\n" for _, q in MIX))
    out = child("reference_queries", [EXE, "query", "--root", root, "--manifest", manifest,
                                      "--queries", data / "queries.jsonl"])
    hits = [json.loads(line)["hits"] for line in out.splitlines()]
    if len(hits) != len(MIX) or not any(hits):
        raise ValueError("missing query results")
    log("reference", queries=len(hits), empty=sum(not h for h in hits),
        hits_sha256=hashlib.sha256(json.dumps(hits, sort_keys=True).encode()).hexdigest())
    done = {"manifest": manifest, "expected": [canonical(h) for h in hits]}
    (data / "done.part").write_text(json.dumps(done))
    (data / "done.part").rename(data / "done.json")


def main(data):
    marker, failed = data / "done.json", data / "failed"
    if failed.exists():
        return log("skipped", reason="an earlier start failed")
    log("container_start", cpus=os.cpu_count(), started=ENV.get("STARTED"),
        memory=Path("/proc/meminfo").read_text().splitlines()[0],
        disk_free=shutil.disk_usage(data).free, wake=marker.exists())
    try:
        wake = marker.exists()
        if not wake:
            build(data, int(ENV["SHARDS"]) * int(ENV["DOCS"]))
        done = json.loads(marker.read_text())
        measure(data / "index", done["manifest"], done["expected"], "wake" if wake else "first")
    except Exception as e:
        failed.write_text(repr(e))
        log("failed", error=repr(e)[:500])


if __name__ == "__main__":
    T0 = time.monotonic()
    body = threading.Thread(target=main, args=(Path(sys.argv[1]),), daemon=True)
    body.start()
    body.join(float(ENV.get("DEADLINE_S", 9000)))
    log("finished", deadline_reached=body.is_alive(), seconds=round(time.monotonic() - T0, 1))
    if body.is_alive():
        for proc in Path("/proc").iterdir():
            if proc.name.isdigit() and int(proc.name) not in (1, os.getpid()):
                os.kill(int(proc.name), signal.SIGKILL)
    while True:
        time.sleep(3600)
