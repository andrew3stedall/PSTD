"""Times bootstrap, deltas, compaction and queries for one or more builds in rotation.

`read_mb` and `reads` come from the operating system, as a stage mount would see them.

    python3 tests/bench.py WORK_DIR SHARDS DOCS RUNS NAME=EXE [NAME=EXE ...]

Corpora are generated once under WORK_DIR and reused. All builds must return the same
hits. Medians are printed and raw numbers go to WORK_DIR/results-SHARDSxDOCS.json.
"""
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
import random
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
CORPUS = HERE / "target" / "release" / "examples" / "gen_corpus"
COMMON = ("the to and of a in is for that on you we be with this are as it please will not or have "
          "your from at by if an our").split()


def word(rank):
    """Same spelling as gen_corpus.rs."""
    if rank < len(COMMON):
        return COMMON[rank]
    n, out = rank * 7 + 11, ""
    while n:
        out += "bcdfghklmnprstvw"[n % 16]
        n //= 16
        out += "aeiou"[n % 5]
        n //= 5
    return out


def queries(seed=1):
    """The recorded results use seed 1."""
    r = random.Random(seed)
    pick = lambda lo, hi: word(r.randrange(lo, hi))
    sets = {
        "common": lambda: {"body": {"all": [pick(0, 30), pick(0, 30)]}},
        "mid": lambda: {"body": {"all": [pick(100, 2000), pick(100, 2000)]}},
        "rare": lambda: {"body": {"all": [pick(50000, 400000)]}},
        "phrase": lambda: {"body": {"phrase": f"{pick(0, 12)} {pick(0, 12)} {pick(0, 300)}"}},
        "no_phrase": lambda: {"body": {"phrase": f"{pick(30, 300)} {pick(30, 300)} {pick(30, 300)}"}},
        "ordered": lambda: {"body": {"ordered": {"text": f"{pick(0, 30)} {pick(30, 300)}", "max_extra_words": 2}}},
        "attachment": lambda: {"attachment": {"name": {"extension": "pdf"},
                                              "content": {"phrase": f"{pick(0, 30)} {pick(0, 30)}"}}},
        "people": lambda: {"sender": [(lambda n: f"person.{n}@org{n % 900}.example")(r.randrange(50))],
                           "subject": {"all": [pick(0, 20)]}},
        "mixed": lambda: {"domain": {"exact": f"org{r.randrange(900)}.example", "role": "to"},
                          "date_range": {"from": "2023-11-01T00:00:00Z", "before": "2023-11-13T00:00:00Z"},
                          "body": {"all": [pick(0, 300)]}},
    }
    out = {name: [make() for _ in range(30)] for name, make in sets.items()}
    # Nothing matches, so every segment must be ruled out.
    out["miss"] = [q for i in range(10) for q in (
        {"body": {"all": [f"qqmissing{i}"]}}, {"sender": [f"missing.{i}@org1.example"]},
        {"attachment": {"name": {"exact": f"qqmissing {i}.pdf"}}})]
    # Two common words in order with 0 to 5 extra words, five queries each. Added last so
    # the queries above, and their order, stay as they were.
    out["ordered_common"] = [
        {"body": {"ordered": {"text": f"{pick(0, 30)} {pick(0, 30)}", "max_extra_words": i % 6}}}
        for i in range(30)]
    out["miss_word"] = absent_words(r)
    return out


