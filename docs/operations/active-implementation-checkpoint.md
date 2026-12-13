# #646 Mailbox rendering performance
Branch perf/extraction-scaling from 451fbe6, no PR or parent. Target repeated global scans in src/output/mailbox.rs render_profile and serialize_message_eml. Preserve first matches, input order, integrity and output. No parser changes. No tests yet or blockers.
## Next exact change
Measure synthetic EML rendering in examples/content_output_benchmark.rs then index borrowed records per render.
