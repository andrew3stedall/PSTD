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

To write all emails into one archive instead of one file each, add `--pack-emails`:

```sh
target/release/pstd export-files --input mailbox.pst --output exported --pack-emails
```

The output must be a **new directory**. Each run reads one input. Work is
staged in a sibling directory and published by rename after all writes succeed.
A PST whose node or block index cannot be read fails with an error instead of
producing an empty export. Failed runs clean up staging on normal error returns.
If only some index pages are damaged, the command exports what it can read, exits
with code 0 and prints a warning. A forced termination may leave a hidden `.pstd-*` directory. This command does not resume or overwrite
an existing export. On Linux the final rename atomically refuses a destination
created during the run. On other platforms ensure exclusive use of the destination.

## Files and keys

| File | Use |
|---|---|
| `email_content.ndjson` | Same record schema and order as canonical `data/email_content.jsonl`. Body content and attachment references are included. |
| `eml/<message_key>.eml` | Message headers and bodies using the separate profile's serializer. Attachment payloads are external. The original message may be unavailable or ineligible. |
| `eml.tar` and `eml_index.ndjson` | Replace `eml/` with `--pack-emails`. See [below](#opt-in-packed-emails---pack-emails). |
| `message_status.ndjson` | Per-message decision, source class and folder. Check for `emitted_message_file` before opening an EML. Metadata-only status rows are excluded. |
| `attachments.jsonl` | NDJSON manifest in the existing attachment retrieval format. Join `attachment_ids` to `attachment_key` and verify `message_key`. Resolve non-null `materialized_path` relative to the export root. |
| `attachments/` | Validated files, including zero-byte files and recovered embedded EML payloads. Absent when no file is written. With `--deduplicate-attachments`, shared files live at `attachments/sha256/<sha256>`. |
| `run_summary.json` | Run and PST IDs, row and file totals, deduplication counters (`deduplicate_attachments`, `attachment_files_reused`, `attachment_bytes_saved`), skipped and unavailable message counts, and parser limit codes. `warnings` is present only when messages may be missing because an index is partly damaged. Also printed on success. |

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

## Opt-in packed emails (`--pack-emails`)

Creating one file per email takes longer than decoding on filesystems such as
Btrfs, and thousands of small files are slow to copy and delete. With
`--pack-emails`, the emails go into one uncompressed TAR file named `eml.tar`.

- `tar -xf eml.tar` creates the same `eml/<message_key>.eml` files, with the same
  bytes, as an export without the option.
- `eml_index.ndjson` has one row per email, ordered by `message_key`, with the
  `offset` and `size` of its bytes in `eml.tar`. Read that range to get one email
  without unpacking or scanning the archive:

  ```python
  import json

  rows = map(json.loads, open("exported/eml_index.ndjson"))
  position = {row["message_key"]: (row["offset"], row["size"]) for row in rows}

  def read_eml(message_key):
      offset, size = position[message_key]
      with open("exported/eml.tar", "rb") as archive:
          archive.seek(offset)
          return archive.read(size)
  ```

- The archive follows the order of messages in the PST. Its bytes do not depend on
  the number of workers.
- `run_summary.json` also contains `"eml_archive": "eml.tar"`. `eml_files` still
  counts the emails. All other files are the same as without the option.
- Attachments remain separate files. The option can be combined with
  `--deduplicate-attachments`.

Workers may finish messages out of order. At most 64 MiB of rendered emails wait
for an earlier batch before workers pause.

Median of nine alternating runs with eight workers on a 12-thread laptop. Memory is
the highest peak of those runs.

| Mailbox | Filesystem | Separate files | Packed | Peak memory |
|---|---|---:|---:|---:|
| 16,000 ordinary messages | Btrfs | 1.04 s | 0.61 s | 222 → 204 MB |
| 16,000 repetitive messages | Btrfs | 1.03 s | 0.59 s | 207 → 189 MB |
| Many duplicate attachments | Btrfs | 0.41 s | 0.28 s | 34 → 34 MB |
| 16,000 ordinary messages | tmpfs | 0.51 s | 0.49 s | 202 → 204 MB |
| 16,000 repetitive messages | tmpfs | 0.48 s | 0.47 s | 185 → 188 MB |
| Many duplicate attachments | tmpfs | 0.24 s | 0.23 s | 33 → 34 MB |

## Performance and bounds

The default worker limit is the available CPU count capped at eight. The
accepted range is 1–64. Small inputs use fewer workers. Workers share the
file reader and immutable indexes, take messages in batches of 32, and join in
source order before resolving embedded children. Platforms without positional
reads decode serially. Each worker finishes its batch: it renders the EML files,
formats the NDJSON rows, hands attachments over for writing and frees the decoded
records. The formatted rows stay in memory until every message has been decoded,
because they are written in message order. One copy of each distinct attachment
also stays in memory, so that later duplicates can be recognised. Peak memory
therefore grows with the size of the unique attachments.

With more than one worker, files pass through a queue of at most 64 MiB (or one
larger file) to separate writer threads, in addition to the worker limit. EML
files waiting in the queue are created before attachment files. Btrfs gets one
writer thread, because threads creating files there wait for the same index
locks. Other filesystems get two. NDJSON is written while the last files are
created. Worker limits do not impose a fixed memory ceiling.

On x86-64 processors with AVX2 but no SHA instructions, body and attachment
digests are computed eight at a time. Other processors hash one at a time.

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

Attachment bytes are immutable once decoded and carry a SHA-256 that is computed
at most once. A payload whose length and sampled words match an earlier one is
compared byte for byte, and an exact match reuses the earlier allocation and
digest without hashing. This also applies inside embedded messages and in the
default mode. The writer still checks every payload's digest against its record.

Release builds on Linux with 12 available CPUs (no SHA instructions), eight
workers and a Btrfs destination. Values are medians of 11 interleaved runs on a
shared machine. "Before" is the first deduplication build, d0b7b77.

| Mailbox | Mode | Before | After | Peak memory before | After |
|---|---|---:|---:|---:|---:|
| 2k messages, 145 MB attachments, 99% duplicate | Default | 1.45 s | 0.43 s | 188 MB | 49 MB |
| 2k messages, 145 MB attachments, 99% duplicate | `--deduplicate-attachments` | 0.63 s | 0.33 s | 188 MB | 48 MB |
| 16k messages, 39 MB attachments, 39% duplicate | Default | 2.29 s | 2.38 s | 234 MB | 229 MB |
| 16k messages, 39 MB attachments, 39% duplicate | `--deduplicate-attachments` | 2.26 s | 2.04 s | 234 MB | 233 MB |
| 16k messages, ordinary mix | Default | 2.34 s | 2.53 s | 234 MB | 248 MB |
| 16k messages, ordinary mix | `--deduplicate-attachments` | 2.30 s | 2.31 s | 233 MB | 247 MB |

CPU time spent hashing and comparing attachments fell from about 1,600 ms to
66 ms on the duplicate-heavy mailbox and from about 590 ms to 234 ms on the 39%
mailbox, where comparisons take 7 ms and the rest is the one digest each unique
payload needs.

The 16,000-message runs are limited by creating 15,833 EML files in one Btrfs
directory, which did not scale with threads, so differences of about 0.2 s there
are within run-to-run variation. Writing to tmpfs, the 39% mailbox went from
1.39 s to 0.96 s with deduplication and from 1.44 s to 1.04 s without.

| Mailbox | Physical files | Reused | Attachment bytes saved |
|---|---:|---:|---:|
| 99% duplicate | 53 | 2,261 | 143,574,600 (98.8%) |
| 39% duplicate | 2,897 | 1,901 | 15,307,461 (38.8%) |
| Ordinary mix | 4,756 | 42 | 0 (empty files) |

Every exported file matched the earlier build byte for byte, after normalizing
run IDs, for these three mailboxes and the four public fixtures in both modes
with 1, 3, 8 and 16 workers.

On the public `tika-testPST.pst` fixture,
`--deduplicate-attachments` reduces physical attachment files from 3 to 2
(1 reused) and attachment storage from 40,756 bytes to 28,894 bytes (11,862
bytes saved, 29.1%). Deduplication remains opt-in so default `export-files`
paths stay unchanged.

### Writing EML while decoding (#652)

EML files are now created while later messages are still being decoded, so the
time one Btrfs directory needs for thousands of new files overlaps with decoding
instead of following it. Attachment-table diagnostics are also counted in one
pass. Same machine, worker count and mailboxes as above, with medians of 11
interleaved runs against 7977827:

| Mailbox | Mode | Before | After | Peak memory before | After |
|---|---|---:|---:|---:|---:|
| 16k messages, ordinary mix | Default | 2.64 s | 1.28 s | 248 MB | 289 MB |
| 16k messages, ordinary mix | `--deduplicate-attachments` | 2.61 s | 1.41 s | 248 MB | 287 MB |
| 16k messages, 39% duplicate | Default | 2.47 s | 1.31 s | 232 MB | 275 MB |
| 16k messages, 39% duplicate | `--deduplicate-attachments` | 2.09 s | 1.29 s | 232 MB | 279 MB |
| 2k messages, 99% duplicate | Default | 0.51 s | 0.43 s | 48 MB | 62 MB |
| 2k messages, 99% duplicate | `--deduplicate-attachments` | 0.36 s | 0.34 s | 47 MB | 61 MB |

Other work on the machine makes individual runs vary by several tenths of a
second. On tmpfs, where creating files is cheap, medians of five runs improved
by 8–20% on the 16,000-message mailboxes. One, two and four writer threads
performed alike within that variation.

Exports matched 7977827 byte for byte, after normalizing run IDs, for these
mailboxes and the public fixtures in both modes with 1, 2, 3, 8 and 16 workers.

### Less CPU work per message (#654)

Decoding reuses verified blocks and parsed indexes within a message instead of
reading them again, batches are finished inside their worker, digests are
computed in groups, and NDJSON and EML text is written straight into its buffer.
Same machine, worker count and mailboxes as above, with medians of 11 interleaved
runs against 838658d:

| Mailbox | Mode | tmpfs before | After | Btrfs before | After | Peak memory before | After |
|---|---|---:|---:|---:|---:|---:|---:|
| 16k messages, ordinary mix | Default | 0.86 s | 0.50 s | 1.20 s | 1.04 s | 290 MB | 221 MB |
| 16k messages, ordinary mix | `--deduplicate-attachments` | 0.87 s | 0.51 s | 1.06 s | 0.98 s | 287 MB | 224 MB |
| 16k messages, 39% duplicate | Default | 0.85 s | 0.48 s | 1.29 s | 1.13 s | 270 MB | 206 MB |
| 16k messages, 39% duplicate | `--deduplicate-attachments` | 0.84 s | 0.48 s | 1.08 s | 0.88 s | 273 MB | 208 MB |
| 2k messages, 99% duplicate | Default | 0.39 s | 0.26 s | 0.41 s | 0.48 s | 60 MB | 34 MB |
| 2k messages, 99% duplicate | `--deduplicate-attachments` | 0.32 s | 0.19 s | 0.33 s | 0.24 s | 62 MB | 37 MB |

Peak memory is the Btrfs figure. Other work on the machine moves Btrfs medians
by 0.1–0.3 s between sessions. The 99% duplicate mailbox in default mode was
0.03–0.08 s slower on Btrfs in four sessions, while its fastest runs were about
equal.

With one worker on tmpfs, medians of three runs fell from 2.45 s to 1.30 s
(ordinary mix), 2.48 s to 1.24 s (39% duplicate) and 0.67 s to 0.45 s (99%
duplicate). User-space instructions fell by 54–56%.

Decoding the 16,000-message mailboxes takes about 0.4–0.5 s. On this Btrfs disk
one thread needs 0.6–0.9 s merely to create their 20,600 files with the contents
already in memory, so less decoding work has little further effect there.

Exports matched 7977827 byte for byte, after normalizing run IDs, for these
mailboxes, the public fixtures and a PST without messages, in both modes with 1,
2, 3, 8 and 16 workers. Canonical `extract` archives matched 838658d apart from
run IDs and timing.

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
