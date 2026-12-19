# Active implementation checkpoint

- Issue: #676 Measure local search service latency under concurrent queries.
- Branch: `t3/service-load-676`. PR: not yet opened.
- Scope: `search-index/tests/service_load.py` load harness; 1M and (disk allowing) 15M
  measurements; results and commands in `docs/operations/search-index-build-scaling.md`
  (or a sibling search operations doc). Out of scope: search semantics, ranking, index
  format, deployment, Snowflake.

## Established conclusions

- Builder/generator executables `f5760924…` / `e0c44065…` are the #677/#680 binaries.
- Service grants all five synthetic scopes (`scope-0`..`scope-4`) with limit default 50,
  so every service page must equal `mail-index query` hits for the same query.
- Cold wave: evict index files, new service, `health` (loads generation, timed separately),
  then each of the 300 seeded queries once, dealt round-robin to clients.
- Warm wave: new service, one unmeasured pass, then every client runs the full mix from
  rotated offsets. VmHWM reset via `/proc/PID/clear_refs` before the measured wave.

## Runs

- 1M index: `$HOME/pstd-service-1m` via `scale_rehearsal.py --single-build`.

## Next exact change

Run `service_load.py` over the 1M index, then decide on 15M (~158 GB, 293 GB free).
