# Storage search lab

Run from this directory with Rust 1.94 and Python 3. No account or services required.

```sh
cargo build --release --locked
bin=target/release/storage-search
dir=$(mktemp -d)
"$bin" build sample.ndjson "$dir/index"
"$bin" and "$dir/index" 'contract termination'
"$bin" phrase "$dir/index" 'contract termination'
"$bin" attached "$dir/index" 'contract termination'
python3 smoke.py "$bin"
```

The three queries should return m3/m2/m1, m2/m1 and m3/m2 respectively.
AND permits terms anywhere in the email. The phrase crosses a split word in
m2. In m3 the words occur in different sources. Attached requires an attachment
source on the email and runs AND across all fields including the subject.
Sender is display-only. Queries contain 1–32 Unicode alphanumeric tokens,
lowercased, without stemming or Unicode normalisation. Operators inside text
are literal words. Results are the newest 50 with ascending key as tie-break.

## Input and trust boundary

Use sample.ndjson as the exact wire contract. export.sql is an unexecuted
Snowflake template for a small, consistent sample. Reconcile unique keys,
missing sources and orphan chunks upstream. Every message must have one row.
The reader requires a distinct sorted (sent DESC, key ASC) pair and assumes
global key uniqueness even across dates. Use string identifiers. Include
actual separators in chunks. Remove overlaps first. Supply a nonempty list
of zero-based consecutive fragments per source and its independent total.
Use a single empty string fragment for an attachment without searchable text.
Validate coverage before export. A missing whole source cannot be detected here.
Snowflake ARRAY_AGG has a [128 MB result limit](https://docs.snowflake.com/en/sql-reference/functions/array_agg).
Use a streaming source adapter for oversized emails.

Use trusted private local files. The index contains plaintext and lacks access
controls, revocation, deletion and encryption. Never expose it as a shared API.
CRC detects accidental damage only on ranges read. Build into a fresh path.
A failed build may leave an unpublished directory. Use a new path on retry.

## Production decisions to test

The builder holds one 65,536-email segment and its postings in memory. Size
segments by bytes and spill sorted runs before attempting attachment-heavy
production builds. The mock uses JSON for sparse IDs and position pages to
simplify inspection. Dense IDs are binary 8 KiB bitmaps. The crossover uses
nominal 16-bit IDs. Measure encoded sizes again with packed integer codecs.

Reader::get models one offset and length read. The manifest selects immutable
segments. Each CRC32 hash selects a bucket with full term comparison.
Fetch matching position pages only for phrases, and result cards in groups
of 128. Search stops after 50 verified hits. Stats include the manifest.
The 32 MiB per-query input budget returns an error without partial results.
It does not cap decoded heap. Rare misses can still visit all segments.
Measure sparse empty intersections and common nonmatching phrases before
choosing a segment routing filter. Local reads are synchronous, subject to
OS caching and do not measure Azure Blob latency.

For a cloud trial, pin an immutable object version per manifest, implement
ranged GET with exact length and checksum verification, parallelise independent
ranges and enforce current visibility before counting hits. Benchmark against
Lucene at matching semantics, including returned cards, cold starts and build
costs. Incremental merges, predicate masks and relevance scoring remain experiments.

For the council regression, run `python3 smoke.py target/release/storage-search --stress`.
It builds 65,536 messages containing 80 copies of "alpha beta" each and
requires the first 50 hits after exactly two position page reads. The default
test also crosses the segment boundary and checks invalid sort order.
