# Unreleased

_Last reviewed: 15 December 2026._

## Attachment text can be capped in the search index

`mail-index build --attachment-words N` indexes only the first N words of each attachment, so very large
files cannot exhaust the build's memory. There is no cap by default. Subjects, bodies and attachment names
are never cut. The manifest records the cap, a delta must use its parent's, and the build prints how many
attachments it cut. See [the contract](../../search-index/CONTRACT.md#commands).

## Body representations say what is stored and what is derived (#607)

`data/body_representations.jsonl` gives each message a text, HTML and RTF row:
`SOURCE_BODY_PRESENT` when the PST stores it, `DERIVED_REPRESENTATION_AVAILABLE`
when PSTD computed it from a stored body (text from HTML or RTF, or the HTML an RTF
body encapsulates), or `SOURCE_BODY_MISS` with a reason. A derived body is written
under `bodies/derived/` with its input body's key and hash and the transformation
used. Derived bodies never replace source bodies, and EML, mbox and MSG output is
unchanged. Nothing is derived from encrypted bodies, invalid RTF, HTML whose
charset is unknown, or RTF text in a font PSTD cannot decode. Text from Outlook's own
RTF bodies matches the plain text Outlook stored beside them on the upstream
fixtures.

## Compressed RTF bodies from Outlook decode (#607)

PSTD checked a compressed RTF body with the wrong CRC variant, so every body Outlook
compressed was reported as `rtf_invalid_header_crc_size_or_budget`. It now uses the
[MS-OXRTFCP] checksum: `email_content.jsonl` has the decoded RTF, `special_items.jsonl`
and `mime_parts.jsonl` mark the RTF part available, `pstd-rtf` writes the decoded RTF,
and `pstd-eml` marks its RTF attachment available. The existing recovery of HTML from
`\fromhtml1` RTF now also applies to compressed bodies, so a message with such a body and
no HTML body gains a derived `text/html` part. A compressed body must end with its end
marker at exactly its raw size, and may only copy from dictionary slots already
written. HTML is recovered only when the RTF starts `{\rtf1`, `\fromhtml1` is one of the first ten
tokens of its header and no other `\fromhtml` or `\fromtext` is, and nothing follows the document's group.
`\binN` data is never read as markup, `\htmlrtf0` ends RTF-only content, and an
`\htmltag` inside a font table or other non-HTML destination stays hidden. Escaped bytes
are read as Windows-1252 only, so a document without an explicit `\ansicpg1252`, or with
another code page (`\ansicpg`, `\mac`, `\pc` or `\pca`), recovers nothing. Outside an
HTML tag, text is in the current font's code page, so only fonts that cannot show
anything else are accepted. Every font defined directly in the document's font table
(in an entry, not a group within one) must be
ANSI (no `\fcharset` or `\fcharset0`, and no `\cpg` or `\cpg1252`, given once) or a
Symbol font (`\fcharset2`). The current font (`\fN`, `\plain`) is tracked per group,
and text shown in a Symbol or undefined font recovers nothing; whether formatting in
`\htmlrtf` content applies is not settled, so text is checked in its font under
both readings. Every other font that can apply to text (the default and associated
default fonts, `\afN`, style and style-sheet default fonts) must be ANSI. Default fonts
and code pages are read from the header only: a second `\fromhtml1`, a `\deff`,
`\adeff`, `\ansi`, `\ansicpg`, `\mac`, `\pc` or `\pca` after it, or a
`\defchp` or `\cchs`, recovers nothing, and so does a font table or style sheet
written `{\*`, in a group, in a tag or inside another destination, or any destination
word after the start of its group. An omitted default is font 0 if the
table defines it; a table without the default fonts recovers nothing. Outlook's Symbol font, used only in `\htmlrtf` content, does not
count. Inside a tag, escapes use the header's code page, `\_` is a soft hyphen, and
control words other than those [MS-OXRTFEX] 2.1.3.1.4.2 lists (such as `\htmlrtf`,
`\line` or `\cpg`) are ignored, though `\upr` and non-HTML destinations still hide their
text. A `\uN` or `\upr` Unicode character, which is not decoded
yet, or an unknown control symbol also recovers nothing; index and table-of-contents
entries (`\xe`, `\tc`) are not text; special characters such as `\~`, `\emdash` and
`\lquote` are decoded. A bare `\htmltag` outside a `{\*\htmltag` group, or a `\*` not at
the start of a group, is malformed. A malformed control escape makes RTF invalid. Uncompressed RTF is accepted with either raw size and
any CRC, as [MS-OXRTFCP] says readers ignore it. An escaped brace or `\binN` data in RTF
no longer counts as a group. The stored body bytes in `bodies/` are unchanged.


## Addresses say how they were resolved (#606)

`pstd extract` now resolves each recipient's and each message identity's SMTP
address from evidence in the PST only: a stored SMTP property, a native address
whose type is `SMTP`, or a one-off EntryID. Recipient rows keep the stored native
address and type, so an Exchange recipient keeps its X.500 address in
`raw_address` beside `smtp_address`; before, the SMTP address replaced it.
Recipients gain `resolution_evidence`, and `resolution_status` uses the new
classifications (`smtp_stored_directly`, `smtp_derived_from_entryid`,
`native_exchange_address_only`, `native_address_only`,
`external_directory_enrichment_required`, `unresolved`). Messages gain
`<role>_smtp_address`, `<role>_address_resolution` and `<role>_address_evidence`
for the sender, sent-representing, received-by and received-representing
identities. EML and mbox `From` use the resolved SMTP sender, so an Exchange
sender is no longer written as an X.500 DN when the PST stores its SMTP address.
When only an EntryID names an identity's native address, the record keeps it, unless
a stored address type contradicts it. MAPI's `Unknown` SMTP placeholder is not an
address.

## Contacts carry their own names, phones, addresses and e-mail slots (#608)

`contacts.jsonl` now fills each contact's names, organisation, phones, home and
business addresses, e-mail slots 1 to 3, file-as name, IM address, web page,
birthday and categories from its own properties, and a distribution list's name and
member count, with `field_sources` naming each property. Named properties are read
through the PST's own Name-to-ID map; a field not stored stays null. The vCard
profile writes them. Distribution-list members are not yet decoded.

## Appointments carry their times, recurrence and reminders (#605)

`calendars.jsonl` now fills appointment start and end times (UTC), all-day,
location, time zone, busy status, reminder minutes and GlobalObjectIds from each
appointment's named properties. A recurring series gets an RRULE, cancelled
occurrence dates and moved occurrences, converted to UTC with the appointment's
time zone. `field_sources` says whether each field was read from a property or
derived, and from which. The iCalendar profile writes them, with one `VEVENT` per
moved occurrence and a `VALARM`; a moved occurrence keeps the series' busy status,
all-day flag and reminder unless it overrides them. Outlook's "default" reminder
delta is 15 minutes. A clean GlobalObjectId is the UID only when it is well formed. A
malformed recurrence keeps its raw bytes and an explicit status. A series' start,
end, cancelled dates and moved instances are written in its own local wall time,
so one inside a daylight-saving gap matches the rule. A time zone that changes at
23:59:59.999 gets no rule and says so. A series gets no rule when its period or
`FirstDateTime` disagrees with [MS-OXOCAL], a deleted date is not one the rule
generates, or a moved occurrence ends before it starts in UTC; one whose first
occurrence was deleted is noted and written as no event. A series that ends before it
starts in UTC gets no rule. An event has a `DTEND` only when it ends after its start,
and one without a start has no reminder. `calendar-profile-status.json` now counts
events and each recurrence status instead of a fixed recurrence status.

## Every recipient and attachment table cell is kept (#603)

`pstd extract` now records each top-level message's recipient and attachment tables in
`data/evidence.jsonl`. A `table_context` row gives the table's row, column and cell
counts, or says why the table could not be read. A `table_cell` row is written for
every set cell, decoded by its column's type, including columns PSTD does not use for
`recipients.jsonl` or `attachments.jsonl`. Cells the table marks as not set get no
row, and cells whose reference cannot be resolved say so. Recipient and attachment
records are unchanged, except that a table is no longer read when it repeats a column
tag, its cell existence bitmap overlaps the row id, a row does not carry the row id its
index entry gives, or another column is stored over the row id and a row-matrix block
other than the last is not full, a block holds more than a block's bytes, or a row is
larger than any block.

## Deleted Items from the store, and reconciled folder counts (#604)

Deleted Items is now the folder the message store names as its wastebasket, checked
against the store's own UID, instead of a folder name, so localized names such as
`Éléments supprimés` are found. That folder has `folder_role: "deleted_items"`, and
its subtree and normal messages in it have `visibility: "deleted"` in `items.jsonl`.
Unless `--include-deleted` is set they route as `filtered_deleted` and named output
profiles such as EML and mbox no longer write them, matching readpst without `-D`
for English mailboxes; canonical records are unchanged.
Folders now report `item_count_unread`, `item_count_associated`, `has_subfolders` and
a decoded `child_folder_count`, and `item_routing_counts.jsonl` adds
`associated_item_count`, `deleted_item_count` and a `count_status` that compares
decoded items with each folder's own counts.

## Search for one thing or another, leave out senders, and find Bcc participants

A text clause can be `{"any":[...]}`, so a subject can hold one phrase or another. `not` leaves out messages by
sender, recipient or domain. With `mail-index build --include-bcc yes`, `bcc`, `any_participant` and `domain` also
find Bcc participants; without it BCC rows are still refused. Existing indexes need no rebuild for `any` and
`not`. See [the contract](../../search-index/CONTRACT.md#queries).

## Find every match of a search

`POST /v1/lists` counts every match exactly and saves the list, up to 100,000 matches. It can be read page by page
for 30 days or exported as CSV. Each time, messages are read again under the current access policy. Over 45M
messages, lists for five combined filters took under 0.9 s, and a common word alone up to 25 s
([results](../operations/search-index-45m-find-all.md)). See
[every match](../../search-index/api/README.md#every-match).

A list that takes over 3 seconds moves to a queue of its own, so searches with millions of matches no longer hold up
other lists. With a list asked for every 2 seconds on 45M messages, the median wait fell from 20.6 s to 1.3 s.

On [ten Snowflake setups](../operations/search-index-45m-full-searches.md), lists for five combined filters took under
0.9 s with 30,000 IOPS or more, one at a time. For 50 people who each make up to 30 lists an hour, HIGHMEM_X64_S
with 30,000 IOPS had a median of 0.14 s.

## Nodes and volumes compared for combined searches of 45M messages

Nine more setups ran the combined searches. HIGHMEM_X64_S with a 30,000 IOPS volume serves 10 searches/s for about
$429 a month in business hours. Only the index in memory, about $784, serves 25/s and 50/s. See
[the comparison](../operations/search-index-45m-combined.md#other-nodes-and-volumes).

## Combined searches of 45M messages are too slow on the chosen node

With five filters combined, 9 of 49 searches took over a second even at 1/s, and about 5 to 6 a second is the
most the node completes. See [the results](../operations/search-index-45m-combined.md).

## One search over emails and their attachments

The `anywhere` filter matches a text clause in the subject, the body, or the name or text of any attachment.
Each email is returned once with every place that matched, through `mail-index query`, REST and MCP. Existing
indexes need no rebuild. See [the contract](../../search-index/CONTRACT.md#queries).

## Search index design chosen

The 45M search index is served from disk with large parts and pair packs, on a 3 vCPU node. See
[ADR-0004](../decisions/ADR-0004-search-index-from-disk.md).

## Storage-only search of 45M messages at 50 searches a second (#722)

`mail-index build --part-text-mib N` makes larger index parts, `mail-index pairs` adds pair packs that rule out up to 64
parts at once for a phrase, and `serve --preload-mib` now loads the small `PairRows` sections first. All are optional,
and indexes built without them are unchanged. With larger parts and pair packs, a CPU_X64_S node with a 10,000 IOPS
volume and no preload answered every search within 0.87 s. `build` with a parent and `compact` leave pair packs out, so
run `pairs` again after them. See
[storage only with fewer reads](../operations/search-index-45m-disk.md#storage-only-with-fewer-reads-722).

## A plan for fewer disk reads per search (#720)

Parts of 40,000 messages instead of 5,000 cut the estimated reads of a search over 45M messages from about
2,000 to 540, with the same hits in a 1M test. [The plan](../operations/search-index-fewer-reads-plan.md) starts with
changes that keep the index format.

## Storage-only search of 45M messages is limited by disk reads (#716)

On CPU_X64_S (3 vCPU, 13 GiB) with a 30,000 IOPS volume and no preload, every search finished within one
second up to 5/s. At 25/s, 280 of 1,501 took longer, because a search makes about 1,300 reads. See
[storage only with more CPU](../operations/search-index-45m-disk.md#storage-only-with-more-cpu-716).

## The cheapest Snowflake node is too small for 45M messages (#707)

CPU_X64_XS (1 vCPU, 6 GiB), with the 45M-message index read from disk without a preload, had
searches over one second even at 1/s, and could not keep up at 25/s. With a 30,000 IOPS volume it costs
the same as HIGHMEM_X64_S with 10,000 IOPS, which kept every search within 0.51 s at 50/s. See
[the cheapest node](../operations/search-index-45m-disk.md#the-cheapest-node-storage-only-707).

## The search gateway answers requests in parallel (#704)

`search-index/api/server.py` answers up to 128 requests at once instead of one, so a slow search no
longer delays the others. Its default request budget is 100 a second, up from 30.
At 50 searches a second over a 15M-message index on local disk, every search finished within
0.5 s. The old gateway took over one second for a third of them.

## 45M messages searched from disk on small nodes (#702)

`mail-index serve` now reads far less from disk. It stops the kernel from reading ahead, keeps the
parts of indexes with more than 8,192 parts open, and with `--preload-mib N` loads the busiest
sections before it accepts searches. On a Snowflake node with 6 vCPU and 58 GiB, a 45M-message
index (208 GB) on a block volume went from most searches over one second at 50 searches/s to all
within 0.41 s. See [search service load](../operations/search-service-load.md#less-to-read-from-disk-702).

The recommended node costs about $309 to $439 a month in business hours, against $782 for one that holds
the index in memory. See [45M messages from disk](../operations/search-index-45m-disk.md).

## 45M messages searched on one Snowflake node

One 240 GiB node on Snowpark Container Services answered all 18,078 test searches over a
45M-message index correctly and within 0.81 s, at 50 to 200 requests/s. `mail-index serve` gained
`--read-budget-mib` (default 128, as before), because some phrase searches need up to 260 MiB at this
size and were refused. Starting from suspended takes about 4.5 minutes. See
[45M messages on one node](../operations/search-index-45m-spcs.md).

## Searches read the index from disk in parallel (#700, #701)

`mail-index serve` searches coming index parts on up to 32 extra threads while reads wait for
storage. With a 15M-message index over four times larger than memory, cold p99 for one client fell
from 1,314 to 106 ms, and 50 searches/s from a simulated network disk finished within one second
after a short warm-up, but for one of 1,984. Results, read counts and warm speed do not change.
`--read-ahead` sets the number of threads and `--read-budget-mib` the index bytes one search may
read. See [search service load](../operations/search-service-load.md#searching-from-disk-with-read-ahead-700-701).

## Block volume settings measured, and a plan to split the search index

On Snowpark Container Services, raising a 20 GiB block volume from the default 3,000 to 10,000
IOPS gave 3.9 times the cold search throughput at 16 clients. It did not change single-client
or warm queries. Raising throughput cut the 4.6 GB index copy from 35 s to 12 s. See
[block volume settings](../operations/search-index-spcs-speed.md#block-volume-settings).
[A proposed plan](../operations/search-index-split-plan.md) covers serving one index from
several services. In a local check, three merged splits returned the same hits as one index
for all 380 test queries.

## Search measured on Snowpark Container Services

The 1M-message index stored in a Snowflake stage has been served by `mail-index` on Snowpark
Container Services. Reading packs straight from the stage mount is too slow, at about 36 ms per
uncached page, so the new `search-index/tests/spcs/hydrate.py` copies and verifies a generation
onto a block volume or local disk at start (35 s for 4.6 GB). Served that way over the SPCS
network, the 380-query mix answers at 5 ms p50 and 21 ms p95 with one warm client and reaches
about 440 requests/s. See [search speed on Snowpark Container Services](../operations/search-index-spcs-speed.md).

## The search-index export runs in Snowflake

`search-index/export.sql` has been run against a Snowflake account for the first time. Its
1M-message export builds an index that matches a local build of the same corpus in listing
and in all 380 seeded query results. Snowflake 10.44 wrote `NUMBER` columns as Parquet
decimals that the builder rejects, so the export now casts each integer through its range
type to `BIGINT`. A plain `INT` cast would have wrapped values silently. A delta of 60,000
edits, deletes and new mail, half of it undated, exported from the same tables also builds
the same index as the local delta. `gen_corpus delta` takes an optional count of undated new
messages. See
[search index export from Snowflake](../operations/search-index-snowflake-export.md).

## Named properties keep their identity across PSTs (#602)

Named properties use IDs from `0x8000` up that each PST assigns differently. `pstd
extract` now reads each PST's Name-to-ID map. Property rows in that range in
`data/evidence.jsonl` carry `named_property`: the property-set GUID with its numeric
LID or string name, or a status saying why the ID could not be translated.
Well-known identities also get their Microsoft name in `property_name`, such as
`PidLidReminderSet`. A new `name_to_id_map` evidence row says how the map was read.
In the library, `NameToIdMap::local_tag` gives the local tag of a named property in a
PST.

## Every MAPI property is decoded by its type (#601)

`pstd extract` property rows in `data/evidence.jsonl` now carry `property_id`,
`property_type` (the [MS-OXCDATA] type name, such as `PtypMultipleString`), a typed
`decoded_value` and a `decode_status`. The type comes from the property tag, not from
PSTD's list of known properties, so properties PSTD has no name for (`property_name`
is absent) are decoded too. All scalar and multi-valued MAPI types are covered.
String8 values use the message's code page strictly: only that code page's own
byte-order mark is removed, and another encoding's mark stays data. Binary values are given by size; the
existing `raw_bytes_hex` stays the exact source. A value that cannot be decoded keeps
its raw bytes and says why; string and multi-valued values over 64 KiB are not decoded into
the row. Every [MS-OXCDATA] type now counts as plausible in the `tag_shape` property
context status. Existing fields are unchanged. In the library, `EvidenceRecord` no
longer implements `Eq` and has new optional fields, so struct literals need
`..Default::default()`.

## Incomplete runs warn and invalid input fails (#660)

When some pages of a PST's node or block index are damaged, `pstd export-files` and
`pstd extract` still write what can be read, but now print a warning and list it
under `warnings` in `run_summary.json`. `pstd batch` reports the file as
`partial_success`. Pages are checked by structure and, in Unicode files, by their
stored checksum. Undamaged files have no `warnings` field and unchanged output.

`pstd extract` now exits with code 1 when nothing can be read from the input: the file
is missing, is not a PST, or uses an unsupported format or encryption. It used to
report `metadata_unavailable` and exit with code 0. `--continue-on-error` is still
accepted by `extract` but has no effect. `pstd batch` reports such a file as failed,
exits with code 1 and continues with the next file. In the library, `ExtractConfig`
no longer has `continue_on_error`, and `fallback_metadata` was removed.

## Damaged and incomplete files stop with an error (#656)

`pstd export-files` and `pstd extract` now exit with an error when the node or block
index of a PST cannot be read, or when the file ends before it. They used to report
a finished run without any messages. `extract` stops even with
`--continue-on-error`, because nothing else in the file can be found. `pstd batch`
reports such a file as failed, exits with code 1 and continues with the next file.

`pstd batch` with one worker also stopped after any failed file although
`--continue-on-error` is the default. It now continues, as it already did with more
workers.

An index that is only partly damaged is still used for what can be read. See #660.

## Less CPU work in extraction (#654)

`pstd export-files` uses 54–56% fewer instructions and 22–43% less memory. The
16,000-message benchmark mailboxes export in about 0.5 s instead of 0.9 s on
tmpfs, and in 0.9–1.1 s instead of 1.1–1.3 s on Btrfs, where creating the files
is now the limit. Output bytes, paths and order are unchanged. See
[the export guide](../operations/direct-export.md).

## EML files written while decoding (#652)

`pstd export-files` writes EML files while later messages are still being
decoded, and counts attachment-table diagnostics in one pass. On a Btrfs
destination the 16,000-message benchmark mailboxes export in about 1.3–1.4 s
instead of 2.1–2.6 s, using about 40 MB more peak memory. Output bytes, paths and
order are unchanged. See [the export guide](../operations/direct-export.md).

## Optional packed emails (#658)

Added opt-in `--pack-emails` to `pstd export-files`. It writes all emails into one
standard `eml.tar` instead of one file each, and their positions into
`eml_index.ndjson`, so one email can be read without unpacking. Unpacking gives
the same files as a normal export, and the bytes do not depend on the number of
workers. On a Btrfs destination the 16,000-message benchmark mailboxes export in
about 0.6 s instead of 1.0 s. On tmpfs the time is unchanged. See
[the export guide](../operations/direct-export.md).

## Shared external attachments (#650)

Added opt-in `--deduplicate-attachments` to `pstd export-files`. Identical
verified attachment payloads are written once per export under
`attachments/sha256/<sha256>` while preserving per-message `attachment_key`,
logical `archive_path`, and `filename_original` in `attachments.jsonl`.
Byte-identical attachments are found by comparison during decoding, share one
allocation, and are hashed once. Unique files are written in parallel, block
checksums use `crc32fast`, and `email_content.ndjson` is formatted in bounded
parallel batches. Output bytes are unchanged. The library type of
`AttachmentPayload::bytes` is now the immutable `PayloadBytes` instead of
`Vec<u8>`.
`retrieve_attachment_by_id` resolves `materialized_path` and verifies size and
SHA-256 on read. `run_summary.json` reports `deduplicate_attachments`,
`attachment_files_reused`, and `attachment_bytes_saved`. See
[the export guide](../operations/direct-export.md).

## Direct file export (#648)

Added `pstd export-files --input mailbox.pst --output exported`. The command
writes NDJSON, standalone EML without attached payloads, and external files
with stable IDs. It skips TAR generation and preserves the existing
`extract` and `batch` interfaces. See [the export guide](../operations/direct-export.md).

## Mailbox rendering (#646)

Large EML and MSG exports reuse message and payload lookups. Unfiltered
exports borrow canonical records, and embedded EML no longer copies child
attachment bytes before encoding. CLI options and file formats are unchanged.
See the [benchmark method and limits](../operations/mailbox-performance.md).

## Recent changes and impact summary (September–November 2026)

| Slice / PRs | Summary | Impact |
|---|---|---|
| Agent skills & instructions (#640, #641, #644) | Vendored 27 `mattpocock/skills` skills under `.agents/skills/` (symlinked to `.claude/skills/`), added `docs/agents/` conventions, and added `CLAUDE.md` pointing to `AGENTS.md`. | **Developer/agent workflow:** Standardises issue tracking, triage labels, domain docs, and skill precedence; no parser or extraction output change. |
| ROBUST-08 (#643 / #638) | Updated `tools/ansi_fixture.rs` and validators to emit leaf BIDs, MS-PST heap-on-node Property Contexts, and recipient table at subnode `0x692` with MSB-first bitmap; Stage B uses ANSI-width SLBLOCK. | **ANSI test validity & coverage:** Stage B again reads its `to` recipient from the recipient table under spec-valid layout; Stage C intentionally keeps Unicode-width SLBLOCK until #642 adds ANSI-width SLBLOCK attachment discovery. |
| ROBUST-07 (#637 / #633) | Added `src/pst/pc_tree.rs` to read XBLOCK/XXBLOCK data-tree Property Contexts by structure and removed legacy evidence-selected recipient fallback. | **Extraction fidelity & fail-closed accuracy:** Recovers subjects/senders for two Tika data-tree messages, resolves Hong-Thai Nguyen as SMTP (all 9 Tika recipients are now SMTP), and recovers 3 text + 1 RTF bodies in `tika-various-body-types.pst`. Messages without a heap Property Context emit no guessed recipients; unreadable data-tree PCs report `data_tree_property_context_unreadable`. |
| ROBUST-03 (#636 / #624) | Verified 16-byte block trailer data size and CRC on every Unicode payload block before use. | **Data integrity & corruption containment:** Withholds corrupted blocks (`block_checksum_mismatch` / `block_trailer_size_mismatch`) while preserving intact sibling items and continuing extraction; closes #624 synthetic-test exclusion. |
| ROBUST-04 (#635 / #625) | Reconciled each message's attachment table against emitted attachment records. | **Completeness & non-silent failure:** Uncovered attachment-table rows emit metadata-only records with `attachment_table_row_without_readable_attachment` instead of silently disappearing; closes #625 synthetic-test exclusion. |
| ROBUST-05 (#634 / #626) | Parsed `nidParent` into `NbtEntry` and rebuilt nested `folder_path` and `parent_folder_key` from NBT parents. | **Folder hierarchy fidelity (path change):** Eliminates same-name folder collisions (e.g., `/Début du fichier de données Outlook/Éléments supprimés`, `/…/Archive/2023`); unknown/cyclic parents stay flat. Closes #626 synthetic-test exclusion. |
| ROBUST-02 (#632 / #623) | Added general Table Context reader (`src/pst/tc_reader.rs`) for multi-block heaps, multi-level row-index BTHs, subnode/heap row matrices, column-tag lookup, and MSB-first existence bitmaps. | **Scale & recipient fidelity:** Enables 300-recipient messages and 1,200-message folder membership; promotes two Tika `lfcnassif@gmail.com` recipients to authoritative SMTP. Closes #623 and #629 synthetic-test exclusions. |
| ROBUST-01 (#630, #631 / #622) | Resolved variable-size Property Context values through owning subnodes and direct/XBLOCK loader (`src/pst/property_source.rs`); handled HNID zero as empty and isolated unrelated empty siblings. | **Body/attachment fidelity:** Recovers large subnode-backed text bodies and zero-byte attachments without leaking locator bytes; Tika body payloads change from 6 files / 271 bytes to 4 valid files / 816 bytes with unchanged DOCX/EML hashes. |
| FIXTURE-01 (#628) | Added dependency-free deterministic Unicode PST generator (`tools/synthetic_pst.rs`) and manifest verification test suite (`tests/synthetic_pst.rs`). | **Test coverage:** Exercises 72- and 1,200-message mailboxes, nested folders, edge-case mail, and deliberate corruption; uncovered #622–#627 and #629. No extraction behaviour change itself. |
| PERF-03 (#620) | Single-pass status-marker summation, O(1) MAPI property lookup, 256 KiB buffered TAR writes, table-based hex encoder (dropping `hex` crate), and `sha2` 0.11 hardware SHA-256. | **CPU performance & dependencies:** Cuts fixture extraction user CPU time nearly in half (18.2 ms → 10.0 ms on Tika, 14.2 ms → 8.4 ms on java-libpst); archives byte-identical apart from timing/IDs. |
| SCALE-01 (#617 / #616) | Lifted 1,000-item candidate caps to 100,000 and B-tree page limit from 1,024 to 262,144; prioritised truncation warnings; fixed embedded-child budget; indexed per-message scans. | **Large-mailbox completeness (status metadata change):** Stops silent truncation at ~20k blocks / 1,000 items and prevents valid embedded messages failing above 4,096 mailbox messages. Index status strings now report `max_pages=262144`. |
| PERF-02 (#615 / #614) | Lazily built O(1) NBT/BBT lookup indexes, positional single-syscall reads, single crypt-method header read, and LTO/stripped release profile. | **Lookup speed & binary footprint:** ~440× faster 100k-entry index resolution and release binary shrunk from 4.03 MB to 2.69 MB (aarch64 Linux); extraction output byte-identical apart from timing. |
| Agent workflow (#612, #613) | Added checkpoint-first continuation fast path and Luna subagent model-routing guidance. | **Developer/agent workflow:** Reduces context reloading across multi-turn work and routes bounded leaf delegations to cheaper models; no parser or extraction change. |
| CI-01 (#598 / #597) | Removed obsolete malformed Vertical-37 temporary patch workflow. | **CI reliability:** Eliminated spurious YAML validation failures on every `main` push; no parser or extraction change. |
| PERF-01 (#596 / #595) | Borrowed ownership/ID indexes, one-record-at-a-time content serialization, streaming manifest lookup, and fail-closed duplicate-ID / body-key collision checks. | **Output scaling & correctness:** 47.09× faster 16k-message content output and 32.95× faster attachment text joins with byte-identical valid hashes; rejects ambiguous attachment IDs before disk writes. |

## Agent workflow and engineering skills (#612, #613, #640, #641, #644)

- Added the branch-local active implementation checkpoint (`docs/operations/active-implementation-checkpoint.md`) and continuation fast path across `AGENTS.md`, skills, PR templates, and developer/onboarding docs (#612).
- Added subagent model-routing policy preferring Luna for bounded low-complexity leaf tasks (#613).
- Vendored 27 engineering and productivity skills from `mattpocock/skills` into `.agents/skills/` (pinned in `skills-lock.json`, symlinked into `.claude/skills/` for Claude Code), configured repository issue-tracker, triage-label, and domain-doc conventions under `docs/agents/`, and added root `CLAUDE.md` deferring to `AGENTS.md` (#640, #641, #644).
- **Impact:** Improves multi-turn resumption, delegation cost efficiency, and skill discovery for coding agents; no runtime, CLI, parser, or extraction contract changes.

## CI maintenance (#598)

- Remove the obsolete Vertical-37 temporary patch workflow. Its unindented embedded
  Rust made the YAML invalid and caused every main push to report a spurious failure
  before the retired branch filter could apply. The production membership parser
  and normal validation workflows remain intact.
- **Impact:** Restores clean workflow YAML validation on `main` pushes with no parser or extraction change.

## Extraction coverage at scale — SCALE-01

- Extract up to `InputLimits::max_candidate_items` (100,000) message and folder
  candidates instead of silently stopping at the first 1,000 of each.
- Raise the default NBT/BBT traversal limit from 1,024 to 262,144 pages. The old limit
  indexed only about 20,000 blocks and dropped the remainder of larger PST files.
- Report `message_candidate_limit_reached`, `folder_candidate_limit_reached` and
  `btree_page_limit_reached` as warning diagnostics, placed ahead of other diagnostics
  so the diagnostic budget cannot omit them. Index status strings now report
  `max_pages=262144`.
- `page_limit_reached` on the NBT/BBT indexes is set only when an unvisited page is
  still queued, so a tree with exactly the page limit is not reported as truncated.
- Count embedded child messages, not all mailbox messages, against the 4,096 embedded
  node budget. Mailboxes with more than 4,096 messages no longer have valid embedded
  messages rejected as `node_budget_exceeded`.
- Bound the item inventory to ten envelopes per decodable candidate and report
  `item_inventory_limit_reached` when source entries are left without an envelope.
- Replace per-message scans with one-pass indexes in MIME part and special-item
  output, body/attachment payload evidence, subnode reference lookup, folder path
  collision detection and message-table entry lookup. Remaining super-linear paths
  are tracked in issue #618.
- **Impact:** Removes silent 1,000-item and 1,024-page (~20,000-block) truncation ceilings on larger PSTs, prevents valid embedded messages from being rejected in mailboxes with >4,096 messages, and guarantees truncation warnings are not dropped by the diagnostic budget. Index status strings change to `max_pages=262144`.

## Synthetic PST generator — FIXTURE-01

- Add `tools/synthetic_pst.rs`, a dependency-free deterministic emitter for Unicode
  PST files of configurable size, with Drafts, Deleted Items, nested and non-ASCII folders,
  edge-case messages, and deliberately damaged attachments and messages. It writes a
  manifest of what a reader must recover. See
  `docs/fixtures/synthetic-pst-generation.md`.
- Add `tests/synthetic_pst.rs`, which extracts a generated mailbox and compares the
  result with the manifest.
- libpff and readpst open the generated files and export their folders, bodies and
  intact attachments; this was checked by hand and is not yet a CI job.
- First use exposed reader gaps recorded as issues #622 to #627 and #629. No
  extraction behaviour changes in this entry.
- **Impact:** Establishes an independent, deterministic large-mailbox and fault-injection regression harness that drove ROBUST-01 through ROBUST-05; all manifest exclusions (#622–#626, #629) are now resolved and active in `tests/synthetic_pst.rs`.

## CPU hot spots — PERF-03

- Sum status-string counters in one pass per status string
  (`src/pst/status_marker.rs`) instead of one substring search per counter. A sampling
  profile attributed about 28% of extraction CPU time to these scans. The values are
  unchanged: first `key:` marker, otherwise first `key=`, matched as a substring.
- Resolve MAPI property definitions through a first-definition-wins map instead of
  scanning the selected-property table for every property and table column.
- Write archive shards through a 256 KiB buffer instead of issuing separate writes
  for each entry's header, data and padding.
- Encode hexadecimal with a lookup table (`src/hexenc.rs`) and drop the `hex`
  dependency.
- Move to `sha2` 0.11, which uses the CPU's SHA-256 instructions on aarch64 as well
  as x86-64.
- User CPU time per fixture extraction fell from about 18.2 ms to 10.0 ms
  (`tika-testPST.pst`) and 14.2 ms to 8.4 ms (`java-libpst-dist-list.pst`) on the
  development sandbox, process start-up included. Archives are byte-identical apart
  from run ids, timestamps and duration.
- **Impact:** Cuts extraction CPU time nearly in half, removes the external `hex` dependency, and enables hardware SHA-256 on aarch64 and x86-64 without altering extracted records.

## Performance and footprint — PERF-02

- Resolve NBT node and BBT block lookups through a lazily built first-occurrence
  position index instead of scanning every entry per lookup. The first-match result
  is unchanged; resolving every block of a 100,000-entry index is about 440× faster
  in `examples/index_lookup_benchmark.rs`.
- Read PST bytes with positional reads (one syscall) instead of duplicating the file
  descriptor and seeking for every read, and read the header crypt method once per
  reader instead of twice per payload block.
- Add a release profile (LTO, single codegen unit, stripped symbols) and drop unused
  dependency features (`chrono` clock/time-zone lookup, `tar` xattr). The stripped
  release binary shrinks from 4.03 MB to 2.69 MB on aarch64 Linux.
- Extraction output is byte-identical apart from run timing on all committed fixtures.
- **Impact:** Eliminates O(n²) index scans (~440× speedup at 100,000 entries), reduces per-read syscall overhead, and shrinks the stripped release binary by ~33% (4.03 MB → 2.69 MB on aarch64 Linux) with no output changes.

## Performance and correctness — PERF-01

- Index canonical email ownership and attachment payload IDs with borrowed records;
  preserve stable ordering and existing collecting APIs.
- Serialize email-content and attachment-text records one at a time instead of
  retaining every expanded record alongside the JSONL output.
- Read attachment manifests through a reusable line buffer and remove the extra
  payload copy during retrieval integrity validation.
- Reject duplicate attachment payload IDs explicitly; preflight duplicate IDs,
  archive paths and unsafe paths before disk attachment writes.
- Keep another message's payload unavailable when body keys collide.
- Add focused regressions and an identical release benchmark against a selected
  baseline, enforcing exact output hashes while reporting timing and peak RSS.
- Refresh stale current-state fixture metrics from inspected artifacts; preserve
  Vertical-38 measurements as historical evidence.
- Measurements and limits: [PERF-01 report](../operations/perf-01-content-output.md).
- **Impact:** Delivers 47.09× faster 16k-message content output and 32.95× faster attachment text joins with byte-identical valid hashes, while hardening disk export and content assembly against duplicate attachment IDs and cross-message body-key collisions.

## Added

### RP-M6-02 ANSI Stage-B message fixture

- Extended `tools/ansi_fixture.rs` with a deterministic ANSI v14 one-folder,
  one-message fixture containing an authoritative contents-table row, ANSI
  String8 message properties, a plain-text body, and one structured To row.
- Added `scripts/validate_ansi_stage_b.py` and a dedicated workflow that validate
  the independent node/property/table layout, repeat-run byte equality, PSTD
  canonical records, and exact plain-text EML headers/body.
- Kept the fixture boundary explicit: it proves one controlled ANSI extraction
  shape and does not claim broad ANSI producer, attachment, HTML/RTF, or typed-item
  compatibility.

### ATT-03 ANSI by-value attachment fixture

- Added a deterministic ANSI v14 Stage-C fixture with one folder, one message, and
  one arbitrary-format by-value attachment represented by an ANSI/String8 property
  context and direct `PR_ATTACH_DATA_BIN` bytes.
- Added an independent validator and workflow checks for exact attachment metadata,
  payload length and SHA-256 (`fc1107a00b29da722c39c00794f0458c1626402f8eeab7f080ce596ba01142c1`),
  canonical extraction, inline MIME/base64 output, and external raw-file/manifest
  materialization.
- Added repeat-run, overwrite-protection, truncated-input, and fail-closed evidence.
  This remains one controlled ANSI by-value shape; reference, embedded, OLE, HTML/RTF,
  typed-item, malformed-producer, and broader corpus coverage remain open.

### ATT-03 ANSI indirect by-value attachment fixture

- Added a second deterministic ANSI v14 attachment variant whose method-1 payload
  is represented by a property-context HNID and resolved through a validated
  SLBLOCK/data-BID mapping.
- Extended the independent structure validator and attachment workflow to compare
  direct and indirect variants across canonical payload hashes, inline MIME/base64,
  external files/manifests, repeatability, overwrite refusal, and truncated-input
  fail-closed behaviour.
- Kept the scope bounded to one ANSI indirect layout; methods 2/3/4, embedded/OLE
  producer layouts, and broad corpus parity remain Partial or open.

### ATT-04 ANSI method-2 by-reference attachment fixture

- Added a deterministic ANSI v14 method-2 attachment variant using the same validated
  HNID `0x311`/SLBLOCK payload mapping as the by-value resolver, while preserving the
  method value as 2 in canonical metadata and EML output.
- Extended the independent validator and workflow matrix to exercise direct, indirect
  method-1, and method-2 variants with exact payload hashes, inline MIME/base64,
  external files/manifests, repeatability, overwrite refusal, and truncation gates.
- Kept unresolved references fail-closed and the ATT-04 scope bounded: methods 3/4,
  external path/ID2 producer layouts, and broad reference corpus parity remain open.

### ATT-04 ANSI method-3 by-reference attachment fixture

- Added a deterministic ANSI v14 method-3 attachment variant using the same validated
  HNID `0x311`/SLBLOCK payload mapping, while preserving `PR_ATTACH_METHOD=3` in
  canonical metadata and generated MIME/external output metadata.
- Extended the independent validator and workflow matrix to exercise direct, indirect
  method-1, method-2, and method-3 variants with exact payload hashes, inline MIME/base64,
  external files/manifests, repeatability, overwrite refusal, and truncation gates.
- Kept unresolved references fail-closed and the ATT-04 scope bounded: method 4,
  external path/ID2 producer layouts, and broad reference corpus parity remain open.

### ATT-04 ANSI method-4 by-reference attachment fixture

- Added a deterministic ANSI v14 method-4 attachment variant using the same validated
  HNID `0x311`/SLBLOCK payload mapping, while preserving `PR_ATTACH_METHOD=4` in
  canonical metadata and generated MIME/external output metadata.
- Extended the independent validator and workflow matrix to exercise direct, indirect
  method-1, method-2, method-3, and method-4 variants with exact payload hashes, inline
  MIME/base64, external files/manifests, repeatability, overwrite refusal, and truncation
  gates.
- Kept unresolved references fail-closed and the ATT-04 scope bounded: external
  path/ID2 producer layouts and broad reference corpus parity remain open.
- The method-4 variant completes the controlled ANSI method-2/3/4 value fan-out;
  this remains evidence for one HNID/SLBLOCK layout, not a universal producer claim.

### ATT-04 attachment-table reference payload recovery

- Threaded the bounded PST reader, BBT, and parser limits into attachment-table
  subnode decoding so valid HNID/SLBLOCK/data-tree references are recovered instead
  of being emitted as metadata-only rows.
- Reused the validated property-context resolver and preserved exact method, size,
  source, hash, MIME, filename, and failure provenance; compact CATB/CATW rows remain
  unchanged.
- Added a reader-backed table-row regression test covering exact payload bytes and
  size/method metadata while keeping unresolved references fail-closed.

### RP-M6-01 ANSI Stage-A fixture

- Added a standalone Linux Rust emitter at `tools/ansi_fixture.rs` for a controlled
  2,048-byte version-14 ANSI PST with empty BBT/NBT leaf roots, ANSI page trailers,
  signatures, weak CRC-32 values, and deterministic crypt-method variants.
- Added an independent byte validator and a dedicated workflow that pins the baseline
  SHA-256 `b5de1ce4cebacc2ea4cefddb4ab9c4d32e5fed04b81cd681e8831faf1323c765`,
  verifies repeat-run equality, checks PSTD's fail-closed empty traversal, and
  validates acceptance by libpff `pffinfo 20180714`.
- Recorded the fixture manifest and preserved the scope boundary: Stage A proves only
  ANSI container structure; ANSI email, folder, item, body, attachment, and EML
  compatibility remain unclaimed.

### ATT-04 compact reference entries

- Resolve validated compact 4-byte SLENTRY attachment references alongside the existing Unicode wide-entry form.
- Keep malformed, truncated, ambiguous, and zero-BID references fail-closed with explicit statuses.

### ATT-06 indirect OLE references

- Resolve method-6 `PR_ATTACH_DATA_OBJ` property-context references through both wide and compact SLBLOCK forms into exact arbitrary OLE/Compound File payload bytes.
- Reject missing, duplicate, truncated, zero, and mismatched mappings rather than emitting fabricated or empty payloads, and publish explicit OLE provenance.

### ATT-03 unnamed attachments

- Preserve validated property-context attachments without usable filename properties.
- Keep the original filename absent and use deterministic safe fallback names while retaining strict method, size, and type validation.

### BODY-01 charset fallback

- Decode legacy MAPI String8 values using the documented ISO-8859-1 byte mapping instead of UTF-8 replacement decoding.
- Select a validated per-context charset from supported `PR_MESSAGE_CODEPAGE` and `PR_INTERNET_CPID` values (UTF-8, Windows-1252, and ISO-8859-1), preserve raw code-page properties and resolution provenance, and reject conflicting or unsupported declarations in favour of the configured fallback.
- Add regression coverage for high-bit bytes, NUL-terminated values, code-page selection, conflicts, malformed values, attachment table rows, and authoritative `-C` overrides; broader producer-specific code-page coverage remains Partial.

### BODY-02 expanded String8 code pages

- Decode validated String8 values for Shift-JIS/CP932 (932), GBK/CP936 (936),
  EUC-KR/CP949 (949), and Big5/CP950 (950) using the pinned `encoding_rs`
  implementation.
- Keep `-C` authoritative, retain the original bytes and selected charset
  provenance, and publish an explicit conversion-error count when malformed
  multibyte sequences are replaced rather than silently treated as valid text.
- Add fixed-byte unit coverage for all four code pages plus malformed-sequence
  and property-context evidence tests.

### CLI-06 fallback charset

- Make `--fallback-charset`/`-C` effective across message, folder, attachment table/property-context, and recursively recovered embedded-message decoding.
- Support `iso-8859-1`, `windows-1252`/`cp1252`, and `utf-8`; reject unsupported names before extraction and retain the default ISO-8859-1 behavior when omitted.

### Compatibility analysis

- A pinned `libpst`/`readpst` parity gap register under `docs/readpst-gaps/`, covering CLI modes, PST/OST and encryption inputs, item classes, metadata, MIME and RTF bodies, attachment methods, contacts, calendar/journal outputs, storage formats, and acceptance fixtures.
- Issue-ready `RP-00`–`RP-13` implementation plans, a complete direct-source review ledger, and a semantic differential harness contract for translating every reviewed `readpst` capability into Rust-native PSTD work.
- A dependency-aware readpst parity agent orchestrator with eight milestone definitions, 28 stable work-unit slices, specialist-agent roles, merge gates, and recursive documentation fan-out.
- Deterministic RP-M0-01 parity contracts and tests for matrix/evidence statuses, fixture provenance, SHA-256/size/family/crypt admission, negative outcomes, pinned source drift, and E2 Unicode baseline evidence.
- RP-M0-03 source manifest and deterministic drift report covering all direct readpst/libpst ledger paths, work-unit anchors, regression profiles, and the no-copy GPL boundary.
- RP-M0-02 bounded semantic differential runner with isolated readpst/PSTD execution, normalized comparison findings, explicit negative outcomes, deterministic reports, and a pinned CLI-oracle workflow.

### RP-M3-03

- Added typed readpst CLI policy translation with fail-closed profile and option validation.
- Integrated visibility/type routing filters and deterministic policy provenance into canonical extraction.
- Added negative and repeat-run CLI evidence coverage; legacy output adapters remain explicitly unsupported until their RP-M4/RP-M5 work units land.

### RP-M4-01

- Added canonical contact records plus deterministic vCard and contact-list projections over source-backed fields.
- Preserved explicit partial/unavailable contact status and evidence when the admitted corpus cannot authorize contact classes.

### RP-M4-02

- Added canonical appointment `CalendarRecord` values and a deterministic `icalendar` profile.
- Preserved explicit missing date/timezone/recurrence/exception/alarm statuses and marked the synthetic iCalendar `DTSTAMP`.

### RP-M4-03

- Added canonical `NonMailRecord` evidence for journals, tasks, sticky notes, unknown classes, and missing message classes.
- Added deterministic Partial `vjournal` output and distinct readpst/PSTD statuses for skipped, preserved, and unsupported non-mail items.

### RP-M5-01

- Added production mailbox projections over canonical records for default mbox, recursive mbox, MH/rfc822, extended EML, and separate numbered message files.
- Added deterministic mboxrd escaping, MIME-header normalization/reconstruction, nested plain/HTML alternatives, binary attachment projection, path-safe folder collision handling, per-message negative decisions, output hashes, and an adapter manifest.

### RP-M5-02

- Added separate binary attachment publication over canonical payload evidence, normalized case-insensitive extension filters, collision-safe `<message-file>-<filename>` names, and explicit filtered, embedded, unavailable, and zero-length decisions.
- Hardened attachment materialization across generated EML: `pstd-eml` now accepts
  `--attachment-mode inline|external`, includes every integrity-validated recovered
  payload in inline MIME (including zero-length and method-5 `message/rfc822` bytes),
  and externalizes raw bytes with safe manifest-linked paths and explicit unavailable
  or integrity-failed statuses.
- Added a deterministic KMail `.<folder>.directory/<folder>.mbox` profile with explicit parent-index invalidation policy and no mutable index output.
- Added repeated-profile, path-safety, positive payload, and negative attachment/KMail evidence workflow coverage; Thunderbird sidecars and MSG remain downstream.

### RP-M5-04

- Added a deterministic synthetic Unicode PST with three messages and five attachments, generated from pinned MIT-licensed EMLtoPST tooling without private mailbox data.
- Added `data/cid_references.jsonl` evidence for unique, duplicate, unmatched, invalid, and orphan inline-CID relationships, with explicit attachment ownership and authoritative extracted-payload status.
- Added byte-for-byte fixture reproduction and readpst comparison coverage for attachment counts, payload materialization, direct HTML bodies, and inline EML Content-ID output.
- Added validated transport-header recipient fallback and direct extracted HTML support to the EML assembly adapter while retaining fail-closed admission rules.

### RP-M5-03

- Added a deterministic Thunderbird profile with recursive mbox output, canonical-identity `.type` and readpst-compatible `.size` sidecars, and explicit unavailable folder-type evidence instead of guessed numeric values.
- Added independent typed contact, appointment, journal, task, sticky-note, unknown, and missing-class projections for Thunderbird, with vCard/iCalendar/vJournal/JSONL outputs and a stable adapter manifest.
- Added semantic sidecar/file parsing, negative typed-source, path-safety, and repeat-run evidence workflow coverage; MSG and input breadth remain downstream.

### RP-M5-04

- Added a Rust-native CFB/OLE `msg` output profile with deterministic root MAPI properties, Unicode strings, FILETIME/scalar flags, recipient storages, by-value attachment storages, and three empty NameID streams.
- Added a separate `.eml` companion for readpst `-m` compatibility, explicit invalid/missing/method-5/method-6/unsupported decisions, and canonical raw evidence preservation.
- Added an independent `olefile` round-trip workflow covering semantic properties, recipient roles, attachment payload hashes, path safety, negative statuses, and repeated-byte determinism.

### RP-M6-01

- Added production ANSI v14/v15 and OST 2013 layout dispatch for headers, roots, BBT/NBT pages, inspect, and canonical metadata loading.
- Added controlled byte-level positive and negative fixtures with exact SHA-256 records, explicit strong-crypt/truncation/malformed statuses, and repeated inspect equality in `readpst-ansi-ost.yml`.
- The input rows are promoted from Gap to Partial structural coverage only; broader semantic family corpora, encryption, hardening, and release-gate promotion remain open.

### RP-M6-02

- Added a production table-driven crypto module for libpst methods 0, 1, and 2, including the pinned substitution permutation and block-ID salted strong transform.
- Added canonical payload-loader integration, machine-readable decode statuses, bounded pre-decode block limits, strong known-vector evidence, repeated decode equality, and explicit unknown-method failures.
- Promoted method-2 capability classification to `ready` when roots are safe; the controlled ANSI/OST workflow now records method-2 readiness and unknown-method unsupported evidence. The pinned NDB methods do not accept passwords, so password validation is not claimed.

### RP-M6-03

- Added a bounded batch worker pool with sorted result reassembly for independent continue-on-error runs, plus explicit symlink-safe and depth/file-count-bounded PST discovery.
- Added archive path confinement and close-then-rename TAR shard publication so incomplete shards remain temporary rather than appearing as final output.
- Enforced the diagnostic budget with an explicit `diagnostics_truncated` status and added malformed, symlink, path-safety, and one-worker/four-worker evidence.

### Product foundation

- Rust `pstd` CLI with `inspect`, `extract`, `batch`, and `version` commands.
- Python operator wrapper and Docker packaging.
- Structured TAR/JSONL output, stable identifiers, run summaries, progress logs, batch checkpoints, resume-by-skip behaviour, and operator handoff documentation.
- Folder, message, body, recipient, threading, attachment, selected-property, manifest, error, and summary record foundations.

### Parser and extraction

- RP-M1-04 canonical evidence stream with stable property, subnode, body-payload,
  and attachment-payload provenance, bounded raw retention, hashes, and explicit
  unavailable/failed statuses.
- RP-M2-01 additive message metadata projection for native representing/received-by
  identities, source dates, flags, importance, priority, sensitivity, and receipt/
  report controls with null-preserving missing-field semantics.
- RP-M2-02 canonical `data/headers.jsonl` projection with readpst-aligned stored-header
  authority checks, folded-field normalization, raw-property evidence links,
  explicit Unicode/String8/default charset policy, and non-authoritative malformed or
  lossy statuses.
- RP-M2-03 attachment source/method and deterministic rendering-position fields for
  by-value and embedded-message records, with safe-path, CID, size-status, and raw
  payload-hash evidence retained in canonical output.
- RP-M2-04 canonical MIME-part projection over body/attachment evidence, bounded
  direct/LZFU RTF validation, validated fromhtml recovery, and repeat-run MIME JSONL
  determinism with explicit unresolved/special-body statuses.
- RP-M3-01 bounded method-5 embedded-message graph projection with deterministic
  parent/child ownership, child evidence links, depth/node/byte limits, cycle
detection, and explicit unavailable/ambiguous/non-email statuses.
- RP-M3-02 typed report, schedule/meeting, encrypted-body, and synthetic RTF records
  with raw-evidence preservation, no encrypted decoded hashes, and deterministic
  special MIME projections.
- Typed input capability envelopes for Unicode/ANSI/OST/unknown family classification, crypt/root readiness, explicit unsupported/malformed/budget statuses, bounded reader limits, inspect visibility, and canonical extraction publication.
- Typed folder/item envelopes with source-ID ownership, visibility, item-kind confidence, parent/child links, explicit ambiguity/duplicate/path-collision statuses, and canonical `data/items.jsonl` output.
- Class-aware canonical routing statuses for ordinary, schedule, appointment, contact, journal, report, task, sticky-note, unknown, associated, deleted, filtered, and unavailable items, with immutable policy tests and no silent ordinary-message fallback.
- Safe PST header/root selection, bounded byte reads, checked arithmetic, BBT/NBT traversal, block and subnode access, depth/cycle guards, Heap-on-Node, BTH, Property Context, and Table Context parsing.
- Public PST progress workflow and deterministic bounded artifacts.
- Table Context descriptor evidence, bitmap mapping, row-payload candidate resolution, direct/ordinal addressing, validated row transport, fixed-width scalar decoding, and production diagnostics through PQ74.
- End-to-end recipient extraction from Table Context rows, including:
  - `PidTagRecipientType` role interpretation;
  - display-name, native email-address, and SMTP-address string resolution;
  - HNID and heap-resident value handling;
  - fail-closed row alignment and table attribution;
  - four structured `RecipientRecord` rows in production output.
- Readable EML assembly from validated message metadata, recipients, transport Date, Message-ID, and body payloads.
- Validated standalone RTF extraction for direct, MELA, and LZFu representations.
- HTML recovery from validated `\fromhtml1` RTF with bounded destination handling.
- Deterministic 956-byte `multipart/alternative` EML output with ordered `text/plain` and `text/html` parts.
- Three pinned upstream PST fixtures for attachment, multi-message, body-type, calendar, recurrence, contact, distribution-list, and Exchange-address validation.
- Filename-bearing attachment metadata extraction from validated recursive heap Property Contexts.
- Exact attachment data-NID to loaded data-BID resolution through validated Unicode SLBLOCK entries.
- Bounded Unicode XBLOCK decoding with ordered external child-BID resolution, exact `lcbTotal` assembly, duplicate/internal-child rejection, and DOCX signature validation.
- One validated 11,862-byte `attachment.docx` payload with deterministic archive path and SHA-256 `0c87a742c970907d3b08c73e7834768abadd00fe4f4995a7dd98a206d4c494c0`.
- A permanent Tika attachment fixture workflow that asserts exact metadata, payload bytes, checksum, ZIP CRCs, expected DOCX text, counts, and output bytes.
- Heap-backed Table Context row-matrix resolution through the owning Heap-on-Node allocation, reusing the existing bounded row and recipient projections.
- Direct root-SLBLOCK recipient-table attribution that excludes nested embedded-message tables from the outer message.
- Eight exact Tika recipient records across seven messages: six authoritative SMTP rows and two preserved raw/native rows, including a complete legacy Exchange distinguished name.
- One deterministic 17,035-byte Tika `multipart/mixed` EML with validated Date fallback, 22-byte plain body, raw/native addresses, and the byte-identical DOCX payload.
- Specification-aligned PtypObject handling that preserves the object HID, validates the exact eight-byte `Nid + ulSize` wrapper, and requires a normal-message NID.
- One separately keyed method-`5` child message linked through `embedded_message_key`, with one directly owned recipient, a 23-byte text body, and explicit unavailable HTML evidence for the unresolved four-byte property reference.
- A permanent Vertical 34 fixture contract covering exact child/parent ownership, stable attachment ordinals, record bytes, archive bytes, and unchanged outer EML.
- One deterministic 453-byte attachmentless `text/plain` EML for the linked method-`5` child, with exact SHA-256, headers, CRLF body, and exclusion of raw HTML bytes.
- Policy-gated plain-text-only EML admission from authoritative attachment metadata, retaining fail-closed behaviour for unrelated unvalidated plain-only messages.
- One exact 453-byte method-`5` `message/rfc822` payload, byte-identical to the standalone child EML, with stable path, key, ordinal, parent ownership and SHA-256.
- Shared plain-text EML construction plus focused rejection tests for missing, mismatched, duplicate, nested, ambiguous-body and unsafe-header cases.
- Exact physical contents-table membership decoding and fail-closed message-folder ownership reduction.
- Permanent Tika assertions for all eight folder records, seven top-level message owners and subjects, and the separate embedded-child boundary.
- Bounded binary-body admission that rejects four-byte Property Context HNID cells instead of materializing them as HTML or RTF payloads.
- Explicit unavailable body-form records plus deterministic valid-sibling selection for both top-level and embedded messages.

## Changed

- Shifted the active development model from milestone/PQ infrastructure work to evidence-led vertical extraction milestones.
- Prioritised extraction correctness and observable email fields over downstream Snowflake, UI, search, analytics, or graph implementation.
- Corrected B-tree page metadata and child-reference traversal.
- Decoded permitted `NDB_CRYPT_PERMUTE` blocks while preserving internal blocks as raw.
- Tightened payload admission so structurally invalid table declarations fail closed.
- Increased selected original-fixture properties from 0 to 16 and reduced unknown properties from 74 to 19.
- Recovered original-fixture text and RTF body payloads and eliminated the former fallback body row.
- Replaced legacy table assumptions with the real TC heap, row-index BTH, subnode-backed row storage, and four validated 52-byte rows.
- Prevented internal LTP row bookkeeping properties from being reported as user-readable fields.
- Preferred authoritative SMTP/native address properties over display-name fallback while retaining display names separately at the complete-record boundary.
- Replaced the original fixture EML's raw `text/rtf` alternative with validated recovered `text/html` while retaining plain text and all validated headers.
- Marked the Tika DOCX-bearing message as attachment-bearing from validated recursive Property Context evidence even though its direct message context omits `PidTagHasAttachments`.
- Resolved the Tika attachment HNID `0x0000833f` to loaded data BID `0x632` without treating the internal block as DOCX bytes.
- Corrected the earlier assumption that `PidTagAttachSize` had to equal the file payload: the fixture preserves 15,503 bytes as attachment metadata while the XBLOCK authoritatively emits 11,862 payload bytes.
- Suppressed unrelated attachment-table fallback rows once the validated filename-bearing Property Context attachment path is selected.
- Rebuilt the root README and current-state documentation so historical milestone/PQ files are no longer presented as the live roadmap.
- Prevented the attachment owner's recursively loaded subnode tree from emitting the same recipient projection twice when attachment presence is inferred from that tree.
- Preserved existing by-value attachment ordinals before appending method-`5` metadata, keeping the proven DOCX key and path stable.
- Replaced the invalid attachment-leaf-BID ownership assumption with the PtypObject's authoritative child NID, admitted only when that NID resolves exactly once within the outer message scope.
- Isolated the recovered child's loaded subnode subtree before reusing direct recipient projection, preventing child rows, bodies, and identifiers from leaking into the parent.
- Corrected PST table NID classification so `0x0e`/`0x0f` are physical contents tables, `0x10` is search contents, and hierarchy, attachment, and recipient tables cannot establish message ownership.
- Replaced synthetic-root ownership for all seven top-level Tika messages with the exact `/Début du fichier de données Outlook` folder from `node_802e` row keys.
- Reclassified two four-byte `PidTagHtml` Property Context locators as unresolved forms, removed their eight non-HTML payload bytes, and retained both valid plain-text bodies and byte-identical EML output.

## Current original-fixture result

```text
BBT/NBT entries: 50/63
Folders: 11
True/extracted messages: 1/1
Body payloads: 2
Attachments: 0
Selected/unknown properties: 19/16
Validated Table Context rows: 4 x 52 bytes
Structured recipient records: 4
EML files: 1
EML MIME alternatives: text/plain, text/html
EML bytes: 956 (historical body-only baseline; current pstd-eml adds validated synthetic body attachment parts when present)
Standalone RTF bytes: 320
Standalone HTML bytes: 95
```

The original public fixture produces one readable email containing sender, To/Cc recipients, subject, Date, Message-ID, plain text, and recovered HTML.

## Current Tika attachment result

```text
Folders: 8 (with nested path /Début du fichier de données Outlook/Éléments supprimés)
Messages: 8 (7 top-level + 1 embedded child)
Body records: 11
Body payload files/bytes: 4/816
Recipients: 9 (9/9 SMTP via recipient-table column tags)
Attachment records: 3
Attachment payload files/bytes: 3/40756
DOCX SHA-256: 0c87a742c970907d3b08c73e7834768abadd00fe4f4995a7dd98a206d4c494c0
DOCX attachment ordinal/key: 0/att_0695091e19397627
Embedded attachment ordinal/key: 1/att_a9c94a13d70f1cb3
Embedded message key/NID: msg_0ff529af59d373d5/0x00200104
Embedded child EML / method-5 payload bytes: 17032
Embedded child SHA-256: 44f7e7bd7d8fbb8a8b7c506ffd6283024a86721f27870dd7dfb9da62065588db
EML files: 2
Messages JSONL bytes: 30302
Bodies JSONL bytes: 3348
Recipients JSONL bytes: 2601
Attachments JSONL bytes: 2073
Headers JSONL bytes: 4638
Extraction TAR bytes: 796160
```

All seven top-level messages belong to `/Début du fichier de données Outlook` through exact physical contents-table rows, and `Éléments supprimés` nests under it via its NBT parent. Two data-tree Property Context messages now recover subject, sender, and SMTP recipient records, and all nine recipients resolve as authoritative SMTP via the structured Table Context reader. The method-`5` attachment belongs to `msg_c6163b9157944cc9`, links to the separately emitted child, and publishes the exact 17,032-byte child EML (including the child's validated attachment) at its archive path.

## In progress

- Admit the first controlled, redistributable Microsoft Purview Unicode PST export and establish its exact baseline.
- Track remaining parser/fixture follow-ups: large Tika body resolution (#639), ANSI-width SLBLOCK attachment discovery (#642), and remaining super-linear paths (#618).

## Known limitations

- PSTD is not yet a generally compatible PST converter or PST-to-EML tool; no controlled Microsoft Purview export fixture is yet admitted.
- The release gate (`RP-M7-03`) remains **NOT PARITY-COMPLETE** (11 Implemented, 54 Partial, 10 Gap in the maintained readpst matrix).
- Block trailer checksum verification (#624) currently covers Unicode payload blocks only; ANSI and 4K-page files and raw reads bypassing the payload loader are not covered.
- Attachment-table reconciliation (#625) does not yet cover attachments nested inside embedded messages.
- ANSI Stage-C attachment discovery still requires a Unicode-width SLBLOCK (#642); broader ANSI, OST, OLE, non-mail, and producer-specific layouts remain Partial or unproven.
- Downstream Snowflake, UI, search, semantic search, graph, and LLM/RAG work remains parked.

## Removed or superseded

- The earlier assumption that completing M1-M25 made the extraction engine release-complete.
- The PQ-cycle roadmap as the default operating model after the validated parser foundation reached PQ74.
- Stale documentation that described recipient complete-record publication or first readable EML assembly as unfinished.
- Raw `text/rtf` as the preferred rich EML alternative for the current HTML-derived fixture body.
- The earlier evidence blocker that no approved attachment-bearing PST was available.
- The assumption that the attachment file payload must be padded or truncated to the 15,503-byte `PidTagAttachSize` value.
### Post-RP-M7 output parity expansion

- Applied routed `-t[eajc]` identities to mailbox, MSG/EML, vCard, iCalendar,
  vJournal, and Thunderbird typed projections while preserving complete canonical
  records and routing counts.
- Extended case-insensitive `-a` attachment filtering from separate files to generated
  mailbox/MSG MIME output, with explicit filtered decisions and unchanged canonical
  payload evidence.
- Added shared deterministic RFC 2047 UTF-8 encoded-word and RFC 2231 MIME parameter
  projection helpers, including ASCII fallbacks and long-value continuations, and used
  them in generated mailbox, embedded, MSG compatibility, and standalone EML output.
- Added focused regression tests for typed projection selection, extension filtering,
  ASCII stability, non-ASCII headers, and long filenames. The intermediate ledger was
  2 Implemented, 59 Partial, and 14 Gap; no full-parity claim is made.

### Easiest Partial closure wave — 22 August 2026

- Promoted `CLI-01` and `CLI-04` after stable help/version, fail-closed option,
  bounded-worker, and normalized progress evidence passed.
- Promoted `CLI-10`, `MSG-09`, `MSG-10`, and `ATT-09` after deterministic canonical
  projection tests covered normalized attachment filtering, RFC 2047/2231 output,
  header-injection rejection, compatibility EML, and all mailbox profiles.
- The maintained ledger is now 8 Implemented, 55 Partial, and 14 Gap; no full-parity
  claim is made.

### Attachment metadata closure wave — 22 August 2026

- Promoted `ATT-01` after direct canonical property-context evidence proved long-name
  preference and short-name fallback with deterministic safe output names.
- Promoted `ATT-02` after generated EML and canonical MIME projection proved MIME-tag
  preservation, octet-stream defaults, unsafe-value rejection, and repeat-run equality.
- The maintained ledger is now 10 Implemented, 53 Partial, and 14 Gap; no full-parity
  claim is made.

### Attachment payload extraction wave — 22 August 2026

- Replaced the DOCX-signature-only attachment loader with a bounded generic resolver
  for direct payload blocks and 0x0101/0x0201 data trees, including validated 4-byte
  and 8-byte child BID layouts, exact byte concatenation, cycle/repeat checks, and
  declared-size diagnostics.
- Added direct `PR_ATTACH_DATA_BIN`/`PR_ATTACH_DATA_OBJ` extraction, method-aware
  reference handling, hidden/rendering-position/MIME-sequence projection, and MIME
  sequence ordering. Attachment property contexts now retain unnamed, zero-length,
  and unresolved metadata rows instead of dropping them.
- Embedded-message recovery now walks child attachment subnodes recursively within
  the existing depth budget. Broad producer, OLE-reference, CID-correlation, and
  differential fixture coverage remain Partial. The maintained matrix is now 10
  Implemented, 54 Partial, and 11 Gap; no full-parity claim is made.

### Synthetic body attachment delivery — 6 September 2026

- Closed ATT-10 for standalone `pstd-eml`: validated RTF and opaque `encrypted`/
  `encrypted_html` body payloads are now exposed as deterministic synthetic attachment
  records in both inline base64 MIME and external raw-file/`attachments.jsonl` output.
- Preserved exact source bytes, SHA-256, size, source body key, safe filename, and
  explicit synthetic/non-authoritative provenance. Empty opaque payloads remain valid
  zero-byte artifacts; invalid or unavailable sources remain metadata-only with explicit
  statuses and no fabricated bytes.
- Added focused adapter tests for exact payloads, empty bodies, invalid/unavailable
  sources, inline MIME, external materialization, manifest provenance, and integrity
  behaviour. The maintained matrix is now 11 Implemented, 54 Partial, and 10 Gap;
  no full-parity claim is made.

### Reconstructible email content and attachment text — 6 September 2026

- Added canonical `data/email_content.jsonl` rows containing serializable message and
  header data, ordered recipients, exact body bytes, decoded/recovered RTF forms, and
  attachment IDs without duplicating attachment bytes into the email row.
- Added `--attachment-storage archive|disk|both|none`, a disk-sidecar manifest, and a
  public ID-based retrieval method with path, size, and SHA-256 validation.
- Added opt-in `--attachment-text office-pdf` parsing for Office Open XML packages and
  well-formed PDFs into a separate `data/attachment_text.jsonl` stream. Raw bytes are
  preserved and unsupported or unavailable formats remain explicit.

## RP-M7 release-gate review

- Added the RP-M7-01 conservative matrix promotion report at main commit `57fbcaf1a83e2ddc79fff300be812a23cc66bb53`: 2 Implemented, 54 Partial, and 19 Gap rows remain explicit.
- Preserved the distinction between readpst-exposed gaps and cases readpst itself skips; no row was promoted from a helper, field, fixture-only probe, or process exit.
- The unresolved Gap set is now the fixed input to the RP-M7-02 differential report and RP-M7-03 final decision.
- Added the RP-M7-02 E4 report and release workflow: the pinned oracle run is green for the approved Unicode fixture, while missing admissible corpus coverage remains explicitly not-proven rather than inferred.
- RP-M7-03 final decision: PSTD is not parity-complete at the reviewed baseline; 2 rows are Implemented, 54 Partial, and 19 Gap, with every remaining row and admissibility blocker named in the release decision.

### ATT-04 external ID2 attachment fixture

- Added a deterministic ANSI Stage-C external-ID2-style method-2 attachment
  variant using reference `0x31f` and an exact SLBLOCK/data-BID payload mapping.
- Extended independent validation and the attachment workflow across canonical,
  inline MIME/base64, external manifest/raw-file, repeatability, overwrite refusal,
  truncation, and best-effort readpst/pffinfo evidence.
- External-ID2 handling is now evidenced for one controlled layout; broader
  external path and producer coverage remains Partial.

### BODY-06 encrypted text/HTML preservation

- Added explicit MAPI definitions and body payload projection for
  `PR_ENCRYPTED_BODY` and `PR_ENCRYPTED_HTML_BODY`.
- Preserved exact opaque bytes, hashes, bounded archive paths, source-property
  statuses, and base64-safe MIME projection without claiming decryption.
- Rejected reference-shaped encrypted values fail-closed and added focused body
  and special-item regression coverage.


### ROBUST-01: Property Context value sources (#622, #630, #631)

Variable-size Property Context values now resolve through the owning node's
subnode tree and the existing bounded direct/XBLOCK data loader. Large text bodies
are recovered exactly, HNID zero represents an empty value, and unresolved references
retain raw evidence with an unavailable status rather than becoming payload bytes.
Unrelated empty sibling subnode entries no longer disrupt lookup, and wide sibling
keys are compared without truncation. Synthetic regression coverage checks large
bodies, zero-byte attachments, and missing attachment blocks.

- **Impact:** Recovers subnode-backed large text bodies and zero-byte attachments while excluding unresolved locator bytes from payloads. In the Tika fixture, body payloads change from 6 files / 271 bytes to 4 valid files / 816 bytes with unchanged DOCX and embedded EML hashes.

### ROBUST-02: Table Context rows read by structure (#623, #632)

A general Table Context reader follows the heap-on-node across data blocks,
multi-level row-index BTHs, and a row matrix stored either in the heap or in a
subnode whose blocks each hold whole rows. Cells are read by column tag and only
when the row's existence bitmap sets them (MSB-first per MS-PST). Folder membership
and message recipients use it: a 300-recipient message yields 300 recipients, and a
1,200-message mailbox keeps every message's folder. A table whose index, matrix or
layout disagree yields no rows. Recipients are not read for a message whose own
Property Context is not a resolved heap; since ROBUST-07 (#633) such messages get no
recipients.

- **Impact:** Enables large recipient lists (300+) and multi-block folder contents tables (1,200+ messages), promotes two Tika `lfcnassif@gmail.com` recipients to authoritative SMTP, and closes the #623 and #629 synthetic-test exclusions.

### ROBUST-05: Folder nesting from NBT parents (#626, #634)

Folder paths are rebuilt from each folder node's NBT parent: `Archive/2023` is
reported as `/…/Archive/2023` with `parent_folder_key` naming the containing
folder, so same-named folders no longer collide. The self-parented mailbox root
adds no path segment. A folder whose parent is not a discovered folder, or whose
parent chain loops, keeps its previous flat path. Message `folder_path` follows the
nested folder path.

- **Impact:** Preserves real nested folder hierarchies (e.g., `/Début du fichier de données Outlook/Éléments supprimés` in Tika) and prevents path collisions for same-named subfolders. Downstream consumers or tests expecting flat folder paths see nested paths. Closes the #626 synthetic-test exclusion.

### ROBUST-04: Attachment-table rows without a readable attachment (#625, #635)

A message's attachment table is read by column tag and compared with the attachment
records already emitted. When the table lists more attachments than were emitted,
each uncovered row gets a record with its filename, declared size and method, no
payload, and the status `attachment_table_row_without_readable_attachment`, so an
attachment whose property context is unreadable or whose node is absent is no longer
silently dropped. If rows cannot be paired with emitted records unambiguously, the
missing attachments are reported without row metadata rather than attributed by
guesswork. Nothing changes for a message whose table and records agree in count.
Attachments nested inside embedded messages are not reconciled yet.

- **Impact:** Eliminates silent loss of damaged or missing attachment nodes while preserving intact sibling attachments on the same message. Closes the #625 synthetic-test exclusion.

### ROBUST-03: Block trailer checksums are verified (#624, #636)

Every payload block of a Unicode PST is checked against its 16-byte trailer before
its bytes are used: the trailer's data size must equal the block-index size and its
CRC must match the stored bytes. A block that fails is withheld, not emitted: the
load returns `block_checksum_mismatch` or `block_trailer_size_mismatch`, the item
that needed the block reports it (an attachment keeps its record with
`data_tree_error=…block_checksum_mismatch`, no payload), and the run continues.
ANSI and 4K-page files are not checked, nor is a block whose aligned extent runs
past the end of the file. The trailer's block id and signature are not compared.
Raw block reads that bypass the payload loader are not covered.

- **Impact:** Prevents corrupted Unicode payload bytes from entering extracted bodies or attachments while containing failures to the affected item. Closes the #624 synthetic-test exclusion.

### ROBUST-07: Property Contexts stored in a data tree (#633, #637)

A message whose Property Context heap does not fit one block stores it in an XBLOCK
data tree. A node whose BID is internal and whose block is an XBLOCK or XXBLOCK is
now read by structure: every heap block is loaded, heap ids resolve across blocks,
and the BTH may have index levels. A repeated property, revisited BTH node, partial
record or non-Property-Context heap yields no properties and the status
`data_tree_property_context_unreadable`. In `tika-testPST.pst` two messages gain
subject and sender and read recipients from their recipient table (Hong-Thai Nguyen
becomes `Hong-Thai.Nguyen@polyspot.com` instead of a truncated Exchange address);
in `tika-various-body-types.pst` three messages gain text bodies and one an RTF
body. Recipients now come only from a recipient table read by column tag: the
evidence-selected projection is removed, so a message whose Property Context is not
a heap has no recipient records. The two recovered Tika messages' bodies stay
present but unresolved, like other large Tika bodies (#639).

- **Impact:** Recovers messages with multi-block Property Context heaps across real fixtures (bringing Tika to 9/9 SMTP recipients and 796,160-byte TAR, and recovering 4 bodies in `tika-various-body-types.pst`) while making recipient extraction strictly table-driven and fail-closed.

### ROBUST-08: ANSI stage-B and stage-C fixtures with leaf BIDs and heap Property Contexts (#638, #643)

`tools/ansi_fixture.rs` now gives every data block a leaf BID; only the SLBLOCK keeps
an internal BID. Folder and message nodes are heap-on-node Property Contexts, with
BTH leaves sorted by property ID and a full 12-byte heap header. The recipient table
sits at the fixed subnode NID `0x692`, and its cell existence bitmap is
most-significant-bit first. The stage-B SLBLOCK uses the ANSI layout (4-byte header,
12-byte entries). The stage-B message again reads one `to` recipient,
`Recipient <recipient@example.test>`, from its recipient table. The stage-C
attachment variants share this layout except for the SLBLOCK, which stays
Unicode-width. That keeps it non-spec on purpose: PSTD's attachment discovery reads
Unicode-width SLBLOCKs only, and with the ANSI layout the stage-C attachment is not
found (#642). Stage C also still stores the attachment Property Context at subnode
`0x31`, with no attachment table.

- **Impact:** Brings controlled ANSI Stage-B and Stage-C fixtures in line with MS-PST leaf-BID, heap Property Context, and recipient-table rules, restoring Stage-B table-read recipient coverage and isolating the remaining ANSI SLBLOCK attachment-discovery gap (#642).
