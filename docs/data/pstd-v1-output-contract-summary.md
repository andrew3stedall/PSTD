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

### Calendar items

`calendars.jsonl` has one record per `IPM.Appointment` message. On the canonical
path its fields come from the appointment's named properties, read through the
PST's own Name-to-ID map (#602); a PST whose map cannot be read gets no such
fields. `field_sources` maps each field to `source:<property>`, a value read from
one property, or `derived:<properties>`, a value computed from them:

| Field | Origin |
|---|---|
| `dtstart`, `dtend` | `PidLidAppointmentStartWhole`, `PidLidAppointmentEndWhole`, UTC |
| `all_day` | `PidLidAppointmentSubType` |
| `location` | `PidLidLocation` |
| `timezone` | `PidLidTimeZoneDescription` |
| `busy_status` | `PidLidBusyStatus`: free, tentative, busy, out_of_office or working_elsewhere |
| `alarm_minutes_before` | derived: `PidLidReminderDelta`, when `PidLidReminderSet` is true; its "default" value `0x5AE980E1` is 15 minutes (`+default_sentinel` in `field_sources`), and other values above `0x5AE980DF` are not a delta ([MS-OXORMDR] 2.2.1.3) |
| `global_object_id`, `clean_global_object_id` | `PidLidGlobalObjectId`, `PidLidCleanGlobalObjectId`, uppercase hex |
| `uid` | `PidLidCleanGlobalObjectId` when it is well formed (the [MS-OXOCAL] byte array id, no instance date, and a size field matching its data) and exactly one appointment in the run has it, else a stable PSTD ID |
| `recurrence_raw` | `PidLidAppointmentRecur`, uppercase hex |
| `recurrence_rule` | derived RFC 5545 RRULE from the recurrence blob, the time zone and the start |
| `recurrence_time_zone` | `PidLidTimeZoneStruct` (biases in minutes, UTC = local + bias, and the yearly transition rules), present exactly when `recurrence_rule` is |
| `exception_dates` | derived UTC starts of cancelled occurrences |
| `occurrences` | derived UTC original start, start and end of moved or changed occurrences, with their subject, location, `busy_status`, `all_day` and `alarm_minutes_before`. `busy_status`, `all_day` and `alarm_minutes_before` are the series' own unless the occurrence overrides them, and an occurrence that turns its reminder off has no alarm; `summary` and `location` are null unless the occurrence overrides them (the iCalendar override `VEVENT` then repeats the series' own) |

A recurrence pattern is in the appointment's local time, so `recurrence_rule` is
evaluated in `recurrence_time_zone` from the pattern's own local start time, never
in UTC; that is `dtstart` converted to the zone's local time, except for a start
inside a daylight-saving gap, which only the iCalendar output shows as written. A rule is derived only with a readable `PidLidTimeZoneStruct`
and only when the pattern's first occurrence is `dtstart` and ends at `dtend`, and
the pattern's start date is itself an occurrence of the pattern; otherwise no rule,
cancelled dates or occurrences are written, and the counts stay in
`exception_status`. A monthly or yearly day 29, 30 or 31 falls on the last day of
a shorter month, as in Outlook. Status fields say what was decoded:

- `recurrence_status`: `not_recurring`, `recurrence_decoded`,
  `recurrence_rule_not_derived; reason=…` (for example `rule_needs_time_zone`,
  with `; time_zone=unavailable|malformed|end_of_day_transition`, `series_start_mismatch`,
  `series_end_mismatch`, `start_date_off_pattern` or Hijri patterns), `recurrence_malformed; reason=…` or `recurrence_unavailable; reason=…`
  (`name_to_id_map_unavailable` when the PST's map cannot be read, so no named
  property is readable; `pattern_without_recurring_flag` when `PidLidRecurring` is
  false but a pattern is stored, which is then kept raw only);
- `exception_status`: `not_applicable`, `no_exceptions`,
  `exceptions_decoded; cancelled=…; modified=…`,
  `exceptions_not_converted; reason=recurrence_rule_not_derived; …`,
  `exceptions_malformed; reason=…` or `exceptions_unavailable`;
- `alarm_status`: `alarm_decoded` (`; delta=default` for the default value), `alarm_not_set`,
  `alarm_set_delta_unavailable`, `alarm_set_delta_malformed` (a stored delta out of range)
  or `alarm_unavailable` (with `; reason=name_to_id_map_unavailable` without the map).

