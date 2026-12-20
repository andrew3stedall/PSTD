# Active implementation checkpoint

- **Issue:** none yet (user-requested Snowflake test of the search-index export path). Epic: none.
- **Branch:** `search-snowflake-export-roundtrip` from `origin/main` 5b85c4b. No PR yet.
- **Scope:** run `search-index/export.sql` for real in the `pstd_trial` Snowflake account (AWS
  ap-southeast-2, trial, ACCOUNTADMIN) on the synthetic 1M corpus, build the download with
  `mail-index build` and compare it with a local build of the same corpus.
- **Out of scope:** SPCS serving, native Search Optimization comparison, Azure stages, roles from
  `prototypes/storage-search/deploy`, any production object.

## Established

- Local reference: `/var/tmp/pstd-sf-1m` (scale_rehearsal.py, 100x10k, threads 6, 2048 MiB) at
  5b85c4b. Manifest `f1980d25…ed12`, listing `37553f91…9653`, hits `5fc0da52…70ec`, 380 queries.
- Snowflake objects (tests/snowflake/00_setup.sql): `PSTD_SEARCH_WH` XS under monitor
  `PSTD_SEARCH_RM` (25 credits), `MAIL_SEARCH.IDX` with stages `SOURCE_IN`, `INDEX_BUILD`.
- PUT of the generator Parquet runs at about 2 shards (130 MB) per minute from this host.
- COPY DETAILED_OUTPUT reports only the base file name; GET needs the local directory to exist.
- The reader accepts Snowflake's DECIMAL(p,0) INT32/INT64 (`input.rs` rejects only scale > 0).

- Load (01_load.sql) took 45 s on XS; table counts equal the reference input rows exactly.
- First export (export.sql as merged) took 167 s on XS, then `mail-index build` failed with
  `column doc_no has the wrong type`: Snowflake 10.44 (parquet-cpp-arrow 21) writes NUMBER(p,0)
  as FIXED_LEN_BYTE_ARRAY decimals. Probes: `::INT` gives INT32 and silently wraps beyond 32 bits;
  `::BIGINT` gives INT64 and silently wraps beyond 64 bits. Fix in export.sql:
  `x::NUMBER(p,0)::BIGINT` (range cast fails closed, then INT64). Contract unchanged.

## Files

- `search-index/tests/snowflake/00_setup.sql`, `01_load.sql`, `search-index/tests/snowflake_roundtrip.py`.

## Result

Rerun at e018853: export 174 s, GET 895 s, build 57 s. Listing, content counts and hits for all
380 queries equal the reference; only segments differ (20 vs 100), as export.sql reshards globally.
Recorded in `docs/operations/search-index-snowflake-export.md` and the changelog.

## Next exact change

Push the branch and open a PR once the user agrees; delete this checkpoint before merge. Optional
follow-ups: delta export with DELETE rows and null sent_us; drop `MAIL_SEARCH` stages to stop storage.
