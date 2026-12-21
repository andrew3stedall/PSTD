# 45M messages on one Snowpark Container Services node

This page records step 1 of the [split plan](search-index-split-plan.md): one `mail-index` index of
45M synthetic messages on one HIGHMEM_X64_M node (28 vCPU, 240 GiB), measured on 21 December 2026
in AWS Sydney.

A small node now does better [from disk](search-index-45m-disk.md). This test also ran before two
fixes: with 9,000 parts, each `no_phrase` search reopened most of them, which made it slower.

## Result

With the whole index in memory, every search finished within one second at 50, 100 and 200
requests/s. This needs `--read-budget-mib` above the default of 128.

| Offered requests/s | Searches | Correct | p50 ms | p95 ms | p99 ms | Slowest ms |
|---:|---:|---:|---:|---:|---:|---:|
| 50, for 120 s | 6,025 | 6,025 | 9.5 | 381 | 640 | 804 |
| 100, for 60 s | 5,987 | 5,987 | 9.6 | 343 | 602 | 788 |
| 200, for 30 s | 6,066 | 6,066 | 10.0 | 328 | 581 | 687 |

The slowest are all `no_phrase` searches: phrases of three common words that never occur together.
At 50 requests/s the slowest `phrase` search took 333 ms, `people` 231 ms and every other class
under 100 ms. One search reads its index parts in sequence, so its latency does not depend on
the load at these rates.

### The default read budget fails at this size

Two earlier runs used the default budget of 128 MiB. They answered 36,112 searches, and all 2,850
from the 30 `no_phrase` queries, 7.9%, returned `budget_exhausted`. The largest search read
260.2 MiB. `mail-index serve --read-budget-mib` now sets the budget; the table above used 1,024.

### Start from suspended

| Step | First wake | Second wake |
|---|---:|---:|
| Resume to container start | 100 s | 92 s |
| Container start to ready, including the load | 171 s | 171 s |
| Resume to ready | 4 min 31 s | 4 min 23 s |

Loading 207.9 GB took 165 s at 1,199 MiB/s in every run, on a volume set to 2,000 MiB/s, so the node
or the reader was the limit. The load is what matters: the service itself is ready in 0.03 s.

**Do not accept searches before the load finishes.** Searches sent during a load took up to 47 s,
and `no_phrase` searches ran into the 120 s client timeout. That test sent one request a second over
128 connections, so many requests also failed on connections that the service had closed after 60
idle seconds. Those failures come from the test client, and its latency percentiles are not used.

### Memory

The index took 193.6 GiB of page cache and the service up to 14.6 GiB more, about 208 of 240 GiB. That
leaves little room to grow or to hold two generations during an update.

### Build

| Step | Time |
|---|---:|
| Generate 290.1 GB of Parquet, 28 threads | 343 s |
| Build the index, 28 threads, 16 GiB budget | 621 s |
| Check the SHA-256 of 9,142 packs | 165 s |
| List and check all 45,000,000 messages | 18 s |

The index is 207,862,565,136 bytes, manifest `ef3be79d…2dfa3`. The hits of the 380 queries have the
digest `218e5580…320a9`. A second build gave the same digests. Every
measured search was compared with `mail-index query` on the same index.

## Method

`large_index.py` runs as a service so that its block volume survives a suspend
(`09_large_index.sql`). Requests arrive at random times at the offered average rate, and latency is
counted from the planned arrival, so waiting for a free connection counts. Eight client processes
with 128 connections ran in the same container as the service, so network time, about 1.5 ms per
request in [the earlier test](search-index-spcs-speed.md), is not included.

The generation pass was rehearsed locally at 1M messages and gave the reference manifest
`f1980d25…` and hits `5fc0da52…`.

A Snowflake task suspended the pool at a fixed time as a spending limit. It was tested before the
run and was not needed. The service, volume, pool and task were then dropped.

## Not covered

Real mail, the REST gateway, a public endpoint, updating the index while it serves, and
searches longer than the 380-query mix.
