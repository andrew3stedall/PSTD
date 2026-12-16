# Active implementation checkpoint

- Issue: #663, production Rust index builder for ten-field email search. No parent epic.
- Branch: `agent/search-index-builder`. No PR yet.
- Scope: `search-index/` crate (build, compact, reference query, list), its contract, tests and benchmark.
- Out of scope: search service (#664), REST and MCP (#665), NDJSON orchestration, Snowflake deployment.

## Method

A code council of three rounds. Each round has three independent implementations, a serial benchmark,
blind evaluation, and adoption of the fastest correct one.

Correctness is a gate: `tests/acceptance.py`, plus faults found by evaluators that reproduce.
Ranking is a weighted geometric mean of medians against the best candidate, set before round 1:

- 50% bootstrap build wall time
- 20% index size
- 15% delta plus compaction wall time
- 15% query wall time over all classes

Peak memory is a gate at 1.25 x budget + 64 MiB.

## Decided

- `search-index/CONTRACT.md` fixes input, commands, query meaning and manifest.
- Input is sharded Parquet because the deployed `INDEX_BUILD` stage has a Parquet file format.
- The crate is its own workspace so the root crate and Docker build do not change.

## State

- Contract, acceptance test and benchmark committed. The builder is a stub and the tests fail.

## Next exact change

Run round 1 of the council and adopt the winner into `search-index/src`.
