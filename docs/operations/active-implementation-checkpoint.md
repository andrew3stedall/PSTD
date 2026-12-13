# #646 Mailbox rendering performance
Branch perf/extraction-scaling from 451fbe6. No parent. Implementation 348047d. Borrowed mailbox/MSG joins, embedded EML selection, unfiltered projections and empty graph fast path. No parser or contract changes. First EML and last MSG payload wins.
519 tests, fmt, stable CI Clippy, CLI/Python smoke and Docker passed. Strict Clippy flags existing argument counts. Four fixtures × nine profiles matched for selected output, attachment and body bytes. Batch 3 complete, 1 partial, 0 failures. Benchmark script passed all three profiles on Tika.
## Next exact change
Complete docs/operations/mailbox-performance.md from /tmp/doc646 with /tmp/pairedlog646 and /tmp/msgold646 vs /tmp/msglast646. Preserve caveats about load. Remove checkpoint from finished PR.
