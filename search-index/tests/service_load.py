"""Measure `mail-index serve` latency and throughput under concurrent clients on Linux.

Serves one built index and replays the seeded queries from `bench.py` over persistent
Unix-socket connections, one client process per connection. Every response is checked
against `mail-index query` output for the same query. Writes machine-readable results to
OUT and prints one summary line per wave.

    python3 tests/service_load.py ROOT MANIFEST WORK OUT [--clients 1,4,16,64]

Each wave starts a new service process. A cold wave first evicts every index file from the
page cache, then sends one `health` request (which loads the generation) before timing.
It runs each query once, dealt round-robin to the clients. A warm wave runs one unmeasured
pass first, then has every client run the whole mix, starting at different offsets.
"""
import argparse
import hashlib
import json
import math
import multiprocessing
import os
import platform
import random
import shutil
import socket
import statistics
import subprocess
import sys
import time
from pathlib import Path

from bench import queries

HERE = Path(__file__).resolve().parents[1]
EXE = HERE / "target" / "release" / "mail-index"
TOKEN = "load-reader"
FIELDS = ("user", "nice", "system", "idle", "iowait", "irq", "softirq")


def canonical(hits):
    return hashlib.sha256(json.dumps(hits, sort_keys=True).encode()).hexdigest()


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def proc_fields(pid, name):
    return {label: value.split()[0] for label, _, value in
            (line.partition(":") for line in Path(f"/proc/{pid}/{name}").read_text().splitlines())
            if value.strip()}


def cpu_seconds(pid):
    stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")


def host_cpu():
    return dict(zip(FIELDS, map(int, Path("/proc/stat").read_text().split()[1:8])))


def evict(root):
    for path in (p for p in root.rglob("*") if p.is_file()):
        fd = os.open(path, os.O_RDONLY)
        try:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)


def percentile(values, p):
    return values[math.ceil(len(values) * p / 100) - 1]


