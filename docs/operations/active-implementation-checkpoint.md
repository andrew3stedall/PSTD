# Active Implementation Checkpoint

Updated: 2026-12-20

## Active delivery

- Issue: #684 — Rule out absent body words cheaply at 15M
- Parent epic: none
- Branch: `t3/absent-words-684`
- PR: not opened
- Base: `11ba746`
- Latest durable implementation commit: none yet
- Validation state: unverified

## Scope

Make an absent body word cheap to rule out at 15M: decorrelated, lower false-positive routing
filters (`mailrt02`) and lazily read routing checksum tables. Seed more absent-word queries in
`bench.py` after `ordered_common`. Rerun `service_load.py` at 1M and 15M.

### Out of scope

- Common-word phrase cost (#683), `people` latency (#685), raising the 128 MiB budget,
  query semantics, a partial `WordDir` read (a possible later win for present rare words).

## Established conclusions — do not re-derive

- 15M #683 index: `~/pstd-683-15m/first`, manifest `82f86680…`; 1M: `~/pstd-683-1m/first`.
  47 routing packs, 1.29 GB of 68.35 GB; footer `(64, 47796, 4921, 1045)`.
- `qqmissing7` at 15M (temporary trace, scratch `trace.patch`): routing lets 1,244 of 3,000
  parts through. Each costs about 61 KB of `WordDir` (whole section, incl. table page) plus
  about 10 KB of leaf. Parts have about 490k distinct words. Routing opens cost 1.47 MB per query
  (47 checksum tables of about 27 KB, read whole on open).
- Cause: every slot of a routing group probes the same bucket with the same mask, and parts
  share most of their vocabulary, so a word that collides in one part collides in nearly all.
  The expected FPR with 11 words per 64-bit bucket and k=4 is about 7%. 41% is only possible if
  the results are correlated.
- Model: 6 words per bucket with k=5 gives an FPR of about 1.4%, with the word filter 1.83× its
  current size (about +1 GB at 15M).

## Current source boundary

- `search-index/src/routing.rs` — `bucket_and_mask`, `build_group`, `RoutingPack::{open,may_have}`
- `search-index/src/build.rs` — `write_routing_packs` passes a seed (first part index of group)
- `search-index/src/read.rs` — pack ids / `Reads::table_page` reused for routing tables
- `search-index/FORMAT.md`, `search-index/tests/bench.py`, `docs/operations/search-service-load.md`

## Focused validation

- NOT RUN yet.

## Blockers / unresolved evidence

- None.

## Next exact change

Implement `mailrt02` in `routing.rs`: seeded bucket, per-slot mask, words at 6 per bucket with
k=5, seed stored in the footer, checksum table pages read lazily and counted through
`Reads::table_page`.
