# Combined searches of 45M messages

On 22 December 2026 the searches of `bench.advanced` ran on the 45M-message index as
[ADR-0004](../decisions/ADR-0004-search-index-from-disk.md) serves it: large parts and pair packs, CPU_X64_S,
a 10,000 IOPS volume, no preload.

**The setup does not meet the one-second target for these searches at any tested rate.** It completes about
5 to 6 of them a second. No answer that was returned was wrong.

| Offered | Searches | p50 | p95 | Slowest | Over 1 s | Failed |
|---|---:|---:|---:|---:|---:|---:|
| 1/s for 55 s | 49 | 177 ms | 5.2 s | 5.6 s | 9 | 0 |
| 10/s for 60 s | 541 | 4.1 s | 62 s | 102 s | 413 | 28 |
| 25/s for 60 s | 1,501 | 68 s | 171 s | 216 s | 1,468 | 79 |
| 50/s for 60 s | 3,018 | 220 s | 458 s | 496 s | 2,994 | 120 |

Failed searches passed the 60-second lease or the client's 120-second timeout. From 10/s on, times are mostly
waiting, so they do not compare the kinds of search. At 1/s, with only about five searches of each kind:

| Search | Median ms | Slowest ms |
|---|---:|---:|
| `any_word`, a word anywhere | 9 | 37 |
| `any_rare`, a rare word anywhere | 24 | 28 |
| `any_phrase`, a phrase of common words anywhere | 202 | 518 |
| `any_no_phrase`, a phrase that hardly occurs | 102 | 1,035 |
| `all5_year`, five filters | 54 | 316 |
| `all5_decade`, over ten years | 477 | 477 |
| `all5_rare_word`, over ten years | 188 | 4,249 |
| `all5_rare_subject`, over ten years | 429 | 4,007 |
| `all5_phrase`, one year, two common words | 1,462 | 5,644 |

The five filters are a time range, a domain in any role, a clause anywhere, one subject word or another, and a
sender to leave out. A search made 5,085 reads from storage on average at 1/s, against 319 for the earlier mix.
The largest read 965 MiB, close to the 1,024 MiB budget. The likely reason, not yet confirmed, is that such a
search seldom finds 50 messages, so it cannot stop early and visits every part in its time range.

## Other nodes and volumes

On the same day nine more setups ran the same searches (`tests/snowflake/13_combined_setups.py`). Cells give p50 /
slowest ms; searches over 1 s; failed. There were 49 searches at 1/s, 541 at 5/s and 10/s, 1,501 at 25/s and 3,018 at 50/s.
Rates after a run with a median over 2 s were skipped.

| Node, volume IOPS | 1/s | 5/s | 10/s | 25/s | 50/s |
|---|---:|---:|---:|---:|---:|
| CPU_X64_S, 10,000 (ADR-0004) | 177 / 5,644; 9; 0 | not run | 4,093 / 101,839; 413; 28 | 67,554 / 215,532; 1468; 79 | 220,075 / 496,482; 2994; 120 |
| CPU_X64_S, 30,000 | 86 / 2,470; 5; 0 | 58 / 1,978; 6; 0 | 110 / 3,870; 21; 0 | 10,524 / 69,008; 1346; 1 | not run |
| HIGHMEM_X64_S, 10,000, preload | 69 / 2,438; 6; 0 | 81 / 5,070; 48; 0 | 2,320 / 70,408; 359; 9 | not run | not run |
| HIGHMEM_X64_S, 30,000, preload | 57 / 953; 0; 0 | 32 / 892; 0; 0 | 35 / 1,123; 1; 0 | 603 / 39,215; 514; 0 | 27,726 / 116,273; 2850; 15 |
| CPU_X64_M, 40,000 | 88 / 1,296; 5; 0 | 38 / 1,164; 2; 0 | 43 / 1,676; 5; 0 | 329 / 20,691; 333; 0 | 20,206 / 75,067; 2891; 8 |
| HIGHMEM_X64_S, 40,000, preload | 58 / 939; 0; 0 | 32 / 834; 0; 0 | 35 / 1,162; 1; 0 | 81 / 4,499; 76; 0 | 14,984 / 62,699; 2778; 2 |
| CPU_X64_M, 80,000 | 88 / 1,223; 4; 0 | 38 / 1,168; 2; 0 | 43 / 1,677; 5; 0 | 343 / 18,770; 332; 0 | 20,750 / 80,925; 2879; 4 |
| HIGHMEM_X64_M, index in memory | 39 / 2,374; 2; 0 | 16 / 2,279; 2; 0 | 17 / 2,273; 5; 0 | 16 / 2,192; 4; 0 | 17 / 1,694; 8; 0 |
| CPU_X64_SL, 80,000, preload | 64 / 868; 0; 0 | 34 / 982; 0; 0 | 33 / 1,237; 1; 0 | 52 / 4,485; 58; 0 | 13,031 / 64,557; 2724; 2 |
| CPU_X64_L, 80,000, preload | 54 / 732; 0; 0 | 29 / 864; 0; 0 | 30 / 1,126; 1; 0 | 47 / 4,616; 56; 0 | 13,882 / 65,494; 2722; 2 |

