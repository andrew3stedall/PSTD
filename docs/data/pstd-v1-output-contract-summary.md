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
  email_content.jsonl
  attachments.jsonl
  attachment_text.jsonl (when `--attachment-text office-pdf` is enabled)
  cid_references.jsonl
  selected_mapi_properties.jsonl
  evidence.jsonl

bodies/
  <message-key>.txt
  <message-key>.html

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
resolution_evidence
```

A native `PidTagEmailAddress` value must not be labelled SMTP unless authoritative SMTP evidence exists. Complete records must preserve row alignment and must not combine evidence from separate parser executions.

### Address resolution

Each recipient row, and each message's sender, sent-representing, received-by and
received-representing identity, gets an SMTP address only from evidence in the PST.
`raw_address` and `address_type` (and the message's `*_email`, `sender_raw_address`
and `*_address_type`) stay as stored: an Exchange X.500 address is never replaced.
When an identity stores no native address, the one its EntryID names fills them:
an Address Book EntryID's X.500 DN with type `EX`, or a one-off EntryID's address
and its type (none if the one-off gives none); the evidence then names the EntryID.
It fills nothing, and a one-off gives no SMTP address (rule 3 below), when a stored
address type contradicts the EntryID's or cannot be read. The evidence notes a
contradiction as `; entry_id_type_conflict=<property>` (also when a native address
is stored), and an identity known only from such an EntryID is `unresolved`. A recipient row uses
`PidTagRecipientEntryId` when `PidTagEntryId` is absent, malformed or unreadable.
An empty EntryID or blank address property is absent.
The SMTP address is chosen in this order:

1. the stored SMTP property (`PidTagSmtpAddress`, or `PidTagSenderSmtpAddress` and
   its sent-representing, received-by and received-representing counterparts),
   except MAPI's `Unknown` placeholder, noted as `; placeholder=<property>`;
2. the stored native address when its stored address type is `SMTP`;
3. a one-off EntryID ([MS-OXCDATA] 2.2.5.1) whose address type is `SMTP`.

The upper-cased SearchKey is not an address source, and an address is never taken
as SMTP because it contains `@`. The recipient fields are `smtp_address`,
`resolution_status` and `resolution_evidence`; the message fields are
`<role>_smtp_address`, `<role>_address_resolution` and `<role>_address_evidence`,
absent when the message has no such identity. The classification is one of:

| Classification | Meaning |
|---|---|
| `smtp_stored_directly` | rule 1 or 2 |
| `smtp_derived_from_entryid` | rule 3 |
| `native_exchange_address_only` | an `EX` native address, or an Address Book EntryID ([MS-OXCDATA] 2.2.5.2) X.500 DN, and no SMTP address in the PST: the Exchange directory holds it |
| `native_address_only` | a native address of another or no stated type |
| `external_directory_enrichment_required` | only an EntryID from another address-book provider |
| `unresolved` | a named or referenced identity with no readable address, including a contact or personal distribution list EntryID ([MS-OXCDATA] 2.2.5.3 and 2.2.5.4: zero flags, version 3, a contact (type 4, index 0 to 5) or list (type 5, index 0xFF), and a contained message EntryID filling the rest, allowing Outlook's 3 unused bytes: a PST's own 24-byte EntryID of a normal message with a nonzero NID index ([MS-PST] 2.4.3.2) or a 70-byte mailbox Message EntryID ([MS-OXCDATA] 2.2.4.2) with zero flags and pads and a private message type under a mailbox's provider UID or a public or ghosted one under the public store's) |

The evidence names the properties used, joined by `+`; an EntryID is named with
its kind (`:one_off`, `:address_book`, `:contact`, `:unsupported_provider`,
`:malformed` or `:unreadable`). A lower-precedence source naming a different SMTP
address (the local part compared as stored, the domain in any case) is listed after
`; conflicting=`; a message's stored SMTP address, native address or address type
property that gives no value because a cell cannot be read, its stored Unicode
bytes are not valid UTF-16 or its stored 8-bit bytes do not decode exactly in the
message's code page, after `; unreadable=`, with any EntryID (for a recipient,
`PidTagEntryId` or `PidTagRecipientEntryId`) that cannot be read when another
source is the evidence. Stored Unicode is readable only as whole UTF-16 with
nothing but NULs after its first NUL. An 8-bit twin gives the value when the
Unicode one cannot or is blank, for resolution and for the stored native address
and type fields alike, before an EntryID is consulted.
An EntryID whose bytes do not match its provider's layout, including one-off
reserved flag bits or 8-bit strings that do not decode exactly in the code page,
is malformed and resolves nothing. The RFC 822 profiles write the resolved SMTP
sender in `From`, falling back to the stored and then the raw address, skipping any
that is not a usable header value. The MSG profile writes a
recipient's `PidTagAddressType` and `PidTagEmailAddress` as the stored pair (or
`SMTP` with the SMTP address when no native address exists; a stored type with no
stored address is not written) and the resolved address as `PidTagSmtpAddress`. A message whose recipient address or address-type
cell cannot be read exposes no recipient rows, like any other unreadable recipient
cell; an unreadable EntryID cell is recorded as `PidTagEntryId:unreadable` (or
`PidTagRecipientEntryId:unreadable`) evidence.

### Bodies

Body records should identify body type, archive path, encoding, size, hash, and status. Raw body artefacts remain available as files in TAR; the reconstruction JSONL additionally embeds exact base64 bytes so a consumer can rebuild the message without reopening the PST.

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
