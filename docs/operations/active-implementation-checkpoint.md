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

- 8 of 300 seeded queries (5 `phrase`, 3 `no_phrase`) return `budget_exhausted` at 1M in
  every wave: the service's fixed 128 MiB per-request read budget, not load. CLI answers
  them. Report as a finding; they are the slowest responses, so `ok_p*` percentiles exist.
- Service `metrics.errors` delta matched client-observed errors in every 1M wave.

## Runs

- 1M index `$HOME/pstd-service-1m/first` (manifest `d2315777…`, input deleted).
  First full load run at harness `4e0e975`: `$HOME/pstd-load-1m.json`; no timeouts,
  disconnects or mismatches. Warm 16/64 saturated host CPU (~95% busy).
- 15M: `scale_rehearsal.py --single-build` into `$HOME/pstd-service-15m`, log
  `$HOME/pstd-service-15m.log`.

## Next exact change

After the 15M build: run `service_load.py` over `$HOME/pstd-service-15m/first`, then rerun
1M with the final harness into new paths, then write `docs/operations/search-service-load.md`
and link it from `search-index/SERVICE.md`.
