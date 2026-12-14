# Cut export-files decode, hashing and allocation cost
Branch perf/decode-cpu from 838658d, no PR yet. Issue title: "Cut export-files decode, hashing and allocation cost".
Scope: CPU and elapsed time of `pstd export-files`. Output bytes, paths, order and fail-closed behaviour must not change for export-files, extract or batch. No packed output.
Established (jobs 1 CPU samples): decode 75%, NDJSON after decode 14%, EML 12%, SHA-256 12-17%, C library (malloc, memcpy, syscalls) about 45%.
Split: decode path under src/pst and the decode loop in src/engine/metadata.rs go to one worker; allocator, hashing, IDs and src/output plus src/engine/export.rs to the other.
No tests or blockers yet.
## Next exact change
Prototype each half separately, measure, then integrate on this branch.
