# #646 Mailbox rendering performance
perf/extraction-scaling from 451fbe6. No parent. Through 5497ea0, mailbox/MSG joins indexed and embedded payloads borrowed. This increment borrows unfiltered projections in src/engine/runner.rs and skips empty graphs in src/pst/embedded_graph.rs. EML first, MSG last, ambiguous embedded children rejected. No parser or contract changes.
cargo test --lib 386 passed. Previous full suite 519 passed. Stable CI lint passed, stricter Clippy flags existing argument counts. Release benchmark /tmp/times646, synthetic CLI /tmp/scale646.py with /tmp/scale646.pst, public workflow /tmp/progress646.sh.
## Next exact change
Validate final binary against /tmp/pstd-old, compare hashes, document results and clean up checkpoint before merge.
