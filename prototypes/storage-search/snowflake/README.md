# 45 million email index • deployment and operations

This is an offline-reviewed Snowflake deployment template. No live account was
used. Run scripts individually with stop-on-error. Never run the directory as a
migration. Use one writer for capture and one serial builder/publisher. The
Snowflake scripts finish at a Parquet handoff and a verified manifest pointer.
The current local Rust lab accepts sorted NDJSON only. A streaming Parquet
adapter, immutable object writer, external authorisation service, shared query
gateway, desktop MCP and REST clients are still required.

## Inventory and installation

1. Run 00_azure_integration.sql as described in ../azure/README.md. Select a database, dedicated owner and private managed environment. Use an
   empty schema name and a fresh account-wide warehouse name. Check inherited
   and future grants. The owner needs schema and warehouse creation privileges,
   object creation, warehouse usage and account EXECUTE TASK. For sandbox and
   production in the same account rename MAIL_BUILD_WH consistently or reuse
   an existing private warehouse by omitting CREATE WAREHOUSE. Use a separate
   small warehouse for gateway operations or an existing shared one.
2. Run 00_install.sql once. It creates MAIL_INDEX, MAIL_BUILD_WH, MAIL_HEAD,
   MAIL_FRAGMENT, HEAD_CHANGES, MAIL_PARQUET, MAIL_OUT, BUILDS, EVENTS,
   REVISIONS, EXPORT_FILES, SCOPE_GRANT, SEARCH_AUDIT, CAPTURE_BATCH and
   CAPTURE_CHANGES. The standard stream is created on the empty head before
   inserts. The task starts suspended. Do not replace the table or stream.
3. 00 also creates CURRENT_BUILD. Run 01_views.sql for V_EXPORT, V_ERRORS,
   V_QUEUE and secure VISIBLE_HEAD / VISIBLE_FRAGMENT. V_ERRORS is meaningful
   only for the pending batch relative to the live ledger. 02_worker.sql adds
   EXPORT_READY and PUBLISH_BUILD. Apply later changes with reviewed migrations.
4. Test first in MAIL_INDEX_SANDBOX with 06_sandbox.sql instead of 05. It
   intentionally publishes fake pointers. Check 1/1/0, named Parquet columns,
   actual COPY file inventory and the output of 03_operations.sql. Repeat
   against a >=1M-event test to exercise partitioned COPY. Check stale-parent,
   duplicate, missing chunk, wrong digest and incorrect row count failures,
   recovery after interrupted COPY, and rollback on publication failure.
5. Provision account roles named in 04_roles.sql under normal identity controls.
   Grant USAGE on the selected database to each and a suitable warehouse to
   loader, reader and gateway. Apply 04 as grant authority. Loader owns no
   historical update rights on fragments. Builder has sensitive stage access.
   Publisher must independently verify the manifest before its call. Manage
   scope grants with a separate policy administrator. No desktop gets builder,
   publisher, gateway or direct stage access. Optional MAIL_READER is only for
   per-user Snowflake sessions. CURRENT_USER() is the session identity.
6. For production adapt 05_bootstrap.sql to two consistent input projections.
   Map PST/mailbox plus message key to a globally unique string, use an
   immutable version per content, metadata or scope change, and a load ID per
   ingest batch for fragment pruning. Use UTC epoch seconds and an explicit
   policy for missing dates. Supply real source/fragment counts from ingestion,
   unique source IDs ('body' or stable attachment ID), zero-based ordinals,
   and de-overlapped text retaining exact separators. Empty attachments get
   one empty fragment. Inventory excluded or unreadable attachments separately.
   Reconcile source totals, orphan fragments and duplicate keys before loading.
   Aggregate counts alone cannot detect substitution of a different source.
   Reuse existing versioned chunks via a mapped view where this contract holds.
   Otherwise this template adds one physical copy. Do not use the older
   single-message ARRAY_AGG projection for large mail. Benchmark ordering costs
   and avoid a global sort when input is already arranged by load.
7. Freeze upstream writes for cutover or replay a durable upstream change log
   from the same snapshot. Run 05 once against empty targets. Reconcile distinct
   mail keys with the exact snapshot count, not a hard-coded estimate of 45M.
   Use 08_delta.sql for ongoing changes. Grant the loader read access to the two sealed delta inputs. Commit new immutable fragments and the corresponding
   head insert/update together. Delete the head for removal. Never mutate or
   recycle a revision. After first publication enable scheduling with
   `ALTER TASK MAIL_INDEX.CAPTURE_CHANGES RESUME` in the selected database.
   Never issue manual captures concurrently with the task.

## Worker protocol

Read V_QUEUE. For each READY UUID call `CALL export_ready('<batch>')`.
An empty queue is a no-op. Retrieve only EXPORT_FILES rows for that batch and
returned prefix. Use the Azure Blob SDK under the builder identity to stream those files
to private, encrypted, ephemeral worker disks. Preserve unique paths across
lanes. No desktop downloads. COPY targets 128 MiB files. Large builds use
256 hash lanes, about 175,781 emails per lane for 45M uniformly distributed
keys. Lanes are parallel build units only. Small batches omit partitioning.

