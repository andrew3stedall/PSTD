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

- 5M cold build (2026-12-19 16:02): wall 954 s, build CPU 2,824 s, mean 1,520 MHz (max 4,100), host CPU ~98% busy; other processes used ~7,700 of ~11,000 CPU-s (another session compiling `datafusion`). Verifiers done 200 s, readers 935 s, publish 11.5 s. Manifest `c0660f32cbf0272c...`.
- 1M cold rerun under lighter load: wall 77.6 s, CPU 292 s, mean 1,813 MHz. Same manifest as before.
- Conclusion so far: measurements on this host are contaminated by concurrent workloads and the power-saver profile. The 15M slowdown cannot yet be attributed to the builder. Readers are the critical path at both 1M and 5M.

## Source changes
- `search-index/src/build.rs`: opt-in `Timings` (env `MAIL_INDEX_TIMINGS`), one stderr JSON line with per-role count/first/last finish seconds.
- Runner (scratchpad, not committed): `cachebuild.py` evicts or warms input, samples thread states, CPU MHz, /proc/stat deltas.

## Tests
- `cargo fmt --check`, `cargo clippy --all-targets -D warnings`, `cargo test` (16 passed) for search-index: ok.

## Next exact change
Waiting on the user: run with no other heavy sessions and (with approval) a balanced/performance power profile. Then run 1M, 5M, 1M back-to-back with `cachebuild.py` and compare build CPU-seconds per message and MHz. If per-message CPU is flat, close #675 as host-bound; if it grows, add per-group read marks to locate the growth.
