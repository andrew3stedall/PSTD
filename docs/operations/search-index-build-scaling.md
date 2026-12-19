# Search index build scaling

An exploratory run measured how the `mail-index build` worker count related to
wall time on a synthetic one-million-message input. It ran every combination of
2, 4, 6, 8, 10, 12 and 16 workers with memory budgets of 2, 4, 6, 8, 10, 12 and
16 GiB, one build at a time. Each cell ran once.

The table reports mean wall time over the seven memory budgets for each worker
count. Values are seconds.

| Workers | Mean build time (s) |
|---:|---:|
| 2 | 73.230 |
| 4 | 62.775 |
| 6 | 61.177 |
| 8 | 56.478 |
| 10 | 53.790 |
| 12 | 53.550 |
| 16 | 52.451 |

Build time fell as worker count increased, with most of the measured reduction
between 2 and 10 workers. The mean at 16 workers was 28.4% lower than at 2; moving
from 10 to 16 workers improved the mean by a further 2.5%. For this input and
machine, the results suggest diminishing returns above 10 workers.

These are single runs, not repeated medians. The memory budget also varied
between runs, and cache state or background load may affect individual timings.
Treat the averages as directional evidence for this synthetic workload, not as
a general worker recommendation. `--memory-mb` is the builder's working-memory
budget; it is not a cap on total process RSS.

## Reproducing the local 1M rehearsal (#668)

Run on an otherwise idle Linux host from the repository root. The destination
must be a new directory on a local filesystem.

```sh
cargo build --manifest-path search-index/Cargo.toml --locked --release --bins --examples
PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/scale_rehearsal.py /var/tmp/pstd-scale-1m \
  --shards 100 --docs-per-shard 10000 --threads 6 --memory-mb 2048 \
  --stop-seconds 1200 --stop-rss-gib 8 --min-free-gib 30
```

The command uses the deterministic `gen_corpus bootstrap` generator. Each
shard contains 10,000 consecutive IDs at revision 1. IDs distribute evenly
over five scopes. The corpus includes variable body and attachment lengths,
skewed correspondent frequency, accented tokens, reused attachments, and
both indexed and encrypted attachments. No real mailbox data is used.

The first build follows corpus generation without dropping the OS page cache.
The repeat uses the same input in a separate empty index directory. The
script collects wall time and peak RSS for each process separately from
verification. Logical bytes (`rchar`/`wchar`) count syscall traffic, while
`read_bytes`/`write_bytes` report Linux storage I/O attributed to the process.
Page-cache hits and filesystem writeback affect the storage counters. The
guardrails sample every 100 ms and stop generation or a build at the first
runtime, RSS or free-space threshold.

Verification hashes the manifest and every referenced pack, checks pack
lengths and all expected message identities, and compares ordered hits for
300 seeded queries across both builds. The machine-readable results and
verification digests are written to `results.json` in the run directory.

### Measured result

The run used an Intel Core i7-8750H (6 cores, 12 logical CPUs), 15.2 GiB
of RAM, Linux 7.2.15-4-omarchy (x86-64), and local Btrfs storage. The
binaries used Rust 1.94.0 with the locked release profile. Builder and
generator source revision: `86e0bda11063384104262383e591de69c86a95c3`.
The runner recorded checkout `9bf40a5368cd37c74654b21999ddeba7a21d8710`,
which adds the rehearsal script and docs to that source revision.

The 6,429,004,003-byte input contained 1,000,000 message heads, 4,997,211
participant rows, 598,815 attachment rows and 2,866,973 body or attachment
chunks. Generation took 45.578 seconds with peak RSS of 660,140 KiB.

| Build metric | First | Repeat |
|---|---:|---:|
| Wall time (s) | 52.179 | 52.286 |
| CPU time (s) | 194.301 | 193.046 |
| Peak RSS (KiB) | 1,495,464 | 1,480,336 |
| Logical bytes read | 13,748,531,508 | 13,748,531,508 |
| Logical bytes written | 4,840,783,467 | 4,840,783,467 |
| Storage bytes read | 8,088,059,904 | 4,568,952,832 |
| Storage bytes written | 4,872,847,360 | 4,870,979,584 |
| Published index bytes | 4,085,763,434 | 4,085,763,434 |

