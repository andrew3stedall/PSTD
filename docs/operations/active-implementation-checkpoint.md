# #646 Mailbox rendering performance
Branch perf/extraction-scaling from 451fbe6, no PR or parent. Mailbox 6e93f4b, MSG in this commit. src/output/mailbox.rs and msg.rs share borrowed MailIndex. EML first and MSG last payload wins. No parser changes. cargo test --lib mailbox 11 passed and cargo test --lib output::msg 3 passed. No blockers.
## Next exact change
Test duplicate behavior. Compare release examples/content_output_benchmark.rs hashes with /tmp/baseboth then validate profiles and full gate.
