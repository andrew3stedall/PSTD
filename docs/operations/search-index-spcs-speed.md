# Search speed on Snowpark Container Services

This page records `mail-index serve` latency in Snowflake with the index packs stored in an
internal stage and served by Snowpark Container Services (SPCS). The index is the 1M-message
generation built from the Snowflake export in
[search index export from Snowflake](search-index-snowflake-export.md). The query mix,
correctness checks and wave definitions are those of
[search service load](search-service-load.md): 380 seeded queries per pass, every response
compared with `mail-index query` output, and no request may fail.

## Result

Packs must not be served directly from the stage mount. Every uncached 4 KiB read through the
mount is an object-store round trip of about 36 ms, and a cold query makes hundreds of them in
sequence. Copied to the node's local disk or to a block storage volume when the service starts,
the same index answers as fast in SPCS as on a laptop at one to four clients.

| Warm, 380-query mix | Clients | p50 ms | p95 ms | p99 ms | Requests/s |
|---|---:|---:|---:|---:|---:|
| SPCS service, block volume, over the network | 1 | 5.0 | 20.9 | 23.9 | 143.7 |
| | 4 | 7.2 | 24.6 | 30.2 | 437.1 |
| | 16 | 29.7 | 84.9 | 105.9 | 448.5 |
| | 64 | 165.8 | 252.7 | 299.6 | 441.6 |
| SPCS job, node-local disk, same container | 1 | 5.1 | 21.0 | 23.9 | 144.8 |
| | 4 | 6.5 | 29.2 | 39.1 | 399.9 |
| | 16 | 20.5 | 121.7 | 180.9 | 387.9 |
| | 64 | 90.7 | 595.6 | 903.7 | 394.9 |
| Laptop, local disk | 1 | 5.9 | 18.3 | 20.9 | 145.2 |
| | 4 | 8.8 | 27.5 | 32.2 | 372.5 |
| | 16 | 23.6 | 81.1 | 104.3 | 537.0 |
| | 64 | 77.8 | 412.7 | 560.4 | 528.2 |

Every request in every wave returned the expected page: 32,680 over the SPCS network, 33,820
in each of the other two runs. Throughput flattens at about 440 requests/s in SPCS because the
service container is limited to 4 to 4.5 vCPU; the laptop has 6 cores and 12 threads. In the
job, 16 and 64 clients also share that CPU with the server; in the service run the clients run
in a separate job.

Cold storage is where SPCS differs. One client, each query once after the files were evicted:

| Cold, one client | p50 ms | p95 ms | p99 ms | max ms | Requests/s |
|---|---:|---:|---:|---:|---:|
| SPCS service, block volume (first pass after start) | 11.9 | 228.0 | 542.7 | 1,044.2 | 20.0 |
| SPCS job, node-local disk | 11.8 | 261.9 | 479.3 | 915.2 | 18.3 |
| Laptop, local NVMe | 10.9 | 82.9 | 162.6 | 342.6 | 43.2 |

Cold reads on SPCS node storage are about three times slower at the tail than on local NVMe.
With more cold clients the node-local copy degraded further (p95 2.4 s at 16 clients, 8.4 s at
64). Each of those cold waves starts a fresh service on evicted files, which a long-running
service only meets right after a start or for parts of the index it has not touched yet.

## Why the stage mount is slow

A probe job read the same packs four ways inside one SPCS container. The 24 queries are two of
each query class and make 13,293 page reads.

| Packs read from | 4 KiB uncached pread p50 | 16 threads | Sequential | 24 queries, first | Repeat |
|---|---:|---:|---:|---:|---:|
| GA stage volume (`source: stage`) | 38.5 ms | 568 reads/s | 98 MiB/s | 63.1 s | 0.23 s |
| Deprecated stage volume (`source: "@stage"`, s3fs) | 0.04 ms | 2,476 reads/s | 121 MiB/s | 24.3 s | 2.27 s |
| Node-local copy | 0.001 ms | 76,411 reads/s | 6,859 MiB/s | 0.12 s | 0.10 s |
| Laptop (Docker, Btrfs) | 0.13 ms | 42,345 reads/s | 1,676 MiB/s | 0.16 s | 0.08 s |

Read through the GA stage volume, a cached page costs about 1 µs, but an uncached one goes to
object storage. The first load job, which ran `service_load.py` directly on that mount, had
not finished its cold waves after 36 minutes and was stopped: each cold query cost about 2.6 s.
The deprecated mount fetches whole files and has no kernel page cache, so it is slow both ways.

Sequential reads from the GA mount are adequate for copying. `hydrate.py` copies a generation
with 16 threads, checks every pack's length and SHA-256 against the manifest, and evicts the
copies so the first queries read storage. The 4,581,699,220 bytes of 184 packs took 34.9 s to a
block volume and 36.0 s to node-local disk (about 125 MiB/s); a single-threaded copy took 193 s.

## Block volume settings

Four jobs ran the same test at the same time, each on its own CPU_X64_M node with new 20 GiB
volumes: `hydrate.py`, `volume_probe.py`, then `service_load.py` in the same container
(`08_volume_jobs.sql`, `volume.sh`, revision 63dada0, one run each). All 38,000 measured
requests returned the expected page.

