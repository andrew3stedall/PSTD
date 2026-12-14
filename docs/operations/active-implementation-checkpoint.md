# #650 Shared external attachments
Branch perf/shared-attachments from 14e2074, no PR or parent. Scope opt-in export-files storage in src/cli.rs, src/engine/export.rs and src/output/attachment_store.rs. Keep occurrence IDs and logical paths, use manifest materialized_path for retrieval. No cross-run cache or TAR changes. No tests or blockers yet.
CLI flag, verified shared writes, occurrence-level retrieval and counts implemented. cargo test --lib attachment_store 2 passed, cargo test --test content_output_scaling 5 passed. No blockers.
332d600 implementation. CLI integration test passed (1). Synthetic 16k repeated saved 15307461 bytes, no consistent runtime benefit. Public sample progress and PQ32–36 identical. Batch 3 complete 1 partial. Tika test saved 11862 bytes.
## Next exact change
Run full gate, document opt-in contract, clean checkpoint and open PR.