def advanced(seed=1):
    """Searches as people combine them. `any_*` look for a clause in the email or its attachments.
    `all5_*` have five filters: a time range, a domain in any role, words anywhere, a subject with
    one word or another, and a sender to leave out. The name tells what is special."""
    r = random.Random(f"advanced {seed}")
    pick = lambda lo, hi: word(r.randrange(lo, hi))

    def five(anywhere, days=365, subjects=(0, 30)):
        # The corpus has a message every 7 s back from 14 November 2023, for ten years at 45M.
        end = datetime(2023, 11, 15, tzinfo=timezone.utc) - timedelta(days=r.randrange(max(1, 3650 - days)))
        who = r.randrange(900)
        return {"date_range": {"from": (end - timedelta(days=days)).isoformat(), "before": end.isoformat()},
                "domain": {"exact": f"org{who}.example"}, "anywhere": anywhere,
                "subject": {"any": [{"all": [pick(*subjects)]}, {"all": [pick(*subjects)]}]},
                "not": {"sender": [f"person.{who}@org{who}.example"]}}
    mid = lambda: {"all": [pick(100, 2000)]}
    sets = {
        "any_word": lambda: {"anywhere": mid()},
        "any_rare": lambda: {"anywhere": {"all": [pick(50000, 400000)]}},
        "any_phrase": lambda: {"anywhere": {"phrase": f"{pick(0, 12)} {pick(0, 12)} {pick(0, 300)}"}},
        "any_no_phrase": lambda: {"anywhere": {"phrase": f"{pick(30, 300)} {pick(30, 300)} {pick(30, 300)}"}},
        "all5_month": lambda: five(mid(), 30),
        "all5_year": lambda: five(mid()),
        "all5_decade": lambda: five(mid(), 3650),
        "all5_phrase": lambda: five({"phrase": f"{pick(0, 30)} {pick(0, 300)}"}),
        "all5_rare_word": lambda: five({"all": [pick(50000, 400000)]}, 3650),
        "all5_rare_subject": lambda: five(mid(), 3650, (100, 2000)),
    }
    return {name: [make() for _ in range(30)] for name, make in sets.items()}


def short_hash(word):
    """`hash_bytes` in text.rs for a word of at most 16 bytes."""
    lo, hi = (int.from_bytes(word.ljust(16, b"\0")[i:i + 8], "little") for i in (0, 8))
    m = ((lo ^ len(word)) ^ 0x9e3779b97f4a7c15) * (hi ^ 0xd1b54a32d192ed03)
    return (m ^ (m >> 64)) & (1 << 64) - 1


def absent_words(r):
    """Body words that occur nowhere, ten of each kind. Corpus words use only the letters of
    `word`, and its numbers are below 2^40."""
    pick = lambda: word(r.choice((r.randrange(0, 30), r.randrange(30, 2000), r.randrange(2000, 400000))))
    found = [pick() + r.choice("qxjz") for _ in range(10)]
    found += [pick()[:-1] + r.choice("qxjz") for _ in range(10)]
    # Hashes that share their top 16 bits with a frequent word: one routing bucket in mailrt01.
    for _ in range(10):
        top, n = short_hash(word(r.randrange(0, 300)).encode()) >> 48, 0
        while short_hash(b"qqnear%d" % n) >> 48 != top:
            n += 1
        found.append(f"qqnear{n}")
    found += [pick() + "qq" + pick() + "qq" + pick() for _ in range(10)]
    found += [str((1 << 41) + r.randrange(1 << 40)) for _ in range(10)]
    return [{"body": {"all": [w]}} for w in found]


def run(*args):
    start = time.perf_counter()
    p = subprocess.Popen([str(a) for a in args], stdout=subprocess.PIPE)
    out = p.stdout.read()
    os.waitid(os.P_PID, p.pid, os.WEXITED | os.WNOWAIT)
    io = dict(s.split(": ") for s in Path(f"/proc/{p.pid}/io").read_text().splitlines())
    _, status, use = os.wait4(p.pid, 0)
    p.returncode = status
    if status:
        raise SystemExit(f"failed: {args}")
    return out, {"wall": time.perf_counter() - start, "cpu": use.ru_utime + use.ru_stime,
                 "rss_mb": use.ru_maxrss / 1024, "reads": int(io["syscr"]),
                 "read_mb": int(io["rchar"]) / 1e6}


def size(root, sha):
    manifest = root / "manifests" / f"{sha}.json"
    return manifest.stat().st_size + sum(p["bytes"] for p in json.loads(manifest.read_bytes())["packs"])


