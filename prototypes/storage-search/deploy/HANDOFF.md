# Email search on Snowflake | Production engineering handoff

**Release decision: sandbox only.** The SQL creates Snowflake objects, stages raw
records and guards a publication transaction. It cannot yet turn a customer's
NDJSON into a searchable ten-field generation. No cloud deployment or live
latency test has been performed. The following contract describes the intended
product and separates it from the supplied implementation.

## Product and decisions

A desktop application for hundreds of investigators connects to a shared
search service over authenticated HTTPS. The same deterministic API serves
direct calls and a local MCP adapter for Claude Code and other clients.
45 million parent emails plus their extracted attachments remain centrally
managed. No desktop downloads a corpus, holds a stage credential or executes
model-generated SQL. No Cortex Search, embeddings, RAG, or resident full index.
Allow bounded per-request memory for decoding and intersection.

Azure supplies the existing inbound external stage. Snowflake tables retain
evidence, revisions and publication state. Internal stages store build exports
and immutable serving packs. Earlier S3 and customer-managed Azure index stores
are alternatives only. Manual discovery replaces Snowpipe and event queues.
A shared Rust service on Snowpark Container Services (SPCS) is the proposed
reader. Its idle compute may dominate monthly cost. Benchmark before reserving
capacity. The local Rust example only demonstrates a subset of retrieval.

## Sandbox sequence

Use an isolated account or reserved names. Run each file individually in
Snowsight with stop-on-error. Never run the entire directory as a migration.
DDL is one-time and commits independently. On partial setup inspect existing
objects and resume from the failed statement. Never replace a live schema.

1. An administrator checks existing names, region support, spending controls
   and privilege inheritance. Run 00_admin with rights to create roles, database
   and warehouse. Select a warehouse for the initial INSERT. Run 01_schema and
   02_access as the trusted object owner. Review every grant. Do not install
   the earlier internal.sql, landing.sql or Azure export kit alongside these.
2. For synthetic data use a restricted trusted test owner with source stage
   USAGE, source database/schema USAGE and warehouse access. Change the two
   stage references in 03_preview. Run LIST first. Compare paths against
   FILE_LEDGER and select only unseen files. Supply explicit relative names
   in FILES. Repeat just COPY for each additional group of up to 1,000.
   Preview freezes raw rows in a session temporary table. An error requires
   discarding that session and restarting the preview.
3. In that session populate expected_files from independently validated
   inventory. Use the exact METADATA$FILENAME, Snowflake FILE_CONTENT_KEY and
   positive row count. A producer SHA-256 is a different identifier. If only
   SHA-256 is available, verify the original immutable bytes and independently
   establish the Snowflake key before acceptance. Never copy the preview into
   the approval table. Run 04_accept only after approval. Missing, extra,
   duplicate or changed files must abort. Check FILE_LEDGER by batch after an
   ambiguous client failure. Raw acceptance is separate from corpus promotion.
4. **Stop here until the mapping and builder exist.** A trusted adapter must
   assemble complete messages, commit immutable field rows and one INDEX_OUTBOX
   item per changed message transactionally. Freeze work after commit. Use
   globally scoped keys and a numeric source sequence separate from textual
   revision labels. A duplicate-only run needs no publication. Add durable run
   state, mapping version, revision heads and policy integration before go-live.
5. An isolated builder reads INDEX_BUILD. A trusted uploader accepts validated
   output under unique names in INDEX_ACTIVE. Restrict write access to that
   uploader. The optional pool template incurs costs when resumed. Supply
   reviewed images, service/job specifications, role bindings, separate query
   compute, authentication and network policy before enabling it. No production
   images or public endpoints are supplied.
