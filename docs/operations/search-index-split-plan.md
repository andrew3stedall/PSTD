# Plan: split the search index over several services

Status: not needed for the current target. Step 1 showed that one node meets it, see
[45M messages on one node](search-index-45m-spcs.md). The split remains the fallback.
It covers serving one corpus from N `mail-index` services on Snowpark Container Services (SPCS), each with its own part of the index and its own block
volume, behind one router that returns the same pages a single index would.

## Target and recommendation

Target, set on 21 December 2026: 45M messages, a peak of 50 requests/s, every search answered within
one second in total. Average load is about 50 requests an hour, on weekdays in business hours only.
Search may be briefly unavailable while a part restarts, so a second copy is not needed.

**Use one HIGHMEM_X64_M node.** With the 45M index in its memory it answered every search within
0.81 s at 50, 100 and 200 requests/s, and it costs the same as the four HIGHMEM_X64_S nodes a split
would need. Three things follow from the test:

* Run `serve` with `--read-budget-mib 1024`. The default of 128 rejects some phrase searches.
* Read the index into memory before accepting searches. That takes most of a 4.5 minute start.
* Consider the split again if the corpus grows more than about 10%, because the node's memory is
  then full.

## Decision summary if the split is needed

* Split messages by a hash of `msg_key` into a fixed N. Four is the smallest N whose parts fit
  in a 58 GiB node's memory.
* Run one service per split, plus a router that queries all splits and merges.
* Publish all splits together as one release, so a page never mixes corpus versions.
* Split for size and for slow queries. Add full copies (replicas) for more requests/s.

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
| One service | 194 GiB | HIGHMEM_X64_M: 28 vCPU, 240 GiB | Yes |
| Three splits | 65 GiB each | HIGHMEM_X64_S: 6 vCPU, 58 GiB | No |
| Four splits | 48 GiB each | HIGHMEM_X64_S: 6 vCPU, 58 GiB | Yes, with little room |

A 100 GiB volume per split allows up to 50,000 IOPS on AWS. IOPS limits concurrent cold queries,
see [block volume settings](search-index-spcs-speed.md#block-volume-settings). Snowflake allows
three block volumes per service and 100 per account.

## Cost

Monthly US dollars for 730 hours at this account's rate of $2.75 per credit (Standard edition,
AWS Sydney, from `RATE_SHEET_DAILY`). Node, volume and transfer prices are from the
[Snowflake Service Consumption Table of 21 January 2026](https://assets.applytosupply.digitalmarketplace.service.gov.uk/g-cloud-15/documents/92783/850515561979997-pricing-document-2026-01-28-1545.pdf).
These are list-price estimates.

| Item | One large node | Four splits |
|---|---:|---:|
| Search nodes | 1.11 credits/h: 2,228 | 4 x 0.28 credits/h: 2,248 |
| Router node, CPU_X64_XS | none | 120 |
| Block volumes: 5,000 IOPS and 1,200 MiB/s for one node, 4,000 and 1,000 for each split | 300 GiB: 116 | 4 x 75 GiB: 316 |
| Index packs in the stage, 208 GB | 5 | 5 |
| Total | about 2,350 | about 2,690 |

* The volume price assumes that all provisioned IOPS and throughput are billed. The account's
  usage lists only "additional IOPS", so the default 3,000 may be free and the real price lower.
* Responses averaged 8.6 KB over the test queries, so transfer cost is negligible at 50 requests an
  hour, even at the $140/TB internet rate.
* Enterprise edition in Sydney is $4.05 per credit, which makes the large node $3,282.
* Not included: warehouse time for exports, builds, the source tables, and the gateway if it
  needs its own node.

A cheaper option at 730 hours is one HIGHMEM_X64_S node ($562) with a 300 GiB, 20,000 IOPS volume ($197), about
$760 in total. The index would not fit in memory, so meeting one second would first need
`mail-index` to issue a query's reads in parallel. That is untested.

### Running in business hours only

At 10 hours on weekdays, about 217 hours a month, the large node costs $661. With its volume and
stage storage the total is about $782. Volumes are billed while the service is suspended.

* **Use a schedule, not an idle timer.** A Snowflake task can resume the service before the day
  starts and suspend it afterwards. At 50 requests an hour spread evenly, a gap of 10 minutes
  would happen about once in eight days, so an idle timer would rarely fire during the day.
* **Snowflake's own idle timer does not fit.** `AUTO_SUSPEND_SECS` on a service is a preview feature
  and counts only service-function queries, not requests to an endpoint. A service used through
  an endpoint would look idle. An idle timer would have to be driven by the service's own request
  counter.
* **A start takes about 4.5 minutes,** measured twice, so schedule it at least 10 minutes early.
* **Searches during a start are too slow to accept.** Some took more than a minute.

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
| 1, done | Load-test one service at 45M messages on HIGHMEM_X64_M, with the index read into memory first. Generate and build the corpus on SPCS | It answers 50 requests/s with a maximum under one second, its start time from suspended is known, and the plan stops here, or there is a measured reason to split |
| 2 | Split the export, build per split, write the release file | 380 queries and the 60,000-change delta merge to the reference digests |
| 3 | Make the four `serve` changes | Existing acceptance tests pass, plus a test per change |
| 4 | Build `mail-index route` | Paging equals the single index, and killing or stalling a split gives an error, never a short page |
| 5 | Deploy four splits and a router on SPCS | Load test against one service and against four replicas, same nodes and corpus |
| 6 | Publish a delta under load | No failed or mixed-version responses during the switch |

Step 1 showed that the split is unnecessary for the current target. Steps 2 to 4 need no
Snowflake compute beyond the export.

## Risks

* **One slow split slows every query.** Tail latency is the slowest of N. Step 5 measures it.
* **One lost split stops search.** That follows from never returning partial results. A second
  copy of each split fixes it at twice the cost. The target accepts this.
* **Cost is estimated.** Nodes stay up while search is available. Record credits in steps 1 and 5.
* **The gateway is not sized for the target.** It handles one request at a time and refuses more
  than 30 requests/s by default. It needs to serve requests in parallel, whether or not the index is split.
