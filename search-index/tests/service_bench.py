"""Compare local service and Lucene exact-term top-10 card reads on Linux."""
import argparse
import concurrent.futures
from contextlib import contextmanager
import math
import statistics
import threading

from acceptance import Base, EXE, HERE, json, message, Path, socket, subprocess, tempfile, time


REQUEST = json.dumps({"search": {"token": "reader",
                      "query": {"subject": {"all": ["benchmark"]}, "limit": 10}}}).encode() + b"\n"


def proc(pid, name, key):
    for line in Path(f"/proc/{pid}/{name}").read_text().splitlines():
        label, _, value = line.partition(":")
        if label == key:
            return int(value.split()[0])
    raise RuntimeError(f"missing {key} for process {pid}")


def publish(state, generation):
    pending = state / "pending"
    pending.write_text(generation)
    pending.replace(state / "current")


@contextmanager
def start_service(command):
    with tempfile.TemporaryDirectory(prefix="mail-bench-") as directory:
        path = str(Path(directory) / "socket")
        process = subprocess.Popen([*command, path])
        try:
            for _ in range(1000):
                if Path(path).exists():
                    break
                if process.poll() is not None:
                    raise RuntimeError("service startup failed")
                time.sleep(.01)
            yield process, path
        finally:
            process.terminate()
            process.wait(timeout=10)


def measure(command, state, initial, refreshed, users, expect):
    publish(state, initial)
    phase = threading.Barrier(users, timeout=60)
    publication = threading.Barrier(users, action=lambda: publish(state, refreshed), timeout=60)

    def worker(count, refresh=False):
        samples = []
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(60)
            for attempt in range(100):
                try:
                    client.connect(path)
                    break
                except ConnectionRefusedError:
                    if attempt == 99:
                        raise
                    time.sleep(.01)
            with client.makefile("rwb") as wire:
                if count > 1:
                    phase.wait()
                for n in range(count):
                    if refresh and n == count // 2:
                        publication.wait()
                    start = time.perf_counter()
                    wire.write(REQUEST)
                    wire.flush()
                    result = json.loads(wire.readline())
                    elapsed = 1000 * (time.perf_counter() - start)
                    if "error" in result:
                        raise RuntimeError(result)
                    hits = result["page"]["hits"]
                    keys = tuple(h["key"] for h in hits)
                    if keys != expect[int(refresh and n >= count // 2)] or any(
                            h["scope"] != "t1" for h in hits):
                        raise RuntimeError("mixed generation or unexpected result")
                    samples.append((elapsed, result["page"].get("stats", {}).get("bytes")))
        return samples

    def wave(refresh=False):
        phase.reset()
        with concurrent.futures.ThreadPoolExecutor(max_workers=users) as pool:
            futures = [pool.submit(worker, 20, refresh) for _ in range(users)]
            return [sample for f in futures for sample in f.result()]

    def report(run):
        before = proc(process.pid, "io", "read_bytes")
        samples = run()
        disk = proc(process.pid, "io", "read_bytes") - before
        times = sorted(t for t, _ in samples)
        out = {f"p{p}_ms": round(times[math.ceil(len(times) * p / 100) - 1], 3)
               for p in (50, 95, 99)}
        out.update(disk_read_bytes=disk, peak_rss_kib=proc(process.pid, "status", "VmHWM"))
        logical = [b for _, b in samples if b is not None]
        if logical:
            out["median_logical_read_bytes"] = statistics.median(logical)
        return out

    cold_samples = []
    for _ in range(10):
        with start_service(command) as (process, path):
            cold_samples.append(report(lambda: worker(1)))
    cold = {
        f"p{p}_ms": sorted(sample["p50_ms"] for sample in cold_samples)[math.ceil(len(cold_samples) * p / 100) - 1]
        for p in (50, 95, 99)
    }
    cold["disk_read_bytes"] = sum(sample["disk_read_bytes"] for sample in cold_samples)
    cold["peak_rss_kib"] = max(sample["peak_rss_kib"] for sample in cold_samples)
    if "median_logical_read_bytes" in cold_samples[0]:
        cold["median_logical_read_bytes"] = statistics.median(
            sample["median_logical_read_bytes"] for sample in cold_samples)
    with start_service(command) as (process, path):
        worker(1)
        warm = report(wave)
        refresh = report(lambda: wave(True))
    return {"cold": cold, "warm": warm, "refresh": refresh,
            "refresh_p95_change_pct": round(100 * (refresh["p95_ms"] / warm["p95_ms"] - 1), 1)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--java", required=True)
    parser.add_argument("--lucene-jar", required=True)
    parser.add_argument("--users", type=int, default=300)
    parser.add_argument("--docs", type=int, default=10000)
    args = parser.parse_args()
    fixture = Base()
    fixture.setUp()
    try:
        state = fixture.tmp
        def mails(first, last):
            return [message(f"k{i}", i, "benchmark" if i % 3 == 0 else "other",
                            scope="t2" if i % 5 == 0 else "t1") for i in range(first, last)]

        first = fixture.build(fixture.export(fixture.spec([mails(0, args.docs)])))
        second = fixture.build(fixture.export(fixture.spec([mails(args.docs, args.docs + 100)],
                                                          first, watermark=2)))
        (state / "policy.json").write_text(json.dumps({
            "epoch": 1, "source_watermark": 2, "grants": {"reader": ["t1"]},
            "deleted": [], "expires_unix": int(time.time()) + 3600,
        }))
        java = Path(args.java).resolve()
        subprocess.run([java.with_name("javac"), "-cp", args.lucene_jar, "-d", state,
                        HERE / "tests" / "LuceneBaseline.java"], check=True)
        lucene = [java, "-Xms32m", "-Xmx512m", "-cp", f"{state}:{args.lucene_jar}", "LuceneBaseline"]
        for name, size in (("one", args.docs), ("two", args.docs + 100)):
            subprocess.run([*lucene, "build", state / name, str(size)], check=True)
        expect = [tuple(f"k{i}" for i in range(n - 1, -1, -1) if i % 3 == 0 and i % 5 != 0)[:10]
                  for n in (args.docs, args.docs + 100)]
        print(json.dumps({
            "users": args.users, "docs": args.docs,
            "mail_index": measure([EXE, "serve", "--root", fixture.root, "--state", state, "--socket"],
                                  state, first, second, args.users, expect),
            "lucene": measure([*lucene, "serve", state], state, "one", "two", args.users, expect),
        }, indent=2))
    finally:
        fixture.doCleanups()


if __name__ == "__main__":
    main()
