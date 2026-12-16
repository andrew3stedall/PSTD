# Continuous ingestion for the internal-stage design
For operator-run batches use [manual refresh](manual-refresh.md) instead of this optional continuous pipeline.

Scope is a proposed pipeline, with landing.sql covering Snowpipe through durable
inbox only. No live deployment. Pair with internal.sql in a fresh sandbox.
The older Azure export kit, five-minute capture task and local Rust v1 are
separate experiments. Do not run their loaders against the same feed.

## Arrival

Use the existing Azure external stage only for inbound files. Write immutable
unique paths, one JSON object per line, optionally gzip. Expose only completed
files under ready/. Prefer A when every writer is under pipeline control.

A. Persist an upload intent before sending bytes. On final commit call
Snowpipe insertFiles for MAIL_PIPE with the relative filename. Retry durable
intents after crashes. Reconcile producer manifests to COPY_HISTORY, raw counts
and publication. HTTP success only means queued. No new Azure resources.
Use a restricted Snowpipe client identity with OPERATE on the pipe plus
database/schema usage and supported Snowflake authentication.

B. If the pipeline cannot call Snowpipe or other writers can drop files, use
Azure Event Grid BlobCreated events filtered to the final prefix and write
completion operations. Use the default Event Grid schema, a dedicated Storage
Queue, and a Snowflake inbound notification integration. ADLS Gen2 writers
must complete FlushWithClose. Do not depend on rename notifications.

```sql
CREATE NOTIFICATION INTEGRATION MAIL_EVENTS
 TYPE=QUEUE ENABLED=TRUE NOTIFICATION_PROVIDER=AZURE_STORAGE_QUEUE
 AZURE_STORAGE_QUEUE_PRIMARY_URI='https://<account>.queue.core.windows.net/<queue>'
 AZURE_TENANT_ID='<tenant-guid>';
DESC NOTIFICATION INTEGRATION MAIL_EVENTS;
```

Complete consent and assign Storage Queue Data Contributor on the queue.
Grant the pipe owner integration USAGE. Follow the mode B edit in landing.sql.
Both modes require stage access, file format usage, target insert/select and
owner privileges for their objects. Grant task owner EXECUTE TASK and EXECUTE
MANAGED TASK for serverless execution plus stream/table permissions. Restrict
raw records and stage access to trusted roles. Exclude raw payloads from logs.

## Work after the inbox

1. A triggered task consumes the append stream in the same INSERT that writes
   durable row references. Retain RAW_MAIL and join by path, content key,
   scan time and file row. An empty trigger is harmless. A separate single
   writer drains NEW and expired leases, independent of further arrivals.
2. Adapt actual NDJSON to schema version, stable event ID, tenant/mailbox
   message key, monotonic source revision, operation, payload hash, scope and
   expected source manifest. Authoritative access events carry a separate
   monotonic policy revision. Content events declare the minimum policy
   revision required for disclosure. Use source sequences, never arrival time. A
   complete one-line email can declare its own child inventory. Split deliveries
   require an independent completion marker with expected source IDs, chunk
   counts and checksums. No guessing completeness based on elapsed time.
3. Persist incomplete revisions in pending_parts. Accept out-of-order chunks,
   count identical retries once and quarantine conflicting hashes, unknown
   schemas or malformed counts. Validate every source including failed or
   encrypted files with explicit extraction status. Reject gaps and unintended
   overlaps. For malformed JSON skip the entire file, alert and replay a new
   immutable file. Isolate bad revisions so unrelated work can continue.
4. Commit field_head, field_participant, field_attachment and field_chunk,
   revision high-water mark, dedup ledger, inbox acknowledgement and index_outbox
   together in a DML transaction. Replace a whole message revision. Ignore
   stale versions, quarantine conflicting equal revisions. Retain deletion
   high-water marks beyond any replay and restore window. A valid delete
   advances the content high-water mark without waiting for attachments. Apply
   access events independently of content order and attachment completion.
   Commit the effective policy, policy high-water mark, dedup entry and inbox
   acknowledgement together. Ignore older policy events and quarantine
   conflicting equal revisions, denying access until the conflict is resolved.
   Only a newer authoritative policy event can restore revoked access.
