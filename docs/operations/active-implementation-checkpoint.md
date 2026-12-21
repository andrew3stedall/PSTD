# Active implementation checkpoint

- Branch: `search-spcs-volume-and-split`, stacked on `search-snowflake-query-speed` (PR #697). No PR yet.
- Scope: compare SPCS block volume settings (`08_volume_jobs.sql`, `volume.sh`, `volume_probe.py`,
  `hydrate.py --spread`), and write a plan for splitting one index over several services.
- Out of scope: implementing the split; changes to `search-index/src`.
- Established: hits are ordered by (sent desc, nulls last, key, scope, rev) with no corpus-wide
  score, so merging per-split top-k lists is exact. Spread packs through symlinks work unchanged.
- Tests: local smoke of the image with a two-directory spread passed (1,520 warm requests ok).
- Next exact change: launch the four jobs, collect `/results/vol-*`, record them in
  `docs/operations/search-index-spcs-speed.md`; write `docs/operations/search-index-split-plan.md`.
