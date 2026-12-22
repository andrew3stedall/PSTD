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

## Limits

The mail is synthetic and six of the ten kinds use all five filters. Each rate ran once. The index has no Bcc
participants. In a local test of 200,000 messages, Bcc changed neither reads nor times measurably. Run with
`tests/snowflake/12_combined_searches.sql`. The service, volume, pool and task were dropped afterwards.
