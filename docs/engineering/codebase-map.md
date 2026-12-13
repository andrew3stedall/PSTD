# PSTD Codebase Map

_Last reviewed: 14 December 2026._

## Purpose

Map the current repository to its runtime, parser, extraction, output, test, and documentation responsibilities.

## Top level

| Path | Responsibility |
|---|---|
| `Cargo.toml` | Rust crate, binary, dependencies, and feature configuration. |
| `src/main.rs` | Binary entrypoint. |
| `src/lib.rs` | Library exports. |
| `python/` | Thin Python operator wrapper. |
| `docker/` | Local container packaging. |
| `tests/` | Integration, regression, CLI, output-contract, synthetic PST, and fixture-oriented tests. |
| `tools/` | Standalone fixture-only emitters (`ansi_fixture.rs`, `synthetic_pst.rs`). |
| `examples/` | Reproducible benchmarks (`content_output_benchmark.rs`, `index_lookup_benchmark.rs`). |
| `scripts/` | Public fixture progress, ANSI validators, and benchmark helpers. |
| `docs/` | Current guidance, agent conventions (`docs/agents/`), plus historical milestone/PQ/vertical evidence. |
| `.agents/skills/` | Repository-scoped planning, execution, and vendored engineering skills (symlinked to `.claude/skills/`). |
| `.github/workflows/` | CI, fixture validation, and artifact generation. |

## Command, configuration, and engine

| Path | Responsibility |
|---|---|
| `src/cli.rs` | `inspect`, `extract`, `batch`, and `version` command surface. |
| `src/config.rs` | Runtime configuration derived from CLI arguments. |
| `src/engine/` | Extraction orchestration, including separate embedded-child message/body/recipient publication. |
| `src/progress.rs` | Structured progress events. |
| `src/error.rs` | Shared error and status types. |
| `src/hexenc.rs` | Dependency-free lookup-table hexadecimal encoding. |
| `src/eml.rs`, `src/bin/pstd-eml.rs`, `src/bin/pstd-rtf.rs` | Non-canonical EML assembly and standalone RTF inspection binaries. |

## Core PST storage and traversal

| Path | Responsibility |
|---|---|
| `src/pst/reader.rs` | Bounded positional random-access reads. |
| `src/pst/header.rs`, `layout.rs`, `capability.rs` | PST/OST header metadata, Unicode/ANSI/OST layout dispatch, and input capability envelopes. |
| `src/pst/crypto.rs` | Table-driven NDB crypto transforms (methods 0, 1, and 2). |
| `src/pst/primitives.rs` | Typed PST identifiers and references. |
| `src/pst/binary.rs` | Checked little-endian decoding helpers. |
| `src/pst/trailer.rs` | Page and block trailers, including Unicode 16-byte block CRC/size verification. |
| `src/pst/bbt.rs`, `nbt.rs`, `lookup_index.rs` | Block and Node B-tree traversal with `nidParent` parsing and lazily built O(1) lookup indexes. |
| `src/pst/block.rs`, `data_tree.rs` | Bounded block loading, CRC verification, and `0x0101`/`0x0201` XBLOCK/XXBLOCK data-tree assembly. |
| `src/pst/logical.rs` | Logical node access. |
| `src/pst/node_payload.rs` | Node payload resolution. |
| `src/pst/subnodes.rs` | Subnode traversal, guards, Unicode/ANSI SLENTRY projection, and isolated loaded-subtree selection. |
| `src/pst/payload.rs` | Payload decoding and structural admission. |
| `src/pst/status_marker.rs` | Single-pass status-string counter summation. |
| `src/pst/limits.rs` | Parser limits (100k candidates, 262,144 B-tree pages), depth limits, and safety bounds. |
| `src/pst/inspect.rs` | Inspect summary and diagnostics. |

## Heap, property, and table parsing

| Path | Responsibility |
|---|---|
| `src/pst/heap.rs` | Heap-on-Node allocation parsing and lookup. |
| `src/pst/bth.rs` | Generic B-tree-on-heap parsing with PtypObject HNID preservation before dereference. |
| `src/pst/property_context.rs`, `pc_tree.rs`, `property_source.rs` | Single-block and XBLOCK/XXBLOCK data-tree Property Context parsing, subnode-backed value resolution, and selected property extraction. |
| `src/pst/tc_reader.rs` | General structured Table Context reader (multi-block heaps, multi-level BTHs, subnode/heap row matrices, column-tag addressing, MSB-first bitmaps). |
| `src/pst/table_context.rs` | General Table Context boundaries. |
| `src/pst/tcinfo.rs` | TCINFO root and column descriptors. |
| `src/pst/tc_bth.rs` | Table Context row-index BTH handling. |
| `src/pst/tc_heap.rs` | Validated Table Context heap resolution. |
| `src/pst/tc_subnode_rows.rs` | Shared validated row-storage resolution for subnode-backed and heap-backed matrices. |
| `src/pst/tc_row_payload_candidates.rs` | Bounded row-payload candidate selection. |
| `src/pst/tc_row_offsets.rs` | Absolute row offset derivation. |
| `src/pst/tc_row_mode.rs` | Validated direct/ordinal row-address mode selection. |
| `src/pst/tc_row_transport.rs` | Coupled row payload and validated offsets. |
| `src/pst/tc_row_resolution_transport.rs` | Bridge from row resolution to validated transport. |
| `src/pst/tc_row_transport_metadata.rs` | Bounded transport reporting. |
| `src/pst/tc_descriptor_evidence.rs` | Descriptor/bitmap evidence and mapping validation. |
| `src/pst/tc_fixed_width_evidence.rs` | Bounded fixed-width row evidence. |
| `src/pst/tc_fixed_width_projection.rs` | End-to-end supported scalar projection. |
| `src/pst/tc_fixed_width_diagnostic.rs` | Stable bounded diagnostic representation. |
| `src/pst/tc_property_classification.rs` | Authoritative classification of known Table Context properties. |

