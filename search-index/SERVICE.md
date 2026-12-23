# Local search service

Build with `cargo build --locked --release --manifest-path search-index/Cargo.toml`.
Run `mail-index serve --root INDEX --state CONTROL --socket SOCKET` under a
dedicated local account. Place the socket in a directory writable only by the
service account. The socket is owner-only. After stopping the service, remove
its socket before starting another instance at that path.

For a container, run `docker build -f search-index/Dockerfile -t mail-index:local .`
from the repository root. Mount immutable packs at `/index`, control files at
`/state`, and a private writable socket directory at `/run/mail-index`.
Arrange ownership for UID 65532 or override the container UID to suit the host.

## Publication and policy

`CONTROL/current` contains the full manifest SHA-256. Publish it by renaming a
file in the same directory after all packs and the manifest are durable. Keep
old packs present while connections can hold a cursor lease. Operators must
treat content-addressed files as immutable. The service checks the manifest
digest and analyzer ID, then checks pack footers and pages as it reads them.

`CONTROL/policy.json` is an owner-managed snapshot with a Unix-time expiry.
Grant keys are bearer credentials created and distributed by the local
operator. Restrict this file to the service account and the publisher.

```json
{"epoch":1,"source_watermark":12,"expires_unix":2000000000,"grants":{"example-token":["mailbox-a"]},"deleted":[["mailbox-a","message-7"]]}
```

Atomically replace policy snapshots. The policy writer must include deletions
through its asserted source watermark, including tombstones that affect
generations still leased. Publish those deletions in policy before updating
`current`. Keep denials through the last affected lease. A policy epoch change
invalidates cursors over packs built with the previous epoch. A mismatched
epoch, lagging watermark, expired snapshot, or change during request evaluation
fails closed. Grant and deletion changes within the same epoch apply to the
next request, including one on an existing cursor.

## Protocol

Send one UTF-8 JSON value per line. Each request produces a JSON line.

- `"health"` returns readiness for the current manifest and policy.
- `"metrics"` returns connection, request, and error counters.
- `{"search":{"token":"…","query":{"subject":{"phrase":"net revenue"},"limit":10}}}`
  accepts the ten-filter query grammar in [CONTRACT.md](CONTRACT.md).
- `{"next":{"token":"…"}}` advances the connection's page cursor. The generation
  stays pinned across compatible publication and compaction. A new search
  replaces the cursor. Continue until a page reports `"cursor":false`.
- `{"find_all":{"token":"…","query":{…},"most":100000,"require_complete":false}}`
  returns `total`, the exact number of matches, and `matches`, the newest `most` of them (up to
  1,000,000) as places in the index without subjects or names. `limit` is not allowed in the query.
  It has its own read budget, `--find-all-budget-mib`, 16384 by default.
  With `"within_ms":3000` it gives up with `out_of_time` when it takes longer.
- `{"cards":{"token":"…","matches":[…]}}` returns the hit of each of these matches from the current
  generation under the current policy, or null. This request may be up to 4 MiB.
- `{"open":{"token":"…","scope":"mailbox-a","key":"message-9","rev":"r3"}}`
  returns the card for that exact scoped revision in the current generation,
  or an empty page. The card is the indexed projection of the message.

Responses carry the manifest digest, page hits and estimated index range-read
counts and bytes. Results are newest-first with stable key ties. Scope grants,
current policy deletions, and pack tombstones apply before a hit can take a
page slot. Requests have a 64 KiB frame limit, a maximum 60-second cursor lease,
and an index read budget (`--read-budget-mib`, 128 by default) that returns `budget_exhausted` without a partial
page. The estimate counts, for each part a request searches, the part's footer, every
4096-byte page it reads, and once each page of the checksum table that those pages need.
A search that goes on past the first parts of the index searches coming parts on extra
threads, so that slow storage answers many reads at once. `--read-ahead N` limits one search
to N extra threads (32 by default, 0 for none) and all searches together to 8 times as many.
The threads stay idle while the page cache answers all reads. Results, read counts and budget
errors do not depend on them.
`--preload-mib N` (0 by default) reads the busiest sections of all packs into the page cache before
the socket opens: first the rows of the word-pair index (about 0.15 GB per million messages in the test
corpus, 0.03 GB with `build --part-text-mib 384`), then the directories (0.05 GB), then the word-pair lists (0.3 GB) and the most frequent word pairs (0.1 GB), each only if it fits as a whole. Choose it
below the memory that the page cache can use. Without it, the first searches read these sections
in small pieces. A generation published later is not preloaded.
The listener supports up to 384 connections. `--lease-seconds` can shorten leases.

## Validation and benchmark

```sh
cargo build --locked --release --bins --examples
python3 tests/acceptance.py --quick
python3 tests/service_bench.py --java /path/to/jdk21/bin/java --lucene-jar /path/to/lucene-core-9.12.3.jar
```

The benchmark uses the same synthetic subject terms, scope and newest-first
top-ten card query for both engines. It exercises 300 persistent connections
and publishes a prebuilt generation halfway through the refresh wave. It
reports process-cold first-request latency, warm and refresh p50/p95/p99,
Linux physical read bytes and process peak RSS. Process-cold measurements may
benefit from a warm filesystem cache. The Lucene reference exercises lexical
matching and card reads for this query, with the allowed scope fixed in the
benchmark. Refresh p95 is compared with each engine's warm p95.

### Recorded 300-user run

The local run used 10,000 synthetic messages, a 100-message refresh, ten
process-cold samples, and 6,000 requests each for the warm and refresh waves.

| Engine | Phase | p50 / p95 / p99 (ms) | Peak RSS (MiB) |
| --- | --- | ---: | ---: |
| Mail index | Process-cold | 2.402 / 2.651 / 2.651 | 5.1 |
| Mail index | Warm | 115.295 / 352.955 / 468.833 | 18.1 |
| Mail index | Refresh | 108.085 / 338.243 / 454.637 | 18.7 |
| Lucene 9.12.3 | Process-cold | 256.521 / 297.900 / 297.900 | 73.7 |
| Lucene 9.12.3 | Warm | 134.128 / 550.619 / 826.540 | 184.9 |
| Lucene 9.12.3 | Refresh | 134.494 / 511.341 / 744.990 | 247.6 |

Mail index refresh p95 was 4.2% below warm p95, within the 10% target.
Lucene refresh p95 was 7.1% below its warm p95. Every benchmark response
matched the expected generation and scope. Both processes recorded zero
physical read bytes in the cached-filesystem run. Mail index median logical
read volume was 84,016 bytes warm and 60,954.5 bytes during refresh.

### Concurrent load over large indexes

`tests/service_offered.py` sends searches at a fixed rate, optionally with slower storage.
`tests/service_load.py` measures latency, throughput, memory and storage reads
with 1 to 64 concurrent clients over a built index, using the 300 seeded
queries and checking every page against `mail-index query`. The method,
commands and 1M and 15M results are in
[search service load](../docs/operations/search-service-load.md).

## REST and MCP clients

See the [local REST and MCP guide](api/README.md) for setup, schemas, and client
configuration.
