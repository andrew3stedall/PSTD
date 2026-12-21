# Plan: split the search index over several services

Status: proposed, not implemented. It covers serving one corpus from N `mail-index` services
on Snowpark Container Services (SPCS), each with its own part of the index and its own block
volume, behind one router that returns the same pages a single index would.

## Decision summary

* Split messages by a hash of `msg_key` into a fixed N. Start with N = 3.
* Run one service per split, plus a router that queries all splits and merges.
* Publish all splits together as one release, so a page never mixes corpus versions.
* Split for size and for slow queries. Add full copies (replicas) for more requests/s.
* First measure one larger service at 15M messages. Build the split only if it misses the target.

## What the checks showed

The 1M reference corpus was built locally as three indexes, by dealing its 100 input shards
round-robin, and compared with the single index `f1980d25…`.

* **Merging is exact.** Hits are ordered by sent time, key, scope and revision, with no
  corpus-wide relevance score. The merged top 50 equalled the single index for all 380 queries
  (hits digest `5fc0da52…` both ways). Paging through `api_search` with one shared position
  matched on all 1,042 pages compared, up to 8 pages deep.
* **The read budget changes.** One deep page returned `budget_exhausted` from the single index
  and succeeded on the splits, because the 128 MiB budget applies to each split.
* **Slow queries get cheaper per service, but total work grows.** Index bytes read, compared
  with the single index:

| Query class | Largest split | All three splits together |
|---|---:|---:|
| no_phrase | 0.34 | 1.01 |
| mixed | 0.43 | 1.20 |
| people | 0.48 | 1.40 |
| phrase | 0.55 | 1.57 |
| rare | 0.84 | 2.32 |
| common, mid, ordered, attachment | 1.01 to 1.11 | 2.94 to 3.06 |
| Whole 380-query mix | 0.71 | 1.97 |

A query that finds 50 recent hits quickly stops early in one index, but every split has to find
its own 50. So if CPU follows bytes read, three splits on three nodes would give about 1.5 times
the throughput of one node, while three full replicas would give about 3 times. This is an
estimate from bytes at 1M messages, not a load test.

## Sizing

The 15M index was 69.3 GB ([search service load](search-service-load.md)), so 45M is about
208 GB. Node sizes are from `SHOW COMPUTE POOL INSTANCE FAMILIES`.

| Option for 45M | Index per node | Node | Fits in memory |
|---|---:|---|---|
| One service | 208 GB | MEM_X64_G2_32: 28 vCPU, 240 GiB | Barely |
| Three splits | 69 GB each | MEM_X64_G2_8: 6 vCPU, 58 GiB | Mostly |
| Four splits | 52 GB each | MEM_X64_G2_8: 6 vCPU, 58 GiB | Barely |

A 100 GiB volume per split allows up to 50,000 IOPS on AWS. IOPS limits concurrent cold queries,
see [block volume settings](search-index-spcs-speed.md#block-volume-settings). Snowflake allows
three block volumes per service and 100 per account.

## Design

```text
client -> gateway -> router -> split 0 service (block volume) <- stage: split 0 packs
                            -> split 1 service (block volume) <- stage: split 1 packs
                            -> split 2 service (block volume) <- stage: split 2 packs
```

### Which split a message belongs to

```sql
MOD(TO_NUMBER(LEFT(SHA2(msg_key, 256), 8), 'XXXXXXXX'), N)
```

On the 1M table this gave 337,309, 337,155 and 337,536 keys for N = 3, and Python's SHA-256 agreed
on 1,000 of 1,000 sampled keys. Snowflake's `HASH()` is avoided because the rule must be
reproducible outside Snowflake.

A key always maps to the same split, so edits, deletes and tombstones reach the split that
holds the earlier revision. Changing N means exporting and building every split again.

Splitting by sent date was rejected as the default. Recent mail would put most load on one
split, and an edit that changes the sent date would have to move between splits. It would
reduce the extra work for common queries, so revisit it if they dominate real traffic.
Splitting by mailbox was rejected because mailbox sizes are uneven.

### Export and build

`export.sql` adds the split to `WORK` and numbers shards within each split. Each split gets its
own `export.json`, output root and parent manifest. Builds are independent and can run at the
same time. The index file format does not change.

### Release file

`releases/<sha256>.json`, named by its own digest, holds N, the split rule, the source watermark,
the policy epoch and one manifest digest per split. It is written after every split's packs and
manifest are in the stage. If any split fails to build, no release is written.

### Changes to `mail-index serve`

1. Accept a generation on the first page. `api_search` can pin one only on later pages today.
2. Keep the current and previous generations loaded. A request for an older one reloads the
   index every time today.
3. Listen on TCP, replacing the Python relay used in the test.
4. Publish a new manifest when only the policy epoch moves. A delta with no changed rows returns
   `no_changes` and keeps the old epoch, so that split would answer `stale_policy`. This becomes
   likely once a small delta is divided over N splits.

### Router

A new `mail-index route` command speaks the same line protocol, so the REST/MCP gateway and the
load test work unchanged.

* **Search:** send the query, limit, position and pinned manifests to all splits at once. Merge by
  the existing order and return the first `limit` hits. There is another page if any split has
  more or hits were left over. The next position is the last returned hit.
* **Open:** hash the key and ask only its split.
* **Failure:** if any split errors, times out or reports another generation, the whole request
  fails. It never returns a partial page as complete.
* **Access:** every split enforces scopes and deletions itself, as now. All splits get the same
  policy snapshot.
* **State:** none beyond the current release, so routers can be replicated.

### Updating without downtime

1. Each split copies its new packs from the stage and verifies them. Unchanged packs stay.
2. Each split loads the new generation and reports it ready.
3. The router switches to the new release once all splits are ready. Until then it uses the old one.
4. Splits drop the old generation after the 60-second page lease ends.

### SPCS layout

* One `CREATE SERVICE` per split. Instances of one service share a DNS name, and Snowflake
  documents no DNS name for reaching a particular instance, so a single service with N instances
  does not fit.
* Services with block volumes must have a fixed instance count, so they cannot autoscale. The
  router has no volume and can.
* `hydrate.py` rereads and hashes every pack on restart. Record verified packs so that a restart
  with an intact volume is quick.
* Only the router endpoint is reachable by clients. Authentication for a public endpoint is a
  separate decision.

## Steps

| Step | Work | Done when |
|---|---|---|
| 1 | Load-test one service at 15M messages on SPCS with a high-IOPS volume, on CPU_X64_M and MEM_X64_G2_8 | There is a measured reason to split, or the plan stops here |
| 2 | Split the export, build per split, write the release file | 380 queries and the 60,000-change delta merge to the reference digests |
| 3 | Make the four `serve` changes | Existing acceptance tests pass, plus a test per change |
| 4 | Build `mail-index route` | Paging equals the single index, and killing or stalling a split gives an error, never a short page |
| 5 | Deploy three splits and a router on SPCS | Load test against one service and against three replicas, same nodes and corpus |
| 6 | Publish a delta under load | No failed or mixed-version responses during the switch |

Step 1 costs little and could show the split is unnecessary at 15M. Steps 2 to 4 need no
Snowflake compute beyond the export.

## Risks

* **One slow split slows every query.** Tail latency is the slowest of N. Step 5 measures it.
* **One lost split stops search.** That follows from never returning partial results. A second
  copy of each split fixes it at twice the cost.
* **Cost is unmeasured.** N nodes stay up while search is available. Record credits in steps 1 and 5.

## Decisions needed

1. The target: corpus size, requests per second and acceptable p95.
2. Whether search may be unavailable while a split restarts, or each split needs a second copy.
