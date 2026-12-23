"""Time `find_all` of `mail-index serve` on a built index, and check its lists.

    python3 tests/find_all.py ROOT MANIFEST WORK [--each 5] [--rates 1,3] [--seconds 60] [--serve "..."]

`kinds`: from an evicted page cache, each search of `bench.advanced` one at a time: the time to count
every match and list the newest `--most`, the first page of the list, and all its pages up to 3,000
matches, as an export reads them. The first page must equal that of `search`. A list of up to 1,000 matches must equal
what `next` pages through, card by card.
`offered`: from an evicted page cache, lists asked for at a fixed average rate, `--finders` at a time. One
that takes over `--quick` seconds starts again in a queue of its own, `--broad` at a time, as in the gateway.
Times count from the planned start.
`beside`: ordinary searches at `--search-rate`, alone and while `--finders` lists, and
`--broad` of those that moved, are always being made.
Every line is JSON.
"""
import argparse
import hashlib
import json
import os
import queue
import random
import subprocess
import threading
import time
from pathlib import Path

from bench import advanced
from service_load import EXE, TOKEN, Service, connect, cpu_seconds, evict, percentile, proc_fields
from service_offered import program

PAGE = 50


def log(test, **fields):
    print(json.dumps({"test": test, **fields}), flush=True)


class Wire:
    def __init__(self, sock):
        self.conn = connect(str(sock), 1800)
        self.wire = self.conn.makefile("rwb")

    def ask(self, request):
        """The answer and its time in ms."""
        started = time.monotonic()
        self.wire.write(json.dumps(request).encode() + b"\n")
        self.wire.flush()
        answer = json.loads(self.wire.readline())
        return answer, 1000 * (time.monotonic() - started)

    def find(self, query, most):
        return self.ask({"find_all": {"token": TOKEN, "query": query, "most": most, "require_complete": False}})

    def cards(self, matches):
        answer, ms = self.ask({"cards": {"token": TOKEN, "matches": matches}})
        if "error" in answer or None in answer["cards"]:
            raise SystemExit(f"cards of a list are missing: {str(answer)[:200]}")
        return answer["cards"], ms


def digest(queries):
    """Shows that a plan made again somewhere else has the same searches."""
    return hashlib.sha256(json.dumps(queries).encode()).hexdigest()[:16]


def stats(ms):
    ms = sorted(ms)
    return {"n": len(ms), "p50_ms": round(percentile(ms, 50), 1), "p95_ms": round(percentile(ms, 95), 1),
            "max_ms": round(ms[-1], 1), "over_1s": sum(x > 1000 for x in ms)} if ms else {"n": 0}


def reads(args):
    return int.from_bytes((args.work / "count").read_bytes(), "little")


def in_turn(each):
    """One of each kind in turn, so that no kind profits most from what the others cached."""
    picked = advanced(1)
    return [(name, picked[name][i]) for i in range(each) for name in picked]


