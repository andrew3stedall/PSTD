"""Run search-index/export.sql in Snowflake, build the download and compare it with a local build.

The upstream tables must already hold the corpus (tests/snowflake/01_load.sql) and the reference
directory must hold a scale_rehearsal.py run of the same corpus with results.json. With --parent the
run is a delta (tests/snowflake/02_load_delta.sql) built into --root on top of the Snowflake parent and
compared with the same generator delta built locally (--local-export, --local-root, --local-manifest).
Needs the Snowflake CLI (`snow`) with a named connection.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import time

from scale_rehearsal import RELEASE, digest, validate

EXPORT_SQL = Path(__file__).resolve().parents[1] / "export.sql"
TABLES = ("head", "participant", "attachment", "chunk")


def snow(connection, sql_file, log):
    started = time.monotonic()
    output = subprocess.run(["snow", "sql", "-c", connection, "--format", "json", "-f", sql_file],
                            capture_output=True, text=True)
    log.write_text(output.stdout + output.stderr)
    if output.returncode:
        raise RuntimeError(f"snow sql failed, see {log}")
    return json.loads(output.stdout), round(time.monotonic() - started, 3)


def summarise(root, sha, query_file):
    """Pack integrity, listing and query hits of any generation, for comparing two builds."""
    path = root / "manifests" / f"{sha}.json"
    manifest = json.loads(path.read_bytes())
    if digest(path) != sha:
        raise ValueError("manifest digest mismatch")
    for pack in manifest["packs"]:
        pack_path = root / pack["path"]
        if pack_path.stat().st_size != pack["bytes"] or digest(pack_path) != pack["sha256"]:
            raise ValueError("pack length or digest mismatch")
    exe = RELEASE / "mail-index"
    listing = subprocess.check_output([exe, "list", "--root", root, "--manifest", sha])
    result = subprocess.check_output(
        [exe, "query", "--root", root, "--manifest", sha, "--queries", query_file])
    hits = [json.loads(line)["hits"] for line in result.splitlines()]
    if len(hits) != len(query_file.read_bytes().splitlines()) or not any(hits):
        raise ValueError("missing query results")
    return {"manifest": sha, "parent": manifest["parent"], "pack_count": len(manifest["packs"]),
            "counts": manifest["counts"], "listing_rows": len(listing.splitlines()),
            "listing_sha256": hashlib.sha256(listing).hexdigest(),
            "hits_sha256": hashlib.sha256(json.dumps(hits, sort_keys=True).encode()).hexdigest(),
            "queries": len(hits)}


def render(run, docs_per_shard, shards, warehouse):
    """export.sql with the run set and the per-shard block repeated, otherwise unchanged."""
    text = EXPORT_SQL.read_text()
    head, marker, block = text.partition("SET shard = 0;")
    block, tail_marker, tail = block.partition("-- An operator step")
    if not marker or not tail_marker or block.count("@INDEX_BUILD/run/s0/") != 4:
        raise ValueError("export.sql no longer has the expected shard block")
    head = head.replace("SET docs_per_shard = 50000;",
                        f"SET docs_per_shard = {docs_per_shard};\nSET run = '{run}';"
                        f"\nUSE WAREHOUSE {warehouse};")
    out = [head]
    for n in range(shards):
        out.append(f"SET shard = {n};" + block.replace("@INDEX_BUILD/run/s0/",
                                                       f"@INDEX_BUILD/{run}/s{n}/"))
    # Independent counts: the joined source rows per shard, not the COPY results.
    out.append("""
SELECT w.shard AS "shard", COUNT(*) AS "head",
  (SELECT COUNT(*) FROM WORK x JOIN PARTICIPANT_FEED p ON p.msg_key=x.msg_key AND p.rev=x.rev
    WHERE x.shard=w.shard AND x.op='UPSERT') AS "participant",
  (SELECT COUNT(*) FROM WORK x JOIN FIELD_ATTACHMENT a ON a.msg_key=x.msg_key AND a.rev=x.rev
    WHERE x.shard=w.shard AND x.op='UPSERT') AS "attachment",
  (SELECT COUNT(*) FROM WORK x JOIN FIELD_CHUNK c ON c.msg_key=x.msg_key AND c.rev=x.rev
    WHERE x.shard=w.shard AND x.op='UPSERT') AS "chunk"