Verify every file, byte length, row count, batch, revision, fragment order and
input coverage. Compute file SHA-256 hashes after download. Treat decimal
Parquet integers as exact integers. Externally sort by key, apply old DELETE
before new INSERT, preserve messages with no fragments, and merge by
(scope, sent descending, key ascending). No ordering is implied by COPY.
A replacement emits one old identity and all new fragments. A deletion emits
one row. Suppress superseded IDs in every inherited segment. Reconcile exact
unique live count and sample queries against a brute-force reference.

Write index objects under fresh immutable names in private low-latency storage.
Build a canonical manifest containing batch, parent, prefix, sorted file
inventory with hashes, analyser version, scope, time bounds, live counts,
tombstone references, all reused and new object keys, lengths and SHA-256s.
Hash its exact bytes and upload to manifests/<batch>/<lowercase-sha256>.json.
An independent trusted process verifies the inventory and object hashes,
then calls PUBLISH_BUILD with batch, parent (SQL NULL initially), prefix,
manifest key, digest, exported row count and resulting live email count,
in that order. Snowflake checks inventory totals and state. It cannot inspect
the external bytes. A retry of the identical current publication succeeds.
The gateway follows CURRENT_BUILD via a control-plane refresh and pins one
manifest per request. No second independently writable latest pointer.

## Shared search and access

Send both desktop REST and MCP requests to the same trusted gateway. Use
the authenticated principal and current scope grants. Partition by access
domain when practical. Apply up-to-date suppression for deleted, superseded
and moved messages before ranking, counts, previews or model disclosure.
SCOPE_GRANT governs only the optional secure SQL views. External indexes do
not inherit Snowflake policies. For the first pilot do an online entitlement
and current revision check before releasing results, refill after filtering,
and include that latency. To remove SQL from the search path require an
authoritative online policy service with synchronous deny-before-change
propagation, version fencing and fail-closed outages. No cached allow-only
shortcut. Keep index objects private. If scopes do not capture all
restrictions, add document-level policy before onboarding users.

Use a hash-addressed global term directory with per-scope time range summaries
and contiguous sparse ID lists. A rare miss should not walk 687 segments.
Use dense 8 KiB bitmap blocks for common terms and compressed positions
per source for phrases. Read only intersecting position pages and coalesce
result ranges. Fetch independent terms concurrently. Precompute only measured
high-value filters. Merge newest-first across base and late deltas using
timestamp and key bounds. Stop at 50 verified hits only when unseen hits
cannot outrank them. No early stop for exhaustive counts. On budget exhaustion
return an explicit error or asynchronous job. Keep at most two overlapping
deltas per partition as a starting target, compact affected partitions during
the next build, and retain all objects pinned by live readers.

## Operating limits and recovery

Run 03 for health and 07 for reviewed retention examples. Alert externally
on failed tasks, READY older than the refresh objective, multiple LIVE or
READY rows, count drift, failed inventory checks, staleness or less than
24 hours to STALE_AFTER. Set retention for the longest expected interruption.
Suspend the task during prolonged backlogs to avoid idle wakes. Suspension
does not pause stream expiry. Retry transient errors against the same READY
batch with a new prefix. Keep failed attempts out of the reader. On permanent
input errors or stale stream, freeze writes, preserve the old snapshot,
correct upstream, and bootstrap into a parallel versioned schema from a
new complete snapshot. Validate and switch the gateway explicitly. Never
skip READY, reset an offset in place or resurrect access on rollback.
Use an old manifest only with current suppression and permission checks.
Remove orphaned prefixes after reconciliation and retention approval. The
sample periods in 07 are examples, not legal or corporate requirements.

Start with a 1M representative sample then the full corpus. Measure warehouse
credits, spills, bytes scanned per delta, build throughput and compaction.
XSMALL is a starting setting for deltas. Size the initial warehouse by
elapsed cost and spill measurements. Track fragment pruning by load_id.
Test random misses, common phrases with few hits, rare+common, cross-chunk,
ACL changes, scope moves, deletes, cold readers and late arrivals. Test
10/50/100 concurrent requests with realistic think time, reusing the same
queries against disk-backed Lucene with equal permissions and cards.
Require exact ordered matches and no access leaks. Proposed interactive goals
are p95 <=100 ms, p99 <=250 ms and within 20% of Lucene per claimed class.
Measure desktop-to-gateway, policy, range waves, bytes, cards and queue time
separately. Batch redacted telemetry to SEARCH_AUDIT. No raw queries or text.

Offline checks use SQLFluff's Snowflake parser and Python with DuckDB for
test_views.py. Procedure bodies inside dollar quotes require real Snowflake
testing. SQL reference links cover [streams](https://docs.snowflake.com/en/user-guide/streams-intro),
[unload](https://docs.snowflake.com/en/sql-reference/sql/copy-into-location)
and [tasks](https://docs.snowflake.com/en/sql-reference/sql/create-task).