def kinds(args, sock):
    wire, order, every = Wire(sock), in_turn(args.each), []
    rows, wrong = {}, 0
    for name, query in order:
        row = {"reads": reads(args)}
        answer, row["find_ms"] = wire.find(query, args.most)
        row["reads"] = reads(args) - row["reads"]
        rows.setdefault(name, []).append(row)
        every.append([round(row["find_ms"], 1), answer.get("answer", {}).get("total")])
        if "error" in answer:
            row["error"] = answer["error"]["code"]
            log("find_all_error", kind=name, ms=round(row["find_ms"]), error=row["error"], query=query)
            continue
        answer = answer["answer"]
        matches, row["total"] = answer["matches"], answer["total"]
        row["mib"] = answer["stats"]["bytes"] / (1 << 20)
        want = min(row["total"], args.most)
        ordered = [(m["sent_us"] is None, -(m["sent_us"] or 0), m["key"]) for m in matches]
        if len(matches) != want or ordered != sorted(set(ordered)):
            raise SystemExit(f"a list is out of order or too short: {name}")
        cards = []
        if matches:
            first, row["page_ms"] = wire.cards(matches[:PAGE])
            cards += first
            started = time.monotonic()
            for at in range(PAGE, min(3000, len(matches)), PAGE):
                cards += wire.cards(matches[at:at + PAGE])[0]
            row["pages_ms"] = row["page_ms"] + 1000 * (time.monotonic() - started)
            row["pages_of"] = len(cards)
        # The same matches through ordinary searches.
        page, row["search_ms"] = wire.ask({"search": {"token": TOKEN, "query": query}})
        paged = page["page"]["hits"]
        whole = row["total"] <= 1000
        while whole and page.get("cursor"):
            page, _ = wire.ask({"next": {"token": TOKEN}})
            if "error" in page:
                whole = False  # paging passed its lease; what came is compared
                break
            paged += page["page"]["hits"]
        row["checked"] = len(paged)
        row["whole"] = whole
        if paged != cards[:len(paged)] or whole and len(paged) != row["total"]:
            wrong += 1
            log("mismatch", kind=name, query=query, total=row["total"], paged=len(paged))
    for name, group in rows.items():
        ok = [r for r in group if "error" not in r]
        middle = lambda key: sorted(r[key] for r in ok if key in r)
        log("find_all", kind=name, n=len(group), errors=len(group) - len(ok),
            totals=middle("total"), find_ms=[round(x, 1) for x in middle("find_ms")],
            reads=middle("reads"), mib=[round(x, 1) for x in middle("mib")],
            page_ms=[round(x, 1) for x in middle("page_ms")], search_ms=[round(x, 1) for x in middle("search_ms")],
            pages=[[r["pages_of"], round(r["pages_ms"])] for r in ok if "pages_of" in r],
            checked=middle("checked"), whole=sum(r["whole"] for r in ok))
    good = [r for group in rows.values() for r in group if "error" not in r]
    log("each", part="kinds", plan=digest([q for _, q in order]), ms_total=every)
    log("find_all_sum", **stats([r["find_ms"] for r in good]), wrong=wrong,
        errors=sum(map(len, rows.values())) - len(good), checked=sum(r["checked"] for r in good),
        whole=sum(r["whole"] for r in good), page=stats([r["page_ms"] for r in good if "page_ms" in r]))


def plan(rate, seconds, seed):
    rng, at, dues = random.Random(seed), 0.0, []
    while (at := at + rng.expovariate(rate)) < seconds:
        dues.append(at)
    mix = []
    while len(mix) < len(dues):
        seed += 1
        more = [q for group in advanced(seed).values() for q in group]
        rng.shuffle(more)
        mix += more
    return list(zip(dues, mix))