5. A trusted Rust SPCS worker drains the durable outbox in order. Start with
   a warm worker checking every 5–10 seconds under sustained traffic. Measure
   warehouse cost of polling and back off when idle. Use an expiring lease with
   increasing fencing token. Flush at 10,000 messages, 64 MiB or oldest age
   15 seconds, whichever comes first. Use immutable revision references and
   four flat exports to @INDEX_BUILD under a fresh attempt prefix. No joins
   that multiply participants by fragments. Validate inventories before build.
6. Build only changed postings, term routing, role masks, date bounds, cards,
   source positions, phrase verification blocks and replacement/deletion masks.
   Pin the same analyser version as the base. Write unique, immutable packs to
   @INDEX_ACTIVE. After close, verify lengths, hashes, source IDs and counts.
   Never expose worker-local results. Commit one manifest pointer update
   conditional on parent, current lease token and expected outbox watermark.
   Require one affected row. Mark the exact claimed events published in the
   same transaction. A losing writer discards its attempt and rebases.
7. Refresh gateways by generation. Pin one manifest per query, merge live IDs
   across base and deltas and check the authoritative live revision and policy
   before top 50, counts and snippets. Deny disclosure if policy is unavailable
   or older than the revision required by the content. Recompute results if a
   policy used by the query changes before response release.
   Record observed generation and searchable timestamp. Trigger size-tiered
   compaction at four overlapping deltas per partition as a pilot setting.
   Use the same fenced publication protocol and preserve newer deltas. Avoid
   LIST per search. Reclaim only unreferenced packs after reader leases and
   rollback retention. Keep capture running under backpressure.

## Cutover, recovery and measurement

Start intake before the historical build. Capture a consistent source snapshot
and upstream watermark. Build 45M once, replay changes after the watermark,
deduplicate overlap, reconcile current keys and deletions, then switch readers.
Maintain the old service until validation passes. Never roll back policy.
Monitor pipe errors, files without receipts, stream STALE_AFTER, oldest inbox,
pending and outbox ages, dead letters, generation drift and compaction backlog.
Reconcile the stage against the producer ledger periodically. Recreate stale
streams only with a reconciled raw replay. If raw retention is insufficient,
restore immutable inputs or rebootstrap. Keep explicit retry and poison queues.

Measure final upload → raw commit → validated revision → verified publication
→ gateway visibility. Start with a two-minute p95 objective for complete small
deliveries on warm infrastructure. No guarantee. Measure attachment completion,
cold starts and time waiting for missing inputs separately. Track Snowpipe,
serverless task, warehouse, SPCS and retained bytes separately. Use a synthetic
canary token and verify it through REST and MCP after every release.

Sandbox gates: duplicate uploads under different names, malformed line, crash
after upload, missing attachment then late completion, delete before late update,
lease expiry during build, crash before and after publication, concurrent
compaction, dropped notification, analyser mismatch and permission revocation.
Deliver a revocation after a newer content revision, complete a pending content
revision after revocation, and replay an older grant. None may disclose the
revoked message in results, counts or snippets.
Require no missing eligible events, partial revisions, duplicate live keys,
resurrections, torn reads or unauthorised results.

[Snowpipe REST](https://docs.snowflake.com/en/user-guide/data-load-snowpipe-rest-overview)
· [Azure notifications](https://docs.snowflake.com/en/user-guide/data-load-snowpipe-auto-azure)
· [Triggered tasks](https://docs.snowflake.com/en/user-guide/tasks-triggered)

## Recovery details

Populate FILE_LEDGER independently of Snowpipe using producer receipts or
periodic stage inventory. Match actual path format in the sandbox. Check
FILE_EXCEPTIONS every five minutes against persisted COPY_HISTORY outcomes.
A missing row in the exception view alone is not proof of success. Mark
reconciled only on positive manifest and raw verification. Never expire raw
rows referenced by pending work. Requeue missed notifications via the chosen
mode and use fresh immutable names for corrected files. Persist receipts
beyond history retention. Check reverse drift for raw files without receipts.

Give compaction an independent lease. Build on a fixed set of delta IDs
offline without holding the publication lock. At swap verify those IDs are
still active and unchanged, preserve all newer overlays and tombstones, then
retry just the short conditional swap on unrelated head changes. Rebuild only
if inputs changed. Alert on increasing delta depth or repeated conflicts.
