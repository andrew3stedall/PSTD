# Direct NDJSON and file export

Use this command for a mailbox whose email records, EML files and attachments
should be separate files on disk. For the full evidence TAR, diagnostics,
archive profiles or directory batch processing, use `extract` or `batch`.

```sh
cargo build --release --bin pstd
target/release/pstd export-files --input mailbox.pst --output exported --jobs 8
```

The output must be a **new directory**. Each run reads one input. Work is
staged in a sibling directory and published by rename after all writes succeed.
Failed runs clean up staging on normal error returns. A forced termination may
leave a hidden `.pstd-*` directory. This command does not resume or overwrite
an existing export. On Linux the final rename atomically refuses a destination
created during the run. On other platforms ensure exclusive use of the destination.

## Files and keys

| File | Use |
|---|---|
| `email_content.ndjson` | Same record schema and order as canonical `data/email_content.jsonl`. Body content and attachment references are included. |
| `eml/<message_key>.eml` | Message headers and bodies using the separate profile's serializer. Attachment payloads are external. The original message may be unavailable or ineligible. |
| `message_status.ndjson` | Per-message decision, source class and folder. Check for `emitted_message_file` before opening an EML. Metadata-only status rows are excluded. |
| `attachments.jsonl` | NDJSON manifest in the existing attachment retrieval format. Join `attachment_ids` to `attachment_key` and verify `message_key`. Resolve non-null `materialized_path` relative to the export root. |
| `attachments/` | Validated files, including zero-byte files and recovered embedded EML payloads. Absent when no file is written. |
| `run_summary.json` | Run and PST IDs, row and file totals, skipped and unavailable message counts, and parser limit codes. Also printed on success. |

A missing or invalid payload retains its manifest record with a null path.
An ambiguous attachment ID or path aborts publication. No inline attachment
copies or placeholder emails are created. The attachment store is independent
of EML eligibility. The input path participates in ID generation, so use the
same input path when comparing runs.

## Performance and bounds

The default worker limit is the available CPU count capped at eight. The
accepted range is 1–64. Small inputs use fewer workers. Workers share the
file reader and immutable indexes and join in source order before resolving
embedded children. Platforms without positional reads decode serially.
After decoding, NDJSON, EML and external attachments can be written concurrently.
The command streams serialized rows and writes individual EML files as they
are rendered. Decoded records and payloads are still held in memory. Worker
limits do not impose a fixed memory ceiling.

### Measured results

A release build on Linux with 12 available CPUs and a Btrfs working directory
processed the same seed-7 synthetic PST of 101,346,304 bytes. Three alternating
runs included process startup, extraction, all output writes and process exit.
They excluded verification and cleanup. These timings measure filesystem writes
without a forced disk flush.

| Workflow | Elapsed seconds | Median |
|---|---|---:|
| Python helper using c0d46cc | 11.10, 10.97, 11.13 | 11.10 s |
| Native export with eight workers | 2.00, 2.32, 1.94 | 2.00 s |

The native command was **5.56× faster** than the helper using the immediately
preceding release build. A separate single run using the helper with 451fbe6,
before mailbox indexing, took 65.23 s. That older comparison includes the
benefit of PR #647. A separate native verification run during compilation took
4.88 s, illustrating the effect of competing work on these wall times.

Every timed comparison matched 16,043 email and message-status rows, 15,833 EML
files, 5,013 attachment records and 4,798 external files. The generator includes
children, non-mail records and intentionally damaged messages. The benchmark
checks file paths and bytes and compares ordered JSON records after dropping
run IDs and normalizing JSON formatting. The summary schemas differ and are
excluded. See [public fixture results](public-pst-progress-log.md#direct-file-export-648).

### Repeat the measurement

```sh
mkdir -p target/bench
rustc --edition=2021 -O tools/synthetic_pst.rs -o target/bench/generate
target/bench/generate --messages 16000 --seed 7 target/bench/mail.pst
python scripts/benchmark_export_files.py target/bench/mail.pst --jobs 1 8
```

For the previous workflow, add `--helper /path/to/pstd_export_files.py`
and `--baseline /path/to/previous/pstd` if those are available. Use
`--work-dir` to choose the destination filesystem. The benchmark creates
and removes temporary exports. File counts and timing depend on mailbox
contents, filesystem latency and the system's available CPUs.
