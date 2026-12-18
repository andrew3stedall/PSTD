# Active implementation checkpoint

Updated: 2026-12-18

## Active delivery

- Issue #600; parent #599; branch `agent/coverage-foundation`; draft PR #611.
- Current main is `7e3ab35`. Main already contains the generic HID/NID path (`bth`, `property_source`, `pc_tree`, `tc_reader`) with bounded owner-root lookup and unresolved HNID evidence. Do not reintroduce the older duplicated resolver from the stale PR branch.
- Current increment: remove the attachment resolver's early return for unresolved `PR_ATTACH_DATA_BIN` so it can try the existing unique SLBLOCK-to-BID mapping. Raw unresolved four-byte HNIDs remain ineligible as inline payloads. Added targeted strict Clippy allowances and version-compatible `chunks_exact_to_as_chunks` suppressions.

## Established conclusions

- The original PR branch diverged from current main and replaced newer modules/APIs; it was reset locally to current main and rebuilt as a focused delta. The old branch tip is preserved at `backup/coverage-foundation-pre-rebase`.
- The generic subnode resolver remains owner-scoped and fail-closed. Attachment's direct fallback is admitted only for one SLBLOCK mapping and one loaded data BID; missing/ambiguous mappings remain unavailable.
- Tika fixture proves exact DOCX (11,862 bytes), embedded EML (17,032 bytes), and child attachment (11,862 bytes) after the fix.

## Validation

- `cargo fmt` completed.
- `cargo test --lib attachment_property_context`: 13 passed, 0 failed, including new regression `unresolved_binary_hnid_uses_only_a_unique_validated_slblock_mapping` and existing ambiguous/missing reference rejection.
- `cargo test --all`: passed (431 library tests; all binary, integration, synthetic, and doc tests).
- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo run -- --help`, `cargo run -- version`, `cargo run -- inspect --help`, and `cargo run -- batch --help`: passed.
- Exact-head CI's first baseline run used Clippy 1.100, where `chunks_exact_to_as_chunks` is a known warning; local Clippy 1.94 did not recognize that lint. Added function-level `allow(unknown_lints)` plus the targeted Clippy suppression on the three affected functions. Local strict Clippy passes with the cross-version attributes; CI rerun is pending.
- Exact Python wrapper command initially failed because this environment has no installed package or pip; `PYTHONPATH=python/src python -m pstd --help` passed, and the image's installed wrapper passed via `docker run --rm --entrypoint python pstd:local -m pstd --help`.
- `docker build -t pstd:local -f docker/Dockerfile .`: passed.
- Local `cargo run -- extract` on `tests/fixtures/upstream/tika-testPST.pst` emitted the exact expected payload sizes above.
- `pstd-eml` inline and external Tika workflows emitted 2 and 4 EML files. External mode published parent and child DOCX payloads at 11,862 bytes each and embedded EML at 17,032 bytes.
- `git diff --check`: passed. Project status now documents the generic resolver and validated attachment fallback evidence.

## Next exact change

Push the cross-version Clippy correction, update PR #611 description if needed, and run exact-head CI. Resolve any failures, merge PR #611, and close #600 with the resolver evidence and validation recorded. The fixture's remaining ANSI SLBLOCK width gap is tracked separately in #642; do not claim broad ANSI attachment support from this issue.
