# Active implementation checkpoint

- Issue: #680 Verify search-index build determinism at 15M messages.
- Branch: `t3/verify-15m-determinism`, stacked on `t3/verify-5m-determinism-677` (PR #679).
- Scope: two-build `scale_rehearsal.py` run at 15M (`--shards 1500`,
  `--stop-seconds 2400`), record preflight, metrics and digests in
  `docs/operations/search-index-build-scaling.md`, then delete the run directory.
- Out of scope: builder changes. A mismatch gets a separate bug issue.
- Run directory: `$HOME/pstd-scale-15m-det` (delete after recording).
- Preflight: load 0.08, `performance` profile, 314.6 GB free; builder
  `f576092498f7b4c7…` (same as #677).
- Next exact change: wait for the run, record `results.json` in the scaling
  doc, remove the run directory, open the PR.
