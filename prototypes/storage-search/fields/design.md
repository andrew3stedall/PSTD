# Ten-field search • Snowflake internal-stage proposal

This is a design for a new index generation. Existing Rust v1 and the Azure
deployment scripts remain unchanged. Do not install the external integration
for this design. One SPCS gateway mount reads @INDEX_ACTIVE. A separate build
job consumes @INDEX_BUILD and writes immutable packs under fresh generation
prefixes. Keep retained generations under their existing paths. Switch a
single committed SQL registry pointer after verification, never via file rename.
Use separate build and read roles. Give desktops service access only.

## Query contract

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
* subject and body each support all tokens or exact token phrase. Use one
  canonical decoded body, excluding duplicate HTML/plain alternatives.
  Normalise Unicode NFC, case-fold then split on non-alphanumeric characters.
  Store original strings separately. No stemming, fuzzy or arbitrary substring
  search in v1.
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

## Capture and query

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

## Sizing assumptions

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

## Council review decisions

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
