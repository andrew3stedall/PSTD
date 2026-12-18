# Active implementation

Issue #664. Branch `t3/complete-664`. Base `25f70e9`. PR pending.
Local Unix service over the #663 pack/query engine. Cloud integration is out of scope.
Reuse manifest and page validation, routing, and filter evaluation.
Search service and candidate policy boundary compile with cargo check --manifest-path search-index/Cargo.toml.

## Next exact change

Add protocol integration coverage for publication, revocation, expiry and compaction, then validate and benchmark.
