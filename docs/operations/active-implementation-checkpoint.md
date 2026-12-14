# #650 Shared external attachments
Branch perf/shared-attachments from 14e2074, no PR or parent. Scope opt-in export-files storage in src/cli.rs, src/engine/export.rs and src/output/attachment_store.rs. Keep occurrence IDs and logical paths, use manifest materialized_path for retrieval. No cross-run cache or TAR changes. No tests or blockers yet.
## Next exact change
Implement verified SHA-256 files, retrieval, saved-byte counts and regression tests.
