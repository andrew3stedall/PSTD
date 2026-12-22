# Every match in 45M messages

On 22 December 2026 `find_all` ran on the 45M-message index on CPU_X64_S (3 vCPU, 13 GiB) with a 30,000 IOPS volume
and no preload, about $327 a month in business hours
([setups](search-index-45m-combined.md#other-nodes-and-volumes)).

**All five filters together list every match in under 0.9 s.** Five searches of each kind ran one at a time, in
turn, starting from an empty page cache. Each counts every match and lists the newest 100,000:

| Search | Matches | Median ms | Slowest ms | Median storage reads |
|---|---:|---:|---:|---:|
| `any_word` | 3,217,753 to 13,896,994 | 18,301 | 24,720 | 540,716 |
| `any_rare` | 11,247 to 65,021 | 231 | 840 | 1,262 |
| `any_phrase` | 449 to 13,112 | 990 | 10,360 | 43,653 |
| `any_no_phrase` | 1 to 176 | 52 | 117 | 341 |
| `all5_month` | 2 to 56 | 25 | 53 | 89 |
| `all5_year` | 36 to 485 | 66 | 83 | 943 |
| `all5_decade` | 1,568 to 3,380 | 397 | 420 | 9,227 |
| `all5_phrase` | 5 to 28 | 645 | 831 | 8,657 |
| `all5_rare_word` | 1 to 44 | 228 | 315 | 7,674 |
| `all5_rare_subject` | 3 to 97 | 297 | 350 | 10,095 |

* **Every list was right.** The first page always equalled that of an ordinary search. All 31 lists of up to 1,000
  matches equalled what paging finds, card by card.
* A page of 50 took 7 ms at most, and 3,000 messages 265 ms. These were read right after the list was made, so
  from memory. Reading a list later from a cold cache was not measured.
* **A common word alone is slow**, with 3 to 14 million matches, of which the list keeps 100,000. The counting reads
  the card of each match, to leave out deleted messages.
* The service used up to 4.1 GB of memory. No search failed.

## Several at the same time

Two lists were made at a time, as the gateway does. One search in ten is a common word, and the others wait behind it.

| Lists asked for | Lists | Median s | Slowest s | Over 1 s |
|---|---:|---:|---:|---:|
| 0.5/s for 60 s | 29 | 20.6 | 32.1 | 20 |
| 1/s for 60 s | 50 | 23.6 | 52.2 | 45 |

Ordinary searches at 5/s for 60 s, from an empty page cache:

| Meanwhile | Searches | Median ms | p95 ms | Slowest ms | Over 1 s |
|---|---:|---:|---:|---:|---:|
| Nothing else | 298 | 65 | 803 | 2,320 | 6 |
| Two lists always being made | 298 | 226 | 3,590 | 7,128 | 56 |

The slowest list took 134 s in the last test.

## Limits

The mail is synthetic, and each part ran once. The test spoke to the index service, not through the gateway, whose
writing of the list files and CSV export are tested only on small indexes. No message was deleted in the
policy. Run with `tests/find_all.py`, on Snowflake with `tests/snowflake/13_combined_setups.py` and `FIND_ALL`. The
service, volume, pool and task were dropped afterwards.
