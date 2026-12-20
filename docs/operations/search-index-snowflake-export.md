# Search index export from Snowflake

This page records the first run of [`search-index/export.sql`](../../search-index/export.sql)
against a real Snowflake account. A 1M-message synthetic corpus was loaded into the
upstream tables named by the template, exported to Parquet on an internal stage, downloaded,
and built with `mail-index build`. The build was then compared with a local build of the same
corpus. Index builds and local service load are described in
[search index build scaling](search-index-build-scaling.md) and
[search service load](search-service-load.md).

## Result

The Snowflake export reproduces the local index. Both builds hold the same 1,000,000 messages
in the same order and return the same ordered hits for all 380 seeded queries. The only
difference is the segment count: `export.sql` orders all messages by sent time and cuts
shards of 50,000, while the generator writes 100 shards of 10,000 consecutive IDs. The
manifest digests differ for the same reason.

| | Local reference | Snowflake export |
|---|---|---|
| Messages / segments | 1,000,000 / 100 | 1,000,000 / 20 |
| Input rows (head, participant, attachment, chunk) | 1,000,000; 4,997,211; 598,815; 2,866,973 | same |
| Input bytes | 6,429,004,003 | 6,386,888,550 |
| Manifest | `f1980d25…ed12` | `a1e7be62…980f` |
| Index bytes / packs | 4,608,141,618 / 205 | 4,581,763,568 / 184 |
| Listing SHA-256 | `37553f91…9653` | same |
| Hits SHA-256, 380 queries | `5fc0da52…70ec` | same |

The first export failed the build with `column doc_no has the wrong type`. That finding is
described below and fixed in `export.sql`.

## Snowflake writes integers as decimals

Snowflake 10.44 unloads Parquet with `parquet-cpp-arrow` 21. It wrote every `NUMBER(p,0)`
column, including `NUMBER(9,0)` and `NUMBER(18,0)`, as a `FIXED_LEN_BYTE_ARRAY` decimal.
`ENABLE_UNLOAD_PHYSICAL_TYPE_OPTIMIZATION` was already `true`. [CONTRACT.md](../../search-index/CONTRACT.md)
requires INT32 or INT64, so the builder rejected the export. Strings, Snappy pages,
nullability, row order, row counts and file sizes were otherwise as the contract requires.

Probes on the same account showed that the declared type name sets the physical type:

| Expression | Parquet type | Values outside the type |
|---|---|---|
| `x::NUMBER(9,0)`, `x::NUMBER(18,0)`, `x::NUMBER` | FIXED_LEN_BYTE_ARRAY decimal | exact |
| `x::INT`, `x::INTEGER` | INT32 | wrap silently: 999,999,999,995 became −727,379,973 |
| `x::BIGINT` | INT64 | wrap silently beyond 64 bits |

A plain `::INT` would therefore have corrupted every `sent_us` without an error. `export.sql`
now writes each integer column as `x::NUMBER(p,0)::BIGINT`. The narrow cast fails on an
out-of-range value, and every contract column fits in `NUMBER(18,0)`, so the BIGINT cast
cannot wrap. The builder still rejects any other physical type, so a later change in
Snowflake's writer would fail the build rather than change values.

## Method

Run on 20 December 2026 on the host in [search index build scaling](search-index-build-scaling.md),
source revision `e018853b611c1cbac620ae38d385091a24273506`, `mail-index` SHA-256
`54c149174946ec793b9e1c716fa93f0542264bf53605f9e204de8296691ff11c`. The account was a
Snowflake trial in AWS ap-southeast-2, version 10.44.108, with an X-Small Gen 2 warehouse
under a 25-credit resource monitor. The Snowflake CLI was version 3.36.0.

```sh
cargo build --manifest-path search-index/Cargo.toml --locked --release --bins --examples
PYTHONDONTWRITEBYTECODE=1 python3 search-index/tests/scale_rehearsal.py /var/tmp/pstd-sf-1m \
  --shards 100 --docs-per-shard 10000 --threads 6 --memory-mb 2048 --single-build
snow sql -c CONNECTION -f search-index/tests/snowflake/00_setup.sql
# PUT /var/tmp/pstd-sf-1m/input/sN/*.parquet to @MAIL_SEARCH.IDX.SOURCE_IN/sN/ for each shard
snow sql -c CONNECTION -f search-index/tests/snowflake/01_load.sql
cd search-index/tests
PYTHONDONTWRITEBYTECODE=1 python3 snowflake_roundtrip.py /var/tmp/pstd-sf-rt /var/tmp/pstd-sf-1m \
  --connection CONNECTION
```

`01_load.sql` fills `FIELD_HEAD`, `PARTICIPANT_FEED`, `FIELD_ATTACHMENT`, `FIELD_CHUNK` and one
bootstrap `INDEX_OUTBOX` row per message from the generator's Parquet. `sent_us` becomes a
`TIMESTAMP_NTZ` and `export.sql` converts it back. `snowflake_roundtrip.py` runs `export.sql`
in one session with only the run name set and its per-shard block repeated. It takes row
counts from separate SQL joins, checks them against each COPY's reported rows and bytes, and
writes `export.json` with SHA-256 digests of the downloaded files. It then builds, verifies
every pack and compares the listing, counts and query hits with the reference.

| Step | Time |
|---|---:|
| PUT 6.43 GB from this host | 23 min 50 s |
| Load the upstream tables (XS) | 45 s |
| `export.sql`, 20 shards, 80 COPY statements (XS) | 174 s |
| GET 6.39 GB to this host | 895 s |
| `mail-index build` | 57 s |

Transfer times depend on this host's link to the region. The test warehouse used about 0.3
credits over both export attempts as metered at the time of writing.

## Not covered

One synthetic corpus at one size, bootstrap only. Delta exports, DELETE rows, null `sent_us`,
Azure external stages, the roles in `prototypes/storage-search/deploy` and serving from a stage
were not exercised. `export.json` was written by the test script, not by an operator step.
