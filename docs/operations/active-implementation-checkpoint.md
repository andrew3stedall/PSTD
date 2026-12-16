# Storage search mock-up
User-requested local prototype, no issue, epic or PR. Branch prototype/storage-search from b058441, latest implementation 6660f76.
Only prototypes/storage-search. No extractor, cloud or deployment changes. Local ranges model object reads.
Offline build, Clippy -D warnings and python3 smoke.py passed including 65,537 records. Release smoke and stress passed. Repeated phrase 7 reads 44,207 bytes, stress 11 reads 476,463 bytes. fmt and Clippy passed. SQL template unexecuted.
New user scope: Snowflake design and DDL only, no deployments. Two council rounds. Existing schema unknown.
DDL 9af3dce and runbook 3d52948. Two rounds completed. Nine SQL files parse offline, DuckDB view tests passed 3 valid and 8 malformed cases. Snowflake runtime unverified. No external adapter or gateway built.


Azure design follow-up. Change external stage to Azure, two council rounds, no deployment. 4 SQL files parsed offline.
Azure SQL a6635b7, Azurite probe 3ad3fce extended through 687 block pairs. 11,250,000 synthetic matches, 12 reads, 11,255,808 bytes. Rust invoice bitmap, bad CRC, stale ETag, inventory, smoke/stress and offline view checks passed. Council complete.

Ten-field internal-stage design only under fields/. No change to Rust or Azure workflows. SQL parses offline.

Phrase planning follow-up under fields/. Two rounds completed. Python reference passed 29 cases, Unicode 16.0.0. Production analyser unchanged.

Continuous NDJSON landing plan in fields/, literal mode removed. No Snowflake runtime.
## Next exact change
3 rounds done. Python 26 passed, DuckDB ledger fixture caught missing, partial and replay. SQLFluff parsed without MULTI_LINE. Next validate live landing in authorised sandbox.
