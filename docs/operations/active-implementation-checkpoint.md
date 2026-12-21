# Active implementation checkpoint

Updated: 2026-12-21

- Issues: #700 (read ahead), then #701 (15M test from disk). #702 (45M on Snowflake) comes later and needs the user's go-ahead.
- Branch: `search-read-ahead`, base `main`. Brings in the read budget option of #699.
- Scope: `search-index/src/ahead.rs`, `Index::search`, `mail-index serve --read-ahead`, `tests/service_offered.py`, `tests/slow_read.c`.
- Out of scope: pack format, query semantics, Snowflake runs.

## Established

- Results, read counts and paging equal `main` for 1,826 pages at 1M with 0, 3 and 16 extra threads.
- With 500 us added per uncached read at 1M, one client: p99 2,350 ms on `main`, 334 ms with read-ahead (noisy host).

## Next exact change

Measure at 15M (`/var/tmp/pstd-15m`, manifest `b928cdb7…`): old and new, cold and warm, then 50 searches/s with and without the read delay. Tune the default of 16 from that. Record in `docs/operations/search-service-load.md`, changelog, delete this file, merge when CI is green.
