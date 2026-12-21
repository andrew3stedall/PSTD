"""Serve a large index from a block volume on a small node, without holding it in memory.

    python3 disk_index.py publish DATA STAGE
    python3 disk_index.py serve STAGE NAME=DIR [NAME=DIR ...]

`publish` runs once on a large node: it builds the index as `large_index.py` does, works out the
expected answers of every phase, runs MEMORY_PHASES with the index in memory for comparison, and
copies the index and the answers to STAGE.

`serve` copies them from STAGE to each DIR, one per block volume, with `hydrate.py`, which checks
every pack. It then runs the phases. A later start finds the index on the volumes and runs
WAKE_PHASES, so it measures a wake from sleep.

A phase is `VOLUME:RATE:SECONDS:WARM_UP`, and phases are separated by commas (PHASES, WAKE_PHASES).
Each one starts a new service from an evicted page cache. MEMORY_PHASES are `RATE:SECONDS`. SERVE
holds more options for `mail-index serve`. As in `large_index.py`, every line is JSON, and the process
sleeps after `finished`, which DEADLINE_S brings about at the latest.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
import time

import large_index
from large_index import ENV, EXE, log
from service_offered import arrivals, references

TESTS = Path(__file__).resolve().parent
SERVE = ENV.get("SERVE", "--read-budget-mib 1024")


def phases(name):
    return [p.split(":") for p in ENV.get(name, "").split(",") if p]


def offered(label, root, manifest, work, rate, seconds, *options):
    out = subprocess.run([sys.executable, TESTS / "service_offered.py", root, manifest, work,
                          "--rate", rate, "--seconds", seconds, "--serve", SERVE, *options],
                         capture_output=True, text=True)
    try:
        result = json.loads(out.stdout)
    except ValueError:
        raise RuntimeError(f"{label}: {out.stderr[-400:]}") from None
    classes = result.pop("by_class")
    log("offered", label=label, **result)
    log("classes", label=label, ms={k: [v["p50_ms"], v["p99_ms"], v["max_ms"], v["over_1s"]]
                                    for k, v in classes.items()})


def publish(data, stage):
    marker, root, work = data / "done.json", data / "index", data / "work"
    if not marker.exists():
        large_index.build(data, int(ENV["SHARDS"]) * int(ENV["DOCS"]))
    manifest = json.loads(marker.read_text())["manifest"]
    packs = large_index.packs_of(root, manifest)["packs"]
    work.mkdir(exist_ok=True)
    log("load", **large_index.load(root, packs))
    started = time.monotonic()
    wanted = {(float(p[-3]), float(p[-2])) for p in phases("PHASES") + phases("WAKE_PHASES")}
    wanted |= {(float(rate), float(seconds)) for rate, seconds in phases("MEMORY_PHASES")}
    for rate, seconds in sorted(wanted):
        args = argparse.Namespace(work=work, manifest=manifest, binary=EXE, root=root)
        references(args, arrivals(rate, seconds)[1])
    log("references", phases=len(wanted), seconds=round(time.monotonic() - started, 1))

    def copy(name):
        target = stage / name
        shutil.copyfile(root / name, target)
        return target.stat().st_size

    # The other node only needs what is on the stage, so that goes first.
    for name in ("packs", "manifests"):
        (stage / name).mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    with ThreadPoolExecutor(int(ENV.get("COPY_THREADS", 32))) as pool:
        total = sum(pool.map(copy, [p["path"] for p in packs]))
    copy(f"manifests/{manifest}.json")
    for path in work.glob("reference-*.json"):
        shutil.copyfile(path, stage / path.name)
    (stage / "manifest").write_text(manifest)
    seconds = time.monotonic() - started
    log("published", manifest=manifest, bytes=total, seconds=round(seconds, 1),
        mib_per_s=round(total / seconds / (1 << 20), 1))
    for rate, seconds in phases("MEMORY_PHASES"):
        offered(f"memory-{rate}", root, manifest, work, rate, seconds, "--keep-cache")


def hydrate(stage, manifest, name, path):
    out = subprocess.run([sys.executable, TESTS / "hydrate.py", stage, path / "index", manifest, "--threads",
                          ENV.get("COPY_THREADS", "32")], capture_output=True, text=True)
    if out.returncode:
        raise RuntimeError(f"hydrate {name}: {out.stderr[-400:]}")
    result = json.loads(out.stdout)
    del result["test"]
    log("hydrated", volume=name, **result)


def serve(stage, volumes):
    first = next(iter(volumes.values()))
    marker = first / "ready"
    wake = marker.exists()
    if not wake:
        manifest = (stage / "manifest").read_text()
        for path in volumes.values():
            (path / "work").mkdir(exist_ok=True)
            for source in stage.glob("reference-*.json"):
                shutil.copyfile(source, path / "work" / source.name)
        with ThreadPoolExecutor(len(volumes)) as pool:
            list(pool.map(lambda v: hydrate(stage, manifest, *v), volumes.items()))
        marker.write_text(manifest)
    manifest = marker.read_text()
    for volume, rate, seconds, warm_up in phases("WAKE_PHASES" if wake else "PHASES"):
        path = volumes[volume]
        offered(f"{'wake-' if wake else ''}{volume}-{rate}-warm{warm_up}", path / "index", manifest,
                path / "work", rate, seconds, "--warm-up", warm_up)


def main(mode, *args):
    log("container_start", mode=mode, cpus=os.cpu_count(), started=ENV.get("STARTED"),
        memory=Path("/proc/meminfo").read_text().splitlines()[0])
    try:
        if mode == "publish":
            publish(*map(Path, args))
        else:
            serve(Path(args[0]), {name: Path(path) for name, path in (a.split("=") for a in args[1:])})
    except Exception as e:
        log("failed", error=repr(e)[:600])


if __name__ == "__main__":
    T0 = time.monotonic()
    body = threading.Thread(target=main, args=sys.argv[1:], daemon=True)
    body.start()
    body.join(float(ENV.get("DEADLINE_S", 7200)))
    log("finished", deadline_reached=body.is_alive(), seconds=round(time.monotonic() - T0, 1))
    if body.is_alive():
        for proc in Path("/proc").iterdir():
            if proc.name.isdigit() and int(proc.name) not in (1, os.getpid()):
                os.kill(int(proc.name), signal.SIGKILL)
    while True:
        time.sleep(3600)
