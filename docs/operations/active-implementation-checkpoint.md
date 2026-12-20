# Active implementation checkpoint

- **Issue:** none (user-requested speed test of mail-index served from Snowflake stages on SPCS).
- **Branch:** `search-snowflake-query-speed` from origin/main 8957208 (#695). PR #696 (delta) is separate, unmerged.
- **Scope:** run `mail-index serve` in SPCS against the 1M Snowflake-built index (`a1e7be62…980f`)
  uploaded to `@MAIL_SEARCH.IDX.INDEX_ACTIVE` (198 files, 4.80 GB), and measure query latency.
- **Out of scope:** SQL/Cortex search, gateway/auth, production roles.

## Established

- SPCS works on the trial: pool `PSTD_SEARCH_POOL` (1x CPU_X64_M, auto-suspend 300 s), repo
  `MAIL_SEARCH.IDX.BENCH_IMAGES`, image `mail-index-bench:2` (tests/spcs/Dockerfile). Re-run
  `snow spcs image-registry login` before each push; the token expires.
- First job (04_load_job.sql, service_load.py on the GA stage mount) ran >36 min without finishing the
  stage phase; dropped.
- Probe job (05_probe_job.sql, stage_probe.py), results in `@INDEX_BUILD/spcs-results/probe-1/`:
  GA stage volume (FUSE): 4 KiB uncached pread p50 38 ms, 16 threads 568 reads/s, sequential 98 MiB/s,
  repeat reads ~1 us (page cache). 24 queries (13,293 page reads) cold 63 s, repeat 0.23 s.
  Deprecated `source: "@stage"` (s3fs): 24 queries cold 24 s, repeat 2.3 s. Copy of the 4.58 GB
  generation from the GA mount to node disk: 193 s single-threaded; queries there 0.12 s.
- Cause: per-page object-store round trips (~36 ms) x ~550 page reads per query, mostly sequential.

## Next exact change

Run service_load.py in SPCS against a node-local copy hydrated from the stage (and report hydration
time), then consider a long-running CREATE SERVICE with a block storage volume.
