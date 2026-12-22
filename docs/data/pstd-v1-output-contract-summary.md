# PSTD Structured Output Contract

_Last reviewed: 14 December 2026._

## Purpose

Define the canonical structured output boundary and distinguish the intended record families from the extraction coverage currently proven on real fixtures.

PSTD does not currently use EML as its canonical output. It emits deterministic TAR shards and JSONL records so extracted evidence can be validated, joined, reviewed, and later assembled into EML or loaded downstream.

## Contract versus capability

The existence of a record type or archive path means the output layer supports that shape. It does not mean every source field is currently recovered from every PST.

| Record family | Contract state | Current extraction maturity |
|---|---|---|
| Run, progress, manifest, error, and summary records | Implemented | Operational |
| Folder records and inventory | Implemented | Original fixture produces 11 folders; Tika produces 8 folders with NBT-parent nesting (`/Début du fichier de données Outlook/Éléments supprimés`) |
| Message records | Implemented | Original fixture emits one message; Tika emits seven top-level messages (including two recovered data-tree PC messages) plus one separately linked embedded message |
| Selected MAPI property records | Implemented | Original fixture produces 19 selected and 16 unknown properties |
| Body records and raw body artefacts | Implemented | Original fixture recovers two payloads; Tika emits 11 records and four valid payload files totalling 816 bytes (unresolved locators are excluded from payload files) |
| Recipient records | Implemented | Column-tag Table Context records are fixture validated (4 on original fixture, 9/9 SMTP on Tika including direct ownership for the embedded child, 300-recipient synthetic table) |
| Message-reference records | Implemented as a contract | Coverage is not yet sufficient to claim complete threading fidelity |
| Attachment records and raw attachment artefacts | Implemented | Tika emits three records and three payloads totalling 40,756 bytes (DOCX, 17,032-byte method-`5` child EML, and child attachment); uncovered attachment-table rows emit `attachment_table_row_without_readable_attachment` |
| Reconstructible email-content JSONL | Implemented | `data/email_content.jsonl` embeds exact non-attachment body bytes and links every attachment by stable ID |
| Office/PDF attachment text JSONL | Opt-in projection | `data/attachment_text.jsonl` provides bounded plain text for Office Open XML and well-formed PDF payloads |
| EML | Non-canonical assembly output | Deterministic inline and external assembly are validated over plain/HTML, DOCX, and recovered `message/rfc822` evidence |

## Single-PST output root

```text
<output-root>/
  run_summary.json
  progress.jsonl
  logs/
    run_errors.jsonl
  archives/
    <pst-id>_000001.tar
    <pst-id>_000002.tar
```

## Batch output root

```text
<batch-output-root>/
  batch_summary.json
  batch_checkpoint.jsonl
  batch_progress.jsonl
  <safe-pst-output-dir>/
    run_summary.json
    progress.jsonl
    archives/
      <pst-id>_000001.tar
```

## TAR shard layout

```text
_pstfast/
  summary.json
  manifest.jsonl
  errors.jsonl
  folder_inventory.jsonl
  extraction_warnings.jsonl
  run_config.json

data/
  folders.jsonl
  messages.jsonl
  recipients.jsonl
  message_references.jsonl
  bodies.jsonl
  body_representations.jsonl
  email_content.jsonl
  attachments.jsonl
  attachment_text.jsonl (when `--attachment-text office-pdf` is enabled)
  cid_references.jsonl
  selected_mapi_properties.jsonl
  evidence.jsonl

bodies/
  <message-key>.txt
  <message-key>.html
  derived/<message-key>.<transformation>.txt|html

attachments/
  <message-key>/
    <attachment-key>_<safe-filename>
```

Files may be absent or empty when the command or source data does not produce that family. Completeness must be represented by statuses and summaries rather than inferred from the directory name alone.

## Stable identifiers

Record families should use deterministic join keys:

```text
run_id
pst_id
folder_key
message_key
recipient_key
body_key
attachment_key
reference_key
```

Keys must derive from stable source identity and ordinal/node information rather than mutable display text.

## Core record expectations

### Messages

Message records should retain source identity, folder relationship, item type, subject/sender/date identifiers where validated, body and attachment indicators, threading fields, transport headers, and per-domain completeness statuses. An embedded child uses its own stable `message_key`, `item_type=embedded_message_metadata`, and source NID identity; it is not folded into the parent record.

### Recipients

Recipient records should retain:

```text
message_key
recipient_key
ordinal
recipient_type
display_name
raw_address
address_type
smtp_address
resolution_status
```