6. Publish a manifest at manifests/<sha256>.json under the active stage. Include
   run, parent, policy epoch, analyzer, source watermark, work digest, live
   counts and a packs array of {path,bytes,sha256}. On an isolated read-only
   mount run Python 3.11+ with `python3 verify.py /mount DIGEST`. This checks
   file integrity only. Independently compare frozen work identities and hashes,
   source totals, permissions and golden queries. On success the verifier
   records exactly one VERIFIED row with run_id, parent, policy_epoch, sha,
   work_count and short expiry. Do not issue a receipt from counts alone.
7. In a separate publisher session set SQL variables run and digest to the
   verified strings and run 05_publish. It requires positive pending work and
   a matching unexpired receipt. Keep work and packs immutable through cutover.
   Check PUBLICATIONS before retry. 06_health shows ledger, pending work,
   current pointer, recent history, reader leases and duplicate paths.
   If generation zero is active, return unavailable. Never serve unverified data.

These scripts intentionally leave application roles underprivileged. Replace
owner-run operator steps with audited, narrowly granted procedures before
delegating them. Restrict verifier access to trusted automation. Read-only
stage access exposes all packs to that service. Authorize every user request
in the gateway. Verify [stage volume configuration](https://docs.snowflake.com/en/developer-guide/snowpark-container-services/specification-reference)
and [COPY options](https://docs.snowflake.com/en/sql-reference/sql/copy-into-table)
in the target account.

## Team deliverables and acceptance

| Owner | Required evidence before release |
|---|---|
| Data engineering | Sanitised source examples, historical table DDL, producer inventory, revision and attachment ordering, complete bootstrap reconciliation |
| Search engineering | Binary builder, compactor, source verifier, immutable routing and benchmark against a Lucene oracle |
| Platform | Signed images, private service, read-only stage test, separate compute, secrets handling, cost ceiling and restore rehearsal |
| Security | Tenant mapping, independent policy epoch and live tombstones, retention and legal hold rules, negative access tests |
| Desktop | Interactive preview and confirmation, search forms, REST/MCP parity, pagination and safe rendering |
| Operations | Alerts on pending work age, mismatched counts, policy lag, failed verification, query latency, stage growth and credits |

Expose POST /v1/search, GET /v1/messages/{id}?revision=..., and privileged
preview, accept and status operations. MCP tools search_mail and open_mail
delegate to the same handlers. Derive scope from authenticated identity.
Return generation, ordered hits, revision, matched source, coverage warnings
and opaque cursor. Bind cursor to principal, query hash, generation and expiry.
Cap page size at 50 initially. Reject unsupported modes and exhausted budgets
explicitly. Treat email text and attachments as untrusted data. Require
explicit user authorization for external disclosure. Audit request IDs, timing,
counts and operation status without writing private content to logs.

## Rollout and cost decision

Run the pack test with `python3 -B -m unittest test_verify` in deploy and
the language oracle with `python3 fields/phrase_cases.py` from the package
root. Then test synthetic imports and forced failures in Snowflake, a
stratified million-message pilot, a full shadow build and a limited user
canary. Compare latency to disk-backed Lucene at identical concurrency and
result semantics. Record cold and warm p50/p95/p99, bytes and range reads,
peak memory, throughput, build duration and credits. Price monthly compute
as metered credits times contractual rate. Add storage by average retained
bytes, temporary copies, history, service logs and data transfer. No guaranteed
Lucene parity or measured production cost exists.

The following specifications describe the target state. When they refer to
a run ID before COPY, the sandbox implementation freezes the approved data
at the temporary table preview. The production workflow also needs durable
previews. Earlier alternative designs do not supersede the manual workflow.

## Operator-run email refresh

This is the preferred plan for the 45M corpus. It supersedes the arrival and
scheduling choices in pipeline.md. No pipe, stream, scheduled task or new Azure
service is required. The workflow below is a proposal, not a deployed admin interface. Keep ingestion off desktop clients.

### Discover and preview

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

### Apply the approved run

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

### Publish without stopping searches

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

### Rehearsal before rollout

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

## Ten-field search • Snowflake internal-stage proposal

This is a design for a new index generation. Existing Rust v1 and the Azure
deployment scripts remain unchanged. Do not install the external integration
for this design. One SPCS gateway mount reads @INDEX_ACTIVE. A separate build
job consumes @INDEX_BUILD and writes immutable packs under fresh generation
prefixes. Keep retained generations under their existing paths. Switch a
single committed SQL registry pointer after verification, never via file rename.
Use separate build and read roles. Give desktops service access only.

### Query contract

All supplied filters intersect. An array within a filter means OR. To require
two participants use two participant clauses. Sort by sent UTC descending,
nulls last, then stable global message key ascending. Return 50 distinct visible
messages with matching sources. Bind a cursor to query, generation and identity.
Recheck policy on each page. Reject unsupported operators and excessive workloads
explicitly. A count needs exhaustive evaluation.

* sender means author shown in From. Use validated sent-representing evidence
  when present, otherwise validated sender. Preserve actual submitting agent
  separately. Do not silently substitute an agent for an unresolved author.
* recipient means To only. cc means Cc only. any_participant includes From,
  To and Cc. Exclude Bcc from all public postings, domains, hints, counts
  and previews. A separately authorised extension could include recorded Bcc.
  Never fold raw routing headers into the searchable body.
* Mailboxes support exact SMTP lookup, preserving local part, normalising
  domains to lowercase IDNA ASCII. Display-name tokens are a separate explicit
  mode. Keep unresolved Exchange identities with type and display name. No
  inferred domain or alias expansion. Domain matches exactly across visible
  roles by default. Optional role constraint. A participant plus a domain
  are independent predicates unless placed on the same participant clause.
* date_range uses sent time [from, before) with explicit UTC offsets. Convert
  calendar-day inputs in the user's zone before querying. Exclude unknown
  times when a range is supplied. Never substitute received time silently.
* Subject, body, filename text and attachment content use the [phrase and language plan](../fields/phrases.md). Keep one canonical decoded body without duplicate HTML/plain alternatives.
* attachment_name supports case-folded exact original basename, token terms
  and extension. Never use the generated safe export name as evidence.
  attachment_content searches only extracted text. All attachment predicates
  in one clause bind to the same (message key, revision, attachment key).
  Missing text never eliminates a filename-only match. Expose authorised
  coverage counts for encrypted, failed, unsupported and unprocessed files.

Example REST/MCP argument object

```json
{
  "sender": ["alex@example.org"],
  "recipient": ["lee@example.net"],
  "cc": ["pat@example.org"],
  "any_participant": ["jo@example.net"],
  "domain": {"role":"to","exact":"example.net"},
  "date_range": {"from":"2025-01-01T00:00:00Z","before":"2026-01-01T00:00:00Z"},
  "subject": {"all":["budget"]},
  "body": {"phrase":"please review"},
  "attachment": {"name":{"exact":"FY25.xlsx"},"content":{"phrase":"net revenue"}}
}
```

### Capture and query

One head change stream drives four flat exports from the same immutable
revision. Never join recipients to chunks. For every change save old identities
for suppression and complete new revisions. Any child edit requires a new head
revision. Require independent expected counts, contiguous chunk ordinals,
unique typed sources, no orphan chunks and matching scope before publication.
A changed permission or deletion must deny access before the next rebuild.
The gateway must check the current authorisation policy before counting or
disclosing anything. Stage read rights alone do not provide per-message policy.

Pack lookup keys for addresses and domains with one role byte per message
(From=1, To=2, Cc=4). OR repeated roles for the same identity. Any uses
nonzero membership. Test same-person compound clauses before reducing to IDs.
Use UTC time bounds on segments and binary search within timestamp columns.
Use one global text dictionary with separate offsets for subject, body,
filename and attachment text. Store sparse sorted IDs or dense 8 KiB pages
for 65,536 local email IDs. Scope and segment routing precede reads.
An email-level bitmap is only a candidate filter for attachment queries.
Verify matching attachment IDs even for unquoted terms. Fetch page-aligned
positions only for phrases, resetting at every source boundary. Restore
continuous text across chunks, remove known overlap and reject gaps.
Tokenise duplicate attachment content once, retaining all parent links.

Start with the smallest candidate set, read independent ranges concurrently
and coalesce adjacent pages. Stop only when all unseen sort bounds lose to
the 50th verified hit. Evaluate 8 KiB through 1 MiB reads on the actual mount.
Track read waves, bytes, CPU, peak RSS and full-card latency including policy.
Compare with matching Lucene semantics at 10/50/100 concurrent queries.
Pilot p95 goals are 100 ms for structured and selective text, 200 ms for
attachment phrases. Require ordered result parity and no access leaks.
Test missing terms, common words with no phrase match, same address in To
and Cc, subdomains, delegated mail, dates at DST boundaries, filename-only
encrypted documents, split words, two attachments satisfying separate halves,
duplicate payloads, revocation and updates during pagination.

### Sizing assumptions

Calculator uses decimal GB and TB, 6 bytes per text posting including source
references and 3 per occurrence. Base text includes subject, body and extracted
attachments. Distinct terms per email count a term once across those sources.
Field factor measures the additional distinct (source,term) pairs across
them. Filename costs are separate. Each participant or domain costs 5 bytes
per message, date 8 bytes, each attachment 128 bytes plus 6 name tokens at
9 bytes each. Allow 512 bytes per card, 100 GB for dictionaries, name lookup,
routing and ancillary data, then 25% for layout overhead. Rebuild peak allows
2.2 active copies plus prior copies and temporary export space. Monthly storage includes active plus retained copies only. These assumptions apply to
packed binaries, not the JSON-heavy Rust prototype. No retained history
beyond that allowance, original tables, warehouse, telemetry or billing
overheads are included. Replace rates and sizes using actual contract units.
Sample 1M stratified emails including large attachments. Record bytes by
pack type and source, then scale to measured corpus counts. Upgrade to 45M
only after testing completeness, build credits, memory and latency.

### Council review decisions

The planning case keeps a full previous generation. With 1,500 tokens and
500 distinct terms, 1.25 field factor and 0.6 files per email the estimate is
627 GB active. At 4,500 tokens, 1,100 terms, 1.4 factor and 1.2 files, it is
1,448 GB. Actual attachment volumes are unknown. Measure prior-copy sharing
and average export residence separately. The previous 5 TB envelope allowed
more speculative duplication. It remains a sensitivity case, not a minimum.

The upstream adapter must resolve From and preserve submitting agent provenance
in a restricted source before emitting role rows. Never export raw participant
rows directly. Verify visible row counts against the intended visibility set.
Use the current stage mount implementation. Snowflake documents the Azure
SSE-only constraint under deprecated mount limitations. Test account encryption
compatibility before deployment. See [mounts](https://docs.snowflake.com/en/developer-guide/snowpark-container-services/snowflake-stage-volume)
and [billing](https://docs.snowflake.com/en/developer-guide/snowpark-container-services/accounts-orgs-usage-views).

## Phrase and language plan · proposed analyser v2

Text inside quotes is data, including operators and wildcards. Server-side
analysis applies identically to REST and MCP. Reject empty clauses and
incompatible flags. Return the resolved mode, language, expansions and version.
Never relax a clause on zero hits.

| Body clause | Meaning |
|---|---|
| {"phrase":"terms and conditions"} | Adjacent in order, case-insensitive, punctuation-sensitive, whitespace collapsed |
| {"ordered":{"text":"terms conditions","max_extra_words":1}} | In order, punctuation separates words, one extra word across the whole span |
| {"all":["terms","conditions"]} | Both surface words in any order |
| {"broad":{"text":"approve payments","language":"en","lemma":true}} | All groups, any order, alternatives within each group |

### Standardisation

1. Preserve decoded source text and extraction version. Join only validated,
   contiguous, de-overlapped chunks within one field and source. Never cross
   missing sections, attachments, subject/body boundaries or MIME alternatives.
   Text extraction determines reading order.
2. Quoted phrase applies NFC, full Unicode default case folding, NFC again,
   collapses whitespace runs to one space and trims. Keep marks, symbols,
   punctuation and accents. For each phrase edge that is a word character
   require a word boundary.
3. Group consecutive Unicode letters, marks and numbers for word positions.
   Ordered requires strictly increasing positions, with total gap equal to
   last minus first plus one minus query word count. Default zero. Reject
   wordless ordered queries. Keep stop words, negation and repeated words.
   Punctuation is a separator in ordered mode. Pin Unicode and whitespace
   tables. Enable language-specific segmentation after native-speaker tests.
4. Keep address identities, domain rules, dates, exact basenames and identifiers
   outside linguistic expansion. Preserve original offsets or retokenise from
   safe checkpoints. Case folding may change length.
5. Retain every stop word in the index. Skip common candidate anchors only
   when verified later. An optional broad stop list can suppress explicit
   function words, never negation. Disable for short or all-stop-word queries.
   Report suppressed words.
6. Begin broad search with a versioned English inflection dictionary over
   indexed surface forms. Always include the original. Union alternatives per
   term, then intersect groups. Only expand compatible language sources.
   Disclose surface-only fallback for mixed or uncertain language. Curate
   ambiguous forms. No default stemming, accent stripping, compatibility
   folding or synonyms. Test optional broad variants separately.

### Serving

Reuse positional postings in @INDEX_ACTIVE, anchored on the rarest guaranteed
whole word. Intersect offset-adjusted positions per source. Verify normalised
source spans for quotes including surrounding symbols, even across page edges.
Read compressed blocks starting at 64 KiB with checkpoints every 128 words.
Allow for safe Unicode boundaries, including combining marks and split words.
For punctuation-only phrases without word anchors require a scoped verified
scan or return an explicit unsupported-query error. Apply permissions and
structured filters first. Queue expensive scans or return an explicit budget
error. Never silently truncate candidate sets, counts or expansions.
Revalidate visibility before returning matches, highlights and counts.

Record Unicode, segmentation, language policy, stop list, lemma dictionary
hash, extraction version and analyser ID in the manifest and audit. Refuse
incompatible readers. Tokenisation or position changes require a new generation.
Query-only dictionaries can be released separately with pinned cursors.

### Pilot

1. Freeze phrase_cases.py examples and add mixed scripts, addresses and codes.
   The Python fixture uses an illustrative three-form lexicon only.
2. Implement source checkpoints, highlights, exact and ordered modes, then
   English expansion. Use one schema for MCP and REST.
3. Replay at least 500 queries over 1M stratified messages against exhaustive
   search. Require ordered result and offset parity, zero leaks. Measure p50,
   p95, p99, bytes and credits at 10/50/100 concurrent requests. Include common
   words with rare adjacency, negatives, split words, deleted and hidden files.
   Repeat at 45M before claiming production latency.
4. Retain selective p95 targets of 100 ms subject, 150 ms body and 200 ms
   attachment text. Report common and scan-only searches separately. Add
   high-use adjacent pairs only after measuring. Always verify final matches.

### Sizing supplement to estimate.html

The earlier 627 GB estimate already budgets 67.5B word positions including
stop words. Six bytes per word at 3:1 compression adds 135 GB for a staged
verification copy. Eight bytes per 128 words gives 4.22 GB before source
rounding. Allow 8 GB total for checkpoints and source pointers plus 2 GB
for dictionaries. Total extra 145 GB per generation. With two generations
the planning estimate is 1.545 TB, about A$62/month at A$40/decimal TB.
Exclude optional common-pair indexes, source tables, temporary
storage and compute. Measure against the pilot. The staged copy is optional
if the source can serve equivalent reads fast enough. The original calculator
does not include this supplement.
