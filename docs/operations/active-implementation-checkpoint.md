# Active implementation checkpoint

Updated: 2026-12-18

## Active delivery

- Issue #600; parent #599; branch `agent/coverage-foundation`; draft PR #611.
- Current main is `7e3ab35`. Main already contains the generic HID/NID path (`bth`, `property_source`, `pc_tree`, `tc_reader`) with bounded owner-root lookup and unresolved HNID evidence. Do not reintroduce the older duplicated resolver from the stale PR branch.
- Current increment: remove the attachment resolver's early return for unresolved `PR_ATTACH_DATA_BIN` so it can try the existing unique SLBLOCK-to-BID mapping. Raw unresolved four-byte HNIDs remain ineligible as inline payloads.

## Established conclusions

- The original PR branch diverged from current main and replaced newer modules/APIs; it was reset locally to current main and rebuilt as a focused delta. The old branch tip is preserved at `backup/coverage-foundation-pre-rebase`.
- The generic subnode resolver remains owner-scoped and fail-closed. Attachment's direct fallback is admitted only for one SLBLOCK mapping and one loaded data BID; missing/ambiguous mappings remain unavailable.
- Tika fixture proves exact DOCX (11,862 bytes), embedded EML (17,032 bytes), and child attachment (11,862 bytes) after the fix.

## Validation

- `cargo fmt` completed.
- `cargo test --lib attachment_property_context`: 13 passed, 0 failed, including new regression `unresolved_binary_hnid_uses_only_a_unique_validated_slblock_mapping` and existing ambiguous/missing reference rejection.
- Local `cargo run -- extract` on `tests/fixtures/upstream/tika-testPST.pst` emitted the exact expected payload sizes above.
- Full suite, EML inline/external, ANSI attachment fixture, Clippy, Docker, and exact-head CI remain to run.

## Next exact change

Run the complete Tika fixture assertions, full Rust suite and ANSI fixture checks; fix any regressions, then update coverage/current-state docs to state the generic resolver evidence already on main plus the new fail-closed fallback behavior. Remove temporary workflow scaffolding only if still present, rebase/push the clean PR head, run the full gate, and merge PR #611 before closing issue #600.