def host_profile(root):
    meminfo = dict(line.split(":", 1) for line in Path("/proc/meminfo").read_text().splitlines())
    model = next((line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                  if line.startswith("model name")), platform.processor())
    try:
        power = subprocess.check_output(["powerprofilesctl", "get"], text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        power = None
    fstype = subprocess.run(["findmnt", "-no", "FSTYPE", "--target", root], capture_output=True,
                            text=True).stdout.strip() or None
    return {"cpu": model, "logical_cpus": os.cpu_count(),
            **{f"{key.lower().replace('(', '_').rstrip(')')}_kib": int(meminfo[key].split()[0])
               for key in ("MemTotal", "MemFree", "Cached", "Active(file)", "Inactive(file)")},
            "kernel": platform.release(), "python": platform.python_version(),
            "power_profile": power, "loadavg": os.getloadavg(), "filesystem": fstype,
            "free_bytes": shutil.disk_usage(root).free}


class Service:
    def __init__(self, root, state, sock, binary):
        self.sock = sock
        sock.unlink(missing_ok=True)
        self.process = subprocess.Popen([binary, "serve", "--root", root, "--state", state,
                                         "--socket", sock])
        for _ in range(60_000):  # a large --preload-mib takes a while
            if sock.exists():
                return
            if self.process.poll() is not None:
                raise RuntimeError("service startup failed")
            time.sleep(.01)
        raise RuntimeError("service socket did not appear")

    def call(self, request):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(600)
            client.connect(str(self.sock))
            with client.makefile("rwb") as wire:
                wire.write(json.dumps(request).encode() + b"\n")
                wire.flush()
                return json.loads(wire.readline())

    def stop(self):
        self.process.terminate()
        self.process.wait(timeout=30)
        self.sock.unlink(missing_ok=True)


# Set before forking clients; read by `client`.
WIRE = {}


def connect(address, timeout):
    """A Unix socket path, or `tcp:HOST:PORT` for a service reached over the network."""
    if address.startswith("tcp:"):
        host, port = address[4:].rsplit(":", 1)
        s = socket.create_connection((host, int(port)), timeout=timeout)
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return s
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(timeout)
    s.connect(address)
    return s


def client(sock, plan, barrier, timeout, think_s, conn):
    """Run one connection. Sends (index, latency_ms, status, logical_bytes, logical_reads) rows and start/end."""
    rows = []
    try:
        with connect(sock, timeout) as s:
            with s.makefile("rwb") as wire:
                barrier.wait()
                started = time.monotonic()
                for step, i in enumerate(plan):
                    if step and think_s:
                        time.sleep(think_s)
                    request = WIRE["requests"][i]
                    t = time.perf_counter()
                    try:
                        wire.write(request)
                        wire.flush()
                        line = wire.readline()
                    except TimeoutError:
                        rows.append((i, 1000 * (time.perf_counter() - t), "timeout", None, None))
                        break
                    elapsed = 1000 * (time.perf_counter() - t)
                    if not line:
                        rows.append((i, elapsed, "disconnect", None, None))
                        break
                    answer = json.loads(line)
                    if "error" in answer:
                        rows.append((i, elapsed, "error:" + answer["error"]["code"], None, None))
                        continue
                    page = answer["page"]
                    matches = (answer.get("generation") == WIRE["manifest"]
                               and canonical(page["hits"]) == WIRE["expected"][i])
                    rows.append((i, elapsed, "ok" if matches else "mismatch",
                                 page["stats"]["bytes"], page["stats"]["reads"]))
                ended = time.monotonic()
        conn.send({"rows": rows, "started": started, "ended": ended})
    except Exception as e:  # reported, never averaged away
        barrier.abort()
        conn.send({"rows": rows, "failure": repr(e)})
    finally:
        conn.close()


def wave(service, plans, timeout, think_s):
    ctx = multiprocessing.get_context("fork")
    barrier = ctx.Barrier(len(plans) + 1)
    procs, pipes = [], []
    for plan in plans:
        mine, theirs = ctx.Pipe(duplex=False)
        p = ctx.Process(target=client, args=(str(service.sock), plan, barrier, timeout, think_s, theirs))
        p.start()
        theirs.close()
        procs.append(p)
        pipes.append(mine)
    pid = service.process.pid
    try:
        barrier.wait(timeout=120)
    except Exception:
        pass
    results = [pipe.recv() for pipe in pipes]
    for p in procs:
        p.join()
    return results, pid


def summarize(results, names):
    rows = [row for r in results for row in r["rows"]]
    failures = [r["failure"] for r in results if "failure" in r]
    starts = [r["started"] for r in results if "started" in r]
    ends = [r["ended"] for r in results if "ended" in r]
    wall = max(ends) - min(starts) if starts and ends and not failures else None
    statuses = {}
    for _, _, status, _, _ in rows:
        statuses[status] = statuses.get(status, 0) + 1
    times = sorted(t for _, t, _, _, _ in rows)
    out = {"requests": len(rows), "statuses": statuses, "client_failures": failures,
           "wall_s": round(wall, 3) if wall else None,
           "throughput_rps": round(len(rows) / wall, 1) if wall else None}
    if times:
        out.update({f"p{p}_ms": round(percentile(times, p), 3) for p in (50, 95, 99)})
        out.update(max_ms=round(times[-1], 3), mean_ms=round(statistics.fmean(times), 3))
    ok = sorted(t for _, t, status, _, _ in rows if status == "ok")
    if ok:
        out.update({f"ok_p{p}_ms": round(percentile(ok, p), 3) for p in (50, 95, 99)})
    logical = [b for _, _, _, b, _ in rows if b is not None]
    if logical:
        out.update(logical_bytes_total=sum(logical), logical_bytes_median=statistics.median(logical))
    classes = {}
    for i, t, status, b, reads in rows:
        classes.setdefault(names[i], []).append((t, status, b, reads))
    out["by_class"] = {}
    for name, v in classes.items():
        ms = sorted(t for t, _, _, _ in v)
        known = [b for _, _, b, _ in v if b is not None]
        read_counts = [r for _, _, _, r in v if r is not None]
        out["by_class"][name] = {
            "n": len(v), "ok": sum(s == "ok" for _, s, _, _ in v),
            **{f"p{p}_ms": round(percentile(ms, p), 3) for p in (50, 95, 99)},
            "max_ms": round(ms[-1], 3),
            "median_logical_bytes": statistics.median(known) if known else None,
            "median_logical_reads": statistics.median(read_counts) if read_counts else None,
            "max_logical_reads": max(read_counts) if read_counts else None,
            "max_logical_bytes": max(known) if known else None}
    out["bad"] = [{"query": i, "class": names[i], "status": s, "ms": round(t, 3)}
                  for i, t, s, _, _ in rows if s != "ok"][:50]
    return out


def measure(root, state, sock, cache, clients, order, names, args):
    if cache == "cold":
        evict(root)
        plans = [order[i::clients] for i in range(clients)]
    else:
        n = len(order)
        plans = [[order[(i * n // clients + j) % n] for j in range(n * args.passes)]
                 for i in range(clients)]
    service = Service(root, state, sock, args.binary)
    try:
        pid = service.process.pid
        io0 = proc_fields(pid, "io")
        t = time.perf_counter()
        health = service.call("health")
        load_ms = 1000 * (time.perf_counter() - t)
        if health.get("status") != "ready" or health.get("generation") != WIRE["manifest"]:
            raise RuntimeError(f"service not ready: {health}")
        if cache == "warm":
            warmup, _ = wave(service, plans, args.timeout, args.think_ms / 1000)
            warm_summary = summarize(warmup, names)
        Path(f"/proc/{pid}/clear_refs").write_text("5")  # reset VmHWM to current RSS
        io1, cpu1, host1 = proc_fields(pid, "io"), cpu_seconds(pid), host_cpu()
        metrics1 = service.call("metrics")
        results, _ = wave(service, plans, args.timeout, args.think_ms / 1000)
        io2, cpu2, host2 = proc_fields(pid, "io"), cpu_seconds(pid), host_cpu()
        status = proc_fields(pid, "status")
        metrics2 = service.call("metrics")
    finally:
        service.stop()
    out = summarize(results, names)
    host = {k: host2[k] - host1[k] for k in FIELDS}
    out.update(
        cache=cache, clients=clients, planned=sum(map(len, plans)),
        generation_load_ms=round(load_ms, 3),
        generation_load_read_bytes=int(io1["read_bytes"]) - int(io0["read_bytes"]),
        service_peak_rss_kib=int(status["VmHWM"]), service_rss_end_kib=int(status["VmRSS"]),
        service_cpu_s=round(cpu2 - cpu1, 3),
        storage_read_bytes=int(io2["read_bytes"]) - int(io1["read_bytes"]),
        logical_rchar=int(io2["rchar"]) - int(io1["rchar"]),
        service_errors=metrics2["errors"] - metrics1["errors"],
        service_requests=metrics2["requests"] - metrics1["requests"] - 1,
        host_cpu_busy_fraction=round(1 - (host["idle"] + host["iowait"]) / sum(host.values()), 3),
        host_iowait_fraction=round(host["iowait"] / sum(host.values()), 3),
    )
    if cache == "warm":
        out["warmup"] = {k: warm_summary[k] for k in ("requests", "statuses", "p50_ms", "p99_ms")
                         if k in warm_summary}
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("root", type=Path)
    parser.add_argument("manifest")
    parser.add_argument("work", type=Path, help="new directory for control files and the socket")
    parser.add_argument("out", type=Path)
    parser.add_argument("--clients", default="1,4,16,64")
    parser.add_argument("--caches", default="cold,warm")
    parser.add_argument("--passes", type=int, default=1, help="passes over the mix per warm client")
    parser.add_argument("--timeout", type=float, default=120, help="per-request seconds")
    parser.add_argument("--scopes", default="scope-0,scope-1,scope-2,scope-3,scope-4")
    parser.add_argument("--seed", type=int, default=676)
    parser.add_argument("--query-class", choices=tuple(queries()))
    parser.add_argument("--think-ms", type=float, default=0, help="delay between requests per client")
    parser.add_argument("--binary", type=Path, default=EXE)
    args = parser.parse_args()
    if not math.isfinite(args.think_ms) or args.think_ms < 0:
        parser.error("--think-ms must be finite and nonnegative")
    root, work = args.root.resolve(), args.work.resolve()
    work.mkdir()
    state, sock = work / "state", work / "socket"
    state.mkdir()
    if len(str(sock)) > 100:
        raise SystemExit("WORK path is too long for a Unix socket")
    manifest_path = root / "manifests" / f"{args.manifest}.json"
    manifest = json.loads(manifest_path.read_bytes())
    if digest(manifest_path) != args.manifest:
        raise SystemExit("manifest digest mismatch")
    (state / "policy.json").write_text(json.dumps({
        "epoch": manifest["policy_epoch"], "source_watermark": manifest["source_watermark"],
        "grants": {TOKEN: args.scopes.split(",")}, "deleted": [],
        "expires_unix": int(time.time()) + 7 * 86400}))
    (state / "current").write_text(args.manifest)

    mix = [(name, q) for name, group in queries().items() for q in group
           if args.query_class is None or name == args.query_class]
    names = [name for name, _ in mix]
    query_file = work / "queries.jsonl"
    query_file.write_text("".join(json.dumps(q) + "\n" for _, q in mix))
    started = time.perf_counter()
    reference = subprocess.check_output([args.binary, "query", "--root", root, "--manifest", args.manifest,
                                         "--queries", query_file])
    reference_s = time.perf_counter() - started
    hits = [json.loads(line)["hits"] for line in reference.splitlines()]
    if len(hits) != len(mix):
        raise SystemExit("reference query output is incomplete")
    WIRE.update(manifest=args.manifest, expected=[canonical(h) for h in hits],
                requests=[json.dumps({"search": {"token": TOKEN, "query": q}}).encode() + b"\n"
                          for _, q in mix])
    order = list(range(len(mix)))
    random.Random(args.seed).shuffle(order)
    index_bytes = manifest_path.stat().st_size + sum(p["bytes"] for p in manifest["packs"])
    result = {
        "revision": os.environ.get("PSTD_REVISION") or subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=HERE, text=True).strip(),
        "binary_sha256": digest(args.binary), "manifest": args.manifest, "index_bytes": index_bytes,
        "pack_count": len(manifest["packs"]), "live_messages": manifest["counts"]["live_messages"],
        "query_class": args.query_class, "think_ms": args.think_ms,
        "queries": len(mix), "seed": args.seed, "passes": args.passes, "timeout_s": args.timeout,
        "reference_hits_sha256": hashlib.sha256(json.dumps(hits, sort_keys=True).encode()).hexdigest(),
        "reference_query_s": round(reference_s, 3),
        "empty_reference_queries": sum(1 for h in hits if not h),
        "host": host_profile(root), "waves": [],
    }
    print(json.dumps({k: v for k, v in result.items() if k != "waves"}), flush=True)
    bad = 0
    for cache in args.caches.split(","):
        for clients in map(int, args.clients.split(",")):
            wave_result = measure(root, state, sock, cache, clients, order, names, args)
            result["waves"].append(wave_result)
            ok = wave_result["statuses"].get("ok", 0)
            bad += wave_result["planned"] - ok + len(wave_result["client_failures"])
            print(json.dumps({k: wave_result.get(k) for k in (
                "cache", "clients", "planned", "requests", "statuses", "p50_ms", "p95_ms", "p99_ms", "max_ms",
                "throughput_rps", "service_peak_rss_kib", "storage_read_bytes", "client_failures")}),
                flush=True)
            args.out.write_text(json.dumps(result, indent=2) + "\n")
    result["host_after"] = host_profile(root)
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    if bad:
        raise SystemExit(f"{bad} requests or clients did not return the expected result")


if __name__ == "__main__":
    main()
