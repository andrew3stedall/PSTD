"""Measure a running mail-index service over TCP, e.g. an SPCS service endpoint.

    python3 remote_load.py HOST PORT MANIFEST EXPECTED OUT [--clients 1,4,16,64] [--passes 1]

EXPECTED holds one canonical hits digest per query of the `bench.py` mix, in mix order
(`service_load.py` digests of `mail-index query` output for MANIFEST). Waves, in order:
`health` round trips; a first pass with one client running every query once, which is
cold when the service has just started from evicted storage; then for each client count
an unmeasured warm-up pass followed by a measured one, as in service_load.py.
"""
import argparse
import json
import multiprocessing
import random
import time
from pathlib import Path

from bench import queries
from service_load import WIRE, client, connect, summarize, TOKEN


def wave(address, plans, timeout):
    ctx = multiprocessing.get_context("fork")
    barrier = ctx.Barrier(len(plans) + 1)
    procs, pipes = [], []
    for plan in plans:
        mine, theirs = ctx.Pipe(duplex=False)
        p = ctx.Process(target=client, args=(address, plan, barrier, timeout, 0, theirs))
        p.start()
        theirs.close()
        procs.append(p)
        pipes.append(mine)
    barrier.wait(timeout=120)
    results = [pipe.recv() for pipe in pipes]
    for p in procs:
        p.join()
    return results


def call(address, request):
    with connect(address, 60) as s, s.makefile("rwb") as wire:
        wire.write(json.dumps(request).encode() + b"\n")
        wire.flush()
        return json.loads(wire.readline())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host")
    parser.add_argument("port", type=int)
    parser.add_argument("manifest")
    parser.add_argument("expected", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--clients", default="1,4,16,64")
    parser.add_argument("--passes", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--seed", type=int, default=676)
    args = parser.parse_args()
    address = f"tcp:{args.host}:{args.port}"
    mix = [(name, q) for name, group in queries().items() for q in group]
    names = [name for name, _ in mix]
    expected = args.expected.read_text().split()
    if len(expected) != len(mix):
        raise SystemExit("EXPECTED does not match the query mix")
    WIRE.update(manifest=args.manifest, expected=expected,
                requests=[json.dumps({"search": {"token": TOKEN, "query": q}}).encode() + b"\n"
                          for _, q in mix])
    order = list(range(len(mix)))
    random.Random(args.seed).shuffle(order)
    result = {"address": address, "manifest": args.manifest, "queries": len(mix), "waves": []}

    def emit(wave_result):
        result["waves"].append(wave_result)
        print(json.dumps({k: wave_result.get(k) for k in (
            "wave", "clients", "requests", "statuses", "p50_ms", "p95_ms", "p99_ms", "max_ms",
            "throughput_rps", "client_failures")}), flush=True)
        args.out.write_text(json.dumps(result, indent=2) + "\n")

    for _ in range(600):
        try:
            health = call(address, "health")
            if health.get("status") == "ready" and health.get("generation") == args.manifest:
                break
        except OSError:
            pass
        time.sleep(1)
    else:
        raise SystemExit("service did not become ready")
    pings = []
    for _ in range(200):
        t = time.perf_counter()
        call(address, "health")
        pings.append(1000 * (time.perf_counter() - t))
    pings.sort()
    emit({"wave": "health_new_connection", "requests": len(pings),
          "p50_ms": round(pings[100], 3), "p95_ms": round(pings[190], 3),
          "p99_ms": round(pings[198], 3), "max_ms": round(pings[-1], 3)})

    first = summarize(wave(address, [order], args.timeout), names)
    emit({"wave": "first_pass", "clients": 1, **first})
    bad = sum(v for k, v in first["statuses"].items() if k != "ok") + len(first["client_failures"])
    for clients in map(int, args.clients.split(",")):
        n = len(order)
        plans = [[order[(i * n // clients + j) % n] for j in range(n * args.passes)]
                 for i in range(clients)]
        wave(address, plans, args.timeout)
        out = summarize(wave(address, plans, args.timeout), names)
        emit({"wave": "warm", "clients": clients, **out})
        bad += sum(v for k, v in out["statuses"].items() if k != "ok") + len(out["client_failures"])
    metrics = call(address, "metrics")
    result["service_metrics"] = metrics
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    if bad:
        raise SystemExit(f"{bad} requests or clients did not return the expected result")


if __name__ == "__main__":
    main()
