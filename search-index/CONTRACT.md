# Mail index contract, version 1

`mail-index` turns a validated Snowflake revision export into immutable index
packs. This file fixes the input, the command line, the query meaning and the
manifest. The byte layout inside a pack is in [FORMAT.md](FORMAT.md).

Upstream owns NDJSON intake, message assembly, choice of From, and quarantine.
The production reader is a separate service. The `query` command here is the
reference reader used to check an index.

## Input export

A directory on local disk with `export.json` and Parquet files. Rows are grouped
into shards. A shard holds whole messages, at most 65,536 of them. Shards may
overlap in time. One message key appears at most once in an export.

```json
{"version":1,"run":"r1","kind":"bootstrap","parent":null,"policy_epoch":1,
 "watermark":120,"work_count":2,
 "shards":[{"head":{"path":"s0/head.parquet","rows":2,"bytes":1,"sha256":"..."},
            "participant":{},"attachment":{},"chunk":{}}]}
```

Each of the four entries has `path`, `rows`, `bytes` and `sha256`. `kind` is
`bootstrap` (parent null) or `delta` (parent is a manifest digest).
`work_count` is the total number of head rows.

Columns are read by name. Strings are UTF-8 BYTE_ARRAY. Integers are INT32 or
INT64. Pages are uncompressed or Snappy. Columns may be OPTIONAL in Parquet. Only those
marked `?` may hold nulls. Extra columns are ignored. A column of another type is an
error, also in an empty table.

| Table | Columns | Order |
|---|---|---|
| head | doc_no, msg_key, rev, source_seq, op, payload_hash, scope_id, sent_us?, subject?, visible_participant_rows, attachment_rows, body_parts | doc_no |
| participant | doc_no, msg_key, rev, ordinal_no, role_name, display_name?, address_type?, smtp_exact?, domain_ascii? | doc_no, ordinal_no |
| attachment | doc_no, msg_key, rev, attachment_key, original_basename?, extraction_state, text_parts | doc_no, attachment_key |
| chunk | doc_no, msg_key, rev, source_kind, attachment_key?, part_no, chunk_text | doc_no, attachment_key with nulls first, part_no |

* `doc_no` runs 0, 1, 2 ... in a shard, in the order sent_us descending, nulls
  last, then msg_key ascending by UTF-8 bytes.
* `op` is `UPSERT` or `DELETE`. A DELETE row has zero child counts.
* `sent_us` is microseconds since the Unix epoch, UTC.
* `role_name` is FROM, TO, CC or, only with `build --include-bcc yes`, BCC. Any other value is an error.
* `smtp_exact` and `domain_ascii` are both null or both set. The domain is
  lowercase ASCII and equals the text after the last `@`.
* `source_kind` is `BODY` (attachment_key null) or `ATTACHMENT`.
* `extraction_state` is INDEXED, ENCRYPTED, FAILED, UNSUPPORTED or PENDING.
  INDEXED has at least one text part. The others have none.
* `part_no` is contiguous from 0. Chunks may split anywhere between code points,
  including inside a word or between a letter and its combining mark.

The builder checks file hashes, sizes, row counts, order, child counts, matching
msg_key and rev on child rows, and every rule above. Any violation fails the whole
build.

## Commands

```text
mail-index build   --input DIR --root DIR [--threads N] [--memory-mb N] [--part-text-mib N] [--attachment-words N] [--include-bcc yes]
mail-index pairs   --root DIR --manifest SHA [--threads N]
mail-index compact --root DIR --manifest SHA --run ID [--small-docs N] [--threads N] [--memory-mb N]
mail-index query   --root DIR --manifest SHA --queries FILE
mail-index list    --root DIR --manifest SHA
```

Defaults: threads = available cores, memory-mb = 2048, small-docs = 32768, part-text-mib = 48 (48 to 512).

