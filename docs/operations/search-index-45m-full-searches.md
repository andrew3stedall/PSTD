# Full searches of 45M messages on ten setups

On 23 December 2026 `find_all` ran on the 45M-message index on the ten setups of
[the combined searches](search-index-45m-combined.md#other-nodes-and-volumes). Each search counts every match and
lists the newest 100,000. Lists that took over 3 s moved to a second queue, as in
[the gateway](../../search-index/api/README.md).

**For 50 people who each make up to 30 full searches an hour, HIGHMEM_X64_S with 30,000 IOPS is the choice**, at
about $429 a month in business hours. CPU_X64_S with 30,000 IOPS, at $327, is enough for 10 an hour each.

## One at a time

The same 100 searches ran on every setup, starting from an empty page cache or after the preload: 60 with all five
filters, 10 of a common word alone, with 3 to 14 million matches, and 30 of a rare word or a phrase alone. Cells
give median / slowest seconds; searches over 1 s.

| Node, volume IOPS | US dollars a month | Five filters | Rare word or phrase | Common word |
|---|---:|---:|---:|---:|
| CPU_X64_S, 10,000 | 207 | 0.30 / 1.77; 4 | 0.26 / 31.2; 9 | 21.5 / 71.7; 10 |
| HIGHMEM_X64_S, 10,000, preload | 309 | 0.13 / 1.18; 1 | 0.15 / 19.2; 3 | 3.09 / 70.4; 10 |
| CPU_X64_S, 30,000 | 327 | 0.23 / 0.87; 0 | 0.26 / 10.3; 2 | 9.28 / 24.8; 10 |
| HIGHMEM_X64_S, 30,000, preload | 429 | 0.13 / 0.62; 0 | 0.14 / 6.12; 1 | 3.12 / 24.3; 10 |
| CPU_X64_M, 40,000 | 453 | 0.15 / 0.72; 0 | 0.15 / 8.48; 2 | 3.07 / 19.8; 10 |
| HIGHMEM_X64_S, 40,000, preload | 489 | 0.13 / 0.62; 0 | 0.14 / 5.27; 1 | 3.02 / 19.4; 10 |
| CPU_X64_M, 80,000 | 741 | 0.15 / 0.72; 0 | 0.15 / 8.54; 1 | 3.05 / 19.7; 10 |
| HIGHMEM_X64_M, index in memory | 784 | 0.20 / 0.73; 0 | 0.35 / 2.07; 4 | 9.61 / 12.6; 10 |
| CPU_X64_SL, 80,000, preload | 854 | 0.12 / 0.69; 0 | 0.10 / 5.40; 1 | 1.41 / 19.5; 10 |
| CPU_X64_L, 80,000, preload | 1,105 | 0.12 / 0.61; 0 | 0.10 / 5.24; 1 | 1.57 / 19.3; 8 |

* **With 30,000 IOPS or more, every search with five filters took under 0.9 s.**
* The first search was a common word, so the slowest times of that column include filling the cache.
* CPU_X64_M was no faster with 80,000 IOPS than with 40,000.
* In memory a common word is slower than on most volumes. The extra threads of a search work only while it waits for
  storage (`src/ahead.rs`), so one thread does all the work. That this is the reason is likely, not confirmed.

## One a second for a minute

50 searches, two at a time and one at a time in the second queue. Times count from the planned start.

| Node, volume IOPS | Five filters | All | Moved |
|---|---:|---:|---:|
| CPU_X64_S, 10,000 | 6.49 / 129.3; 30 | 9.10 / 160.7; 48 | 22 |
| HIGHMEM_X64_S, 10,000, preload | 3.01 / 100.4; 23 | 5.82 / 101.1; 40 | 16 |
| CPU_X64_S, 30,000 | 1.08 / 4.92; 16 | 1.38 / 58.5; 31 | 11 |
| HIGHMEM_X64_S, 30,000, preload | 0.35 / 4.73; 7 | 0.71 / 46.4; 20 | 8 |
| CPU_X64_M, 40,000 | 0.29 / 4.68; 8 | 0.74 / 46.8; 21 | 8 |
| HIGHMEM_X64_S, 40,000, preload | 0.21 / 4.31; 7 | 0.63 / 44.4; 19 | 8 |
| CPU_X64_M, 80,000 | 0.27 / 4.45; 9 | 0.75 / 46.9; 22 | 8 |
| HIGHMEM_X64_M, index in memory | 0.34 / 3.34; 7 | 0.51 / 33.3; 19 | 7 |
| CPU_X64_SL, 80,000, preload | 0.20 / 4.38; 8 | 0.46 / 34.1; 20 | 6 |
| CPU_X64_L, 80,000, preload | 0.18 / 4.76; 7 | 0.34 / 37.4; 18 | 6 |

Volumes with 10,000 IOPS do not keep up with this rate.

## 50 people

10 searches an hour each are 0.14/s, and 30 an hour each 0.42/s. Both ran for 15 minutes, with volumes of 30,000 IOPS.
The seconds are those of searches with five filters, and of the lists that moved.

| Rate | Node | Five filters | Median | p95 | Slowest | Over 1 s | Moved | Median / slowest moved |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 0.14/s | CPU_X64_S | 65 | 0.24 | 0.96 | 2.70 | 2 | 17 of 118 | 17.2 / 59.9 |
| 0.14/s | HIGHMEM_X64_S | 65 | 0.11 | 0.75 | 1.07 | 2 | 5 of 118 | 14.5 / 33.9 |
| 0.42/s | CPU_X64_S | 211 | 0.37 | 1.55 | 3.83 | 35 | 55 of 360 | 19.6 / 63.6 |
| 0.42/s | HIGHMEM_X64_S | 211 | 0.14 | 0.70 | 2.27 | 6 | 19 of 360 | 14.1 / 35.7 |

Nearly all lists that moved had no other filter than the words.

## Two common words

Two common words together take about as long as one. This ran on a workstation with an index of 1M messages, as the
median of three runs, each after the index files were dropped from the page cache:

| Words, all required | Matches | ms |
|---|---:|---:|
| `the` | 994,477 | 803 |
| `it` | 766,098 | 821 |
| `the` and `it` | 760,012 | 764 |
| `heta` | 332,436 | 663 |
| `cawa` | 308,577 | 710 |
| `heta` and `cawa` | 156,101 | 593 |
| `raveteca` | 991 | 34 |
| `the` and `raveteca` | 983 | 15 |

The number of matches sets most of the time, as the card of each match is read. Differences under 0.1 s are mostly
noise. This was not measured at 45M.

## Limits

The mail is synthetic, and each part ran once, except that three of the 15-minute runs were repeated because the test
lost requests on connections that the service had closed for being idle. Those first runs are left out. The test
now opens a connection for each request and fails if one gets no answer. No search failed, and each found the same
number of matches on every setup. The test spoke to the index service, not through the gateway, so saving a list
is not included.

Run with `tests/find_all.py`, on Snowflake with `tests/snowflake/13_combined_setups.py` and `FIND_ALL`. The services,
volumes, pools and tasks were dropped afterwards.
