# Storage search mock-up
User-requested local prototype, no issue, epic or PR. Branch prototype/storage-search from b058441, latest implementation 6660f76.
Only prototypes/storage-search. No extractor, cloud or deployment changes. Local ranges model object reads.
Offline build, Clippy -D warnings and python3 smoke.py passed including 65,537 records. Release smoke and stress passed. Repeated phrase 7 reads 44,207 bytes, stress 11 reads 476,463 bytes. fmt and Clippy passed. SQL template unexecuted.
New user scope: Snowflake design and DDL only, no deployments. Two council rounds. Existing schema unknown.
DDL 9af3dce and runbook 3d52948. Two rounds completed. Nine SQL files parse offline, DuckDB view tests passed 3 valid and 8 malformed cases. Snowflake runtime unverified. No external adapter or gateway built.


Azure design follow-up. Change external stage to Azure, two council rounds, no deployment. 4 SQL files parsed offline.
## Next exact change
Azure SQL a6635b7. Azurite range test passed for Rust pack plus 45M synthetic IDs (3 block pairs), wrong CRC and stale ETag. Next review Azure kit.