FROM WORK w GROUP BY w.shard ORDER BY w.shard;
""")
    return "".join(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path, help="new directory for the run")
    parser.add_argument("reference", type=Path, help="scale_rehearsal.py run directory")
    parser.add_argument("--connection", default="pstd_trial")
    parser.add_argument("--warehouse", default="PSTD_SEARCH_WH")
    parser.add_argument("--run", default="sf-rt-1")
    parser.add_argument("--docs-per-shard", type=int, default=50_000)
    parser.add_argument("--threads", type=int, default=6)
    parser.add_argument("--memory-mb", type=int, default=2048)
    parser.add_argument("--parent", help="parent manifest in --root: export a delta")
    parser.add_argument("--root", type=Path, help="index root holding the parent")
    parser.add_argument("--watermark", type=int, default=1)
    parser.add_argument("--local-export", type=Path, help="the same delta as generated locally")
    parser.add_argument("--local-root", type=Path, help="root of the local delta build")
    parser.add_argument("--local-manifest", help="manifest of the local delta build")
    args = parser.parse_args()
    work = args.work.resolve()
    work.mkdir()
    query_file = args.reference / "queries.jsonl"
    if args.parent:
        local = json.loads((args.local_export / "export.json").read_bytes())
        count = local["work_count"]
        reference_rows = {t: sum(e[t]["rows"] for e in local["shards"]) for t in TABLES}
    else:
        reference = json.loads((args.reference / "results.json").read_bytes())
        count = reference["messages"]
        reference_rows = reference["input_rows"]
    shards = -(-count // args.docs_per_shard)

    sql = work / "export.sql"
    sql.write_text(render(args.run, args.docs_per_shard, shards, args.warehouse))
    results, export_seconds = snow(args.connection, sql, work / "export.log")
    counts = {row["shard"]: row for row in results[-1]}
    unloaded = [row for result in results for row in result if "FILE_NAME" in row]
    if len(counts) != shards or len(unloaded) != 4 * shards:
        raise ValueError("unexpected shard or file count from Snowflake")
    print(json.dumps({"export_seconds": export_seconds, "files": len(unloaded)}), flush=True)

    source = work / "input"
    for n in range(shards):
        (source / f"s{n}").mkdir(parents=True)
    get = work / "get.sql"
    get.write_text("USE SCHEMA MAIL_SEARCH.IDX;\n" + "".join(
        f"GET @INDEX_BUILD/{args.run}/s{n}/ 'file://{source}/s{n}/' PARALLEL=16;\n"
        for n in range(shards)))
    _, get_seconds = snow(args.connection, get, work / "get.log")

    entries = []
    for n in range(shards):
        shard = {}
        for table in TABLES:
            path = source / f"s{n}" / f"{table}.parquet"
            rows = counts[n][table]
            # COPY reports the base name only, so the statements are matched in order.
            copied = unloaded[4 * n + TABLES.index(table)]
            if (copied["FILE_NAME"], copied["ROW_COUNT"], copied["FILE_SIZE"]) != (
                    f"{table}.parquet", rows, path.stat().st_size):
                raise ValueError(f"COPY output disagrees with counts for s{n}/{table}")
            shard[table] = {"path": f"s{n}/{table}.parquet", "rows": rows,
                            "bytes": path.stat().st_size, "sha256": digest(path)}
        entries.append(shard)
    if sum(e["head"]["rows"] for e in entries) != count:
        raise ValueError("head rows do not add up to the reference message count")
    export = {"version": 1, "run": args.run, "kind": "delta" if args.parent else "bootstrap",
              "parent": args.parent, "policy_epoch": 1, "watermark": args.watermark,
              "work_count": count, "shards": entries}
    (source / "export.json").write_text(json.dumps(export, sort_keys=True))
    input_rows = {t: sum(e[t]["rows"] for e in entries) for t in TABLES}
    if input_rows != reference_rows:
        raise ValueError(f"row totals differ from the reference: {input_rows}")

    root = args.root.resolve() if args.parent else work / "index"
    if not args.parent:
        root.mkdir()
    started = time.monotonic()
    log = work / "build.json"
    with log.open("wb") as out:
        subprocess.run([RELEASE / "mail-index", "build", "--input", source, "--root", root,
                        "--threads", str(args.threads), "--memory-mb", str(args.memory_mb)],
                       stdout=out, check=True)
    build_seconds = round(time.monotonic() - started, 3)
    outcome = json.loads(log.read_bytes())
    if outcome["status"] != "built":
        raise ValueError(f"expected a new generation, got {outcome}")
    if args.parent:
        validation = summarise(root, outcome["manifest"], query_file)
        expected = summarise(args.local_root, args.local_manifest, query_file)
    else:
        validation = validate(root, outcome["manifest"], count, query_file)
        expected = reference["first"]["validation"]
    # export.sql reshards by global sent order, so only the segment count may differ.
    def content(counts):
        return {k: v for k, v in counts.items() if k != "segments"}
    same = {"counts": content(validation["counts"]) == content(expected["counts"]),
            "listing_sha256": validation["listing_sha256"] == expected["listing_sha256"],
            "hits_sha256": validation["hits_sha256"] == expected["hits_sha256"]}
    result = {
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=RELEASE.parent.parent,
                                            text=True).strip(),
        "binary_sha256": digest(RELEASE / "mail-index"),
        "export_sql_sha256": hashlib.sha256(EXPORT_SQL.read_bytes()).hexdigest(),
        "kind": export["kind"], "parent": args.parent, "head_rows": count, "shards": shards, "docs_per_shard": args.docs_per_shard,
        "input_rows": input_rows,
        "input_bytes": sum(e[t]["bytes"] for e in entries for t in TABLES),
        "export_seconds": export_seconds, "get_seconds": get_seconds,
        "build_seconds": build_seconds, "validation": validation,
        "reference": expected, "matches_reference": same,
    }
    (work / "results.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result), flush=True)
    if not all(same.values()):
        raise SystemExit("the Snowflake export does not reproduce the reference index")


if __name__ == "__main__":
    main()