Larger parts make a search read less from disk, because it looks into fewer of them. Each build thread
then needs more memory: about 160 MiB for each 48 MiB of part text. The memory limit below holds for the
default. `pairs` publishes a generation with pair packs, which let phrases of frequent words skip parts
([FORMAT.md](FORMAT.md#pair-packs)). Neither changes any result.

Peak resident memory stays under 1.25 x memory-mb + 64 MiB, for memory-mb from
256 up, as long as one message's text is below an eighth of memory-mb. A larger message may fail with a clear
error. It must not be truncated, except by `--attachment-words`.

`--attachment-words N` indexes only the first N words of each attachment's text. There is no limit by
default. Later words cannot be found, and `ordered` and phrases do not match across the cut. Subjects,
bodies and attachment names are never cut. Words are counted in the text as exported, before
normalisation. The text after the cut is still checked but takes no memory. A cut attachment stays
INDEXED and hits do not mark it. The manifest records the limit, and a delta must be built with the same
one as its parent. `compact` and `pairs` keep it. Another limit needs a new bootstrap.

An exploratory synthetic 1M-message worker-scaling run is recorded in
[the build performance note](../docs/operations/search-index-build-scaling.md).
It shows the observed build-time trend and the limits of that measurement; it is
not a production sizing guarantee.

`build`, `compact` and `pairs` print one JSON line on success:
`{"status":"built","manifest":"<sha256>"}` or
`{"status":"no_changes","manifest":"<parent sha256>"}`. With `--attachment-words`, `build` adds
`"attachments_cut":N`, the attachments of applied messages that this run cut.

Failure means a nonzero exit, a message on stderr and no new manifest. Messages on
stderr never include mail content.

## Output root

```text
manifests/<sha256>.json     file name is the digest of its own bytes
packs/<sha256>.pack         file name is the digest of its own bytes
```

Existing files are never changed or removed. A file appears at its final path only
when complete and synced. The manifest is written last. Temporary files live under
`tmp/` and a later run may ignore or clear leftovers of dead runs. Rerunning the
same build gives the same manifest digest, whatever the thread count, after a crash
or with the packs already there.

Manifest keys:

* `version`, `run`, `parent`, `policy_epoch`, `source_watermark`
* `analyzer`: `id`, `unicode`, `lemma_sha256` and anything else that changes results
* `attachment_words`: the limit given to `build`, absent without one
* `work_digest`: SHA-256 over `msg_key NUL rev NUL source_seq NUL op LF` for each
  head row, in msg_key byte order. `compact` keeps the parent's value.
* `counts`: `live_messages`, `suppressed_messages`, `tombstones`, `segments`,
  `attachments` (live attachments per extraction state, all five keys)
* `packs`: every file the generation needs, as `{path, bytes, sha256}` with path
  relative to the root. Optional extra keys per entry are fine.

`deploy/verify.py` in the prototype must accept the result.

`compact` uses its `--run` value and the parent's policy epoch and watermark.

## Revisions

For each head row, compare with what the parent knows about that msg_key, live or
deleted:

| source_seq | Result |
|---|---|
| no record | apply |
| higher | apply. The old revision disappears from every field |
| equal, same rev, op and payload_hash | ignore |
| equal, anything else | fail the build |
| lower | ignore |

An applied DELETE leaves a tombstone with its source_seq, so a late older revision
cannot return. Compaction keeps tombstones. If nothing is applied the result is
`no_changes`. A delta whose watermark or policy epoch is below the parent's, or
whose parent has another analyzer, fails. A repeated msg_key in one export fails.

Untouched packs of the parent are referenced again, not rewritten.

## Compaction

`compact` rewrites segments that hold suppressed messages and, when there are two or
more, segments with fewer than `--small-docs` live messages. Rewritten segments may
merge up to 65,536 messages. All other packs of segments stay referenced as they are.
Afterwards there are no suppressed messages and query results are unchanged. It
needs no source export. With nothing to do it returns `no_changes`.

## Text analysis

`normal(s)`: NFC, full default case folding, NFC, then each run of whitespace becomes
one space, trimmed. A word is a maximal run of code points with general category L, M
or N in the normalised text. Word positions count from 0 in each source. A source is
one subject, one body, one attachment name or one attachment's text. Chunks of a
source are joined before analysis. Nothing matches across sources.

Whitespace is what Python `str.split()` uses. All words are kept, stop words too.
Unicode tables are version 16 or later and the version is recorded.

The index stores word positions in pages that are read only when a query needs them,
and stores normalised text in compressed, checksummed blocks so quoted phrases can be
checked with their punctuation.

## Queries

`--queries` has one JSON object per line. The command writes one JSON line per query,
in order. All given filters must hold.

| Key | Value |
|---|---|
| sender, recipient, cc, bcc, any_participant | list of addresses, any of which matches role FROM, TO, CC, BCC or any of the four |
| domain | `{"exact":"example.net","role":"from"}`, role optional: from, to, cc or bcc |
| not | object of the participant and domain filters above, none of which may hold |
| date_range | `{"from":T,"before":T}`, either optional, RFC 3339 with offset, from inclusive, before exclusive |
| scopes | list of scope_id, any |
| subject, body | text clause |
| attachment | `{"name":{...},"content":text clause}`, at least one, all bound to one attachment |
| anywhere | text clause for the subject, the body, or the name or text of one attachment |
| limit | 1 to 50, default 50 |

Addresses compare exactly, except that the domain part is lowercased. A message with
no sent time never matches a date_range. Digits beyond microseconds count.

A text clause has exactly one of:

* `{"any":[{"phrase":"net revenue"},{"all":["budget"]}]}` - at least one of these clauses, which cannot
  hold another `any`. In `attachment` and `anywhere`, each one must hold in one source as usual.
* `{"phrase":"net revenue"}` - normal(query) occurs in normal(source). When the
  first or last character of the query is a word character, the source has a word
  boundary there.
* `{"ordered":{"text":"net revenue","max_extra_words":1}}` - the words in strictly
  increasing positions with last - first + 1 - count at most max_extra_words (default
  0).
* `{"all":["terms","conditions"]}` - every word of every string is present.
* `{"broad":{"text":"approve payments","language":"en","lemma":true}}` - as `all`,
  but each word may be replaced by any word that shares a line with it in
  [lemma_en.txt](lemma_en.txt).

`attachment.name` takes any of `exact` (case-folded whole basename: NFC, fold, NFC),
`extension` (text after the last dot, folded, only if text precedes the dot) and at
most one text clause key.

Result: `{"hits":[...],"stats":{"reads":N,"bytes":N}}`. Hits are the newest `limit`
live messages, ordered by sent time descending, nulls last, then key ascending:

```json
{"key":"m1","rev":"2","scope":"t1","sent_us":3,"subject":"As exported",
 "from":["jo@example.org"],
 "attachments":[{"key":"a1","name":"FY25.xlsx","state":"INDEXED"}],
 "matched_attachments":["a1"]}
```

`from` lists each FROM participant in ordinal order as smtp_exact, else display_name,
else an empty string. `matched_attachments` lists, in key order, every attachment that satisfies the
attachment clause, and is empty without one. `stats` counts range reads of packs.

`{"not":{"sender":["jo@example.org"]}}` keeps messages without such a FROM address, so also those whose
sender has no SMTP address. Several filters in `not` each exclude messages.

**Bcc is private by default.** An index built with `--include-bcc yes` lets everyone who may search a
scope find out who was blind copied in it, through `bcc`, `any_participant` and `domain`. Hits do not
list Bcc participants. Each delta with BCC rows needs the option too.

An `anywhere` clause must hold as a whole in one source: `all` does not combine a word of the subject with
one of an attachment. Hits of such a query also have `matched_anywhere`, every source in which the clause
holds: subject, body, then attachments in key order, the name before the text. It does not change
`matched_attachments`.

```json
"matched_anywhere":[{"field":"subject"},{"field":"attachment_content","attachment_key":"a1"}]
```

`field` is `subject`, `body`, `attachment_name` or `attachment_content`.

Bad queries give `{"error":{"code":C,"message":"..."}}` and the command goes on.
Codes: `invalid_query` (unknown or repeated key, unknown mode, empty list or clause, no filter, no words
in ordered, all or broad, time without offset, language other than en) and
`unsupported_query` (a phrase with no word in it). Nothing is silently relaxed.

Every byte range read from a pack is checked against a stored checksum. Damage
gives a nonzero exit, never a wrong result. No full pack is loaded to answer a query.

## list

One line per live message in msg_key byte order: `{"key":..,"rev":..,"source_seq":..}`.
It lets a verifier compare the index with the frozen work.
