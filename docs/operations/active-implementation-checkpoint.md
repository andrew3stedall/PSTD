# #648 Direct file export
perf/direct-files from c0d46cc, no PR or parent. Implement native export in src/cli.rs and src/engine with canonical email rows, separate body-only EML and validated attachments. Preserve helper decision ordering and keys. No changes to extract or batch contracts. No tests or blockers yet.
Native export-files command and staged concurrent output pass cargo test --test export_files (2 passed). No blockers. CLI jobs currently bounds writers only.
7401db6 added export-files. Metadata decoding now uses source-ordered chunks for direct exports and bypasses archive-only reports. cargo test --test synthetic_pst direct_export passed 1/1 with 1 and 4 workers matching 73 synthetic rows and output files.
55615e4 measured 1.70s at 8 jobs on Btrfs versus helper 10.57s and original 65.23s, matching files/normalized rows. New EML writer split and Linux no-replace publication pass cargo test --test export_files (2) and cargo test --test synthetic_pst direct_export (1, 300 generated messages, jobs 1 and 8).
f433937 parallel EML writes had a small median win (1.933s vs 1.988s, three alternating runs). Attachment manifest now streamed. cargo test --test export_files --test synthetic_pst passed 7/7. No blockers.
ce21f65 production complete. cargo test --test export_files 3/3 including cleanup after duplicate ID. scripts/benchmark_export_files.py measured 11.102s helper vs 1.998s native at 8 jobs on Btrfs (three-run medians, digest bf6d241dc6ad7e0fe34f85b4b3f55c6654df96a65936a9ab4012da2c103ad596). Three public exports matched, both paths rejected Java fixture. Batch 3 complete, 1 partial, 0 failed.
## Next exact change
Finish docs/operations/direct-export.md. Confirm /tmp/finalgate648 and /tmp/docker648, inspect diff, remove checkpoint and open PR.
