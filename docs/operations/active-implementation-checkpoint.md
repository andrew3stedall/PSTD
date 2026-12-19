# Active implementation checkpoint

- Issue: #677 Verify search-index build determinism at 5M messages.
- Branch: `t3/verify-5m-determinism-677`; PR: not yet opened.
- Scope: run `search-index/tests/scale_rehearsal.py` with two builds at 5M
  (`--shards 500`), record preflight, metrics and digests in
  `docs/operations/search-index-build-scaling.md`, then delete the run directory.
- Out of scope: builder changes. A mismatch gets a separate bug issue.
- Run directory: `$HOME/pstd-scale-5m-677` (delete after recording).
- Preflight: host idle (load 0.05), `performance` profile, 293 GB free on `/`.
- Next exact change: wait for the run, copy `results.json` figures into the
  scaling doc, remove the run directory, open the PR.