## Recipient extraction

| Path | Responsibility |
|---|---|
| `src/pst/recipients.rs` | Recipient domain helpers and output foundations. |
| `src/pst/tc_recipient_identity_reference.rs` | Extract recipient identity HNID references from validated rows. |
| `src/pst/tc_recipient_identity_string.rs` | Resolve and decode heap-resident recipient strings. |
| `src/pst/tc_recipient_identity_projection.rs` | Compose row transport, reference extraction, and string resolution. |
| `src/pst/tc_recipient_identity_diagnostic.rs` | Bounded recipient identity diagnostics and value-kind classification. |
| `src/pst/tc_recipient_records.rs` | Assemble row-aligned role/name records and complete role/name/address/address-kind records. |
| `src/pst/tc_complete_recipient_projection.rs` | Project display names and preferred addresses from one validated row source and assemble complete records. |
| `src/pst/tc_message_recipient_selection.rs` | Select exactly one directly attributed validated recipient projection per message. |
| `src/pst/tc_message_recipient_output.rs`, `tc_message_recipients.rs` | Convert selected projections into stable structured `RecipientRecord` rows. |
| `src/pst/tc_reporting.rs` | Production Table Context diagnostic integration. |
| `src/pst/tc_extraction_reporting.rs`, `tc_run_reporting.rs`, `tc_probe_collection.rs` | Aggregate and publish Table Context evidence. |

## Other extraction domains

| Path | Responsibility |
|---|---|
| `src/pst/folder_tree.rs`, `folders.rs` | Folder classification, NBT-parent nested path reconstruction, and folder records. |
| `src/pst/message_table.rs`, `message_table_membership.rs`, `message_ownership.rs`, `message_metadata.rs`, `messages.rs` | Physical contents-table membership, message discovery, metadata, and records. |
| `src/pst/item_envelope.rs`, `item_routing.rs`, `evidence.rs`, `header_projection.rs`, `embedded_graph.rs` | Typed folder/item envelopes, class-aware routing, provenance evidence, stored-header projection, and bounded embedded-message graphs. |
| `src/pst/mapi.rs` | O(1)-indexed MAPI property registry and String8/Unicode code-page decoding. |
| `src/pst/rtf.rs` | Direct/MELA/LZFu RTF decoding and validated `\fromhtml1` HTML recovery. |
| `src/pst/attachments.rs`, `attachment_table.rs` | Attachment metadata/table foundations, attachment-table reconciliation, and by-value/reference payload evidence. |
| `src/pst/attachment_property_context.rs` | Filename/unnamed Property Context attachments, direct/data-tree/OLE payloads, and strict method-`5` object-wrapper resolution. |
| `src/pst/threading.rs` | Threading and reference helpers. |
| `src/pst/compatibility.rs`, `compatibility_m21.rs` | Fixture-backed compatibility classification. |

## Output

| Path | Responsibility |
|---|---|
| `src/output/tar_writer.rs` | 256 KiB buffered TAR shard creation with close-then-rename publication. |
| `src/output/jsonl_writer.rs` | JSONL serialisation. |
| `src/output/metadata.rs` | Canonical output record types, including optional attachment-to-embedded-message links. |
| `src/output/reconstruction.rs` | Streaming `email_content.jsonl` generation and `reconstruct_email` EML helper. |
| `src/output/attachment_store.rs`, `attachment_index.rs`, `attachment_text.rs` | Stable attachment storage (`archive\|disk\|both\|none`), borrowed lookup indexes, ID-based retrieval, and opt-in Office Open XML/PDF plain-text extraction. |
| `src/output/cid.rs`, `headers.rs`, `mime.rs`, `special.rs` | Inline-CID correlation, header/MIME projections, RFC 2047/2231 encoding, and special-item records. |
| `src/output/mailbox.rs`, `msg.rs`, `thunderbird.rs`, `contact.rs`, `calendar.rs`, `non_mail.rs` | Non-canonical mbox/MH/KMail/MSG/Thunderbird/vCard/iCalendar/vJournal output adapters. |
| `src/output/ids.rs` | Stable identifier generation, including child keys derived from parent attachment identity and object NID. |
| `src/output/paths.rs` | Safe deterministic archive paths and path-confinement checks. |
| `src/output/summary.rs` | Extraction and run summaries. |

## Where to start

| Work | First files |
|---|---|
| Current capability or blocker | `README.md`, `docs/product/project-status.md` |
| Fixture evidence | `docs/operations/public-pst-progress-log.md`, workflow artifacts |
| Table Context parsing | `src/pst/tcinfo.rs`, `tc_heap.rs`, row transport modules |
| Recipient extraction | recipient identity modules, `tc_recipient_records.rs`, `tc_reporting.rs` |
| Structured output | `src/output/`, `docs/data/pstd-v1-output-contract-summary.md` |
| Validation | `docs/operations/local-validation.md`, `.github/workflows/` |

## Boundaries

Parser modules interpret bytes; extraction modules create semantic records; output modules serialise records. Python must not parse PST internals. Downstream systems must consume output rather than reopening PST files. Unsupported structures must remain explicit rather than being hidden by fallback heuristics.
