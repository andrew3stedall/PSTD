# #648 Direct file export
perf/direct-files from c0d46cc, no PR or parent. Implement native export in src/cli.rs and src/engine with canonical email rows, separate body-only EML and validated attachments. Preserve helper decision ordering and keys. No changes to extract or batch contracts. No tests or blockers yet.
Native export-files command and staged concurrent output pass cargo test --test export_files (2 passed). No blockers. CLI jobs currently bounds writers only.
## Next exact change
Parallelize src/engine/metadata.rs candidate decoding in source order and bypass archive-only projections, preserving full canonical path. Compare /tmp/direct648.pst against /tmp/base648.