def offer(sock, jobs, workers, request, quick=None, broad=0, every=None):
    """Latencies from the planned start, and errors. With `quick`, requests that take more seconds move to
    `broad` other workers. The list `every` gets the number of each request in `jobs`, the ms from its planned start
    to its answer, the ms of its last try alone, its total and whether it moved."""
    todo, moved, done, late, errors = queue.Queue(), queue.Queue(), [], [], []
    start = time.monotonic() + .5

    def work(jobs, done, within):
        while (job := jobs.get()) is not None:
            wire = Wire(sock)  # one for each request, as the service closes those that idle
            asked = request(job[1])
            if within:
                asked["find_all"]["within_ms"] = int(1000 * within)
            answer, ms = wire.ask(asked)
            wire.wire.close()
            wire.conn.close()
            if within and answer.get("error", {}).get("code") == "out_of_time":
                moved.put(job)
                continue
            done.append(1000 * (time.monotonic() - start - job[0]))
            if every is not None:
                every.append([job[2], round(done[-1], 1), round(ms, 1), answer.get("answer", {}).get("total"),
                              int(jobs is moved)])
            if "error" in answer:
                errors.append(answer["error"]["code"])

    pool = [threading.Thread(target=work, args=(todo, done, quick)) for _ in range(workers)]
    others = [threading.Thread(target=work, args=(moved, late, None)) for _ in range(broad)]
    for t in others:
        t.start()
    for t in pool:
        t.start()
    for i, job in enumerate(jobs):
        time.sleep(max(0, start + job[0] - time.monotonic()))
        todo.put((*job, i))
    for _ in pool:
        todo.put(None)
    for t in pool:
        t.join()
    for _ in others:
        moved.put(None)
    for t in others:
        t.join()
    if len(done) + len(late) != len(jobs):
        raise SystemExit("some requests got no answer")
    split = {"quick": stats(done), "moved": stats(late)} if quick else {}
    return {**stats(done + late), **split, "errors": len(errors), "error_codes": sorted(set(errors)),
            "took_s": round(time.monotonic() - start, 1)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("root", type=Path)
    parser.add_argument("manifest")
    parser.add_argument("work", type=Path, help="short path, for a Unix socket")
    parser.add_argument("--each", type=int, default=5)
    parser.add_argument("--most", type=int, default=100_000)
    parser.add_argument("--rates", default="1,3", help="lists a second; 0.4:900 goes on for 900 s")
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--finders", type=int, default=2)
    parser.add_argument("--beside", type=int, default=1, help="0 leaves that part out")
    parser.add_argument("--keep-cache", action="store_true", help="do not evict the index before each part")
    parser.add_argument("--quick", type=float, default=3)
    parser.add_argument("--broad", type=int, default=1)
    parser.add_argument("--search-rate", type=float, default=5)
    parser.add_argument("--serve", default="--read-budget-mib 1024")
    args = parser.parse_args()
    args.root, args.work, args.binary, args.read_delay_us = args.root.resolve(), args.work.resolve(), EXE, 0
    (args.work / "state").mkdir(parents=True, exist_ok=True)
    manifest = json.loads((args.root / "manifests" / f"{args.manifest}.json").read_bytes())
    (args.work / "state/policy.json").write_text(json.dumps({
        "epoch": manifest["policy_epoch"], "source_watermark": manifest["source_watermark"], "deleted": [],
        "grants": {TOKEN: [f"scope-{i}" for i in range(5)]}, "expires_unix": int(time.time()) + 86400}))
    (args.work / "state/current").write_text(args.manifest)
    script = program(args)
    find = lambda q: {"find_all": {"token": TOKEN, "query": q, "most": args.most, "require_complete": False}}
    search = lambda q: {"search": {"token": TOKEN, "query": q}}

    def part(name, run):
        if not args.keep_cache:
            evict(args.root)
        service = Service(args.root, args.work / "state", args.work / "s", script)
        try:
            pid = service.process.pid
            cpu, before, started = cpu_seconds(pid), reads(args), time.monotonic()
            run(service.sock)
            status = proc_fields(pid, "status")
            log("part", part=name, seconds=round(time.monotonic() - started, 1), cpu_s=round(cpu_seconds(pid) - cpu, 1),
                storage_reads=reads(args) - before, service_peak_rss_mib=int(status["VmHWM"]) // 1024)
        finally:
            service.stop()

    part("kinds", lambda sock: kinds(args, sock))

    def offered(sock, rate, seconds):
        jobs, every = plan(rate, seconds, 70), []
        result = offer(sock, jobs, args.finders, find, args.quick, args.broad, every)
        log("each", part=f"offered-{rate:g}", rate=rate, seconds=seconds, plan=digest([q for _, q in jobs]),
            n_ms_try_total_moved=sorted(every))
        log("find_all_offered", rate=rate, seconds=seconds, finders=args.finders, broad=args.broad,
            quick_s=args.quick, **result)

    for item in filter(None, args.rates.split(",")):
        rate, _, seconds = item.partition(":")
        part(f"offered-{rate}", lambda sock: offered(sock, float(rate), float(seconds or args.seconds)))

    def beside(sock, busy):
        stop, made, moved, late = threading.Event(), [], queue.Queue(), []

        def always(k):
            wire = Wire(sock)
            for _, query in plan(50, 600, 90 + k):
                if stop.is_set():
                    return
                asked = find(query)
                asked["find_all"]["within_ms"] = int(1000 * args.quick)
                answer, ms = wire.ask(asked)
                if answer.get("error", {}).get("code") == "out_of_time":
                    moved.put(query)
                else:
                    made.append(ms)

        def always_broad():
            wire = Wire(sock)
            while not stop.is_set():
                try:
                    late.append(wire.ask(find(moved.get(timeout=.1)))[1])
                except queue.Empty:
                    pass
        pool = [threading.Thread(target=always, args=(k,)) for k in range(args.finders if busy else 0)]
        pool += [threading.Thread(target=always_broad) for _ in range(args.broad if busy else 0)]
        for t in pool:
            t.start()
        out = offer(sock, plan(args.search_rate, args.seconds, 80), 64, search)
        stop.set()
        for t in pool:
            t.join()
        log("beside", busy=busy, rate=args.search_rate, searches=out, lists=stats(made), moved_lists=stats(late))

    for busy in (False, True) if args.beside else ():
        part(f"beside-{busy}", lambda sock: beside(sock, busy))


if __name__ == "__main__":
    main()
