# #646 Mailbox rendering performance
Branch perf/extraction-scaling from 451fbe6, no PR or parent. Mailbox 6e93f4b, MSG in this commit. src/output/mailbox.rs and msg.rs share borrowed MailIndex. EML first and MSG last payload wins. No parser changes. cargo test --lib mailbox 11 passed and cargo test --lib output::msg 3 passed. No blockers.
842eb99 MSG complete. src/eml.rs now skips unrelated archives and indexes only embedded children, preserving duplicate rejection. cargo test --test vertical36_embedded_eml 7 passed. First 16k EML and 4k MSG release results 301 and 397ms with identical hashes to baseline.
7018fd9 embedded EML complete. cargo test --lib duplicate_body_payloads 1 passed, cargo test --test vertical36_embedded_eml 8 passed.
## Next exact change
Check /tmp/gate646, /tmp/times646, /tmp/finalbuild646 and rerun Docker after embedded changes. Compare fixtures and document.
