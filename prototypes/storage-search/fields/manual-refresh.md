# Operator-run email refresh

This is the preferred plan for the 45M corpus. It supersedes the arrival and
scheduling choices in pipeline.md. No pipe, stream, scheduled task or new Azure
service is required. The workflow below is a proposal, not a deployed admin interface. Keep ingestion off desktop clients.

## Discover and preview

1. Establish a baseline from the existing Snowflake message and chunk tables at
   one consistent snapshot. Seed file receipts only from trustworthy provenance.
   If unavailable, start a fresh ready prefix for new deliveries and reconcile
   ambiguous old paths separately against stable source keys and revisions.
2. Run `LIST @SOURCE_DB.LANDING.MAIL/ready/ PATTERN='.*[.]ndjson([.]gz)?$';`
   with the actual stage and path. List completed immutable deliveries only.
   Require a final completion marker for multipart deliveries or an upstream
   guarantee that the prefix contains only closed batches. Include late files
   regardless of sent date. Periodically inventory all prefixes.
3. Compare canonical stage + relative path against permanent receipts. Show
   new, previously accepted, pending, changed and rejected files and byte totals.
   Freeze explicit paths and fingerprints under a run ID. Quarantine reused
   paths with changed contents. Verify producer hashes when available. Listing
   metadata alone cannot prove content identity. Absence never deletes mail.
   Files arriving after preview belong to the next run.

## Apply the approved run

Use one fenced admin writer. COPY explicit groups of at most 1,000 files into
new empty attempt tables with JSON MULTI_LINE=FALSE and ON_ERROR=ABORT_STATEMENT.
Keep file path, content key and row number. Verify membership, fingerprints,
row totals and completeness across groups before accepting the run. Quarantine
errors, fix under new paths and replan. Never force reload into live tables.

Assemble complete revisions including attachments before deduplication. For each
scoped message key compare authoritative source sequence and payload hash.
Ignore identical retries and older versions, quarantine equal-version conflicts.
Reduce to one winning revision per key. Require a source ordering contract for
edits. A stable key plus hash alone cannot order conflicting revisions.

Commit immutable field rows, revision heads, receipts, run state and durable
index work together. Track PREVIEWED → LOADED → VERIFIED → PUBLISHED. Resume
LOADED work without recopying. A duplicate-only run closes with NO_CHANGES.
Process authoritative deletes and permission changes independently of batch
success. A manual feed cannot enforce a revocation it has yet to receive.

## Publish without stopping searches

Build from a fixed work sequence on a separate warehouse and SPCS job pool.
Export only changed revisions to @INDEX_BUILD. Write new immutable packs under
@INDEX_ACTIVE, including role and domain postings, dates, subject, body,
attachment names and extracted text, phrase positions and routing entries.
Recompute any-participant via role union. Suppress old versions across every
field. Merge by sent time across segments even for historical imports.

One candidate manifest references unchanged packs plus changes, suppression
data, analyzer version and work watermark. Verify hashes, counts, negative
tests for obsolete terms, exact phrases across chunk seams and same-attachment
binding. Warm only small routing pages. Switch the registry row conditionally
on the parent generation and writer fence, recording publication and work
acknowledgment in the same transaction. Require one row updated or roll back.
A stale builder must rebase and revalidate. Never switch fields separately.

Pin a generation per search and signed expiring cursor. Fetch each message by
scoped key and revision. Enforce current access and deletion rules before
counts, results, snippets and opens, failing closed if unavailable. Retain
referenced revisions and packs until reader leases and rollback windows clear.
Rebuild a faulty publication from the last good manifest plus retained work
through the required watermark under a new generation. Keep live denies active.
Compact offline, preserving newer deltas, then use the same publication checks.

## Rehearsal before rollout

- Replay a frozen batch after crashes immediately after corpus commit and
  immediately after pointer commit before client acknowledgment. Resolve by
  run ID and publication history. Require one revision and one publication.
- Race two publishers while paging generation N. Delete A and revoke B.
  Require one winner, no stale disclosures, remaining results matching the
  N reference and document hashes, and no mixed generations. Check expired
  cursors require a restart. Simulate malformed files and missing attachments.
- Replay 300 concurrent users at matched load on 45M emails before, during
  and after small additions, historical backfill and compaction. Measure each
  query class separately. Proposed gate is at most 10% p95 and p99 regression
  against baseline, zero cutover errors or cursor drift. Throttle or pause
  builds on regression. Record credits, bytes rewritten and shard reuse.

References: [LIST](https://docs.snowflake.com/en/sql-reference/sql/list)
and [COPY INTO](https://docs.snowflake.com/en/sql-reference/sql/copy-into-table).
