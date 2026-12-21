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
[the rerun](#pair-index-rerun-683), and 380 since #684, see
[the routing rerun](#absent-word-routing-rerun-684)): 30 each of `common`,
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

## Absent-word routing rerun (#684)

After #683, one seeded `miss` query, `{"body":{"all":["qqmissing7"]}}`, still
needed 91.6 MiB at 15M, while other body-word misses needed 2.6 MiB. Issue #684
made ruling out an absent word cheap at any scale. Both indexes were rebuilt and
the load script was rerun on the same host the same day, with the other indexes
evicted from the page cache first.

### Why some absent words were expensive

Before any part is opened, the query checks each word against the parts'
routing Bloom filters (`mailrt01`; see
[`FORMAT.md`](../../search-index/FORMAT.md)). One routing pack covers 64 parts
and stores, for each bucket, a 64-bit word of each part side by side. A part
the filter lets through has its word dictionary read: at 15M a part has about
490,000 distinct words, so its whole `WordDir` is about 52 KB, and with a
checksum page and a dictionary leaf a part costs about 70 KB.

A temporary trace of reads by structure for `qqmissing7` on the #683 15M index
showed:

| Structure | Reads |
|---|---:|
| Parts the routing filters let through | 1,244 of 3,000 |
| `WordDir` per part, with its checksum page | 60.7 KB |
| Dictionary leaf per part | 9.6 KB |
| Opening 47 routing packs (whole checksum tables) | 1.47 MB per query |

With 11 words per 64-bit bucket and 4 bits per word, a part's filter should let
through about 7% of absent words. Letting through 41% is only possible if the
parts' results are correlated, and they were. Every part of a group used the
same bucket and the same 4 bits for a word, and parts share most of their
vocabulary. So a bucket held much the same words in every part, and an absent
word whose bits those words covered passed in nearly every part of every group.
The cost of a body-word miss therefore depended on its hash, from 3.9 to
177.6 MiB in #676. Sender and attachment-name misses use the facet filters,
which hold far fewer items, and stayed between 1.4 and 10.6 MiB.

### What changed

- **`mailrt02` routing packs.** Each group has a seed, kept in its footer, that
  chooses a word's bucket, and each part of the group sets its own bits for it.
  So an absent word passes each part's filter independently. Filters hold 6
  items per 64-bit bucket with 5 bits each (words had 11 with 4), for a modelled
  false-positive rate of 1.4% (it was 7%). The same layout applies to facets and
  message keys. `mailrt01` packs are refused; build such an index again.
- **Routing checksum tables.** Opening a routing pack reads its footer. A page
  of its checksum table is read when a filter page it covers is needed, and
  counted once per pack and request, as for part packs since #683.
- **Query mix.** `bench.py` adds a `miss_word` class of 50 absent body words
  after `ordered_common`, so the first 330 queries and their order are
  unchanged: ten each of a real word with a letter added, a real word with
  its last letter changed, a word whose hash shares its top 16 bits with a
  frequent word (the same `mailrt01` bucket), a word longer than 16 bytes (the
  long-word hash) and a number above any number in the corpus. The mix is
  380 queries.

### Results are unchanged

`mail-index query` from `main` (`11ba746`) on the #683 indexes and from this
branch on the new indexes returned the same hits for each of the 380 queries
at 1M and at 15M. The first 300 reproduce `f77e0524…` (1M) and `13cf935a…`
(15M), and all 380 give `5fc0da52…` (1M) and `7736b82e…` (15M). The 15M
rehearsal validation also returned `7736b82e…`. Two 1M builds produced the
same manifest.

| Index | Manifest | Index bytes | Change | Routing bytes |
|---|---|---:|---:|---:|
| 1M | `f1980d251fc342f4b070db5df0847e5485c1fa419c24d64abc9448202300ed12` | 4,608,070,023 | +1.4% | 149.9 MB, was 86.1 MB |
| 15M | `b928cdb735c25b9b6515268d37ab341d7cf00cce7afc2cd822c65ddd378e743f` | 69,309,260,816 | +1.4% | 2.25 GB, was 1.29 GB |

The 15M build took 926.0 s against 904.7 s for #683, with peak RSS
1,692,252 KiB. Its input was generated again from the same seed (export digest
`9c267cc…`).

### Read cost of misses

Logical bytes `mail-index query` reports, without the service's scope facets,
min / median / max in MiB at 15M:

| Miss kind | Before (#683 index, `main`) | After |
|---|---:|---:|
| `miss` body word (10) | 2.6 / 8.7 / 91.4 | 1.9 / 2.7 / 3.5 |
| `miss` sender (10) | 1.4 / 1.8 / 6.8 | 0.7 / 0.9 / 1.1 |
| `miss` attachment name (10) | 1.5 / 1.7 / 2.4 | 0.7 / 0.9 / 1.1 |
| `miss_word` (50) | 1.9 / 5.0 / 94.2 | 2.0 / 3.0 / 4.6 |

The worst body-word miss made 7,560 reads before and at most 530 after. Over
the 60 body-word misses at 15M, the routing filters let through 21 to 57 of
3,000 parts (mean 35.7, 1.2%); `qqmissing7` went from 1,244 parts to 35. At
1M they let through 0 to 12 of 200 parts. Routing reads fell from 1.47 MB to
about 0.41 MB per query at 15M. Every other class reads the same number of bytes
or fewer, though slightly more reads, because checksum pages of routing packs are
now counted one by one: for example, the largest `rare` query went from 13.2 to
12.2 MiB.

### Load results

Binary `fd89554e…`. No request in any wave returned an error, timed out or
differed from the reference, and the service's error counter stayed at 0.
Latency is in milliseconds.

| Index | Cache | Clients | Requests | p50 / p95 / p99 | Requests/s | Peak RSS (MiB) | Storage read (GB) | Host busy |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 1M | Cold | 1 | 380 | 10.5 / 70.2 / 129.7 | 48.1 | 150.1 | 0.860 | 6% |
| 1M | Cold | 64 | 380 | 61.3 / 534.6 / 739.0 | 311.3 | 208.2 | 0.933 | 79% |
| 1M | Warm | 1 | 380 | 6.1 / 19.7 / 24.4 | 137.4 | 150.5 | 0 | 13% |
| 1M | Warm | 16 | 6,080 | 24.0 / 82.2 / 103.3 | 527.6 | 265.3 | 0 | 98% |
| 1M | Warm | 64 | 24,320 | 79.3 / 415.3 / 559.2 | 525.2 | 234.6 | 0 | 99% |
| 15M | Cold | 1 | 380 | 26.7 / 828.4 / 1,372.9 | 8.0 | 852.2 | 2.927 | 3% |
| 15M | Cold | 4 | 380 | 32.8 / 1,054.9 / 1,750.6 | 24.3 | 915.3 | 2.889 | 10% |
| 15M | Cold | 16 | 380 | 39.7 / 1,399.4 / 2,517.3 | 53.5 | 967.7 | 3.099 | 32% |
| 15M | Cold | 64 | 380 | 112.0 / 2,611.5 / 3,393.8 | 92.6 | 919.2 | 2.939 | 65% |
| 15M | Warm | 1 | 380 | 7.1 / 49.3 / 64.5 | 78.0 | 852.4 | 0 | 11% |
| 15M | Warm | 4 | 1,520 | 10.6 / 75.6 / 103.0 | 201.8 | 911.5 | 0 | 41% |
| 15M | Warm | 16 | 6,080 | 23.7 / 203.2 / 309.4 | 307.6 | 926.7 | 0 | 95% |
| 15M | Warm | 64 | 24,320 | 76.5 / 1,026.0 / 1,530.4 | 282.9 | 944.7 | 0 | 97% |

The 380-query mix has 50 more cheap queries than the 330 of #683, so its
overall percentiles and throughput are not directly comparable. The `miss`
class is the same 30 queries in both, p50 / p95 / p99 in milliseconds, with
the largest logical read of any request of the class in the service, which
adds the granted scopes:

| `miss` | #683 | #684 |
|---|---:|---:|
| 15M warm, 1 client | 0.7 / 8.5 / 25.1 | 0.8 / 1.3 / 1.3 |
| 15M warm, 16 clients | 2.9 / 25.5 / 76.2 | 2.7 / 6.5 / 8.8 |
| 15M warm, 64 clients | 14.8 / 111.3 / 302.9 | 14.4 / 26.6 / 34.8 |
| 15M cold, 1 client | 17.2 / 227.9 / 486.2 | 19.2 / 48.8 / 64.1 |
| 15M cold, 64 clients | 121.1 / 1,425.3 / 1,981.4 | 99.0 / 243.9 / 251.4 |
| 1M warm, 64 clients | 2.9 / 15.6 / 43.9 | 2.1 / 10.7 / 15.4 |
| Largest read (MiB) 1M / 15M | 10.3 / 91.6 | 0.4 / 3.8 |

Other classes at 15M, as in the #683 table:

| Class | 15M warm, 1 client | 15M warm, 16 clients | 15M cold, 1 client | Largest read (MiB) 1M / 15M |
|---|---:|---:|---:|---:|
| `phrase` | 26.8 / 60.4 / 62.5 | 102.4 / 253.0 / 287.0 | 183.2 / 959.5 / 961.5 | 33.2 / 102.8 |
| `no_phrase` | 43.1 / 82.4 / 93.1 | 193.5 / 345.5 / 412.3 | 844.3 / 2,073.0 / 2,463.8 | 5.7 / 85.7 |
| `ordered_common` | 6.9 / 12.8 / 13.2 | 23.0 / 47.8 / 58.2 | 7.1 / 20.2 / 27.5 | 5.3 / 6.3 |
| `people` | 17.3 / 50.1 / 54.7 | 66.1 / 179.2 / 205.5 | 60.1 / 216.1 / 340.0 | 26.2 / 70.8 |
| `miss_word` | 1.1 / 1.3 / 1.5 | 3.3 / 7.0 / 8.6 | 29.2 / 65.4 / 259.6 | 0.9 / 4.9 |

### Observations

- **Every absent word is cheap.** The worst of the 60 body-word misses needs
  3.5 MiB of index reads at 15M in `mail-index query` and 4.9 MiB in the
  service, against the 16 MiB goal of #684 and 91.6 MiB before. Their cost no
  longer depends on the word: the 60 needed 1.9 to 4.6 MiB.
- **What remains is linear in the parts.** About 1.2% of parts pass the filters
  by chance, and each still costs about 70 KB of dictionary reads, so at 15M a
  miss reads about 35 parts plus one filter page and one checksum page for each
  of the 47 routing packs. Reading only the needed part of `WordDir` would cut
  the per-part cost, and with it the cost of rare present words; it is not done
  here.
- **The tail under concurrency.** The `miss` warm p99 at 64 clients fell from
  303 ms to 35 ms, and the cold p99 at 64 clients from 1,981 ms to 251 ms. The
  cold one-client `miss_word` p99 of 259.6 ms is one slow request among 50;
  its cause was not investigated.
- **Cost.** The routing filters grew by 1.4% of the index; the 15M build took
  2.4% longer.

## Follow-up

- `people` at 16 or more warm clients and cold `phrase`/`no_phrase` requests
  that visit every part remain the slowest classes at 15M.
- Run the clients on a separate host to separate client CPU from service
  contention at 16 and more clients.

## Sender-plus-subject rerun (#685)

This run isolates the 30 seeded `people` queries on the #684 15M index.
Each connection waits 50 ms after processing a response before sending the
next request. Client and service still share the 12-logical-CPU host. Each
wave starts a fresh service and warms it with the same request plan. All
ranges below are logical reads, including reads satisfied from cache.

The query already intersects postings in newest-first document order within
each part. Previously it evaluated routing packs for the entire date range
before searching any part. It now evaluates a routing pack on first use and
reuses the resulting mask for that query. Once the 50th hit sets a cutoff,
parts older than that hit and their unused routing packs can be skipped.
Parts that can tie the cutoff remain eligible. Bloom filters still only
rule out parts. The reader, verifier and access checks still determine
which hits are returned.

From the repository root, build the baseline from `c994c9c` and the candidate
from `21b894c` with
`cargo build --manifest-path search-index/Cargo.toml --locked --release`.
Save the respective binaries as `/tmp/mail-index-685-old` and
`/tmp/mail-index-685-new`. Run the updated harness against both:

```sh
ROOT="$HOME/pstd-684-15m/first"
MANIFEST=b928cdb735c25b9b6515268d37ab341d7cf00cce7afc2cd822c65ddd378e743f
for variant in old new; do
  PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/service_load.py \
    "$ROOT" "$MANIFEST" "/tmp/685-$variant-wave" "/tmp/685-$variant-wave.json" \
    --binary "/tmp/mail-index-685-$variant" --query-class people \
    --caches warm --clients 1,10,50,100 --think-ms 50
done
```

The two CLI references produced the same ordered hit digest,
`d60c2fcfff94494827eb7b3e81bba2df29dbc44aaa62f832ad0861277c963f60`.

| Clients | Warm p95 before (ms) | Warm p95 after (ms) | Verified responses per binary |
|---:|---:|---:|---:|
| 1 | 53.143 | 47.954 | 90 |
| 10 | 81.982 | 72.948 | 300 |
| 50 | 512.319 | 469.430 | 1,500 |
| 100 | 1,337.908 | 1,154.038 | 3,000 |

The one-client row uses a paired repeat with `--clients 1 --passes 3` and
fresh work directories. The initial one-client sweep gave 51.217 ms before
and 197.451 ms after. The after wave ran immediately following the
100-client baseline and reported 98.3% host CPU busy versus 12.7% before.
The paired repeat reported 5.0% before and 4.2% after. The 50- and
100-client waves still exceeded 100 ms despite think time. Both
100-client waves spent over 96% of host CPU time busy.

| Per-query work | Before | After |
|---|---:|---:|
| Median logical reads | 3,478.5 | 3,150.5 |
| Maximum logical reads | 12,021 | 11,744 |
| Median logical bytes | 21,289,761.5 | 20,314,177.5 |
| Maximum logical bytes | 74,252,113 | 73,438,257 |

Every measured service response matched the corresponding ordered reference.
The service reported zero storage read bytes in the measured warm waves.

### Baseline breakdown

A separate instrumented baseline run counted ranges and bytes around filter
setup and cursor seeks, document metadata loads, card reads and final card
materialization, and routing. It sampled Linux thread CPU time around those
same calls. The table shows stage medians for the five warm service
requests with the largest attributed byte totals. Facet seeks include both
sender and authorization scopes. The subject stage includes the source
window map. Document metadata includes sent-time order and attachment
offsets. Pack-open accounting and remaining query work are outside these
stages. Repeated CPU clock sampling around individual seeks adds overhead,
so the CPU figures are diagnostic and come from a separate run from the
latency table.

| Baseline structure | Logical reads | Logical bytes | Instrumented CPU (ms) |
|---|---:|---:|---:|
| Sender and scope facets | 7,018 | 36,271,240 | 73.11 |
| Subject postings and source windows | 2,052 | 23,824,384 | 8.13 |
| Document metadata | 96 | 1,687,552 | 0.05 |
| Cards | 249 | 1,309,884 | 1.59 |
| Routing | 349 | 1,029,560 | 0.50 |

Facet and subject posting work dominates logical bytes on these queries.
A follow-up can investigate scope posting intersection when policy grants
cover most of a part, while keeping per-hit authorization.

All 380 seeded CLI queries also returned identical ordered hits before and
after. The search-index Rust tests passed (18 tests), as did the quick
acceptance suite (23 passed, one memory stress test skipped), including
byte-for-byte build determinism across thread counts.

## Searching from disk with read-ahead (#700, #701)

A search used to visit index parts one after another and wait for each storage read in turn.
`mail-index serve` now searches coming parts on up to 32 extra threads (`--read-ahead`) while
reads have to wait for storage. This run asks whether an index much larger than memory can then
answer 50 searches/s within one second each.

Yes at 15M, once the service has opened its parts. The 69.3 GB index is over four times the
host's 16 GB of memory, close to the ratio of a 45M index (208 GB) on a 28 GiB node.

### 50 searches/s from disk

`service_offered.py` starts requests at random times, uses every query once, counts latency from
the planned start and checks every response. These runs offered 1,984 searches in 40 s, from an
evicted page cache. `slow_read.c` adds 0.5 ms to each read that misses the page cache, on top of
the local disk's own time, to resemble a Snowflake block volume (0.57 ms per read). The service was
limited to 6 hardware threads, like a CPU_X64_M node, except where noted.

| Service | p50 / p95 / p99 / max ms | Over 1 s | Max in the last 20 s |
|---|---:|---:|---:|
| No read-ahead (as before) | 46.4 / 1,494 / 3,933 / 6,192 | 148 | 3,731 |
| Read-ahead | 35.9 / 344 / 833 / 2,240 | 14 | 622 |
| Read-ahead, 5 warm-up searches (1.6 s) | 37.5 / 323 / 587 / 1,245 | 1 | 593 |
| Read-ahead, no added delay | 32.7 / 338 / 782 / 2,170 | 13 | 639 |
| Read-ahead, all 12 threads | 16.1 / 124 / 243 / 766 | 0 | 243 |
| Read-ahead, all 12 threads, 100 searches/s for 20 s | 110.5 / 653 / 1,183 / 2,085 | 34 | 1,183 (last 10 s) |

* **The start is the hard part.** The first search that visits a part has to open it. With 50
  searches/s from the first moment, all searches over one second fell into the first 20 s. A few
  searches that visit every part, before the service is announced, remove nearly all of them.
* **CPU is the next limit.** Results with 6 threads are the same with and without the read
  delay, and twice as good with 12. A cold search costs 61 to 94 ms of CPU, so 50 searches/s
  can keep 3 to 5 CPUs busy at 15M.
* **Storage must sustain about 20,000 reads/s.** A search made about 370 reads that missed the
  page cache, 5.7 MB in all. That is above the 10,000 IOPS volume measured in
  [search speed on SPCS](search-index-spcs-speed.md#block-volume-settings).
* All runs used `--read-budget-mib 1024`. With the default of 128, one of these searches
  returned `budget_exhausted`, as it does without read-ahead.
* Service memory peaked at 1.4 GiB, the same as without read-ahead.
* With an earlier revision on 12 threads, 16, 32 and 64 extra threads gave p99 of 432, 309 and 298 ms,
  so the default is 32.

### Closed-loop waves

The method above, `main` (`89227bd`) against this change, without a read delay. Hits digests
`5fc0da52…` (1M) and `7736b82e…` (15M) are unchanged, and so are the logical bytes of every wave.

| Index | Cache | Clients | Before p50 / p95 / p99 ms, requests/s | After |
|---|---|---:|---:|---:|
| 1M | Cold | 1 | 10.3 / 87.1 / 143.8, 42.5 | 8.3 / 20.5 / 46.4, 103.6 |
| 1M | Cold | 4 | 14.0 / 115.0 / 246.8, 113.0 | 14.2 / 45.7 / 91.7, 220.2 |
| 1M | Cold | 16 | 19.7 / 196.1 / 423.6, 250.3 | 36.1 / 187.8 / 251.1, 270.8 |
| 1M | Cold | 64 | 52.2 / 547.1 / 773.8, 301.9 | 136.8 / 536.6 / 1,062.1, 256.8 |
| 1M | Warm | 1 | 6.2 / 20.1 / 26.1, 132.4 | 6.1 / 19.2 / 22.7, 139.9 |
| 1M | Warm | 4 | 9.2 / 28.5 / 33.7, 360.6 | 9.1 / 28.8 / 35.1, 353.1 |
| 1M | Warm | 16 | 23.8 / 83.9 / 105.9, 527.9 | 24.1 / 83.9 / 105.5, 521.6 |
| 1M | Warm | 64 | 78.9 / 429.8 / 582.9, 517.0 | 79.1 / 423.5 / 561.5, 521.1 |
| 15M | Cold | 1 | 21.6 / 735.9 / 1,314.3, 9.0 | 9.2 / 70.3 / 105.9, 55.8 |
| 15M | Cold | 4 | 25.7 / 880.1 / 1,637.0, 27.1 | 20.8 / 162.1 / 246.2, 92.8 |
| 15M | Cold | 16 | 32.9 / 1,408.8 / 2,570.1, 54.1 | 84.8 / 579.0 / 929.8, 89.3 |
| 15M | Cold | 64 | 82.7 / 2,610.6 / 3,335.4, 93.8 | 386.4 / 1,735.4 / 2,881.6, 91.3 |
| 15M | Warm | 1 | 6.8 / 53.0 / 94.2, 69.2 | 6.7 / 50.9 / 66.6, 78.3 |
| 15M | Warm | 4 | 9.8 / 74.7 / 100.5, 206.6 | 10.1 / 73.9 / 103.0, 206.1 |
| 15M | Warm | 16 | 22.6 / 205.9 / 304.4, 312.8 | 22.8 / 207.6 / 308.7, 308.0 |
| 15M | Warm | 64 | 67.5 / 1,020.6 / 1,516.1, 289.9 | 66.7 / 1,102.7 / 1,667.2, 275.4 |

* **Warm searches are unchanged within run-to-run differences.** The extra threads stay out unless a
  read misses the page cache. A first version that always used them lost 30% to 45% of warm
  throughput at 16 and 64 clients.
* **Cold searches trade CPU for time.** With one client, CPU per search rose from 24 to 61 ms at
  15M while p99 fell to a twelfth. Once many cold clients saturate the CPU, slow searches still
  gain but the median gets worse: 33 to 85 ms at 16 clients. At 1M with 64 cold clients,
  throughput fell 15%.

### Same answers

Full responses, with read counts and bytes, were compared between `main` and this change for the 380
queries under two access policies, up to four pages deep and starting from an evicted cache: 1,826
pages at 1M and 2,089 at 15M were equal, including 92 `budget_exhausted` errors at 15M. With a
20 MiB budget, all 1,644 responses, 312 of them errors, were equal with and without read-ahead.

### Commands

```sh
cd search-index
R=/var/tmp/pstd-15m/first M=b928cdb735c25b9b6515268d37ab341d7cf00cce7afc2cd822c65ddd378e743f
python3 tests/service_offered.py $R $M /tmp/offered --seconds 40 --read-delay-us 500 \
  --warm-up 5 --serve "--read-budget-mib 1024"       # --serve "... --read-ahead 0" for the old way
python3 tests/service_load.py $R $M /tmp/load /tmp/load.json
```

For 6 threads, `--binary` named a script that runs `taskset -c 0-2,6-8 mail-index "$@"`. Host as in
[search index build scaling](search-index-build-scaling.md), 21 December 2026.

## Less to read from disk (#702)

The first run of the 45M index from a block volume failed: at 50 searches/s, 70% or more of
all searches took over a second on nodes with 6 and with 14 vCPU. Three causes, each found by
measuring on those nodes and on the 15M index here:

| Cause | Evidence | Change |
|---|---|---|
| The kernel reads ahead up to 4 MiB on these nodes (128 KiB here) | A search read 35 MB from a cold volume, and 6 MB with `POSIX_FADV_RANDOM` | Packs are opened with that advice |
| At most 8,192 parts stayed open, and the index has about 9,000. A search that visits all of them then reopened nearly all | Simulated at 15M with a limit of 2,730 for 3,000 parts: 192 instead of 48 ms of CPU for a phrase that never occurs | The limit is 32,768, if the process may open so many files |
| After a start, the word-pair directory was read in 4 KiB pieces, until the volume's 30,000 reads/s were used up | A trace of 6,013 searches at 15M: over a third of all reads that missed a cache the size of a 58 GiB node's, from 3.5% of the index | `--preload-mib N` reads it and other small sections before the service accepts searches |

At 50 searches/s for 30 s over the 15M index on this host, from an evicted cache, after 5 warm-up
searches, two rounds each:

| Service | p99 ms | Slowest ms | MB read per search | CPU ms per search |
|---|---:|---:|---:|---:|
| Before | 214, 228 | 426, 400 | 7.5, 7.5 | 63, 62 |
| First two changes | 137, 145 | 246, 245 | 2.5, 2.5 | 60, 60 |
| With `--preload-mib 4000` | 90, 88 | 189, 210 | 1.1, 1.1 | 53, 53 |

Results at 45M on a volume with 30,000 IOPS and 1,200 MiB/s, 6,013 searches at 50/s for 120 s, after
5 warm-up searches:

| Node | Preload | Before: over 1 s | After: over 1 s | After: slowest ms |
|---|---:|---:|---:|---:|
| CPU_X64_M, 6 vCPU, 28 GiB | 12,000 MiB, 8 s | 5,618 | 0 | 964 |
| HIGHMEM_X64_S, 6 vCPU, 58 GiB | 32,000 MiB, 22 s | 4,379 | 0 | 404 |
| CPU_X64_SL, 14 vCPU, 58 GiB | 32,000 MiB, 24 s | 4,207 | 0 | 314 |

Hits, read counts and read bytes of the 6,013 queries at 15M are identical to `main`, and every
measured search at 45M was compared with the expected hits.