A native `PidTagEmailAddress` value must not be labelled SMTP unless authoritative SMTP evidence exists. Complete records must preserve row alignment and must not combine evidence from separate parser executions.

### Bodies

Body records should identify body type, archive path, encoding, size, hash, and status. Raw body artefacts remain available as files in TAR; the reconstruction JSONL additionally embeds exact base64 bytes so a consumer can rebuild the message without reopening the PST.

### Body representations

`body_representations.jsonl` has three rows per message, `text`, `html` and `rtf`,
saying how each representation Outlook can show is available:

| `origin` | `coverage` | Meaning |
|---|---|---|
| `source` | `SOURCE_BODY_PRESENT` | the PST stores it: the row repeats the `bodies.jsonl` key, path, size and hash |
| `derived` | `DERIVED_REPRESENTATION_AVAILABLE` | PSTD computed it from a stored body: `source_body_key` and `source_sha256` name the input, `transformation` the rule, and the UTF-8 result is at `archive_path` under `bodies/derived/` |
| `unavailable` | `SOURCE_BODY_MISS` | neither; `status` is `not_derived; reason=…` |

The transformations are `html_to_text_v1` (text from HTML), `rtf_to_text_v1` (text
from RTF that does not encapsulate HTML), `rtf_fromhtml_to_html_v1` (the HTML an RTF
body encapsulates with `\fromhtml1`) and `rtf_fromhtml_to_text_v1`. Text comes from
HTML before RTF; HTML that does not decode gives way to RTF, and its reason stands if
RTF gives no text either. Every derived row has `status: derived_lossy`: markup,
formatting and layout are dropped. A derived HTML payload is UTF-8 and starts with a
byte order mark, which overrides the charset its `<meta>` tag may still declare. A
stored body that is empty counts as absent, so a message with an empty plain-text body
may get a derived text row.

HTML stored as a string property is already UTF-8; HTML stored as bytes is read by its
byte order mark, else by the charset its first `<meta>` tag declares (in the first
4 KiB, outside comments), else as UTF-8 when it is valid UTF-8. RTF text is read only
from the document group, in each font's code page (`\cpg`, else `\fcharset`, where
`\fcharset0` is Windows-1252, else the document's `\ansicpg`); where text may be in a
font or character set (`\cchs`) PSTD cannot decode, only ASCII is read. Hidden
(`\v`) and deleted (`\deleted`) text, footnotes, bookmarks, index and table-of-contents
entries are dropped. The reasons in `not_derived; reason=…` are:

