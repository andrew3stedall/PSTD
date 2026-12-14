# #648 Direct file export
perf/direct-files from c0d46cc, no PR or parent. Implement native export in src/cli.rs and src/engine with canonical email rows, separate body-only EML and validated attachments. Preserve helper decision ordering and keys. No changes to extract or batch contracts. No tests or blockers yet.
## Next exact change
Reuse mailbox rendering for direct files and compare against /tmp/base648 from the helper. Then parallelize independent work and measure.
