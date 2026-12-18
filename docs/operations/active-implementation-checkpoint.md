# Active implementation checkpoint

Issue #639 on `t3/implement-issue-639`, no PR yet. #642 is separately awaiting CI
on PR #672. Scope: recover the seven reported Tika text/HTML body forms by
validated structure and pin public-fixture expectations.

The approved Tika fixture reproduces all seven missing forms twice with
`/tmp/pstd-639-repro.sh`. No payload bytes are needed in diagnostics.

## Next exact change

Trace HNID handling in `property_source.rs` for the fixture and distinguish
namespace misses, data-tree validation errors and heap allocation misses.