| Reason | Meaning |
|---|---|
| `no_source_body` | no stored HTML or RTF body to derive from |
| `encrypted_source` | the message's body is encrypted |
| `html_charset_unknown` | HTML with no byte order mark or declared charset that is not UTF-8 |
| `html_charset_unsupported` | a declared charset PSTD does not know |
| `html_undecodable` | bytes that are not valid in their charset |
| `rtf_invalid` | RTF that fails validation (#708) |
| `rtf_not_html_encapsulated` | no HTML recovered from the RTF body, so no HTML is derived |
| `rtf_fromhtml_unrecovered` | the RTF encapsulates HTML that was not recovered, so its RTF text is not the body either |
| `rtf_groups`, `rtf_control` | malformed groups or control words, or content after the document group other than NULs and white space |
| `rtf_destination` | a destination word or `\*` after the start of its group, which readers treat differently |
| `rtf_formatting_unsupported` | alternative ANSI and Unicode text (`\upr`) or a character set in the default character formatting (`\defchp`), which are not followed |
| `rtf_font_table` | a font table a reader may skip or read (`{\*\fonttbl`, or one in another destination) |
| `rtf_code_page_unsupported` | non-ASCII text in a code page PSTD cannot decode, or where a font's `\cpg` and `\fcharset`, or its associated font, disagree; any text in a font defined twice or a Symbol font with a `\cpg` |
| `rtf_symbol_font` | text in a Symbol font other than a list bullet or space |
| `rtf_undecodable` | bytes or `\uN` values that do not decode |
| `rtf_derivation_unsupported` | RTF is never derived |
| `derived_body_empty` | the derived body would be empty |
| `derived_body_too_large` | the derived body would be larger than 16 MiB |

Derived bodies never replace source bodies: `bodies.jsonl`, `email_content.jsonl`
and the EML, mbox and MSG profiles use source bodies only.

### Reconstructible email content

`email_content.jsonl` contains one `EmailContentRecord` per message. It embeds the
complete serializable message record, the selected header projection, ordered
recipient records, every body record, exact body payload bytes as base64, and (for
validated RTF) decoded RTF bytes and recovered HTML when available. Attachment bytes
are intentionally excluded; the row carries `attachment_ids` and full metadata-only
attachment references so a consumer can retrieve or materialize them independently.

The public `pstd::output::reconstruction::reconstruct_email` helper accepts one row
and separately retrieved attachment payloads and returns deterministic EML bytes.

### Folders, deleted items and counts

`folders.jsonl` carries each folder's own counts: `item_count_total`
(`PidTagContentCount`), `item_count_unread`, `item_count_associated`
(`PidTagAssociatedContentCount`) and `has_subfolders`, each `null` when the folder does
not record it. `has_subfolders` is `null` unless the stored Boolean byte is 0 or 1.
`child_folder_count` is the number of distinct decoded child folders.

Deleted Items is the folder the message store names in `PidTagIpmWastebasketEntryId`,
accepted only when the property is `PtypBinary`, the EntryID's provider UID equals the
store's `PidTagRecordKey`, and its NID is a normal folder other than the root folder
and the folder named by `PidTagIpmSubtreeEntryId`, which must itself be a valid EntryID
of the same store naming a folder other than the root folder
(`ipm_subtree_root_folder`). The node index must hold one root folder and one entry for
the IPM subtree, whose parent is that root folder, and the wastebasket must be a decoded
folder strictly below the IPM subtree folder, each decoded once and not repeated in the
node index. The node index must have been read whole: no page limit reached and no
damaged page (`node_index_incomplete`). That folder has `folder_role: "deleted_items"`; a folder
name is never used, so a localized name such as `Éléments supprimés` is found too.
Folder envelopes in that subtree, and normal messages in it, have
`visibility: "deleted"` in `items.jsonl`, as do messages embedded in them at any
depth; associated items stay `associated`. Unless
`--include-deleted` is set, a deleted item's `routing_status` is `filtered_deleted`
whatever the `-t` filter, and named output profiles (EML, mbox, vCard, iCalendar and
the rest) do not write it. Canonical `data/*.jsonl` records are never dropped, and
attachment files written by `--attachment-storage disk` or `both` are canonical too,
so neither `-t` nor `--include-deleted` filters them. This is
logical Deleted Items membership, not recovery of physically deleted PST records. A
folder recorded twice, or below one, is never marked deleted. A folder node that
appears more than once anywhere in the node index is not nested under a parent and
can never be Deleted Items (info diagnostic `folder_node_duplicated`). A normal message that
a deleted folder's contents table lists, but any of whose node-index entries (the whole
index, past the inventory cap too) names no parent, a zero parent or a folder outside
Deleted Items, is not marked deleted either (`message_parent_node_conflict` in its
`provenance_status`, and an info diagnostic). The store's property context is read only
when the block index was read whole and repeats no block (`block_index_ambiguous`), its node and property IDs are unique and its heap
was read structurally. When the store has no wastebasket, or it cannot
be trusted, nothing is marked deleted and an info diagnostic (`wastebasket_absent`,
`wastebasket_unverified`, `wastebasket_folder_not_decoded`,
`wastebasket_folder_ambiguous` or `wastebasket_outside_ipm_subtree`) says why.

This differs from readpst on purpose. readpst 0.6.76 skips, without `-D`, any folder
whose display name case-insensitively equals `Deleted Items`, with its subtree (read
from its source, not run). So readpst writes a localized wastebasket such as
`Éléments supprimés`, which PSTD skips, and skips a user folder named `Deleted Items`
that is not the store's wastebasket, which PSTD writes.

Each `item_routing_counts.jsonl` row adds `associated_item_count` and
`deleted_item_count`, which count envelopes like `item_count`, and `count_status`,
which compares distinct decoded source nodes with the folder's own counts, and
`has_subfolders` with whether any child folder was decoded. Unread counts are reported
but not yet reconciled. A folder key recorded by more than one folder, or whose
node repeats in the node index, has one row, `not_reconciled_duplicate_folder`. The synthetic root's `child_folder_count` counts
every discovered folder:

```text
counts_reconciled; content=matched; associated=matched; subfolders=matched
counts_partially_reconciled; content=matched; associated=source_unavailable; subfolders=source_unavailable
counts_differ; content=matched; associated=source_228_decoded_0; subfolders=matched
counts_differ; content=matched; associated=matched; subfolders=source_true_decoded_0
counts_unavailable; content=source_unavailable; associated=source_unavailable; subfolders=source_unavailable
not_applicable_root | not_applicable_search_folder | not_applicable_no_folder_record
not_reconciled_duplicate_folder
```

