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
- `cargo test --release`: 17 pass (incl. `pair_index_round_trip`). `tests/acceptance.py --quick`: OK.
- 1M rehearsal (earlier pk03 layout): hits digest `f77e0524…` = old engine; two builds same manifest.
- 1M current layout (`~/pstd-683-1m/b`, manifest `0e244e6e…`): all classes < 23 MiB;
  worst all-parts phrase "you we heta" 7.4 MiB (~37 KB/part ⇒ ~112 MiB projected at 15M).

## Next exact change
Generate and build 15M (`scale_rehearsal.py ~/pstd-683-15m --shards 1500 --single-build`),
check hits digest `13cf935a…`, then measure per-class bytes with `mail-index query`.
