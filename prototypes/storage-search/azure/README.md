# Azure handoff and serving

This kit targets public Azure with a Snowflake account hosted in the same region.
Verify actual regions and network policy before provisioning. No account changes
have been made. The Azure-specific scripts target fresh installs only.

## Storage boundary

| Place | Durable contents | Reader |
|---|---|---|
| Snowflake | Existing mail, versioned chunks or mapped views, capture events, revisions, access assignments, audit, inventory, manifest path and SHA-256 | Loader, controlled SQL views and service roles |
| Standard GPv2, private mail-unload container | Temporary Snappy Parquet under out/<attempt>/ | Builder |
| Separate private serving account, mail-index container | Immutable directory, sparse and dense postings, positions, cards, suppression sets and manifest bytes | Gateway, verifier |
| Worker scratch | Temporary sorted runs | Builder only |

MAIL_OUT is a Snowflake external stage pointing to the first container. There is
no second copy of Parquet in Snowflake stage storage. The serving account has
no Snowflake stage. No desktop has either storage role. All searchable index
payload bytes live on Azure. Snowflake still bills for its tables and history.

## Setup

1. Use dedicated storage accounts. Disable anonymous access. Keep serving
   private via a Blob private endpoint and private DNS. Allow network traffic
   from the builder and gateway. Configure Snowflake connectivity to the
   unload account separately, including approved outbound private connectivity
   or explicit firewall rules. RBAC alone does not establish network access.
2. Substitute the Entra tenant, unload account and owner role in
   ../snowflake/00_azure_integration.sql and the identical URL in 00_install.sql.
   Run the integration script first. Follow AZURE_CONSENT_URL and identify the
   Snowflake service principal via AZURE_MULTI_TENANT_APP_NAME. Assign Storage
   Blob Data Contributor on mail-unload only. The owner needs USAGE on the
   integration. Use [Snowflake's Azure guide](https://docs.snowflake.com/en/user-guide/data-load-azure-config).
3. Builder managed identity needs Storage Blob Data Reader on mail-unload
   and create/write access to new index objects. Limit deletion to a separate
   maintenance identity. Publisher and gateway need Storage Blob Data Reader
   on mail-index. Split audit and inventory privileges as appropriate. Give
   the reporting identity list/read on the containers it measures.
4. Follow ../snowflake/README.md. In sandbox confirm LIST @mail_out and COPY,
   validate the output paths against the exact allowed account, container and
   out/<attempt>/ prefix, and refuse mismatched file sizes or inventories.
   The builder uses Azure SDK reads, never Snowflake GET. In an existing
   installation drain all pending exports and suspend capture before cutover.
   Use a new integration and separately named stage, migrate the worker and
   verify a complete canary before retiring the old stage. Retain old files
   for the rollback window. Do not rerun CREATE scripts against live tables.
5. New generations use unique names. Publish only after verifying data hashes,
   sizes and permission boundaries. Never overwrite a live pack. Keep readers
   pinned to the manifest hash and object ETag. Lifecycle expiry applies only
   to verified disposable exports. Use reference-aware garbage collection for
   old index objects after readers and recovery windows clear.

## Local range experiment

From prototypes/storage-search run cargo build --release --locked. Install
azure/requirements.txt in an isolated Python environment. Run Azurite Blob
on loopback port 10000 (azurite-blob --blobHost 127.0.0.1 --skipApiVersionCheck).
Run python azure/bitmap_probe.py with assertions enabled. It creates and removes
a random development container. It uploads a real local Rust data pack and
traverses it using a local v1 manifest. The separate dense.bin test file has
two synthetic predicates over 45M logical IDs, 687 blocks each. It reads the
first, middle and final blocks, then all 687 pairs in 12 coalesced reads. It tests stale ETag and
bad checksum rejection. This is a functional test, not a latency benchmark.
The [Azure Get Blob API](https://learn.microsoft.com/en-us/rest/api/storageservices/get-blob)
supports offset and length via HTTP range. The demo is sequential.

## Sizing and the next implementation boundary

Use a reporting role with ACCOUNT_USAGE.TABLE_STORAGE_METRICS access for 09_storage.sql for table metrics and historical COPY volume. Run
python azure/storage_report.py ACCOUNT mail-unload and again for the separate
ACCOUNT mail-index using managed identity. Both report current logical bytes
by top-level prefix. Use stable, bounded prefixes such as packs/ and manifests/.
Listing excludes prior versions, snapshots, soft deletes, physical redundancy,
transaction costs and temporary disks. Reconcile those with Azure billing.
Do not sum historical exports into current usage. Budget separately for a
simultaneous rebuild. Separate a new physical copy of MAIL_FRAGMENT from the
already-paid source data if the existing chunk tables cannot be mapped.

Pilot Standard Hot against Premium Block Blob for the whole serving set in
the gateway region. Select Premium only if end-to-end latency per query class
justifies its storage rate. First build a global term-to-segment directory.
The current Rust loop can issue 1 + 3*687 logical reads for a miss before
budget limits. For sparse terms store complete ID lists in contiguous ranges.
For common terms store 8 KiB blocks and fetch independent terms concurrently.
Limit fan-out. Fetch source positions only for phrases. Apply current policy
and deletion suppression before returning cards. Benchmark 10/50/100 concurrent
requests and cold starts, including authorisation, DNS, retries and full cards.
The Snowflake Parquet adapter, production Rust Azure reader, gateway, policy
synchronisation and desktop integration are outstanding.

For the Snowflake-to-unload path, the integration script has two commented
network options. [Outbound Private Link](https://docs.snowflake.com/en/user-guide/data-load-azure-private)
requires Business Critical or higher. Approve the endpoint before enabling the
integration property. If organisational policy permits a restricted public
endpoint, use [Snowflake platform subnet IDs](https://docs.snowflake.com/en/sql-reference/functions/system_get_snowflake_platform_info)
on the unload firewall. Neither option opens the serving account to Snowflake.
