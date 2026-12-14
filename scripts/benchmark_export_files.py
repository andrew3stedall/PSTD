"""Time direct exports and verify every projected row, EML and attachment.

Use a synthetic PST. Optionally compare with the previous external Python helper.
Only the extraction process is timed. Output validation and cleanup are excluded.
"""
import argparse
import hashlib
import json
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time


def fingerprint(root):
    digest = hashlib.sha256()
    counts = {}
    for folder in ("eml", "attachments"):
        files = sorted(p for p in (root / folder).rglob("*") if p.is_file())
        counts[folder] = len(files)
        for file in files:
            digest.update(file.relative_to(root).as_posix().encode())
            digest.update(file.stat().st_size.to_bytes(8, "big"))
            with file.open("rb") as stream:
                while chunk := stream.read(1024 * 1024):
                    digest.update(chunk)
    for name in ("email_content.ndjson", "message_status.ndjson", "attachments.jsonl"):
        digest.update(name.encode())
        counts[name] = 0
        with (root / name).open(encoding="utf-8") as source:
            for line in source:
                row = json.loads(line)
                row.pop("run_id", None)
                digest.update(json.dumps(row, sort_keys=True).encode())
                digest.update(b"\n")
                counts[name] += 1
    if not counts["email_content.ndjson"] or not counts["eml"]:
        raise SystemExit("Choose a synthetic mailbox containing exportable mail")
    return counts, digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/pstd"))
    parser.add_argument("--helper", type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--work-dir", type=Path, default=Path("target"))
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--jobs", type=int, nargs="+", default=[1, 8])
    args = parser.parse_args()
    if bool(args.helper) != bool(args.baseline) or args.runs < 1:
        parser.error("Use positive --runs and supply --baseline and --helper together")
    commands = {}
    if args.helper:
        commands["helper"] = [sys.executable, args.helper, "--pstd",
                              args.baseline.resolve(), args.source]
    for jobs in args.jobs:
        commands[f"jobs={jobs}"] = [args.binary.resolve(), "export-files", "--jobs",
                                    str(jobs), "--input", args.source, "--output"]
    timings = {name: [] for name in commands}
    reference = None
    for run in range(args.runs):
        for name in (reversed(commands) if run % 2 else commands):
            with tempfile.TemporaryDirectory(dir=args.work_dir) as tmp:
                dest = Path(tmp) / "export"
                start = time.perf_counter()
                subprocess.run([*commands[name], dest], check=True, stdout=subprocess.DEVNULL)
                timings[name].append(time.perf_counter() - start)
                current = fingerprint(dest)
                if reference is None:
                    reference = current
                if reference != current:
                    raise SystemExit(f"Output mismatch for {name}, run {run + 1}")
                print(name, timings[name][-1], flush=True)
    print(json.dumps({"counts": reference[0], "sha256": reference[1],
                      "median_seconds": {k: statistics.median(v) for k, v in timings.items()}}))


if __name__ == "__main__":
    main()