Both builds produced the same manifest and 205 verified packs. The
manifest recorded 100 segments, 1,000,000 live messages, no suppressed
messages or tombstones, 523,507 indexed attachments and 75,308 encrypted
attachments. All 1,000,000 expected keys, revisions and source sequences
matched. All 300 ordered query results matched across builds.

| SHA-256 | Digest |
|---|---|
| Builder executable | `8cfaf948c7b4aad39eb7e7ad8a1c594e049146d3b9b82f625dcb32a4b8773adc` |
| Generator executable | `e0c4406eab5cee97f84972caa9a4a378cea49920e32da67d946f91bf84d504dc` |
| Input export manifest | `d36ad8f44a6cf0654747c2fa006e35669c59da9b6dc480a7625bf1e904660403` |
| Index manifest | `d231577791c2e7a6a8acffd76c80858cfd7ed07a8d09f00c1ca55ff96838d6f1` |
| Message listing | `37553f91d3774288b372de110ef525902b6206ab7b9eda1898d108f65c339653` |
| Ordered query hits | `f77e0524cb169b93b3b969004473c8c4823bf0dd63fcc31b894ef8e3453bc6c4` |

The two measured builds were about 15% below the earlier six-worker mean
of 61.177 seconds. That mean combines seven memory budgets and the runs
were not paired for host or cache conditions. The repeat read 3.52 GB
less from storage with almost the same wall time. CPU time averaged
roughly 3.7 cores occupied, so these counters do not isolate a single
bottleneck. A follow-up worker sweep should hold the host, corpus, memory
budget and cache protocol fixed and collect per-phase timings.

This verifies reproducible publication at 1M and supports using the
generated packs for local service integration. Query comparison here
checks determinism; the run does not measure concurrent service latency.

### Local 15M rehearsal

Run one build and verify all referenced pack digests, all message identities,
and 300 seeded queries. The 100,000-message pilot projects about 159 GB for
input, published packs and the verification listing. Budget at least 192 GB
free for those files and the 30 GiB reserve, plus build scratch space.

```sh
cargo build --manifest-path search-index/Cargo.toml --locked --release --bins --examples
PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/scale_rehearsal.py "$HOME/pstd-scale-15m" \
  --shards 1500 --docs-per-shard 10000 --threads 6 --memory-mb 2048 \
  --single-build --stop-seconds 2400 --stop-rss-gib 8 --min-free-gib 30
```

The 1M rates project about 24 minutes for generation and build, plus
verification time. The time limit applies separately to generation and
build.

### Measured 15M result

Measured on 2026-12-19 on the same host, storage and builder binary as the
1M run. Rehearsal checkout: `1dbb9ef8ebd22de930313ea40009008f7bea411a`.
A first attempt was interrupted during generation by the operator session
ending, not by a tool failure; it was discarded and rerun from a new
directory.

The 96,723,725,862-byte input contained 15,000,000 message heads,
75,000,346 participant rows, 8,996,976 attachment rows and 43,111,124 body
or attachment chunks. Generation took 918.352 seconds with peak RSS of
990,220 KiB.

| Build metric | 15M single build |
|---|---:|
| Wall time (s) | 2,285.021 |
| CPU time (s) | 6,924.907 |
| Peak RSS (KiB) | 1,528,748 |
| Logical bytes read | 208,094,267,402 |
| Logical bytes written | 74,066,515,804 |
| Storage bytes read | 202,869,923,840 |
| Storage bytes written | 74,562,424,832 |
| Published index bytes | 61,453,161,835 |

The build produced 3,048 verified packs. The manifest recorded 1,500
segments, 15,000,000 live messages, no suppressed messages or tombstones,
7,871,483 indexed attachments, 1,125,493 encrypted attachments and no
failed or pending attachments. All 15,000,000 expected keys, revisions
and source sequences matched, and all 300 seeded queries ran. With a
single build, query output was recorded but not compared to a repeat.

