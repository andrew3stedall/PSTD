# Active implementation checkpoint

Issue #642 on `t3/implement-issue-642`. No PR yet. #639 follows separately.

Scope: select SLBLOCK width from the source version for recursive discovery,
attachment lookup and table-row diagnostics. Keep the Stage-C attachment
topology and replace its legacy SLBLOCK encoding.

`property_source.rs` already uses header-derived BID width. Production payloads
come from `payload.rs`; use that width as provenance for loaded-payload consumers.
Validation pending.

## Next exact change

Share the leaf decoder in `subnodes.rs`, migrate attachment and table-row
callers, and regenerate and validate all six ANSI Stage-C variants.
