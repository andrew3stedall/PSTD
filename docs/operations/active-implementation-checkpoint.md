# Active implementation checkpoint

Issue #668. Branch `t3/implement-issue-668`. No PR yet. Builder and generator
baseline `86e0bda11063384104262383e591de69c86a95c3`.

Scope is a reproducible local synthetic 1M build and verification. No search
service, index format, cloud or production changes. The 45M rehearsal is optional.

Run artifacts are under `/var/tmp/pstd-668-86e0bda`. Use the existing deterministic
generator with 100 shards of 10,000 rows, six build workers and a 2 GiB working
budget. The 400-message smoke run passed. The 1M generator completed in
45.578 seconds with 6,429,004,003 input bytes. Build and verification running.
45M deferred because projected input alone exceeds total free disk.

## Next exact change

Collect the measured build and repeat-build verification. Append host, commands,
counts, index size, I/O, correctness and the 45M decision to the scaling note.