| Volume | Copy 4.58 GB | 4 KiB reads/s, 1 / 16 / 64 threads | Sequential MiB/s |
|---|---:|---:|---:|
| Default: 3,000 IOPS, 125 MiB/s | 35.4 s | 1,733 / 3,532 / 3,036 | 137 |
| 3,000 IOPS, 750 MiB/s | 12.5 s | 1,723 / 3,532 / 3,036 | 741 |
| 10,000 IOPS, 2,000 MiB/s | 11.9 s | 1,731 / 12,045 / 10,351 | 1,638 |
| Three default volumes, packs spread by symlink | 12.3 s | 1,730 / 10,728 / 9,273 | 421 |

| Cold, p50 / p95 ms, requests/s | 1 client | 4 clients | 16 clients | 64 clients |
|---|---:|---:|---:|---:|
| Default | 11.3 / 209, 22.1 | 17.9 / 520, 36.0 | 47.6 / 2,166, 35.0 | 158 / 8,625, 30.3 |
| 750 MiB/s | 12.7 / 246, 18.4 | 18.8 / 524, 36.8 | 46.2 / 2,204, 34.0 | 159 / 8,605, 30.0 |
| 10,000 IOPS | 13.4 / 250, 18.2 | 12.9 / 251, 61.2 | 17.3 / 382, 135.3 | 56.4 / 1,955, 116.7 |
| Three volumes | 12.1 / 212, 21.6 | 13.0 / 247, 65.6 | 19.1 / 486, 122.8 | 63.5 / 2,262, 105.4 |

* Concurrent cold queries are limited by IOPS. At 16 clients, 10,000 IOPS gave 3.9 times the
  default's throughput and cut p95 from 2.2 s to 0.38 s. Raising throughput alone did nothing.
* One cold query is limited by latency. It reads one page at a time at about 0.57 ms each on
  every volume, so no setting helps. Issuing a query's reads in parallel would need a code change.
* Warm queries do not touch the volume: 139 to 150 requests/s at one client and 376 to 395 at
  16, on every volume.
* The copy is limited by the default volume's 125 MiB/s. Above that it reached about
  350 MiB/s, and more volume throughput did not help further.
* Three default volumes nearly match one 10,000 IOPS volume here, but three is the most one
  service may have, so raising the settings of one volume is simpler and goes further.

## Setup

Run on 20 and 21 December 2026 in the trial account described in
[search index export from Snowflake](search-index-snowflake-export.md), AWS ap-southeast-2.

* Compute pool `PSTD_SEARCH_POOL`: CPU_X64_M (6 vCPU, 28 GiB), one node for the jobs and two
  for the service test so the client job ran apart from the service.
* Stage `@MAIL_SEARCH.IDX.INDEX_ACTIVE`, SNOWFLAKE_SSE, holding the bootstrap and delta
  generations: 198 files, 4,804,749,206 bytes. Manifest
  `a1e7be629b40a89d4a527b84d11d8c66c6feb2775b0bb581958a72652ee3980f`.
* Image `search-index/tests/spcs/Dockerfile`: `mail-index` built in `rust:1.94-bookworm`,
  Python 3.12. Service container requests 4 vCPU and 16 GiB, limit 4.5 vCPU and 20 GiB. The GA
  stage-volume sidecar has a 1 vCPU limit, the probe's 2 vCPU.
* Service `MAIL_INDEX_SVC` (`06_service.sql`): `serve.sh` hydrates to a 20 GiB block volume at
  default performance (3,000 IOPS, 125 MiB/s), publishes the generation with a sandbox policy,
  starts `mail-index serve` and `relay.py`, which exposes the Unix-socket line protocol on a
  private TCP endpoint. The relay adds no authentication; the service still requires the
  policy's bearer token. `remote_load.py` connects with `TCP_NODELAY` and persistent
  connections. A `health` request on a new connection took 1.47 ms at p50.
* Laptop: the host in [search index build scaling](search-index-build-scaling.md),
  `service_load.py` on the same generation.

```sh
docker build --platform linux/amd64 -f search-index/tests/spcs/Dockerfile -t mail-index-bench .
snow spcs image-registry login -c CONNECTION   # the registry token expires; repeat before a push
docker tag mail-index-bench REGISTRY/mail_search/idx/bench_images/mail-index-bench:TAG
docker push REGISTRY/mail_search/idx/bench_images/mail-index-bench:TAG
snow sql -c CONNECTION -f search-index/tests/snowflake/03_spcs.sql       # repository and pool
snow sql -c CONNECTION -f search-index/tests/snowflake/05_probe_job.sql  # stage-mount probe
snow sql -c CONNECTION -f search-index/tests/snowflake/04_load_job.sql   # node-local load test
snow sql -c CONNECTION -f search-index/tests/snowflake/06_service.sql    # service, then its dns_name
snow sql -c CONNECTION -f search-index/tests/snowflake/07_client_job.sql # HOST = dns_name
```

`07_client_job.sql` reads `/results/inputs/expected-<manifest>.txt` from
`@INDEX_BUILD/spcs-results/inputs/`: one `service_load.canonical` digest of `mail-index query`
hits per query of the `bench.py` mix, in mix order. Results are written under
`@INDEX_BUILD/spcs-results/<RUN>/`.

## Not covered

One index of 1M messages that fits in node memory once read. The 45M corpus would need roughly
200 GB of packs, more than a node's 100 GB disk, so it needs a block volume, and its cold reads
would matter more. A GEN_X64_G2 pool, the
REST gateway and authentication in front of the relay, a public endpoint, and credit cost were
not measured. [Splitting the search index over services](search-index-split-plan.md) plans for
larger corpora.
