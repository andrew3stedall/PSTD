# Plan: fewer disk reads per search

Status: proposal for #720, 22 December 2026. A, B and C were then built and
[tested](search-index-45m-disk.md#storage-only-with-fewer-reads-722) in #722: C meets the target with 10,000 IOPS.
It adds files to an index, so existing indexes need no rebuild. The rest of this page is the plan as proposed.

## Why

Served from disk with nothing preloaded, a search over 45M messages makes 1,160 to 2,200 reads
([test](search-index-45m-disk.md#storage-only-with-more-cpu-716)). 50 searches/s then need about
58,000 IOPS. The volume is the limit, not the CPU.

## Where the reads go

* **Parts are small.** The builder ends a part at 48 MiB of text, and never joins shards that are above that. So
  45M messages make 9,000 parts of about 5,000 messages, and a search pays for lookups in each part it visits.
* **One kind of search makes most of the reads.** A phrase of frequent words that matches nothing visits every part:
  about 19,600 reads at 45M. Such phrases are 8% of the test mix and 78% of its estimated reads.
* Most of those reads are in `PairRows` and `PairLists`, the index of adjacent word pairs.

## Measurements

The 1M-message corpus was built with three part sizes, using temporary changes to constants in `build.rs`.
All three indexes returned the same hits for the 380 test queries. Reads were counted for each query with an
empty page cache of the process. Parts were already open.

The 45M figures are estimates: the reads of a search that found fewer than 50 hits are multiplied by up to 45, until it
would have 50. For today's index this gives 1,993 reads per search. The measured value was 2,193 at 1/s, and 1,160 at
50/s, when the page cache helps.

| Messages per part | 5,000 (today) | 20,000 | 40,000 |
|---|---:|---:|---:|
| Reads per search, 1M, measured | 262 | 179 | 151 |
| Reads per search, 45M, estimated | 1,993 | 841 | 544 |
| Reads for a phrase without a match, 45M, estimated | 19,634 | 7,629 | 4,424 |
| CPU-bound time per search, 1M, all in page cache | 2.45 ms | 1.81 ms | 1.56 ms |
| Index size, 1M | 4.61 GB | 4.38 GB | 4.32 GB |
| `PairRows` at 45M | 6.8 GiB | 2.8 GiB | 1.4 GiB |
| Build of 1M on a laptop, peak memory | 47 s, 2.5 GB | 51 s, 3.5 GB | 97 s, 4.5 GB |

## Options

Estimated reads per search at 45M, and IOPS at 50 searches/s without help from the page cache:

| | Reads | IOPS | Format change |
|---|---:|---:|---|
| Today | 1,993 | 100,000 | |
| A. 40,000 messages per part | 544 | 27,000 | no |
| B. A, and `PairRows` held in memory (1.4 GiB) | 358 | 18,000 | no |
| C. A, and the pair index stored together for each 64 parts | about 200 | 10,000 | yes |

In C, one read of up to about 170 KB gets a word's pair rows for 64 parts, instead of 64 reads. The value assumes
that the volume counts it as one operation.

## Proposal

1. **Larger parts, and a small preload (A and B).** Make the part size a build option, let the builder join larger
   shards, and let `serve` load `PairRows` alone. Check memory limits, deltas and compaction with large parts.
2. **Test on Snowflake.** Build a second 45M index with large parts next to the one in stage `INDEX_LARGE`, and run it on CPU_X64_S
   with 10,000 and 30,000 IOPS. The target is 50 searches/s, all within one second, with less than 8 GiB of memory.
3. **Only if that is not enough, C.** It changes the pack format, so every index must be built again.

## Expected cost

US dollars a month in business hours, on CPU_X64_S, with volume prices interpolated from
[the earlier test](search-index-45m-disk.md#cost):

| Volume | Total | Needs |
|---|---:|---|
| 30,000 IOPS | 338 | A |
| 20,000 IOPS | 273 | B |
| 10,000 IOPS | 208 | C, or B with enough help from the page cache |

HIGHMEM_X64_S with 10,000 IOPS and 28 GB in memory costs 309 and already meets the target. So storage only saves money
if 20,000 IOPS or fewer are enough.

## Not known yet

* Latency at 45M with large parts. Reads were counted here, not timed.
* The time to apply deltas and to compact, which rewrite whole parts.
* How often real users search for phrases that match nothing. Without them, the mix makes an estimated 481 reads today and
  212 with option A.
