# PSTD Compatibility Matrix

_Last reviewed: 14 December 2026._

## Purpose

Track compatibility by independently testable capability and approved fixture. Passing one PST must not be treated as evidence that the same capability works across the wider PST format or across Microsoft Purview exports.

## Status definitions

| Status | Meaning |
|---|---|
| **Exact** | Fixture output is locked by counts, ownership, byte lengths, hashes, MIME structure, or equivalent deterministic evidence. |
| **Observed** | The capability is present in structured output but is not yet protected by a complete exact regression contract. |
| **Partial** | Some required evidence is extracted, but the object cannot yet be represented completely. |
| **Unsupported** | PSTD identifies the boundary and does not emit a misleading substitute. |
| **Not exercised** | The fixture does not contain suitable evidence for the capability. |
| **Not admitted** | No approved fixture exists yet for the producer/corpus lane. |
| **Unknown** | The fixture has not yet been assessed for the capability. |

## Approved fixture coverage

| Capability | Original public fixture | Apache Tika `testPST.pst` | Controlled Microsoft Purview corpus | Required next evidence |
|---|---|---|---|---|
| Unicode PST header and root discovery | Exact | Exact | Not admitted | First immutable Purview Unicode export, then additional exports and large files |
| ANSI PST header diagnostics | Not exercised | Not exercised | Not exercised | Controlled Stage-A/B/C fixtures (`tools/ansi_fixture.rs`) are exact; broader external ANSI corpus remains unproven |
| ANSI PST root traversal and extraction | Unsupported | Unsupported | Not exercised | Partial: controlled Stage-A container, Stage-B message (table-read recipient), and Stage-C attachment shapes pass; Stage-C still requires Unicode-width SLBLOCK (#642) and broad ANSI producers remain unproven |
| Folder hierarchy | Exact | Exact: eight folder records with NBT-parent nesting (`/Début du fichier de données Outlook/Éléments supprimés`) and seven physical message owners | Not admitted | Synthetic 1,200-message nested/non-ASCII hierarchy is exact; Purview multi-folder corpora remain unadmitted |
| Message discovery | Exact: 1 message | Exact: 8 messages including two data-tree PC messages and one embedded child | Not admitted | Synthetic 72- and 1,200-message discovery is exact (up to 100k candidate ceiling); Purview inventory remains unadmitted |
| Subject and sender metadata | Exact | Exact for validated messages (including two data-tree PC messages recovered by ROBUST-07) | Not admitted | Purview Unicode subjects, producer-specific combinations, and encodings |
| Transport or FILETIME Date | Exact | Exact for emitted parent and child | Not admitted | Purview conflicting-Date and missing-Date cases |
| Message-ID | Exact | Exact where present | Not admitted | Purview present, missing, malformed, and duplicate Message-ID cases |
| Direct To recipients | Exact | Exact (column-tag Table Context reader) | Not admitted | Synthetic 300-recipient table is exact; Purview Table Context layouts remain unadmitted |
| Cc recipients | Exact | Observed | Not admitted | Exact multi-message Purview Cc evidence |
| Bcc recipients | Exact | Not exercised | Not admitted | Controlled Purview Bcc evidence |
| SMTP addresses | Exact | Exact for all 9 rows (column-tag reader + MSB-first bitmap + data-tree PC) | Not admitted | Purview SMTP-native and Exchange combinations |
| Legacy Exchange/native addresses | Not exercised | Exact preservation for native sender; all 9 recipients resolve to SMTP | Not admitted | Purview authoritative SMTP mapping evidence and explicit unresolved cases |
| Plain-text body | Exact | Exact for validated payloads (4 files / 816 bytes); large unresolved Tika bodies tracked in #639 | Not admitted | Synthetic 60 KB subnode-backed body is exact; Purview encodings and large bodies remain unadmitted |
| HTML body recovered from RTF | Exact | Unsupported for invalid four-byte child/parent values | Not admitted | Independent valid Purview HTML and RTF evidence |
| Plain-text-only attachmentless EML | Not exercised | Historical 453-byte baseline superseded by 17,032-byte attachment-bearing child EML | Not admitted | Independently validated ordinary Purview plain-only messages |
| Multipart alternative EML | Exact: 956-byte historical baseline (current `pstd-eml` adds validated synthetic body attachments when present) | Not exercised on current Tika message | Not admitted | Purview messages with independently valid plain and HTML forms |
| By-value attachment metadata | Not exercised | Exact for 3 records (DOCX, method-5 child, child attachment) | Not admitted | Synthetic 25-attachment and zero-byte cases are exact; Purview multi-attachment corpora remain unadmitted |
| By-value attachment payload | Not exercised | Exact: 11,862-byte DOCX + child attachment (40,756 bytes total across 3 payloads) | Not admitted | Generic direct/data-tree extraction implemented; Purview formats, non-ASCII filenames, and larger payloads remain unadmitted |
| Multipart mixed EML | Not exercised | Deterministic parent EML with DOCX and recovered 17,032-byte `message/rfc822` parts | Not admitted | Multiple Purview attachments and mixed HTML body |
| Method-5 embedded-message link | Not exercised | Exact: one separately owned child with exact standalone EML and payload | Not admitted | Additional Purview producer/layout evidence |
| Embedded-message attachment payload | Not exercised | Exact: 17,032-byte `message/rfc822`, byte-identical to standalone child EML | Not admitted | Additional Purview layouts and bounded recursion |
| Nested embedded messages | Not exercised | Child attachment subnodes walked under depth budget | Not admitted | Controlled Purview recursive fixture and nested attachment-table reconciliation |
| Inline attachments and Content-ID | Not exercised | Not exercised | Not admitted | Dedicated synthetic inline-CID fixture (`fixtures/inline-cid/`) is exact against `readpst`; Purview inline CID remains unadmitted |
| Contacts | Not exercised | Unknown | Not admitted | Canonical `ContactRecord` + vCard projection implemented; synthetic contact scenario tested; Purview contact fixture unadmitted |
| Distribution lists | Not exercised | Unknown | Not admitted | Typed Purview distribution-list fixture |
| Appointments and recurrence | Not exercised | Unknown | Not admitted | Canonical `CalendarRecord` + iCalendar projection implemented; synthetic appointment scenario tested; Purview fixture unadmitted |
| Tasks, notes, and journals | Not exercised | Unknown | Not admitted | Canonical `NonMailRecord` + vJournal projection implemented; Purview non-mail fixtures unadmitted |
| Malformed or truncated PST handling | Partial bounded parser tests | Partial bounded parser tests | Not admitted | Unicode block trailer CRC checks (#624), attachment-table reconciliation (#625), and synthetic fault scenarios are exact; Purview corrupt derivatives remain unadmitted |
| Ambiguous ownership rejection | Exact focused tests | Exact for duplicate embedded-child rejection | Not admitted | Purview duplicate, cross-scope, and conflicting ownership cases |
| Encrypted or unsupported exports | Partial diagnostic boundaries | Partial diagnostic boundaries | Not admitted | NDB crypto methods 0/1/2 and opaque encrypted-body preservation implemented; Purview encrypted evidence remains unadmitted |
| Deterministic output | Exact | Exact: 796,160-byte canonical TAR, deterministic inline/external EMLs and `email_content.jsonl` | Not admitted | Two byte-identical PSTD runs for every admitted Purview fixture |
| Completeness accounting | Partial fixture-specific counts | Exact fixture-specific counts + truncation/checksum/missing-attachment statuses | Not admitted | Exact Purview counts plus explicit unavailable, unsupported, ambiguous, corrupt, and incomplete statuses |
| Large-file performance and memory | Unknown | Measured (~10 ms user CPU on Tika; PERF-01..03, SCALE-01) | Not admitted | 1,200-message synthetic and 16k-message output benchmarks pass; Purview large-file benchmarks and #618/#627 remain open |

## Current release interpretation

PSTD currently demonstrates a material Unicode email extraction path, including nested folder hierarchies, single-block and XBLOCK/XXBLOCK data-tree Property Contexts, column-tag Table Context recipients, Unicode block trailer CRC checks, attachment-table reconciliation, generic by-value and method-`5` `message/rfc822` payloads, canonical `email_content.jsonl`, stable attachment storage/retrieval, opt-in Office/PDF text projection, and deterministic inline/external EML assembly. Controlled synthetic fixtures also validate 1,200-message scale, fault containment, inline-CID correlation, and ANSI Stage-A/B/C shapes. However, none of these is a controlled Microsoft Purview export.

Microsoft Purview is the primary producer target. Every Purview capability remains **Not admitted** until immutable synthetic export bytes, provenance, redistribution basis, exact hashes, an independent inventory, repeated PSTD output, and explicit completeness statuses are committed. No single `Purview supported` state is permitted.

ANSI support remains Partial: controlled Stage-A container, Stage-B message, and Stage-C attachment shapes are validated, but Stage-C attachment discovery still requires Unicode-width SLBLOCKs (#642) and broad ANSI producer coverage is unproven.

No capability may be promoted to broadly supported solely because it passes one fixture. Promotion requires representative fixtures from more than one producer or a controlled structural corpus, exact regression evidence, and explicit malformed-input behaviour.

## Immediate sequence

1. Admit the smallest controlled Microsoft Purview Unicode export that exposes a capability not already proven by the existing fixtures.
2. Prefer multiple by-value attachments with exact ownership; otherwise select verified inline CID, authoritative Exchange-to-SMTP mapping, another embedded-message layout, or broader independent HTML/RTF evidence.
3. Lock the complete before-state with exact counts, paths, lengths, hashes, ownership, MIME structure, diagnostics, and two deterministic PSTD runs before changing parser behaviour.
4. Add deterministic corrupt and ambiguous derivatives after the corresponding clean Purview fixture is admitted.
5. Keep ANSI traversal in backlog until Purview Unicode email coverage is materially broader.

## Dependency boundary

PSTD must remain a self-contained Rust parser and EML generator. Do not add java-libpst, libpst, libpff, Apache Tika, Outlook, or another PST parser/converter as a required library, build, runtime, normal test-runtime, CI, Docker, Python-wrapper, or end-user dependency. Pinned external implementations may be used offline or in explicitly isolated fixture-generation and comparison workflows, but acceptance still requires PSTD's own deterministic output against immutable fixture bytes and exact evidence. External-tool agreement is supporting evidence, not sufficient proof.

## Maintenance rule

Every extraction pull request must update this matrix when it changes a capability state or adds fixture evidence. The pull request must state the previous status, new status, exact evidence, unsupported boundary, and next unproven case. Purview rows must remain `Not admitted` until the corresponding controlled fixture passes the full admission gate.
