# Search service load

This page records the latency and throughput of `mail-index serve` with several
concurrent clients over large local indexes (#676). It complements the
300-connection comparison with Lucene in
[`search-index/SERVICE.md`](../../search-index/SERVICE.md), which uses one
cheap query over 10,000 messages. Index builds are described in
[search index build scaling](search-index-build-scaling.md).

## Method

`search-index/tests/service_load.py` serves one built index and replays the
300 seeded queries from `search-index/tests/bench.py` (330 since #683, see
[the rerun](#pair-index-rerun-683)): 30 each of `common`,
`mid`, `rare`, `phrase`, `no_phrase`, `ordered`, `attachment`, `people` and
`mixed`, plus 30 `miss` queries that match nothing. The mix order is shuffled
once with seed 676. Each client is a separate process with one persistent
Unix-socket connection, and it sends the next request when the previous
response arrives. Latency is measured in the client from writing the request to
reading the response line, so it includes the client's share of a host whose
CPUs are shared with the service.

The policy grants all five synthetic scopes and the queries use the default
limit of 50, so a service page must equal the `mail-index query` output for the
same query. The script first runs `mail-index query` over the mix as the
reference. It then checks the generation and the full hit list of every service
response against that reference. Errors, timeouts, disconnects and mismatches
are counted by status rather than discarded; latency percentiles cover every
response, and `ok_p*` percentiles cover successful responses only.

Every wave starts a new service process.

- **Cold:** every index file is evicted from the page cache with
  `POSIX_FADV_DONTNEED`, the service is started, and one `health` request
  loads the generation before timing starts. Each of the 300 queries then
  runs once, dealt round-robin to the clients, so no query is served from a
  cache another client filled. The service's own 32 MiB page cache is empty.
- **Warm:** the service runs one unmeasured pass of the measured wave. Then
  every client runs the whole mix, starting at evenly spaced offsets, so the
  measured wave has 300 requests per client.

Before the measured wave the script resets the service's peak RSS through
`/proc/PID/clear_refs`. For the wave it records the service's peak RSS, CPU time
and Linux storage bytes read (`/proc/PID/io` `read_bytes`), the logical index
bytes each response reports, and the fraction of host CPU time that was busy or
waiting on I/O. It compares the service's `metrics` error counter with the
errors the clients observed. Throughput is completed responses divided by the
time from the first client starting to the last client finishing.

## Commands

Build the binaries and an index, then run the load script on an otherwise idle
host. `WORK` must be a new directory with a short path for the socket.

```sh
cargo build --manifest-path search-index/Cargo.toml --locked --release --bins --examples
PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/scale_rehearsal.py "$HOME/pstd-service-1m" \
  --shards 100 --docs-per-shard 10000 --threads 6 --memory-mb 2048 \
  --single-build --stop-seconds 1200 --stop-rss-gib 8 --min-free-gib 30
cd search-index
PYTHONDONTWRITEBYTECODE=1 python3 tests/service_load.py "$HOME/pstd-service-1m/first" \
  d231577791c2e7a6a8acffd76c80858cfd7ed07a8d09f00c1ca55ff96838d6f1 \
  "$HOME/pstd-load-1m" "$HOME/pstd-load-1m.json"
```

The 15M run used `--shards 1500 --stop-seconds 2400` for the build and manifest
`56792bcdbc9d18173be3c0b955e4ade8e7d23a18340a931399b2e0c02e0237c9`. The
generated input is not needed by the service and can be deleted after the
build. The defaults are `--clients 1,4,16,64`, `--caches cold,warm`, one warm
pass and a 120-second per-request timeout. The script exits non-zero when any
planned request did not return the expected page, after writing all results.

## Host and inputs

Measured on 2026-12-20 on the host described in
[search index build scaling](search-index-build-scaling.md): Intel Core
i7-8750H (6 cores, 12 logical CPUs), 15.2 GiB RAM, Linux
7.2.15-4-omarchy, LUKS-encrypted Btrfs with zstd, `performance` power
profile, Python 3.14.8. No other heavy process ran during the runs; the
load average before each run was the decay of the previous run. The
clients ran on the same host as the service.

Both indexes were rebuilt for this run with the #677/#680 builder
(`f576092498f7b4c73ec3c0110cb4c5e7f254b7ee9b5adde3f1380aa12c763590`) and
produced the previously recorded manifests and query-hit digests.

| Index | Manifest | Index bytes | Packs | Reference hits SHA-256 | Load script revision |
|---|---|---:|---:|---|---|
| 1M | `d231577791c2e7a6a8acffd76c80858cfd7ed07a8d09f00c1ca55ff96838d6f1` | 4,085,763,434 | 205 | `f77e0524cb169b93b3b969004473c8c4823bf0dd63fcc31b894ef8e3453bc6c4` | `176cf7804062da624e1b9c8d0dd8ed49622848bc` |
| 15M | `56792bcdbc9d18173be3c0b955e4ade8e7d23a18340a931399b2e0c02e0237c9` | 61,453,161,835 | 3,048 | `13cf935ab90ab6ad7a20b298c5110ce18f82eab58bb8e099f8f00da2e4d4ad57` | `96c1268dc0e6a51f358beb5bd1dbd9ae4cd820ca` |

The two script revisions measure the same way; the later one also records
page-cache state. The 15M index is about four times the host RAM.

## Results

Latency is in milliseconds. "All" percentiles cover every response; "OK"
percentiles cover only responses that returned the expected page. Storage
bytes are the service process's Linux `read_bytes` during the measured wave.
Host busy is the share of all CPU time that was neither idle nor waiting on
I/O.

### 1M messages

| Cache | Clients | Requests | OK / budget exhausted | All p50 / p95 / p99 | OK p50 / p95 / p99 | Requests/s | Peak RSS (MiB) | Storage read (GB) | Host busy |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cold | 1 | 300 | 292 / 8 | 16.9 / 244.9 / 697.6 | 15.9 / 225.6 / 635.8 | 14.9 | 153.5 | 2.382 | 4% |
| Cold | 4 | 300 | 292 / 8 | 21.5 / 351.5 / 1,694.2 | 19.9 / 323.2 / 1,694.2 | 41.0 | 234.2 | 2.353 | 18% |
| Cold | 16 | 300 | 292 / 8 | 29.9 / 591.9 / 1,683.4 | 29.1 / 558.3 / 1,683.4 | 81.4 | 252.4 | 2.393 | 42% |
| Cold | 64 | 300 | 292 / 8 | 90.8 / 1,753.7 / 1,853.1 | 87.7 / 1,705.1 / 1,854.6 | 115.1 | 233.5 | 2.326 | 64% |
| Warm | 1 | 300 | 292 / 8 | 7.5 / 76.3 / 91.3 | 7.3 / 63.3 / 87.0 | 55.5 | 153.6 | 0 | 10% |
| Warm | 4 | 1,200 | 1,168 / 32 | 11.1 / 111.7 / 143.2 | 10.9 / 88.9 / 122.1 | 151.2 | 227.3 | 0 | 39% |
| Warm | 16 | 4,800 | 4,672 / 128 | 25.5 / 308.3 / 420.9 | 24.9 / 239.1 / 350.7 | 230.8 | 236.7 | 0 | 95% |
| Warm | 64 | 19,200 | 18,688 / 512 | 74.3 / 1,618.6 / 2,205.9 | 71.7 / 1,169.5 / 1,802.7 | 210.4 | 243.8 | 0 | 96% |

### 15M messages

| Cache | Clients | Requests | OK / budget exhausted | All p50 / p95 / p99 | OK p50 / p95 / p99 | Requests/s | Peak RSS (MiB) | Storage read (GB) | Host busy |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cold | 1 | 300 | 249 / 51 | 26.8 / 6,527.5 / 11,575.6 | 22.2 / 201.8 / 414.0 | 1.2 | 281.4 | 23.756 | 3% |
| Cold | 4 | 300 | 249 / 51 | 36.5 / 8,976.2 / 12,320.1 | 30.5 / 267.5 / 503.5 | 3.3 | 856.2 | 24.724 | 12% |
| Cold | 16 | 300 | 249 / 51 | 54.4 / 12,722.2 / 18,310.3 | 46.6 / 400.0 / 995.5 | 6.2 | 1,229.1 | 24.893 | 25% |
| Cold | 64 | 300 | 249 / 51 | 122.0 / 14,593.3 / 20,534.0 | 102.3 / 1,090.4 / 2,152.5 | 9.5 | 1,107.7 | 25.199 | 33% |
| Warm | 1 | 300 | 249 / 51 | 8.8 / 1,788.0 / 3,650.0 | 7.9 / 81.1 / 161.8 | 4.0 | 283.8 | 2.332 | 7% |
| Warm | 4 | 1,200 | 996 / 204 | 13.9 / 2,042.2 / 2,448.5 | 11.7 / 115.1 / 230.1 | 18.1 | 709.7 | 0.021 | 34% |
| Warm | 16 | 4,800 | 3,984 / 816 | 35.7 / 4,825.7 / 5,975.4 | 25.7 / 311.3 / 611.6 | 29.6 | 1,123.1 | 0 | 83% |
| Warm | 64 | 19,200 | 15,936 / 3,264 | 124.0 / 14,433.8 / 18,763.4 | 84.7 / 1,007.9 / 2,097.4 | 38.2 | 1,031.7 | 0 | 89% |

Loading the generation with the `health` request took 0.8 to 2.6 ms at 1M
and 7.4 to 10.6 ms at 15M.

### Errors, timeouts and mismatches

No request timed out, no connection closed early, and every successful page
matched `mail-index query` exactly, including its generation. Every
unsuccessful response was `budget_exhausted`. In every wave the service's
`metrics` error count equalled the number the clients observed.

The failures are deterministic, not caused by load. The service stops a
request after 128 MiB of estimated index reads and returns no partial page
(see [`SERVICE.md`](../../search-index/SERVICE.md)); `mail-index query` has
no such budget and answers these queries. The same queries failed in every
wave and at every concurrency level:

- 1M: 8 of 300 queries (5 `phrase`, 3 `no_phrase`).
- 15M: 51 of 300 queries (all 30 `no_phrase`, 20 `phrase`, 1 `miss`).

These requests are also the slowest. At 15M a cold `no_phrase` query takes
up to 24 seconds before failing, and the warm `no_phrase` median is
1.8 seconds. They set the all-response p95 and p99 at 15M, which is why the
OK percentiles are reported separately. At 15M the local service returned
no page for any `no_phrase` query, whose words never form the requested
phrase, or for two thirds of the `phrase` queries over very common words.

### Observations

- **Warm throughput peaks at 16 clients.** At 1M, 16 clients reached
  231 requests/s with 95% of host CPU busy; 64 clients reached 210 requests/s
  with p95 five times higher. Service CPU time per request rose from 18 ms
  with one client to 48 ms with 64. The clients' own CPU use and lock or
  cache contention in the service both may contribute; this run does not
  separate them.
- **Cold reads are storage-bound.** At 1M, cold waves read about 2.4 GB
  from storage for the 300 queries regardless of concurrency, and
  throughput rose from 15 to 115 requests/s as concurrency hid I/O latency.
  At 15M they read about 24 GB, and throughput was 1.2 to 9.5 requests/s.
  Storage bytes exceeded the logical index bytes the responses reported;
  read-ahead and compressed Btrfs extents are a likely cause but were not
  measured.
- **15M does not fit one warm pass in memory.** The one-client warm-up at
  15M reads more than the host can cache, so the measured one-client warm
  wave still read 2.3 GB. After the heavier 4-client warm-up the mix's
  working set stayed cached, and the 16- and 64-client waves read nothing
  from storage.
- **Memory stays bounded.** Service peak RSS was at most 252 MiB at 1M and
  1.23 GiB at 15M.

### Host page-cache sensitivity

Two 1M reruns made directly after the 15M waves had about twice the cold
storage reads (3.5 to 5.6 GB) and about half the cold throughput at one to
16 clients, and their one-client warm waves read 0.2 to 0.7 GB from
storage. About 9 GB of the 15M index was then on the kernel's active file
list, so the 1M pages read once during warm-up were likely reclaimed first.
Evicting the 15M index files with `POSIX_FADV_DONTNEED` restored the
results above: the cold and warm numbers of a run before the 15M index was
built matched within 3%. Before a cold or warm measurement, evict other
large indexes from the page cache; the script now records free memory and
the active and inactive file-cache sizes before and after each run.

## Pair index rerun (#683)

The results above are from the `mailpk02` engine. Issue #683 added an
adjacent-pair index and cut the reads a phrase needs per part, so that
common-word phrase queries fit the unchanged 128 MiB budget at 15M. Both
indexes were rebuilt with the new builder and the load script was rerun on
the same host the same day, after evicting the other indexes from the page
cache.

### What changed

- **Pair index (`mailpk03`).** Each part lists, for its 512 most frequent
  words, the windows in which one is directly followed by another (see
  [`FORMAT.md`](../../search-index/FORMAT.md)). Pairs of two top-32 words stay
  in the bigram index. A `phrase`, or an `ordered` clause with
  `max_extra_words` 0, narrows candidates with these lists. A pair that never
  occurs in a part rules the part out. Every candidate is still checked
  against word positions and normalised separators. `ordered` with
  `max_extra_words` above 0 is unchanged.
- **Ruling parts out early.** If the lists of a phrase never line up in a
  part, the part is skipped before its times, sources, scope facets or word
  dictionary are read.
- **Per-part reads.** Opening a part now reads its footer only. Each 4096-byte
  page of the checksum table is read when a page it covers is needed, and
  counted once per part and request. Pair and bigram sections follow the
  sources, so a phrase usually needs one table page. A bigram entry is read on
  its own rather than the whole 8 KiB directory.
- **Open parts.** The service kept 400 parts open. A query that visits every
  part of the 15M index (about 3,000 parts) reopened most of them each time,
  which cost about 130 ms per warm query. It now keeps up to 8,192 parts open,
  leaving 1,024 files below the process's open-file limit, and keeps 400 when
  that limit is low.
- **Query mix.** `bench.py` adds 30 `ordered_common` queries, two words from
  the 30 most common with `max_extra_words` 0 to 5, five of each. They come
  after `miss`, so the first 300 queries and their order are unchanged. The
  mix is now 330 queries, and the report gives p50, p95 and p99 for each class.

### Results are unchanged

`mail-index query` from `main` (`b0341b0`) on the old indexes and from this
branch on the new indexes returned the same hits for each of the 330 queries,
at 1M and at 15M. The first 300 reproduce the recorded digests `f77e0524…`
(1M) and `13cf935a…` (15M), and the rehearsal validation of the new 15M
build returned `13cf935a…`. Three 1M builds produced the same manifest.

| Index | Manifest | Index bytes | Change | Packs |
|---|---|---:|---:|---:|
| 1M | `0e244e6e663b680abc8b9639648d7ce8947b4690c6280948471d7899082383a5` | 4,544,304,010 | +11.2% | 205 |
| 15M | `82f8668081b6cf0350f02d539233501358f93b7dcb473b677c954bd595159af5` | 68,351,230,519 | +11.2% | 3,048 |

In a median part, pair rows and lists take about 2.3 MB of 22 MB.

| Build | Before | After | Change |
|---|---:|---:|---:|
| 1M, cached input, two alternating runs each | 52.2 / 50.9 s | 61.4 / 56.7 s | +14% |
| 15M, cold input, one run | 764.1 s (#676 rebuild) | 904.7 s | +18% |

The 15M build used 3,182 CPU-seconds against 2,784, and its peak RSS was
1,713,900 KiB against 1,759,672 KiB. Its input was generated again from the
same seed (export digest `9c267cc…`). Its builder binary (`2c52eded…`) predates
the last reader-only commits, which do not change the pack format.

### Load results

Binary `98befd6f…` at `b9bab30`. No request in any wave returned an error,
timed out or differed from the reference. Latency is in milliseconds.

| Index | Cache | Clients | Requests | p50 / p95 / p99 | Requests/s | Peak RSS (MiB) | Storage read (GB) | Host busy |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 1M | Cold | 1 | 330 | 14.3 / 93.6 / 169.1 | 35.7 | 152.9 | 0.853 | 7% |
| 1M | Cold | 64 | 330 | 78.8 / 547.3 / 795.9 | 276.6 | 209.2 | 0.867 | 80% |
| 1M | Warm | 1 | 330 | 6.3 / 19.2 / 21.5 | 125.4 | 152.9 | 0 | 12% |
| 1M | Warm | 4 | 1,320 | 9.7 / 28.8 / 34.4 | 318.3 | 220.0 | 0 | 46% |
| 1M | Warm | 16 | 5,280 | 26.7 / 84.7 / 103.6 | 459.9 | 272.5 | 0 | 98% |
| 1M | Warm | 64 | 21,120 | 90.2 / 433.0 / 560.1 | 459.2 | 240.8 | 0 | 99% |
| 15M | Cold | 1 | 330 | 22.9 / 834.7 / 1,293.9 | 7.7 | 883.3 | 2.981 | 3% |
| 15M | Cold | 4 | 330 | 26.9 / 987.3 / 1,516.4 | 23.4 | 943.9 | 2.880 | 11% |
| 15M | Cold | 16 | 330 | 37.0 / 1,207.2 / 2,496.4 | 47.8 | 985.1 | 3.056 | 32% |
| 15M | Cold | 64 | 330 | 112.4 / 2,534.5 / 3,196.0 | 72.1 | 950.5 | 2.937 | 56% |
| 15M | Warm | 1 | 330 | 7.5 / 52.4 / 66.3 | 67.6 | 883.4 | 0 | 11% |
| 15M | Warm | 4 | 1,320 | 11.3 / 76.5 / 103.9 | 180.3 | 949.6 | 0 | 41% |
| 15M | Warm | 16 | 5,280 | 27.2 / 217.1 / 318.3 | 266.8 | 966.7 | 0 | 95% |
| 15M | Warm | 64 | 21,120 | 88.4 / 1,143.8 / 1,593.8 | 245.1 | 976.2 | 0 | 97% |

Before #683 the 15M waves answered 249 of 300 queries, with a warm one-client
p95 of 1,788 ms over all responses. At 1M, cold throughput at 4, 16 and 64
clients rose to 104.4, 242.8 and 276.6 requests/s, from 41.0, 81.4 and 115.1.

Classes the issue reports separately, p50 / p95 / p99 in milliseconds, with
the largest logical read of any request of the class:

| Class | 15M warm, 1 client | 15M warm, 16 clients | 15M cold, 1 client | Largest read (MiB) 1M / 15M |
|---|---:|---:|---:|---:|
| `phrase` | 26.3 / 60.6 / 64.8 | 103.9 / 257.2 / 294.9 | 167.9 / 1,048.5 / 1,163.8 | 33.3 / 103.4 |
| `no_phrase` | 45.0 / 86.4 / 95.4 | 191.4 / 362.7 / 434.5 | 735.8 / 1,504.4 / 2,104.8 | 5.7 / 86.3 |
| `ordered_common` | 6.5 / 12.6 / 17.8 | 23.0 / 45.4 / 56.0 | 7.1 / 16.8 / 18.6 | 5.4 / 7.0 |
| `people` | 18.5 / 50.0 / 55.9 | 67.0 / 178.4 / 203.1 | 56.2 / 194.4 / 522.7 | 26.2 / 71.6 |
| `miss` | 0.7 / 8.5 / 25.1 | 2.9 / 25.5 / 76.2 | 17.2 / 227.9 / 486.2 | 10.3 / 91.6 |

At 1M, warm one-client p95 was 20.3 ms for `phrase`, 5.9 ms for `no_phrase`
and 13.5 ms for `ordered_common`.

### Observations

- **Every query fits the budget.** The largest request at 15M read
  103.4 MiB (a `phrase` with few matches, which visits every part), against
  1,186 MiB for the median failing `no_phrase` before. The `miss` query that
  needed 178 MiB now needs 91.6 MiB, because opening a part no longer counts
  its whole checksum table.
- **The phrase target is met when warm.** Warm one-client p95 at 15M is
  60.6 ms for `phrase`, inside the 150 ms body goal of
  `prototypes/storage-search/fields/phrases.md`, and 86.4 ms for `no_phrase`.
  Cold, a `phrase` or `no_phrase` request that visits every part still takes
  one to two seconds, bounded by about 3,000 storage reads.
- **Common-word ordered queries are cheap.** Two common words in order fill
  a page in the first part, so `ordered_common` stays below 20 ms at one
  client for every `max_extra_words` from 0 to 5.
- **Memory.** Keeping all 15M parts open raised peak service RSS from 211 MiB
  to 883 MiB at one client. The highest peak, 985 MiB at 16 clients, is below
  the 1.23 GiB recorded before #683.

## Follow-up

- `people` at 16 or more warm clients and cold `phrase`/`no_phrase` requests
  that visit every part remain the slowest classes at 15M.
- Run the clients on a separate host to separate client CPU from service
  contention at 16 and more clients.