### Property evidence

`data/evidence.jsonl` keeps one `evidence_kind=property` row per source property of
each top-level message, ordered by tag, with `raw_size_bytes`, `raw_sha256` and up to
64 KiB of `raw_bytes_hex`. Embedded child messages do not yet have property rows.
Each property row also carries:

```text
property_id      0x8005
property_type    PtypString | PtypMultipleTime | ... (from the tag's low 16 bits)
property_name    PSTD's semantic name; absent when PSTD has none
decoded_value    {"kind": "<kind>", "value": ...}; absent unless decode_status is
                 decoded or decoded_lossy
decode_status    see below
```

Decoding depends only on the datatype, never on whether PSTD knows the property.
Value shapes by `kind`:

| kind | value |
|---|---|
| `integer16`, `integer32`, `integer64`, `error_code` | integer |
| `floating32`, `floating64`, `floating_time` | finite number (`floating_time` is days since 1899-12-30) |
| `currency` | exact decimal string with four places, e.g. `"-12.5000"` |
| `boolean` | `true` or `false` |
| `string` | text; covers both String8 (decoded with the message's code page) and Unicode |
| `time` | `{"filetime": <ticks>, "utc": "<RFC 3339>" or null after year 9999}` |
| `guid` | registry form, e.g. `"00062008-0000-0000-c000-000000000046"` |
| `binary` | `{"size_bytes": n}`; the bytes are in `raw_bytes_hex`, which holds only the first 64 KiB of a larger value |
| `object` | `{"nid": n}` plus `size_bytes` when an 8-byte descriptor was read |
| `multiple_<kind>` | array in source order; `multiple_binary` elements are hex |

Properties in the named range (`0x8000` up) also carry `named_property`, translated
through this PST's own Name-to-ID map, because local IDs differ between PSTs:

```text
named_property   {"status": "resolved", "property_set": "<guid>", "lid": 34064}
                 {"status": "resolved", "property_set": "<guid>", "name": "Keywords"}
                 {"status": "unresolved_local_id" | "ambiguous_local_id" |
                            "mapping_absent" | "mapping_malformed"}
```

The stable identity is the property set with the LID or name, never the local ID in
`property_id`. `property_name` gives the [MS-OXPROPS] name, such as
`PidLidSideEffects`, only for well-known identities; custom properties keep their
full identity without one. A string name stored without a GUID, which [MS-PST]
permits, has no `property_set`. A local ID that two entries claim differently, or
that an unreadable entry also claims, is `ambiguous_local_id`. One
`evidence_kind=name_to_id_map` row per PST records whether the map was absent,
malformed (for example duplicate map nodes, repeated keys, or a declared stream that
cannot be read), or loaded, with entry and skip counts.

`decode_status` values:

| status | meaning |
|---|---|
| `decoded` | `decoded_value` is exact |
| `decoded_lossy` | text had malformed bytes or content after a NUL; raw bytes are exact |
| `hnid_unresolved` | the value's reference could not be resolved to bytes |
| `malformed_length` | wrong byte length for the type |
| `malformed_multi_value` | inconsistent multi-value count, offsets or trailing bytes |
| `multi_value_limit_exceeded` | well-formed, but more than 65,536 elements (evidence rows report `exceeds_evidence_limit` first) |
| `invalid_value` | a Boolean byte other than 0 or 1 |
| `non_finite_float` | NaN or infinity |
| `object_descriptor_unresolved` | an object slot holds an unread heap ID |
| `exceeds_evidence_limit` | a string or multi-valued value over 64 KiB; only the raw prefix is kept |
| `opaque_type_raw_only` | ServerId, Restriction, RuleAction, Unspecified or Null |
| `unsupported_type_raw_only` | not a MAPI datatype |

### Attachments

Attachment records should preserve known metadata even when payload bytes are unavailable, empty, unsupported, or deferred. Every attachment has a deterministic `attachment_key` and owning `message_key`. Raw extracted bytes remain files in TAR by default, or can be written beneath the extraction root with `--attachment-storage disk|both`. The root `attachments.jsonl` sidecar produced by disk mode links the ID to its materialized path; `pstd::output::attachment_store::retrieve_attachment_by_id` validates the ID, path, size, and SHA-256 before returning bytes. A method-`5` record may carry `embedded_message_key` to link a separately emitted child; that optional field does not imply that an EML payload exists at `archive_path`.

`--attachment-storage none` keeps metadata and IDs while suppressing binary
materialization. `--attachment-text office-pdf` emits a separate
`attachment_text.jsonl` projection. It performs plain text extraction only for
Office Open XML packages (`docx`, `docm`, `dotx`, `dotm`, `xlsx`, `xlsm`, `xltx`,
`xltm`, `pptx`, `pptm`, `potx`, and `potm`) and well-formed PDFs; original
attachment bytes are never replaced. Legacy binary Office formats remain explicit
unsupported text projections until a dedicated parser is added.

### CID references

`cid_references.jsonl` records the relationship between extracted HTML `cid:`
references and explicit attachment `content_id` values. Each record retains the
message/body source, normalized CID, candidate attachment keys, and a fail-closed
status such as `matched_unique_attachment`, `duplicate_attachment_content_id`,
`unmatched_html_cid_reference`, or `unmatched_inline_attachment`. A unique match
may carry one `attachment_key`; ambiguous or unresolved relationships retain the
full candidate set without guessing from filenames or ordinals.

### Errors, integrity, and completeness

Errors and warnings should carry scope, severity, code, source identity, recoverability, and bounded location evidence where safe. Scale and integrity statuses surfaced by the parser include:

- `message_candidate_limit_reached`, `folder_candidate_limit_reached`, `btree_page_limit_reached`, and `item_inventory_limit_reached` (prioritised ahead of the diagnostic budget);
- `block_checksum_mismatch` and `block_trailer_size_mismatch` (Unicode payload blocks withheld before use);
- `attachment_table_row_without_readable_attachment` (uncovered attachment-table rows preserved as metadata-only records);
- `data_tree_property_context_unreadable` (malformed XBLOCK/XXBLOCK Property Contexts rejected fail-closed).

Recommended statuses include:

```text
success
partial_success
failed
missing
unsupported
unavailable
skipped_unsupported_type
skipped_corrupt
skipped_completed
failed_stopped_early
```

Domain completeness should remain separate:

```text
metadata_status
threading_status
body_status
attachment_status
recipient_status
```

## Batch rules

- Keep discovered, attempted, completed, partial, failed, skipped, and not-run counts separate.
- Preserve append-only checkpoint and progress streams.
- Make reruns deterministic and explicit when outputs are skipped or overwritten.
- Do not report batch success when individual PSTs are partial or failed without preserving those counts.

## Privacy and payload rules

- Never place private PST files in source control or CI artifacts.
- Do not publish complete message bodies or attachment payloads in diagnostic artifacts.
- Do not base64 raw attachment data into JSONL; body bytes in `email_content.jsonl`
  are the deliberate reconstruction exception, and attachment text JSONL contains
  parsed text plus source hash/size rather than attachment bytes.
- Bound diagnostic strings and sanitise delimiters.
- Preserve hashes and byte counts where available for later verification.

## EML policy

EML generation is a non-canonical assembly layer over validated structured evidence.
The fixture gates cover plain/HTML, plain/DOCX, and recovered `message/rfc822`
payload assembly. Inline mode carries every integrity-validated payload as a standard
base64 MIME part; external mode writes validated raw files plus a manifest-linked
sidecar without base64-ing payloads into JSONL. Metadata-only and integrity-failed
attachments remain explicit rather than becoming fabricated MIME parts.

## Content output ambiguity and access

The schema and ordering of valid `email_content.jsonl`, attachment text rows and disk
manifests remain unchanged by PERF-01. `attachment_payload_duplicate_id` is an explicit
attachment-text failure status with no parsed text. Disk export preflights duplicate
payload IDs, duplicate record IDs, duplicate paths and unsafe relative paths before
writing attachment files. Integrity-failed or absent payloads retain their existing
metadata-only statuses.

`retrieve_attachment_by_id` reads one manifest row at a time and still scans to EOF,
so duplicate target IDs or malformed later rows fail instead of returning an early
match. It validates payload size/hash without copying the bytes. A content body key
that resolves only to another message's payload remains unavailable.

The iterator APIs avoid retaining all expanded records, but parser metadata, source
payloads and serialized JSONL TAR entries still consume memory proportional to input
and output. No whole-PST bounded-memory guarantee is implied.

## Downstream boundary

Snowflake, search, UI, tagging, graph, and LLM/RAG systems should consume this contract. They must not compensate for missing extraction by reparsing source PST files or silently inventing absent values.

The Rust source record types under `src/output/` are the implementation authority when this summary and code diverge. Any contract change must update both the code and this document.
