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

## The cheapest node, storage only (#707)

On 21 December 2026 the same index ran on CPU_X64_XS (1 vCPU, 6 GiB, 0.06 credits/h) with no preload
and a 5,000 MiB container limit, load generator included. HIGHMEM_X64_S ran the same rates with its
32,000 MiB preload, about 28 GB of page cache.

**CPU_X64_XS does not meet the target.** Each cell gives p50 / slowest ms, then searches over 1 s.

| Offered | XS, 10,000 IOPS | XS, 30,000 IOPS | HIGHMEM_X64_S, 10,000 IOPS | HIGHMEM_X64_S, 30,000 IOPS |
|---|---:|---:|---:|---:|
| 1/s for 55 s | 38 / 5,469; 3 of 49 | 32 / 1,285; 1 of 49 | not comparable | not comparable |
| 5/s for 120 s | 73 / 15,024; 70 of 541 | 28 / 1,567; 7 of 541 | 15 / 460; 0 | 15 / 456; 0 |
| 10/s for 120 s | 1,080 / 120,100; 609 of 1,189 | 84 / 6,854; 88 of 1,189 | 14 / 287; 0 | 14 / 276; 0 |
| 25/s for 60 s | 25,308 / 185,993; 1,359 of 1,501 | 13,295 / 58,313; 1,371 of 1,501 | 15 / 280; 0 | 15 / 303; 0 |
| 50/s for 60 s | not recorded | 67,049 / 161,738; 2,958 of 3,018 | 15 / 482; 0 | 16 / 509; 0 |

* **Without the preload, a search makes about 1,700 reads from storage instead of 117 to 200.** So
  10,000 IOPS allow about 6 searches/s, and 30,000 about 18.
* **CPU is the second limit.** A search takes 59 to 79 ms of CPU on this node.
* Searches without a usable phrase are the slow ones. At 1/s on 10,000 IOPS their median is 4.5 s,
  against 0.5 s on 30,000.
* No answer was wrong. On 10,000 IOPS, 51 searches at 10/s and 105 at 25/s failed with an expired
  cursor or a timeout after long waits.
* The 1/s run on HIGHMEM_X64_S lasted 120 s, so idle connections were closed after 60 s and 42 to 44
  of 96 searches failed. None of the others took over 459 ms.
* The first copy to both volumes took 87 minutes, against 19 on HIGHMEM_X64_S.

| US dollars a month, business hours | XS, 10,000 IOPS | XS, 30,000 IOPS | HIGHMEM_X64_S, 10,000 IOPS |
|---|---:|---:|---:|
| Node | 36 | 36 | 167 |
| Volume and stage | 142 | 272 | 142 |
| **Total** | **178** | **308** | **309** |

The volume costs more than the node. XS with the faster volume costs the same as HIGHMEM_X64_S with
the slower one, which is far quicker.

## Storage only with more CPU (#716)

On 22 December 2026 the storage-only test ran on two CPU_X64_S nodes (3 vCPU, 13 GiB, 0.11 credits/h),
one per volume, with no preload and an 8 GiB container limit, load generator included. Cells are as above.

| Offered | 10,000 IOPS | 30,000 IOPS | Reads per search, 30,000 IOPS |
|---|---:|---:|---:|
| 1/s for 55 s | 31 / 5,488; 3 of 49 | 25 / 931; 0 of 49 | 2,193 |
| 5/s for 120 s | 29 / 11,318; 51 of 541 | 18 / 723; 0 of 541 | 1,524 |
| 10/s for 120 s | 871 / 85,655; 566 of 1,189 | 18 / 1,496; 8 of 1,189 | 1,352 |
| 25/s for 60 s | 24,207 / 138,201; 1,364 of 1,501 | 169 / 11,218; 280 of 1,501 | 1,278 |
| 50/s for 60 s | 106,233 / 287,815; 2,907 of 3,018 | 14,535 / 73,842; 2,462 of 3,018 | 1,160 |

* **Storage only meets one second up to 5/s with 30,000 IOPS.** With 10,000 IOPS it fails at every rate.
* **The volume is the limit, not the CPU.** At 25/s, 1,278 reads per search need 32,000 IOPS, which is all
  the volume gives, while the service used 1.5 CPUs.
* At 50/s the reads alone need about 58,000 IOPS. Fewer reads per search would help more than a faster
  volume.
* No answer was wrong. On 10,000 IOPS, 225 searches failed with an expired cursor or a timeout after long
  waits; on 30,000 IOPS, one did.