A pattern is rejected as malformed when a value is outside its [MS-OXOCAL] range:
a zero occurrence count, a series or instance date that is not a midnight, an end
date before the start date, a start offset past the day or an end before the start,
an exception ending before it starts, a moved occurrence that does not name a
deleted instance at the series' start time and start on a modified date (or names
the same instance as another), an override flag [MS-OXOCAL] does not define, a
sliding pattern, or a repeated deleted date. A series gets no rule when its
`Period` is outside [MS-OXOCAL] 2.2.1.44.1 (1–999 whole days, 1–99 weeks or
months, 12 months for yearly) or its `FirstDateTime` is not the value that section
computes from the start date and period (an every-weekday series, daily with a
one-week pattern, may also carry the daily value 0), or when its end is not after
its start in UTC though its local end is, as a daylight-saving gap can make it
(`series_end_not_after_start`). A series whose exceptions cannot be placed
gets no rule either (`exceptions_malformed`): a deleted or moved date the rule
does not generate (`deleted_date_off_pattern`), including one after its last
occurrence or end date; a moved occurrence that ends before it starts once
converted to UTC, as a daylight-saving gap can make it
(`exception_end_before_start`); or an occurrence with an unknown busy status or
reminder delta. A series without a rule, for any of these reasons other than
`series_start_mismatch`, whose first occurrence was deleted or moved has
`; first_occurrence_deleted` in `recurrence_status`, and the iCalendar profile
writes no `VEVENT` for it, since its start is no longer an occurrence. When the
pattern itself gives no rule, the appointment's start is taken to be the series'
start, as Outlook writes it.
A time-zone struct needs UTC offsets under 24 hours, its repeated years to agree,
and transitions at a whole minute. A transition at 23:59:59.999, which some Windows
zones use, is valid but has no whole-minute rule, so its series gets no rule and
`; time_zone=end_of_day_transition`.
A local time that a clock change skips keeps the offset from before the change, and
a repeated one is its first occurrence, as in RFC 5545.
An empty global object ID is absent.

A malformed recurrence blob never drops the item: its times and raw bytes remain.
The iCalendar profile writes these fields as `DTSTART`, `DTEND`, `LOCATION`,
`RRULE`, `EXDATE`, `VALARM`, `X-MICROSOFT-CDO-BUSYSTATUS` (`FREE`, `TENTATIVE`,
`BUSY`, `OOF` or `WORKINGELSEWHERE`) and `X-MICROSOFT-CDO-ALLDAYEVENT`, one
`VEVENT` with `RECURRENCE-ID` per moved occurrence, and `X-PSTD-DERIVED` naming
the derived properties. A recurring series has a `VTIMEZONE` built from its
`PidLidTimeZoneStruct`, and its `DTSTART`, `DTEND`, `EXDATE` and `RECURRENCE-ID`
carry that `TZID` in local time; the series' `DTSTART` and `DTEND`, `EXDATE` and
`RECURRENCE-ID` use the pattern's own local wall time, so a time inside a
daylight-saving gap still matches the instance the rule generates. Each moved
occurrence's `VEVENT` repeats its busy status, all-day flag and `VALARM`, since it
replaces the instance, and its `X-PSTD-DERIVED` names `TRIGGER` when it has one.
An event has a `DTEND` only when it has a start and its end is after it (RFC 5545
3.6.1), and one without a start has no `VALARM`. The profile's
`calendar-profile-status.json` gives `record_count`, `event_count` (every
`BEGIN:VEVENT` line written) and `recurrence_status_counts`, the records by the leading part
of their `recurrence_status`. Lines are folded at 75 octets. Meeting requests,
responses and cancellations, attendees, and linking schedule messages to their
series are not yet decoded, and all-day events are written as date-times, not
`VALUE=DATE`.

### Table evidence

For each top-level message with a recipient table (subnode `0x692`) or attachment
table (subnode `0x671`), `data/evidence.jsonl` has one `evidence_kind=table_context`
row. Its `status` is either `table_parsed; rows=…; columns=…; cells=…;
unresolved_cells=…; width_mismatch_cells=…` or `table_structure_unreadable;
reason=…`. A table that cannot be read structurally gives only this row, never a
partial set of cells. That includes:

- a message subnode tree that cannot be read, or that names the table more than
  once (`reason=subnode lookup failed: …`);
- a table that repeats a column tag, or a row-matrix row that does not start with
  the `dwRowID` its row-index entry gives;
- a table whose columns are not laid out as [MS-PST] 2.3.4.1 and 2.3.4.4.1 require: the
  4-byte row id and row version columns at offsets 0 and 4 with existence bits 0
  and 1, no two columns sharing bytes, columns listed in ascending tag order, each
  8- or 4-byte, 2-byte and 1-byte column within its TCINFO region (no other widths)
  and starting on a 4-byte (8- and 4-byte cells) or 2-byte boundary, a 4-byte
  region that ends on a 4-byte boundary and a 2-byte region of whole 2-byte cells,
  and a cell existence bitmap of exactly one bit per column;
- a row-matrix block holding more than 8,176 (Unicode) or 8,180 (ANSI) bytes, rows
  larger than such a block, a block other than the last that does not hold exactly
  as many whole rows as fit or is not 8,192 bytes with its trailer and alignment
  (it holds 8,112 (Unicode) or 8,116 (ANSI) bytes or fewer), or a last block that
  ends with part of a row (dead space at the end of a last data block, too few bytes
  for another row in the block its trailer and 64-byte alignment make, is ignored,
  as [MS-PST] 2.3.4.4 requires);
