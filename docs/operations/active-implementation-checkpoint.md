# Active implementation checkpoint

- Issue: #675 (search-index build slowdown on inputs larger than memory). Stacked on PR #674 branch `t3/next-step`.
- Branch: `search-build-slowdown-675`. No PR yet.
- Scope: measure and explain; fix only if the cause is in the builder. Out of scope: index format, search semantics, service.

## Established
- `build()` reads input twice: readers parse shards; 2 verifier threads hash every file. Logical reads ~2.15x input at 1M and 15M.
- 1M with input evicted (`posix_fadvise DONTNEED`) vs cached: no wall-time difference (54-66 s both). Verifiers finish at ~11-14 s; readers finish last (~49-61 s); workers/writers finish <2 s after readers; publish ~2.6 s. Page-cache misses are not the 1M bottleneck.
- Manifest with timings build is unchanged: `d231577791c2e7a6...` (same as #668 1M runs).
- Consecutive 1M builds drifted 54 -> 66 s. 5M generation took 377 s (1.8x linear from 1M).
- Host: power-profiles-daemon `power-saver`, platform profile `quiet`, EPP `power`, governor `powersave`. Disk is LUKS (kcryptd) + btrfs zstd; kernel workers use CPU for every storage read/write.

## Source changes
- `search-index/src/build.rs`: opt-in `Timings` (env `MAIL_INDEX_TIMINGS`), one stderr JSON line with per-role count/first/last finish seconds.
- Runner (scratchpad, not committed): `cachebuild.py` evicts or warms input, samples thread states, CPU MHz, /proc/stat deltas.

## Tests
- `cargo fmt --check` ok; release build ok. `cargo test` for search-index not yet run on this branch.

## Next exact change
Read the 5M cold build result (`~/pstd-675/out5`). Compare per-role times, MHz and system/iowait share with 1M. If host CPU (power profile, kcryptd/zstd) explains it, ask the user before changing the power profile and rerun 1M/5M under the same profile.
