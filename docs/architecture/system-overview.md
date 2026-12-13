# PSTD System Overview

_Last reviewed: 14 December 2026._

## Purpose

Describe the implemented PSTD architecture, current extraction flow, validated boundaries, and the remaining path to reliable email reconstruction.

## System direction

PSTD is a Rust-first PST parser and extraction engine. It reads PST structures directly, produces deterministic structured TAR/JSONL output, and records explicit partial/unsupported states. Python is an operator wrapper. Snowflake, UI, search, analytics, and graph systems are future consumers and do not parse PST internals.

## Runtime flow

```text
CLI / Python wrapper
  -> validated runtime configuration
  -> bounded PST reader
  -> header and root selection
  -> BBT/NBT traversal
  -> block, node, and subnode loading
  -> Heap-on-Node / BTH / Property Context / Table Context parsing
  -> folder, message, property, body, recipient, threading, and attachment projections
  -> extraction engine
  -> TAR shards + JSONL records + summaries + progress diagnostics
```

## Parsing layers

| Layer | Responsibility | Current maturity |
|---|---|---|
| Bounded I/O | Positional single-syscall range-checked file reads and checked arithmetic. | Implemented |
| Header/root | Unicode, ANSI v14/v15, and OST 2013 layout dispatch, capability envelopes, and safe root selection. | Implemented and fixture validated |
| NDB traversal | O(1)-indexed BBT/NBT pages (up to 262,144 pages), block lookup, NDB crypto transforms (methods 0/1/2), Unicode 16-byte block trailer CRC/size verification, logical nodes, subnodes, and bounded XBLOCK/XXBLOCK data trees. | Implemented with guards; Unicode CRC verified; ANSI/4K trailer checks remain open |
| Heap-on-Node and BTH | Single-block and multi-block heap allocation lookup, multi-level B-tree-on-heap maps, and exact PtypObject HNID preservation. | Implemented and reused by property, table, and embedded-object paths |
| Property Context | Selected MAPI property lookup, subnode/data-tree value resolution (`property_source`), XBLOCK/XXBLOCK data-tree Property Contexts (`pc_tree`), and String8 code-page decoding. | Implemented for the validated subset |
| Table Context | General structured reader (`tc_reader`): multi-block heaps, multi-level row-index BTHs, heap- or subnode-backed row matrices, column-tag lookup, and MSB-first existence bitmaps. | Implemented for folder contents, recipients, and attachment-table reconciliation |
| Semantic extraction | NBT-parent nested folder hierarchies, message discovery (up to 100k candidates), class-aware item routing, bodies, table-only recipients, threading, attachment extraction and reconciliation, bounded method-5 embedded children, and inline-CID correlation. | Materially functional on approved and synthetic fixtures; broad producer coverage remains Partial |
| Reporting & output | Buffered TAR shards, canonical JSONL (`email_content.jsonl`, `attachment_text.jsonl`, `cid_references.jsonl`, `headers.jsonl`, `items.jsonl`, `evidence.jsonl`), stable attachment storage/retrieval, and non-canonical EML/mailbox/MSG/Thunderbird/typed adapters. | Implemented with deterministic output and fail-closed statuses |

## Current Table Context recipient flow

```text
validated TC heap (single-block or multi-block via tc_reader)
  -> TCINFO column descriptors
  -> single- or multi-level row-index BTH
  -> subnode-backed or heap-backed row matrix
  -> MSB-first cell existence bitmap check
  -> column-tag cell addressing (role, display name, email address, SMTP address)
  -> Heap-on-Node / subnode string resolution with code-page decoding
  -> row-aligned recipient record assembly
```

Recipients come strictly from each message's recipient table (`tc_reader` read by column tag); the legacy evidence-selected recipient fallback was removed in ROBUST-07. The original fixture publishes four complete recipient records, Tika publishes nine directly owned SMTP recipient records (including two recovered via XBLOCK data-tree Property Contexts and one isolated embedded child), ANSI Stage B publishes its recipient from subnode `0x692`, and synthetic tests verify 300-recipient tables.

## Embedded-message flow

```text
method-5 attachment Property Context
  -> preserved PtypObject HID
  -> exact 8-byte Nid + ulSize allocation
  -> normal-message NID validation
  -> exactly one NID match in the outer message's loaded subnode scope
  -> child Property Context + isolated child subnode subtree
  -> separate message/body/direct-recipient records
  -> parent attachment embedded_message_key link
```

Zero, duplicate, malformed, wrong-type, missing-block, or invalid-heap candidates produce no child. Nested child attachments and generated EML payload materialisation remain separate boundaries.

## Extraction and output boundaries

The parser layer owns byte interpretation and validated evidence. The extraction layer converts validated evidence into domain records. The output layer serialises records and raw body/attachment artefacts without reinterpreting PST bytes.

```text
Parser evidence
  -> extraction/domain records
  -> output contract
  -> TAR + JSONL
```

Diagnostics are not automatically part of the canonical data contract. A diagnostic becomes output data only after its semantic meaning, completeness behaviour, and stable record shape are explicitly validated.

## Canonical output

```text
<output-root>/
  run_summary.json
  progress.jsonl
  archives/
    <pst-id>_000001.tar
```

A TAR shard can contain:

```text
_pstfast/
  summary.json
  manifest.jsonl
  errors.jsonl
  folder_inventory.jsonl
  extraction_warnings.jsonl
  run_config.json

data/
  input_capability.json
  folders.jsonl
  items.jsonl
  item_routing_counts.jsonl
  messages.jsonl
  headers.jsonl
  recipients.jsonl
  message_references.jsonl
  bodies.jsonl
  email_content.jsonl
  attachments.jsonl
  attachment_text.jsonl (opt-in)
  cid_references.jsonl
  evidence.jsonl
  selected_mapi_properties.jsonl
bodies/
attachments/
```

The presence of a file family in the contract does not imply complete extraction coverage for every PST layout.

## Safety model

- All offsets, lengths, counts, row widths, and reference arithmetic are bounded.
- Ambiguous candidates remain unavailable rather than being selected heuristically.
- Internal table properties are excluded from user-readable value selection.
- Property identity and type are preserved through semantic decoding.
- Row-aligned records require equal complete evidence sequences.
- Partial values are suppressed after any validation failure.
- Cycle and depth guards bound recursive traversal.
- Public diagnostics exclude private payload bytes.

## Current limitations

- Fixture evidence is narrow and no controlled Microsoft Purview export is yet admitted; this does not establish general PST compatibility.
- ANSI/OST support is Partial: controlled Stage-A/B/C fixtures pass, but Stage-C attachment discovery still requires Unicode-width SLBLOCKs (#642) and broad ANSI/OST producer coverage remains open.
- Block trailer CRC verification covers Unicode payload blocks only; ANSI/4K-page files and raw reads bypassing the payload loader are not covered.
- Large Tika bodies that remain present-but-unresolved (#639), nested attachment-table reconciliation inside embedded messages, and remaining super-linear paths (#618) remain open.
- Structured output and `email_content.jsonl` are not yet sufficient to claim lossless or RFC-complete EML reconstruction across arbitrary PSTs.

## Evolution path

The active architecture should evolve by wiring already validated evidence into complete extraction behaviours. New abstractions are justified only when they unlock an observable field or remove a demonstrated correctness blocker.
