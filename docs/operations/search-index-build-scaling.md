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
skewed correspondent frequency, multilingual text, reused attachments, and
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

### Optional 45M rehearsal

For a single 45M local build, allow at most 30 minutes total for generation
and build, keep the 8 GiB RSS ceiling and reserve at least 30 GiB of free
disk throughout. Admit the run only when measured-scale projections for
the input, index and temporary build files fit that envelope.

Deferred on this host. At the measured density, the 6,429,004,003-byte
input projects to about 289 GB for 45M messages. The filesystem had about
264 GB free before the 1M run, so the projected input alone exceeds the
available disk, before accounting for packs, scratch space or the reserve.