def search(exe, root, sha, work, result, hits):
    """One process per query class, so a class cannot warm another."""
    for name, rows in queries().items():
        f = work / f"{name}.ndjson"
        f.write_text("".join(json.dumps(q) + "\n" for q in rows))
        out, use = run(exe, "query", "--root", root, "--manifest", sha, "--queries", f)
        rows = [json.loads(s) for s in out.splitlines()]
        result["query." + name] = {
            k: use[k] for k in ("wall", "rss_mb", "reads", "read_mb")}
        hits.append(hashlib.sha256(json.dumps([r["hits"] for r in rows], sort_keys=True).encode()).hexdigest())


def change(exe, root, delta, parent):
    spec = json.loads((delta / "export.json").read_text())
    spec["parent"] = parent
    (delta / "export.json").write_text(json.dumps(spec))
    os.sync()
    out, use = run(exe, "build", "--input", delta, "--root", root)
    return json.loads(out)["manifest"], use


def once(exe, work, base, tiny, delta):
    root = work / "root"
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir()
    result, hits = {}, []
    os.sync()
    out, result["build"] = run(exe, "build", "--input", base, "--root", root)
    sha = json.loads(out)["manifest"]
    result["build"]["index_mb"] = size(root, sha) / 1e6
    search(exe, root, sha, work, result, hits)
    _, result["tiny"] = change(exe, root, tiny, sha)
    sha, result["delta"] = change(exe, root, delta, sha)
    os.sync()
    out, result["compact"] = run(exe, "compact", "--root", root, "--manifest", sha, "--run", "c")
    sha = json.loads(out)["manifest"]
    result["compact"]["index_mb"] = size(root, sha) / 1e6
    search(exe, root, sha, work, {}, hits)
    shutil.rmtree(root)
    return result, hits


def main():
    work, shards, docs, runs = Path(sys.argv[1]), *map(int, sys.argv[2:5])
    builds = dict(a.split("=", 1) for a in sys.argv[5:])
    work.mkdir(parents=True, exist_ok=True)
    tag = f"{shards}x{docs}"
    base, tiny, delta = (work / f"{name}-{tag}" for name in ("base", "tiny", "delta"))
    total = shards * docs
    for out, args in ((base, ["bootstrap", base, shards, docs]),
                      (tiny, ["delta", tiny, total, 10, "0" * 64]),
                      (delta, ["delta", delta, total, 5000, "0" * 64])):
        if not (out / "export.json").exists():
            subprocess.run([CORPUS, *map(str, args)], check=True)
    for f in [p for d in (base, tiny, delta) for p in d.rglob("*.parquet")]:
        # Fill the page cache from another process. A child's peak memory starts at ours.
        subprocess.run(["cat", f], stdout=subprocess.DEVNULL, check=True)
    all_runs, expected = {name: [] for name in builds}, None
    for i in range(runs):
        for name, exe in builds.items():
            result, hits = once(exe, work, base, tiny, delta)
            expected = expected or hits
            if hits != expected:
                raise SystemExit(f"{name}: hits differ from {next(iter(builds))}")
            all_runs[name].append(result)
            print(i, name, *(f"{k}={result[k]['wall']:.2f}s" for k in ("build", "delta", "compact")), flush=True)
    (work / f"results-{tag}.json").write_text(json.dumps(all_runs))
    print(f"\n{'':24}" + "".join(f"{n:>22}" for n in builds))
    first = next(iter(all_runs.values()))[0]
    for step in first:
        for unit in first[step]:
            cells = []
            for results in all_runs.values():
                v = [r[step][unit] for r in results]
                cells.append(f"{statistics.median(v):12.3f} ±{(max(v) - min(v)) / 2:8.3f}")
            print(f"{step + ' ' + unit:24}" + "".join(cells))


if __name__ == "__main__":
    main()
