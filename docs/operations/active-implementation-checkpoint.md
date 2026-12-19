# Active implementation checkpoint

- Issue: #683 — answer common-word phrase queries within budget and latency at 15M.
- Branch: `pair-index-683`. PR: not yet opened. Durable commit: none yet.

## Scope
Search-index only (`search-index/`). Adjacent-pair index for high-use words, per-part cost
cuts so phrase/no_phrase queries fit the 128 MiB service budget at 15M, new seeded
`ordered_common` class, 1M/15M load reruns recorded in `docs/operations/search-service-load.md`.
Out of scope: query semantics/ranking, raising the budget, `people` latency, Snowflake.

## Established conclusions (do not re-derive)
- 15M index: 3,000 parts of ~5,000 messages, ~65k windows each. Per-part fixed reads for a
  phrase query are ~200 KB (open cost = footer + whole page table ~25 KB, Docs 27 KB,
  Sources 23 KB, WordDir 52 KB, BigramDir 8 KB, word lists). 3,000 × that dominates; text
  verification does not. Budget/part when visiting all parts ≈ 44 KB.
- Existing top-32 bigram index (window granularity) covers phrase pairs of top words only;
  failing queries have a word of rank 30..300.
- Plan: (1) pair index over W = up to 512 most frequent words (>64 occurrences), pairs of W
  not both top-32, window postings, small lists inline in rows; W stored with text codes so
  verification needs no WordDir; (2) Near precheck: no aligned window in the part ⇒ part
  ruled out before Docs/Sources; (3) lazy page-table verification so opening a part no
  longer charges the whole table; (4) BigramDir read per entry.
- Pack magic bumps to `mailpk03`; mailpk02 generations must be rebuilt.

## Implemented (branch commits)
- `mailpk03` packs: sections Docs, Sources, BigramDir, Bigrams, PairRows, PairLists, Text, ...
  Pair-word table (front-coded words + row lengths) in the footer after the top-word table.
  Rows: varint text code, varint list start, then per second word: delta, count, inline
  windows (count <= 4) or list length. Pair words = 512 most frequent with >64 occurrences.
- Query: phrase/ordered(extra 0) uses pair cursors; absent pair rules out the part;
  precheck `next_window(0, windows)` sets `Near::floor`; W words take codes from rows;
  Docs read lazily in `search_part`; lazy page-table pages charged once per pack per query;
  BigramDir read per entry.

## Test state
- `cargo test --release`: 17 pass. `tests/acceptance.py --quick`: OK. clippy/fmt clean.
- Reference: `main` engine built at `~/pstd-main-ref`; old-engine outputs for all 330 queries
  reproduce digests `f77e0524…` (1M) and `13cf935a…` (15M). New engine: all 330 identical at
  1M (`~/pstd-683-1m/t-new-1`, manifest `0e244e6e…`) and 15M (`~/pstd-683-15m/first`,
  manifest `82f86680…`).
- Determinism: three 1M builds gave `0e244e6e…`.
- Sizes: 1M 4,085,763,434 → 4,544,304,010 B (+11.2%); 15M 61,453,161,835 → 68,351,230,519 B (+11.2%).
- Build time: 1M old 52.2/50.9 s vs new 61.4/56.7 s (cached input, alternating);
  15M new 904.7 s (cold input) vs old 764.1 s (#676 rebuild).
- 15M `mail-index query` read MiB max per class: phrase 68.3, no_phrase 85.3, miss 91.4,
  people 40.8, ordered_common 6.3; none over 128.

## Next exact change
Run `service_load.py` at 1M (running → `~/pstd-683-load-1m.json`) then 15M
(`~/pstd-683-15m/first`, manifest `82f8668081b6cf0350f02d539233501358f93b7dcb473b677c954bd595159af5`),
record in `docs/operations/search-service-load.md`, open PR, full gate, merge.
