# Direct NDJSON and file export

Use this command for a mailbox whose email records, EML files and attachments
should be separate files on disk. For the full evidence TAR, diagnostics,
archive profiles or directory batch processing, use `extract` or `batch`.

```sh
cargo build --release --bin pstd
target/release/pstd export-files --input mailbox.pst --output exported --jobs 8
# Optional: store identical attachment bytes once per export under attachments/sha256/<sha256>
target/release/pstd export-files --input mailbox.pst --output exported --jobs 8 --deduplicate-attachments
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
| `attachments/` | Validated files, including zero-byte files and recovered embedded EML payloads. Absent when no file is written. With `--deduplicate-attachments`, shared files live at `attachments/sha256/<sha256>`. |
| `run_summary.json` | Run and PST IDs, row and file totals, deduplication counters (`deduplicate_attachments`, `attachment_files_reused`, `attachment_bytes_saved`), skipped and unavailable message counts, and parser limit codes. Also printed on success. |

A missing or invalid payload retains its manifest record with a null path.
An ambiguous attachment ID or path aborts publication. No inline attachment
copies or placeholder emails are created. The attachment store is independent
of EML eligibility. The input path participates in ID generation, so use the
same input path when comparing runs.

## Opt-in attachment deduplication (`--deduplicate-attachments`)

Pass `--deduplicate-attachments` to store identical verified attachment bytes
once per export at `attachments/sha256/<sha256>` instead of per-occurrence
paths under `attachments/`.

- Each email keeps its own `attachment_key`, `message_key`, logical
  `archive_path`, and `filename_original` in `attachments.jsonl`.
- The first verified occurrence writes the shared file with
  `materialization_status: "attachment_file_emitted"`; subsequent occurrences
  with byte-identical payloads skip writing and record
  `materialization_status: "attachment_file_reused"` pointing to the same
  `materialized_path`.
- Deduplication is scoped strictly to a single export run (no cross-run cache,
  no TAR archive changes).
- `retrieve_attachment_by_id` resolves `materialized_path`, validates it against
  the expected logical or SHA-256 path, rejects null paths even if a stale file
  exists, and re-verifies size and SHA-256 on read.
- Corrupted payloads claiming the same digest still fail closed as
  `attachment_payload_integrity_failed` with `materialized_path: null`. Different
  bytes claiming a verified SHA-256 abort the export.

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

### Deduplication measurements (#650)

During `export-files`, decoded attachment bytes pass through a 64-shard
exact-match blob pool (`AttachmentBlobPool`): duplicates match by an O(1)
length-and-sample fingerprint plus byte equality (`memcmp`), skipping redundant
SHA-256 hashing and sharing a single `Arc<Vec<u8>>` across occurrences. In
`write_shared_disk_rows`, duplicate checks reduce to O(1) `Arc::ptr_eq`
(falling back to exact byte equality to guard against hash collisions), manifest
rows stream directly without `serde_json::Value` DOM allocation, unique files
write in parallel within the `--jobs` budget, Unicode block trailers are read
and verified in a single `pread` with slice-by-8 CRC32, and
`email_content.ndjson` formats chunks in parallel without `#[serde(flatten)]`
buffering.

Measured with full LTO release builds on Linux (12 CPUs, 8 workers, 3
alternating runs, full output-hash equivalence verified) before and after these
optimizations:

| Mailbox | Filesystem | Mode | Before | After | Speedup | Physical files | Reused | Bytes saved |
|---|---|---|---:|---:|---:|---:|---:|---:|
| 2k heavy-dup (148 MB, 145 MB att) | tmpfs | Default | 2.06 s | 0.42 s | **4.86×** | 2,314 | 0 | 0 |
| 2k heavy-dup (148 MB, 145 MB att) | tmpfs | `--deduplicate-attachments` | 0.97 s | 0.29 s | **3.31×** (7.04× vs old default) | 53 | 2,261 | 143,574,600 (98.8%) |
| 2k heavy-dup (148 MB, 145 MB att) | Btrfs | Default | 2.96 s | 0.82 s | **3.62×** | 2,314 | 0 | 0 |
| 2k heavy-dup (148 MB, 145 MB att) | Btrfs | `--deduplicate-attachments` | 1.11 s | 0.58 s | **1.92×** (5.13× vs old default) | 53 | 2,261 | 143,574,600 (98.8%) |
| 16k repeated (97 MB, 39.5 MB att) | tmpfs | Default | 1.93 s | 1.56 s | **1.24×** | 4,798 | 0 | 0 |
| 16k repeated (97 MB, 39.5 MB att) | tmpfs | `--deduplicate-attachments` | 1.86 s | 1.57 s | **1.19×** | 2,897 | 1,901 | 15,307,461 (38.8%) |
| 16k repeated (97 MB, 39.5 MB att) | Btrfs | `--deduplicate-attachments` | 3.49 s | 2.67 s | **1.30×** | 2,897 | 1,901 | 15,307,461 (38.8%) |
| 16k ordinary (97 MB, 39.5 MB att) | tmpfs | Default | 1.89 s | 1.57 s | **1.21×** | 4,798 | 0 | 0 |
| 16k ordinary (97 MB, 39.5 MB att) | tmpfs | `--deduplicate-attachments` | 1.76 s | 1.48 s | **1.19×** | 4,756 | 42 | 0 (empty files) |

On the attachment-writing stage alone (`write_attachments`), deduplication
processing dropped **4.6×** on `repeated.pst` (355 ms → 76.5 ms on tmpfs;
780 ms → 263 ms on Btrfs) and **3.5×** on `heavy-dup.pst` (51.8 ms → 15.0 ms on
tmpfs; 51.8 ms → 20.0 ms on Btrfs; **47–63× faster** than the pre-dedup
942 ms write stage). On the public `tika-testPST.pst` fixture,
`--deduplicate-attachments` reduces physical attachment files from 3 to 2
(1 reused) and attachment storage from 40,756 bytes to 28,894 bytes (11,862
bytes saved, 29.1%). Deduplication remains opt-in so default `export-files`
paths stay unchanged.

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
