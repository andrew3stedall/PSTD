# #652 Write EML files while decoding
Branch perf/stream-eml from 7977827, no PR or parent. Scope: `extract_metadata_with_limits` in src/engine/metadata.rs, src/engine/export.rs, column counts in src/pst/table_context.rs. Output bytes, paths and order must not change. No packed output, no `extract` or `batch` change.
Established: an EML needs only its own message's header, recipients and bodies, all final once that message (or embedded child) is decoded. Creating many files in one Btrfs directory does not scale with threads.
No tests or blockers yet.
## Next exact change
Decode in small batches, pass each batch to a sink that renders EML, and write files from separate threads through a bounded channel.