| SHA-256 | Digest |
|---|---|
| Builder executable | `8cfaf948c7b4aad39eb7e7ad8a1c594e049146d3b9b82f625dcb32a4b8773adc` |
| Generator executable | `e0c4406eab5cee97f84972caa9a4a378cea49920e32da67d946f91bf84d504dc` |
| Input export manifest | `9c267cc981ba6f880c9dff1fc7ffd4948fa5cd4b69dce46be286c2c6b6604304` |
| Index manifest | `56792bcdbc9d18173be3c0b955e4ade8e7d23a18340a931399b2e0c02e0237c9` |
| Message listing | `f30fa5c5e90fe2b789fc83987301fdb71d091f7b990491514bd6835ef6b86c29` |
| Ordered query hits | `13cf935ab90ab6ad7a20b298c5110ce18f82eab58bb8e099f8f00da2e4d4ad57` |

Allocated space at the end of the run was 96.7 GB for the input, 61.5 GB
for the index and 0.75 GB for the listing, within 0.4% of the pilot
projection. The filesystem had 70.4 GB free after verification, above the
30 GiB reserve.

Peak RSS stayed near the 1M value, so memory use did not grow with corpus
size. Build time did not scale linearly: 2,285 seconds is about 2.9 times
the 783 seconds a linear projection from the 1M first build gives, and
generation took about 1.3 times its linear projection. Logical bytes read
per message were almost unchanged, but at 1M about 41% of reads were
served from the page cache, while at 15M about 97% came from storage.
The build finished 115 seconds inside the 2,400-second limit, so a larger
local run needs a higher limit. The follow-up below found that the host,
not the input size, was the likely cause of the slowdown.

### Build time beyond memory size (#675)

The 15M slowdown was investigated with per-role finish times. Setting
`MAIL_INDEX_TIMINGS` makes `mail-index build` write one JSON line to
stderr with the count, first and last finish time in seconds of each role:
`read`, `verify`, `digest`, `work`, `write`, the end of the parallel stage
(`scope`) and `publish`. It records no message data and does not change
the published index. `search-index/tests/cache_build.py` runs one build
with its input evicted from or loaded into page cache and records the
timings with CPU clock, package temperature and host-wide CPU use.

All builds used 6 threads and a 2,048 MiB memory budget on the host
described above. The disk is LUKS-encrypted Btrfs with zstd compression,
so storage reads also use CPU in kernel threads.

With the power-saver profile and another heavy workload on the host, two
measurements were unreliable. Four consecutive 1M builds drifted from 54
to 67 seconds with cold or cached input. A cold 5M build took 954 seconds,
with a mean clock of 1,520 MHz; other processes used about 7,700 of the
roughly 11,000 CPU-seconds available during it.

With the `performance` profile and an otherwise idle host, cold builds
were run back to back:

| Build | Wall time (s) | CPU time (s) | Wall s per 1M | Storage bytes read | Mean MHz | Max package °C |
|---|---:|---:|---:|---:|---:|---:|
| 1M | 53.333 | 199.131 | 53.3 | 13,287,419,904 | 2,690 | 79 |
| 5M | 270.599 | 983.959 | 54.1 | 67,155,136,512 | 2,624 | 97 |
| 1M | 52.537 | 191.901 | 52.5 | 12,295,897,088 | 2,717 | 84 |

Wall and CPU time per message were flat from 1M to 5M, although the
31 GB 5M input is about twice the host RAM and 97% of its reads came
from storage. Earlier 1M builds also showed no difference between cold
and cached input. Exceeding memory does not by itself slow the build.

In every build the readers finished last. The verifiers that hash each
input file finished at about 22% of wall time, and workers and writers
finished within 2.2 seconds of the last reader. Publication took 1.3 to
1.4 seconds at 1M and 8.9 seconds at 5M, about 6.5 times as long for 5
times the messages. It is a small share of the total but should be
checked again before a much larger run. The 1M manifests were
`d231577791c2e7a6a8acffd76c80858cfd7ed07a8d09f00c1ca55ff96838d6f1`, the same as
the earlier 1M runs, and the 5M manifest was
`c0660f32cbf0272cbf3982e54a65cdf85dbde0942583a9b99416fe732c7ac865` both times.

The 15M rehearsal most likely ran with the power-saver profile, which
was the saved profile for mains power that day. Whether other workloads
competed with it was not recorded, so its 2,285 seconds should
not be used as a scaling estimate. At the measured rate, 15M projects to
about 800 seconds; that projection has not been measured. Record the power
profile and host-wide CPU use with any future timing run.
