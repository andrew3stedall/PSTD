# #648 Direct file export
perf/direct-files from c0d46cc, no PR or parent. Implement native export in src/cli.rs and src/engine with canonical email rows, separate body-only EML and validated attachments. Preserve helper decision ordering and keys. No changes to extract or batch contracts. No tests or blockers yet.
Native export-files command and staged concurrent output pass cargo test --test export_files (2 passed). No blockers. CLI jobs currently bounds writers only.
7401db6 added export-files. Metadata decoding now uses source-ordered chunks for direct exports and bypasses archive-only reports. cargo test --test synthetic_pst direct_export passed 1/1 with 1 and 4 workers matching 73 synthetic rows and output files.
## Next exact change
Compare /tmp/native648 against /tmp/base648, measure writer costs, refine worker limits and staged publication. Run full gate.
