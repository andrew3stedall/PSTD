# Issue #685 implementation

Branch sender-subject-685. Base c994c9c. PR pending.
Scope is sender-plus-subject latency, preserving query results, order and read budget.
Phrase and absent-word optimization are outside scope.
Benchmark fixture available at ~/pstd-684-15m/first. Validation pending.

## Next exact change

Inspect search-index/src/query.rs for the intersection and sent-time traversal, then measure and remove unnecessary work.

The query already intersects postings in descending sent-time order within each
part. The implementation defers routing packs until the traversal reaches them,
at most once per query, after testing the existing sort cutoff.
Changed query.rs and the service load harness. Initial baseline on the #684
15M fixture delivered warm 1-client p95 of 51.217 ms.
Next exact change is to run the matching after waves, compare baseline hit
digests and read counts, and record results in search-service-load.md.