| US dollars a month | Business hours | Always on |
|---|---:|---:|
| CPU_X64_S, 10,000 (ADR-0004) | 207 | 363 |
| CPU_X64_S, 30,000 | 327 | 483 |
| HIGHMEM_X64_S, 10,000, preload | 309 | 704 |
| HIGHMEM_X64_S, 30,000, preload | 429 | 824 |
| CPU_X64_M, 40,000 | 453 | 763 |
| HIGHMEM_X64_S, 40,000, preload | 489 | 884 |
| CPU_X64_M, 80,000 | 741 | 1,051 |
| HIGHMEM_X64_M, index in memory | 784 | 2,350 |
| CPU_X64_SL, 80,000, preload | 854 | 1,433 |
| CPU_X64_L, 80,000, preload | 1,105 | 2,276 |

* **Only the index in memory serves 25/s and 50/s.** From 25/s on it is also cheaper than the large nodes with fast volumes.
* **Up to 10/s, HIGHMEM_X64_S with 30,000 IOPS is the cheapest setup with next to nothing over 1 s**: 1 search of 1,131.
* CPU_X64_S with 30,000 IOPS is cheaper, but 5 of its 49 searches at 1/s, which start from an empty page cache,
  and 21 of 541 at 10/s took over 1 s.
* **IOPS above 40,000 bring nothing here.** CPU_X64_M gave the same times with 40,000 and 80,000. At 50/s the nodes
  with 80,000 IOPS seem to have read roughly 43,000 times a second (estimated from the length of the run), so
  something other than the volume setting is the limit. The cause was not measured.
* CPU_X64_L was no faster than CPU_X64_SL. The preload loads the same sections in 40,000 and 90,000 MiB.
* In memory, the slowest searches are rare words and subjects over ten years, up to 2.4 s. They read nothing from
  storage, and the extra threads of a search work only while it waits for storage (`src/ahead.rs`). That one thread
  does all the work is the likely reason, not yet confirmed.
* No returned answer was wrong. All failures were expired cursors.

Costs are list prices as in [the split plan](search-index-split-plan.md#cost): $2.75 per credit, 217 business hours or
730 hours a month, and the volume and stage billed all the time. The volume and node prices are unchanged in the
Snowflake consumption table of 18 December 2026. Volumes have 1,000 MiB/s, or 2,000 with 80,000 IOPS; the one of
HIGHMEM_X64_M has 5,000 IOPS and 1,200 MiB/s. Loading the index into its memory took 168 s.

## Limits

The mail is synthetic and six of the ten kinds use all five filters. Each rate ran once. The index has no Bcc
participants. In a local test of 200,000 messages, Bcc changed neither reads nor times measurably. Run with
`tests/snowflake/12_combined_searches.sql`. The services, volumes, pools and tasks were dropped afterwards.
