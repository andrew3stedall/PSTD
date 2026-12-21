"""Check that two delta builds answer targeted queries the same way, and correctly.

For sampled messages of a gen_corpus delta, one subject query each checks that
undated new mail is found without a sent time and never matches a date range,
that an edited message is found by its new subject at revision 2 and no longer by
its old one, and that a deleted message is no longer found by its old subject.

Needs pyarrow, for example `uv run --no-project --with pyarrow python -I delta_targets.py ...`.
"""
import argparse
import json
from pathlib import Path
import random
import subprocess

import pyarrow.parquet as pq

DOCS_PER_SHARD = 10_000


def heads(path):
    return pq.read_table(path, columns=["msg_key", "rev", "op", "scope_id", "sent_us",
                                        "subject"]).to_pylist()


def phrase(subject, scope, **extra):
    return {"subject": {"phrase": subject}, "scopes": [scope], **extra}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mail_index", type=Path)
    parser.add_argument("bootstrap", type=Path, help="gen_corpus bootstrap export directory")
    parser.add_argument("delta", type=Path, help="gen_corpus delta export directory")
    parser.add_argument("index", nargs="+", help="ROOT=MANIFEST of each delta build")
    parser.add_argument("--sample", type=int, default=40)
    parser.add_argument("--out", type=Path, required=True, help="new directory for queries")
    args = parser.parse_args()
    args.out.mkdir()
    rows = [r for s in json.loads((args.delta / "export.json").read_bytes())["shards"]
            for r in heads(args.delta / s["head"]["path"])]
    old_cache = {}

    def old(key):
        n = int(key[4:])
        shard = n // DOCS_PER_SHARD
        if shard not in old_cache:
            old_cache[shard] = heads(args.bootstrap / f"s{shard}" / "head.parquet")
        row = old_cache[shard][n % DOCS_PER_SHARD]
        assert row["msg_key"] == key and row["rev"] == "1"
        return row

    def distinct(subject):
        # Long subjects keep a phrase from matching more than one page of other mail.
        return subject is not None and len(subject.split()) >= 6

    groups = {"undated": [], "edited": [], "deleted": []}
    for r in rows:
        existing = int(r["msg_key"][4:]) < 1_000_000
        if r["op"] == "DELETE":
            groups["deleted"].append(r)
        elif r["sent_us"] is None:
            groups["undated"].append(r)
        elif existing:
            groups["edited"].append(r)
    rng = random.Random(695)
    queries, checks = [], []
    for name, members in groups.items():
        picked = 0
        for r in rng.sample(members, len(members)):
            if picked == args.sample:
                break
            before = old(r["msg_key"]) if name != "undated" else None
            if name == "undated" and distinct(r["subject"]):
                checks.append((len(queries), r["msg_key"], "found_undated"))
                queries.append(phrase(r["subject"], r["scope_id"]))
                checks.append((len(queries), r["msg_key"], "absent"))
                queries.append(phrase(r["subject"], r["scope_id"],
                                      date_range={"from": "1900-01-01T00:00:00Z"}))
            elif name == "edited" and distinct(r["subject"]) and distinct(before["subject"]) \
                    and r["subject"] != before["subject"]:
                checks.append((len(queries), r["msg_key"], "found_rev2"))
                queries.append(phrase(r["subject"], r["scope_id"]))
                checks.append((len(queries), r["msg_key"], "absent"))
                queries.append(phrase(before["subject"], before["scope_id"]))
            elif name == "deleted" and distinct(before["subject"]):
                checks.append((len(queries), r["msg_key"], "absent"))
                queries.append(phrase(before["subject"], before["scope_id"]))
            else:
                continue
            picked += 1
        if picked < args.sample:
            raise ValueError(f"only {picked} usable {name} messages")
    query_file = args.out / "queries.jsonl"
    query_file.write_text("".join(json.dumps(q) + "\n" for q in queries))

    outputs = []
    for spec in args.index:
        root, sha = spec.rsplit("=", 1)
        out = subprocess.check_output([args.mail_index, "query", "--root", root,
                                       "--manifest", sha, "--queries", query_file])
        hits = [json.loads(line)["hits"] for line in out.splitlines()]
        failures = []
        for i, key, want in checks:
            mine = [h for h in hits[i] if h["key"] == key]
            ok = {"absent": not mine,
                  "found_rev2": len(mine) == 1 and mine[0]["rev"] == "2",
                  "found_undated": len(mine) == 1 and mine[0]["rev"] == "2"
                  and mine[0].get("sent_us") is None}[want]
            if not ok:
                failures.append({"query": i, "key": key, "expected": want})
        outputs.append(hits)
        print(json.dumps({"index": spec, "checks": len(checks), "failures": failures}))
        if failures:
            raise SystemExit(f"{len(failures)} targeted checks failed for {spec}")
    if any(o != outputs[0] for o in outputs[1:]):
        raise SystemExit("the builds answer the targeted queries differently")
    print(json.dumps({"queries": len(queries), "checks": len(checks),
                      "groups": {k: len(v) for k, v in groups.items()}, "identical": True}))


if __name__ == "__main__":
    main()