- row-matrix data blocks that hold another number of bytes than an XBLOCK above
  them (the root or one under an XXBLOCK) declares in its `lcbTotal`;
- a row matrix with rows the row index does not name, that cannot be read even
  though the row index is empty, or that is stored (a nonzero `hnidRows`) but holds
  no rows.

The recipient and attachment records still read the indexed rows of a table that
only fails the layout, block or row-count checks, unless another column is stored over
the row id and a block is too large, rows are larger than any block, or a block other
than the last is not full: no row's `dwRowID` can then show where the rows belong, so
the table is not read at all. A partial row at the end of the last block moves no row,
so the rows before it are still read. A message with no table subnode
has no row.

A parsed table then has one `evidence_kind=table_cell` row per cell that the row's
cell-existence bitmap marks as set, in row then column order. A cell that is not set
has no row, so a missing value is never shown as zero or empty. The `source_ref` ends
`:row_<index>:row_id_0x<id>:column_0x<tag>`, where `<index>` is the row's position in
row-matrix (`dwRowIndex`) order. Cell rows carry the same identity, typed value and `named_property`
fields as property rows. Fixed-width types are read from the row. Strings, binary,
GUIDs and multi-valued types are 4-byte HNIDs resolved through the heap or the
table's subnodes; a set cell whose HNID is 0 is an empty value. A `PtypObject` cell
that is a heap ID resolves to its 8-byte object descriptor (an ID of 0 is
unresolved, and an allocation of another size is a width mismatch); a subnode NID is kept as stored. Cells of unclassified types (`PtypUnspecified`, `PtypNull` or unknown codes)
are kept as stored and never dereferenced. Their `status` is one of these:

- `cell_present`;
- `cell_reference_unresolved`, with `decode_status=hnid_unresolved` and the stored
  4-byte reference as raw bytes, when the heap allocation or subnode cannot be found
  or loaded within limits;
- `cell_column_width_mismatch`, with `decode_status=malformed_length`.

### Contacts

`contacts.jsonl` holds one record per contact or distribution list
(`IPM.Contact`, `IPM.DistList` and their subclasses, in any case), with fields copied from the
item's own properties ([MS-OXOCNTC]); nothing is composed or guessed, and a field
the item does not store, or stores blank, is null. Named properties are read
through the PST's own Name-to-ID map. `field_sources` names the property every
present field came from:

| Field | Source |
|---|---|
| `display_name`, `given_name`, `middle_name`, `surname`, `name_prefix`, `generation`, `initials`, `nickname` | `PidTagDisplayName`, `PidTagGivenName`, `PidTagMiddleName`, `PidTagSurname`, `PidTagDisplayNamePrefix`, `PidTagGeneration`, `PidTagInitials`, `PidTagNickname` |
| `company`, `department`, `job_title`, `office_location` | `PidTagCompanyName`, `PidTagDepartmentName`, `PidTagTitle`, `PidTagOfficeLocation` |
| `business_phone`, `home_phone`, `mobile_phone`, `business_fax` | `PidTagBusinessTelephoneNumber`, `PidTagHomeTelephoneNumber`, `PidTagMobileTelephoneNumber`, `PidTagBusinessFaxNumber` |
| `home_address`, `business_address` | the home (`PidTagHomeAddress*`) and business (`PidTagStreetAddress`, `PidTagLocality`, `PidTagStateOrProvince`, `PidTagPostalCode`, `PidTagCountry`) parts, each as stored |
| `emails` | slots 1 to 3, each with the display name, address type and address `PidLidEmailN*` stores; a slot with none is left out |
| `file_as`, `instant_messaging`, `web_page` | `PidLidFileUnder`, `PidLidInstantMessagingAddress`, `PidLidHtml` |
| `birthday_utc` | `PidTagBirthday`, a UTC time as stored, not a calendar date |
| `categories` | `PidNameKeywords`, in stored order |
| `distribution_list_name`, `distribution_list_member_count` | `PidLidDistributionListName`, and how many entries `PidLidDistributionListMembers` stores (the members are not yet decoded) |

`full_name` is the display name, and `email` and `address_type` are the first
e-mail slot with an address. `status` is `contact_source_fields`,
`contact_fields_unavailable` (no field stored, and `authoritative` false) or
`contact_fields_not_read`. The vCard profile writes `FN` (the display name, else the file-as
name), `N`, `NICKNAME`, `TITLE`, `ORG`, `TEL`, `EMAIL` (typed by the stored address
type), `ADR`, `URL`, `BDAY` as a date-time, `CATEGORIES`, `X-PSTD-FILE-AS` and
`X-PSTD-IM`, each only when stored. Distribution-list members, contact photos,
other phone and address slots, and tasks, journals and reports (also #608) are not
yet decoded.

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
