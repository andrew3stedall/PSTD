"""Compare two release CLIs on the same synthetic PST, including archive writes."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory
from time import perf_counter


def measure(binary, source, profile):
    with TemporaryDirectory() as directory:
        start = perf_counter()
        subprocess.run(
            [binary, "extract", "--input", source, "--output", directory,
             "--overwrite", "--output-profile", profile],
            stdout=subprocess.DEVNULL,
            check=True,
        )
        seconds = perf_counter() - start
        root = Path(directory)
        summary = json.loads((root / "run_summary.json").read_text(encoding="utf-8"))
        digest = hashlib.sha256()
        entries = 0
        # Avoid run identifiers and timestamps in the surrounding TAR metadata.
        for shard in sorted((root / "archives").glob("*.tar")):
            with tarfile.open(shard) as archive:
                for member in archive:
                    if not member.isfile() or not member.name.startswith(
                        ("outputs/", "bodies/", "attachments/")
                    ):
                        continue
                    digest.update(member.name.encode())
                    with archive.extractfile(member) as content:
                        while chunk := content.read(1024 * 1024):
                            digest.update(chunk)
                    entries += 1
        if not entries or not summary["messages_extracted"]:
            raise SystemExit("Expected a synthetic mailbox with extracted messages and payloads")
        return seconds, {
            "entries": entries,
            "sha256": digest.hexdigest(),
            **{key: summary[key] for key in (
                "messages_extracted", "messages_not_extracted",
                "attachments_extracted", "attachments_not_extracted",
            )},
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("--profiles", nargs="+", default=["canonical", "eml", "msg"],
                        choices=["canonical", "eml", "msg"])
    args = parser.parse_args()
    for profile in args.profiles:
        before, original = measure(args.baseline.resolve(), args.source, profile)
        after, current = measure(args.candidate.resolve(), args.source, profile)
        if original != current:
            raise SystemExit(f"{profile} output changed: {original} != {current}")
        print(json.dumps({
            "profile": profile, "before_seconds": before, "after_seconds": after,
            "speedup": before / after, **current,
        }), flush=True)


if __name__ == "__main__":
    main()
