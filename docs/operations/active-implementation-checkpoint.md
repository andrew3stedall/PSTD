# #646 Mailbox rendering performance
Branch perf/extraction-scaling from 451fbe6, no PR or parent. Target repeated global scans in src/output/mailbox.rs render_profile and serialize_message_eml. Preserve first matches, input order, integrity and output. No parser changes. No tests yet or blockers.
Mailbox indexes implemented. cargo test --lib mailbox passed 11/11. Release baseline eml 16000 256 took 33803 ms. No blockers.
## Next exact change
Reuse MailIndex in src/output/msg.rs and hoist last-wins MSG payload maps. Verify benchmark hashes.
