# #650 Shared external attachments
Branch perf/shared-attachments from 14e2074, no PR or parent. Scope opt-in export-files storage in src/cli.rs, src/engine/export.rs and src/output/attachment_store.rs. Keep occurrence IDs and logical paths, use manifest materialized_path for retrieval. No cross-run cache or TAR changes. No tests or blockers yet.
CLI flag, verified shared writes, occurrence-level retrieval and counts implemented. cargo test --lib attachment_store 2 passed, cargo test --test content_output_scaling 5 passed. No blockers.
## Next exact change
Run /tmp/bench650.py with target/dup650 synthetic inputs, add command integration coverage and document results. Validate full gate.
