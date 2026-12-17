# Active implementation checkpoint

- Issue: #663, production Rust index builder for ten-field email search. No parent epic.
- Branch: `agent/search-index-builder`. No PR yet.
- Scope: `search-index/` crate (build, compact, reference query, list), its contract, tests and benchmark.
- Out of scope: search service (#664), REST and MCP (#665), NDJSON orchestration, Snowflake deployment.

## Method

A code council of three rounds. Each round has three independent implementations, a serial benchmark,
blind evaluation, and adoption of the fastest correct one.

Correctness is a gate: `tests/acceptance.py`, plus faults found by evaluators that reproduce.
Ranking is a weighted geometric mean of medians against the best candidate, always set before a round.

- Round 1: build wall 50%, index size 20%, delta plus compaction wall 15%, query wall 15%.
- Round 2 on: build wall 40%, index size 20%, deltas plus compaction wall 15%, queries 25%
  (wall 10%, bytes read 10%, read calls 5%). Reads count because production packs sit on a stage mount.

Peak memory is a gate at 1.25 x budget + 64 MiB.

## Decided

- `search-index/CONTRACT.md` fixes input, commands, query meaning and manifest.
- Input is sharded Parquet because the deployed `INDEX_BUILD` stage has a Parquet file format.
- The crate is its own workspace so the root crate and Docker build do not change.

## State

- Round 1 done. All three candidates had faults that reproduced. Candidate C won on speed and was adopted
  after five small fixes (memory for recipients, revision comparison, participant order, column types,
  separator table memory). Each fault found in any candidate has a test in `tests/acceptance.py`.
- Known weak points for later rounds: bytes read by common phrases, number of packs at 45 million messages,
  and key lookup of a small delta on a large parent.

## Next exact change

Run round 2 of the council on this commit.
