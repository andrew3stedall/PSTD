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

### Local 20M rehearsal

Run one build and verify the pack digests, all message identities and the
300 seeded queries. Use a new directory on a local filesystem. The 1M measurements project
about 129 GB for input and 82 GB for published packs. On an uncompressed
filesystem, budget at least 244 GB for those files and the 30 GiB reserve,
plus space for scratch files and the verification listing. On a compressed
filesystem, use measured allocation to judge whether the run fits.

```sh
cargo build --manifest-path search-index/Cargo.toml --locked --release --bins --examples
PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/scale_rehearsal.py "$HOME/pstd-scale-20m" \
  --shards 2000 --docs-per-shard 10000 --threads 6 --memory-mb 2048 \
  --single-build --stop-seconds 2400 --stop-rss-gib 8 --min-free-gib 30
```

The 1M rates project about 33 minutes for generation and build, plus
verification time. The time limit applies separately to generation and
build.

A 100,000-message pilot on the local Btrfs volume verified all message
identities, 22 packs and 300 query outputs. Allocated space was 646,881,280
bytes for the input, 411,283,456 bytes for the index and 5,001,216 bytes for
the listing. At that density, 20M projects to 212.6 GB for these files.
With the 30 GiB reserve, the preflight requirement is about 245 GB before
build scratch space. The local run was deferred because available space
was below that requirement.
