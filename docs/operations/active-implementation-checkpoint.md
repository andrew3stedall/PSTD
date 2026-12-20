# Active Implementation Checkpoint

Updated: 2026-12-20

## Active delivery

- Issue: #684 — Rule out absent body words cheaply at 15M
- Parent epic: none
- Branch: `t3/absent-words-684`
- PR: not opened
- Base: `11ba746`
- Latest durable implementation commit: `19ecbd7` (mailrt02), then bench queries
- Validation state: focused-green (cargo test, clippy, acceptance.py)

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

- PASS: `cargo test --release`, clippy, `python3 tests/acceptance.py` (24 tests).
- Reference hits of all 380 bench queries with `main` on the #683 indexes are in the scratchpad
  (`ref-1m.out`, `ref-15m.out`); first 300 digests `f77e0524`/`13cf935a`, all 380
  `5fc0da52` (1M) / `7736b82e` (15M).
- 1M rebuilt twice from `~/pstd-683-1m/input`: manifest `f1980d25…` both times, at
  `~/pstd-684-1m-a`. All 380 queries return the same hits. The largest `miss` went from 10.2 to
  0.4 MiB and the largest `miss_word` from 10.4 to 0.9 MiB. Index 4,608,070,023 bytes (+1.4%);
  routing 149.9 MB against 86.1 MB.
- Before (main, #683 15M): `miss` body 2.6/8.7/91.4 MiB, `miss_word` 1.9/5.0/94.2 MiB.
- 1M `service_load.py` done: `~/pstd-684-load-1m.json`, all waves 380/380 ok. Worst `miss`
  0.4 MiB and `miss_word` 0.92 MiB.
- FORMAT.md documents mailrt02 (`cbaeabe`). `~/pstd-service-15m` was deleted with the user's
  approval to make room.

## Blockers / unresolved evidence

- None.

## Next exact change

15M rebuild running: `scale_rehearsal.py ~/pstd-684-15m --shards 1500 ... --single-build`
(log `~/pstd-684-15m.log`). Then compare all 380 hits against `ref-15m.out`, delete
`~/pstd-684-15m/input`, evict the other indexes, run `service_load.py` at 15M into
`~/pstd-684-load-15m.json`, and write the #684 section of `search-service-load.md`.
