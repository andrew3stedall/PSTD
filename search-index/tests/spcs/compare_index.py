"""Compare ways to serve a large index from disk: larger parts, a small preload, pair packs.

    python3 compare_index.py publish DATA STAGE
    python3 compare_index.py serve STAGE DISK

`publish` builds the index of `large_index.py` with BUILD_ARGS, adds pair packs, works out the
expected answers of every run and copies all of it to STAGE. The generation without pair packs is
called `plain`, the one with them `pairs`.

`serve` copies both to DISK, checks every pack, and does RUNS, separated by commas. A run is
`NAME:GENERATION:RATE:SECONDS:WARM_UP:PRELOAD_MIB`, and starts a new service from an evicted page
cache. FIND_ALL, with options of `find_all.py` separated by semicolons, runs that first, with
every pack in memory if they include `--keep-cache`. With PRELOAD_MIB `all`, every pack is in memory before the service starts. MIX chooses the
searches of `service_offered.py`. After a run whose median is over STOP_P50_MS, the runs of the same
name are skipped: list rates in rising order. Every line is JSON. The process sleeps after `finished`.
"""
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import shutil
import subprocess
import sys
import time
from types import SimpleNamespace

import large_index
from large_index import ENV, EXE, log
from service_offered import arrivals, references

TESTS = Path(__file__).resolve().parent


def runs():
    for run in filter(None, ENV.get("RUNS", "").split(",")):
        name, generation, rate, seconds, warm_up, preload = run.split(":")
        yield name, generation, rate, seconds, warm_up, preload


def publish(data, stage):
    root, work = data / "index", data / "work"
    if not (data / "done.json").exists():
        large_index.build(data, int(ENV["SHARDS"]) * int(ENV["DOCS"]))
    plain = json.loads((data / "done.json").read_text())["manifest"]
    out = large_index.child("pairs", [EXE, "pairs", "--root", root, "--manifest", plain,
                                      "--threads", ENV.get("PAIR_THREADS", "8")])
    names = {"plain": plain, "pairs": json.loads(out)["manifest"]}
    packs = large_index.packs_of(root, names["pairs"])["packs"]
    log("pair_index", packs=len(packs), bytes=sum(p["bytes"] for p in packs),
        pair_bytes=sum(p["bytes"] for p in packs if "pairs" in p))
    large_index.load(root, packs)
    work.mkdir(exist_ok=True)
    for rate, seconds in sorted({(float(r[2]), float(r[3])) for r in runs()}):
        mix = arrivals(rate, seconds)[1]
        both = [references(SimpleNamespace(work=work, manifest=m, binary=EXE, root=root), mix)
                for m in names.values()]
        if both[0] != both[1]:
            raise ValueError("pair packs change the hits")
    log("references")
    for sub in ("packs", "manifests"):
        (stage / sub).mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    with ThreadPoolExecutor(int(ENV.get("COPY_THREADS", 32))) as pool:
        list(pool.map(lambda p: shutil.copyfile(root / p["path"], stage / p["path"]), packs))
    for m in names.values():
        shutil.copyfile(root / f"manifests/{m}.json", stage / f"manifests/{m}.json")
    for path in work.glob("reference-*.json"):
        shutil.copyfile(path, stage / path.name)
    (stage / "generations.json").write_text(json.dumps(names))
    log("published", **names, seconds=round(time.monotonic() - started, 1))


def serve(stage, disk):
    names = json.loads((stage / "generations.json").read_text())
    work = disk / "work"
    work.mkdir(exist_ok=True)
    for path in stage.glob("reference-*.json"):
        shutil.copyfile(path, work / path.name)
    out = subprocess.run([sys.executable, TESTS / "hydrate.py", stage, disk / "index", names["pairs"],
                          "--threads", ENV.get("COPY_THREADS", "16")], capture_output=True, text=True)
    if out.returncode:
        raise RuntimeError(f"hydrate: {out.stderr[-400:]}")
    log("hydrated", result=json.loads(out.stdout))
    plain = f"manifests/{names['plain']}.json"
    shutil.copyfile(stage / plain, disk / "index" / plain)
    stop, overloaded, loaded = float(ENV.get("STOP_P50_MS", "inf")), set(), None
    if ENV.get("FIND_ALL"):
        if "--keep-cache" in ENV["FIND_ALL"]:
            packs = large_index.packs_of(disk / "index", names["pairs"])["packs"]
            log("loaded", **large_index.load(disk / "index", packs))
            loaded = "pairs"
        with subprocess.Popen([sys.executable, "-u", TESTS / "find_all.py", disk / "index", names["pairs"], work,
                               *ENV["FIND_ALL"].split(";")], stdout=subprocess.PIPE, text=True) as p:
            for line in p.stdout:
                log(**json.loads(line))
        if p.returncode:
            raise RuntimeError(f"find_all.py: exit {p.returncode}")
    for name, generation, rate, seconds, warm_up, preload in runs():
        label = f"{name}-{rate}"
        if name in overloaded:
            log("skipped", label=label)
            continue
        whole = preload == "all"
        if whole and loaded != generation:
            packs = large_index.packs_of(disk / "index", names[generation])["packs"]
            log("loaded", **large_index.load(disk / "index", packs))
            loaded = generation
        serve = f"--read-budget-mib 1024 --preload-mib {0 if whole else preload}"
        out = subprocess.run([sys.executable, TESTS / "service_offered.py", disk / "index",
                              names[generation], work, "--rate", rate, "--seconds", seconds,
                              "--warm-up", warm_up, "--mix", ENV.get("MIX", "classic"), "--serve", serve,
                              *(["--keep-cache"] if whole else [])], capture_output=True, text=True)
        try:
            result = json.loads(out.stdout)
        except ValueError:
            log("offered_failed", label=label, err=out.stderr[-400:])
            continue
        classes = result.pop("by_class")
        if result["p50_ms"] > stop:
            overloaded.add(name)
        log("offered", label=label, **result)
        log("classes", label=label, ms={k: [v["p50_ms"], v["p99_ms"], v["max_ms"], v["over_1s"]]
                                        for k, v in classes.items()})
        log("times", label=label, ms={k: v["all_ms"] for k, v in classes.items()})


if __name__ == "__main__":
    log("container_start", mode=sys.argv[1], cpus=os.cpu_count())
    try:
        {"publish": publish, "serve": serve}[sys.argv[1]](*map(Path, sys.argv[2:]))
    except Exception as e:
        log("failed", error=repr(e)[:600])
    log("finished")
    while True:
        time.sleep(3600)