* The first copy took 9.3 minutes per volume.
* In business hours a month, the node costs $66. With volume and stage that is $208 with 10,000 IOPS and
  $338 with 30,000, against $309 for HIGHMEM_X64_S with 10,000 IOPS and the preload.

## Storage only with fewer reads (#722)

On 22 December 2026 [the plan's](search-index-fewer-reads-plan.md) three options ran on the same two CPU_X64_S
nodes, volumes and 8 GiB container limit as above, with the same searches:

* **A**: parts of about 40,000 messages (`build --part-text-mib 384`), so 1,125 parts instead of about 9,000.
* **B**: A, and `serve --preload-mib 1600`, which loads the 1.4 GiB `PairRows`.
* **C**: A, and pair packs (`mail-index pairs`), with nothing preloaded.

**C meets the target on the 10,000 IOPS volume: 50 searches/s, all within one second.** A and B need the faster one.
Cells give p50 / slowest ms, then searches over 1 s.

| 10,000 IOPS | Before | A | B | C |
|---|---:|---:|---:|---:|
| 1/s for 55 s | 31 / 5,488; 3 of 49 | 23 / 401; 0 | 21 / 221; 0 | 23 / 406; 0 |
| 5/s for 120 s | 29 / 11,318; 51 of 541 | 13 / 739; 0 | 13 / 733; 0 | 13 / 737; 0 |
| 10/s for 120 s | 871 / 85,655; 566 of 1,189 | 11 / 629; 0 | 11 / 630; 0 | 11 / 634; 0 |
| 25/s for 60 s | 24,207 / 138,201; 1,364 of 1,501 | 14 / 3,060; 33 | 11 / 502; 0 | 11 / 500; 0 |
| 50/s for 60 s | 106,233 / 287,815; 2,907 of 3,018 | 12,467 / 45,651; 2,528 | 298 / 26,489; 820 | **10 / 866; 0** |

| 30,000 IOPS | Before | A | B | C |
|---|---:|---:|---:|---:|
| 1/s for 55 s | 25 / 931; 0 of 49 | 23 / 406; 0 | 21 / 274; 0 | 23 / 417; 0 |
| 5/s for 120 s | 18 / 723; 0 of 541 | 13 / 742; 0 | 13 / 747; 0 | 13 / 743; 0 |
| 10/s for 120 s | 18 / 1,496; 8 of 1,189 | 11 / 631; 0 | 11 / 634; 0 | 11 / 636; 0 |
| 25/s for 60 s | 169 / 11,218; 280 of 1,501 | 11 / 504; 0 | 11 / 520; 0 | 11 / 501; 0 |
| 50/s for 60 s | 14,535 / 73,842; 2,462 of 3,018 | 11 / 922; 0 | 11 / 893; 0 | 10 / 866; 0 |

| Reads per search, 30,000 IOPS | Before | A | B | C |
|---|---:|---:|---:|---:|
| 1/s | 2,193 | 664 | 473 | 319 |
| 50/s | 1,160 | 303 | 239 | 101 |

* **C reads about 5,000 times a second at 50/s**, half of what the smaller volume gives.
* With C, a faster volume makes no difference. The slowest searches are ordered phrases early in a run, with
  thousands of reads one after another. In the second half of the 50/s runs, none took over 128 ms.
* **The slowest search leaves little room**: 866 ms, measured without network time.
* No run returned a wrong answer. On the overloaded volume, A and B were slow at 50/s but no search failed.
* The service used up to 3.5 GB of memory itself. The rest of the 8 GiB was page cache and the load generator.
* Runs went C, B, A in one container, each from an evicted page cache. Each cell is a single run.
* The new index gives the same hits as the old one (`218e5580…`), with and without pair packs. It is 195 GB, and
  pair packs add 16.8 GB. On HIGHMEM_X64_M the build took 19 minutes and the pair packs 23 seconds.
* The first copy to a volume took 9.3 minutes.

In business hours a month C costs **$208** (node $66, volume and stage $142), against $309 for HIGHMEM_X64_S with its
preload. The volume is billed all the time, so stopping the node when idle saves only part of the $66.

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
the stage and the task were dropped afterwards. For #707 the index was built again, with the same digests,
and stayed in stage `INDEX_LARGE` until option C was [chosen](../decisions/ADR-0004-search-index-from-disk.md). For #722, `compare_index.py` and `11_compare_index.sql` did the same; that index is in
stage `INDEX_LARGE_PARTS`.

## Not covered

Real mail, whose busy sections may be larger, a public endpoint, and updating the index while
it serves. A new generation is not preloaded, so the first searches after an update are slower.
