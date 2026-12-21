# Active implementation checkpoint

- Branch: `search-45m-spcs-test`, stacked on `search-spcs-volume-and-split` (PR #698, green, merge not yet approved).
- Scope: step 1 of `docs/operations/search-index-split-plan.md`: one 45M-message index on one
  HIGHMEM_X64_M node; latency at 50 requests/s; start time from suspended.
- Limits: the owner asked not to exceed the trial balance ($355.64 on 21 Dec 2026). Self-imposed cap
  $20. A Snowflake task suspends PSTD_BIG_POOL at a fixed time.
- Next exact change: smoke test the image locally, run `09_large_index.sql`, record results.
