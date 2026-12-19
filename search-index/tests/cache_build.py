"""Time one Linux `mail-index build` with its input evicted from or loaded into page cache.

Prints one JSON line: wall and CPU time, peak RSS, I/O counters, sampled thread states,
CPU clock and package temperature, host-wide CPU use, and the builder's per-role finish
times (`MAIL_INDEX_TIMINGS`).

    python3 tests/cache_build.py EXE INPUT NEW_ROOT cold|warm THREADS MEMORY_MB
"""
import json
import os
import resource
import subprocess
import sys
import time
from pathlib import Path

FIELDS = ("user", "nice", "system", "idle", "iowait", "irq", "softirq")


def host_cpu():
    return dict(zip(FIELDS, map(int, Path("/proc/stat").read_text().split()[1:8])))


def mean_mhz():
    rates = [int(p.read_text()) for p in Path("/sys/devices/system/cpu").glob("cpu[0-9]*/cpufreq/scaling_cur_freq")]
    return sum(rates) / len(rates) / 1000 if rates else 0


def package_sensor():
    for zone in Path("/sys/class/thermal").glob("thermal_zone*"):
        if (zone / "type").read_text().strip() == "x86_pkg_temp":
            return zone / "temp"
    return None


def prepare(source, cache):
    for path in (p for p in source.rglob("*") if p.is_file()):
        fd = os.open(path, os.O_RDONLY)
        try:
            if cache == "cold":
                os.fsync(fd)  # dirty pages cannot be evicted
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            else:
                while os.read(fd, 1 << 22):
                    pass
        finally:
            os.close(fd)


def main():
    exe, source, root, cache, threads, memory = sys.argv[1:7]
    if cache not in ("cold", "warm"):
        raise SystemExit("cache must be cold or warm")
    source, root = Path(source), Path(root)
    prepare(source, cache)
    root.mkdir()
    sensor = package_sensor()
    before, rates, temps, states, io = host_cpu(), [], [], {}, {}
    started = time.monotonic()
    proc = subprocess.Popen([exe, "build", "--input", source, "--root", root, "--threads", threads,
                             "--memory-mb", memory], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env=dict(os.environ, MAIL_INDEX_TIMINGS="1"))
    while proc.poll() is None:
        try:
            for task in Path(f"/proc/{proc.pid}/task").iterdir():
                state = (task / "stat").read_text().rsplit(")", 1)[1].split()[0]
                states[state] = states.get(state, 0) + 1
            io = dict(line.split(": ") for line in Path(f"/proc/{proc.pid}/io").read_text().splitlines())
        except (OSError, ValueError):
            pass
        rates.append(mean_mhz())
        if sensor:
            temps.append(int(sensor.read_text()) // 1000)
        time.sleep(0.2)
    wall = time.monotonic() - started
    after = host_cpu()
    out, err = proc.stdout.read(), proc.stderr.read().decode()
    if proc.returncode:
        raise SystemExit(err[-2000:])
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    timings = next((json.loads(line) for line in err.splitlines() if line.startswith('{"timings"')), {})
    print(json.dumps({
        "cache": cache, "wall": round(wall, 3), "cpu": round(usage.ru_utime + usage.ru_stime, 3),
        "rss_kib": usage.ru_maxrss, "manifest": json.loads(out)["manifest"],
        "rchar": int(io.get("rchar", 0)), "read_bytes": int(io.get("read_bytes", 0)),
        "thread_states": states, "mhz_mean": round(sum(rates) / len(rates)) if rates else 0,
        "pkg_c_max": max(temps) if temps else None,
        "host_cpu_jiffies": {k: after[k] - before[k] for k in FIELDS}, **timings,
    }))


if __name__ == "__main__":
    main()
