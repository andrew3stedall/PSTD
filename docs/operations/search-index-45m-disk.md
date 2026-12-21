# 45M messages from disk on a small Snowflake node

This page records the test of issue #702, run on 21 December 2026 in AWS Sydney: the 45M-message
index (208 GB) served from a block volume, by nodes with 28 or 58 GiB of memory. An earlier test
[held the whole index in 240 GiB of memory](search-index-45m-spcs.md).

## Result

**Every search finished within one second at 50 searches/s, on all three node sizes.** That needed the
changes in [less to read from disk](search-service-load.md#less-to-read-from-disk-702). Before them,
70% to 93% of the searches took longer. All 6,013 answers of every run below were correct.

Each row is one run of 6,013 different searches in 120 s, from an evicted page cache, after the
preload and 5 warm-up searches.

| Node | Volume IOPS, MiB/s | Preload | p50 / p95 / p99 ms | Slowest ms | CPUs busy |
|---|---|---:|---:|---:|---:|
| CPU_X64_M: 6 vCPU, 28 GiB | 30,000, 1,200 | 12,000 MiB, 8 s | 14.6 / 157 / 260 | 964 | 2.5 |
| CPU_X64_M | 10,000, 500 | 12,000 MiB, 19 s | 37,276 / 54,627 / 62,415 | 82,054 | 2.2 |
| HIGHMEM_X64_S: 6 vCPU, 58 GiB | 30,000, 1,200 | 32,000 MiB, 22 s | 14.1 / 176 / 290 | 404 | 2.1 |
| HIGHMEM_X64_S, second run | 30,000, 1,200 | 32,000 MiB, 22 s | 13.9 / 169 / 280 | 414 | 2.1 |
| HIGHMEM_X64_S | 10,000, 1,000 | 32,000 MiB, 26 s | 13.9 / 172 / 287 | 439 | 2.1 |
| HIGHMEM_X64_S, after a suspend | 10,000, 1,000 | 32,000 MiB, 26 s | 13.9 / 174 / 290 | 406 | 2.1 |
| CPU_X64_SL: 14 vCPU, 58 GiB | 30,000, 1,200 | 32,000 MiB, 24 s | 12.2 / 132 / 224 | 314 | 1.9 |
| HIGHMEM_X64_M: 28 vCPU, 240 GiB, index in memory, before the changes | not read | whole index | 10.3 / 422 / 651 | 863 | 2.8 |

**Use HIGHMEM_X64_S.** The 28 GiB node costs little less and came close to the limit once. The 14 vCPU
node is only slightly faster.

### Other rates, on HIGHMEM_X64_S

| Offered | Volume IOPS | Searches | Over 1 s | Slowest ms |
|---|---:|---:|---:|---:|
| 1/s for 60 s | 30,000 | 53 | 0 | 193 |
| 25/s for 60 s | 30,000 | 1,501 | 0 | 272 |
| 50/s for 30 s, no warm-up searches | 30,000 | 1,501 | 0 | 375 |
| 50/s for 30 s, no warm-up searches | 10,000 | 1,501 | 13 | 2,672 |
| 100/s for 30 s | 30,000 | 3,018 | 1 | 1,123 |
| 100/s for 30 s | 10,000 | 3,018 | 2,492 | 15,311 |

* **10,000 IOPS are enough for the target, with little room.** The warm-up searches are then
  required, and twice the target rate fails. Settings of a volume cannot be changed later. A new
  volume means a new service and a 4.5 minute copy.
* One of the 53 searches at 1/s failed because the service had closed a connection after 60 idle
  seconds. Clients must reconnect then. The other 52 answers were correct.

## Start from suspended

| Step | First wake | Second wake |
|---|---:|---:|
| Resume to container start | 98 s | 116 s |
| Preload | 22 s | 26 s |
| Warm-up searches | 1 s | 1 s |
| Total | about 2 min | about 2 min 25 s |

The volumes kept the index. The first start also copies it from the stage: 4.3 minutes on
HIGHMEM_X64_S at 764 MiB/s. The 240 GiB node needed about 4.5 minutes for each wake.

## Cost

US dollars a month at $2.75 per credit, with the prices and the 217 business hours of
[the split plan](search-index-split-plan.md#cost). Volumes are billed while the service sleeps.

| | HIGHMEM_X64_S, 10,000 IOPS | HIGHMEM_X64_S, 30,000 IOPS | HIGHMEM_X64_M, index in memory |
|---|---:|---:|---:|
| Node, business hours | 167 | 167 | 661 |
| 300 GiB volume | 137 | 267 | 116 |
| Stage storage | 5 | 5 | 5 |
| **Total, business hours** | **309** | **439** | **782** |
| Total, always on | 704 | 834 | 2,350 |

The test used about 1.6 credits ($4.40) for nodes and warehouse, plus a few hours of volume storage.

## What limited the first runs

`fio` reached the full 30,000 IOPS and 1,270 to 1,330 MB/s on a 6 vCPU node, so the volume was the
limit and not the node. AWS may limit such nodes to fewer IOPS over long periods. Snowflake does
not document that, and these runs were too short to show it.

At 50 searches/s with the 32,000 MiB preload, a search makes 94 reads from storage on average over 120 s,
and 154 over the first 30 s. With 12,000 MiB on the small node it makes 301, which is why 10,000 IOPS
are not enough there.

## Method

`disk_index.py publish` built the index on one HIGHMEM_X64_M node and copied it to a stage
(`10_disk_index.sql`). Build and hits had the same digests as in the first 45M test, `ef3be79d…` and
`218e5580…`, so the build gives the same result twice at this size. `disk_index.py serve` copied it to each
volume, checked every SHA-256 and ran `service_offered.py`. The load generator ran on the same node,
so its CPU counts against the node and network time is not included.

`serve` ran with `--read-budget-mib 1024` and the listed `--preload-mib`. A Snowflake task would have
suspended the pools at a fixed time. It was tested first and not needed. Services, volumes, pools,
the stage and the task were dropped afterwards.

## Not covered

Real mail, whose busy sections may be larger, a public endpoint, and updating the index while
it serves. A new generation is not preloaded, so the first searches after an update are slower.
