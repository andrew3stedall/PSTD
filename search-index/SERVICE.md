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
- `{"open":{"token":"…","scope":"mailbox-a","key":"message-9","rev":"r3"}}`
  returns the card for that exact scoped revision in the current generation,
  or an empty page. The card is the indexed projection of the message.

Responses carry the manifest digest, page hits and estimated index range-read
counts and bytes. Results are newest-first with stable key ties. Scope grants,
current policy deletions, and pack tombstones apply before a hit can take a
page slot. Requests have a 64 KiB frame limit, a maximum 60-second cursor lease,
and an index read budget that returns `budget_exhausted` without a partial page.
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
