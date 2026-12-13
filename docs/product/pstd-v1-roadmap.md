# PSTD Roadmap

_Last reviewed: 14 December 2026._

## Objective

Deliver reliable, evidence-backed email extraction from Microsoft Purview Unicode PST exports before investing in downstream systems or lower-value format breadth. Progress is measured by new correct observable extraction and EML behaviour on approved fixtures while preserving bounded, deterministic, fail-closed behaviour.

## Roadmap principles

- Prioritise end-to-end extraction capability over parser infrastructure for its own sake.
- Treat Microsoft Purview Unicode exports as the primary producer target.
- Implement the smallest coherent vertical slice that exposes new behaviour.
- Prefer representative corpus breadth over abstractions that do not change observable extraction.
- Fail closed when bounds, types, references, ownership, encodings, recursion, or completeness do not validate.
- Preserve existing stable identifiers and deterministic fixture output unless an intentional contract change is documented.
- Re-run every approved fixture after each milestone and revise the next milestone from measured artifacts.
- Treat contacts, appointments, tasks, journals, and distribution lists as typed non-mail objects rather than forcing them into EML.
- Keep PSTD self-contained. External PST implementations may support isolated fixture generation and comparison but cannot become required shipped dependencies.
- Keep Snowflake, UI, search, analytics, semantic search, and graph work parked.

## Completed foundation

### Product and parser foundation

M1-M25 and PQ1-PQ74 are complete. The repository has a Rust CLI, Python wrapper, Docker packaging, structured TAR/JSONL output, stable IDs, batch/resume, diagnostics, bounded PST traversal, Heap-on-Node/BTH/Property Context/Table Context decoding, row transport, and selected MAPI values.

### Original fixture email path

The approved original fixture emits four exact To/Cc recipients and validated plain text and HTML recovered from RTF. Its historical body-only projection is a deterministic 956-byte `multipart/alternative` EML; current standalone `pstd-eml` additionally projects validated RTF and opaque encrypted body payloads as synthetic attachments.

### Tika attachment and embedded-message path

Current merged baseline (through ATT-11 and ROBUST-07):

- eight folders (with `Éléments supprimés` nested under `/Début du fichier de données Outlook` via NBT parent IDs) and seven exact top-level physical message owners;
- eight messages including two data-tree Property Context messages with recovered subject/sender and one separately linked method-5 child;
- nine directly owned SMTP recipient records read from recipient tables by column tag;
- 11 body records with four valid body payloads totalling 816 bytes (large Tika bodies that remain present-but-unresolved are tracked in #639);
- three attachment records and three exact attachment payloads totalling 40,756 bytes (including the 11,862-byte DOCX and 17,032-byte embedded child);
- deterministic inline and external EML assembly, with the method-5 `message/rfc822` payload byte-identical to the 17,032-byte standalone child EML;
- fail-closed rejection of missing, mismatched, duplicate, nested, ambiguous, and unsafe child candidates.

### ANSI structural and controlled fixture baselines

ANSI v14/v15 and OST 2013 structural page/index dispatch and NDB crypto transforms are integrated, and `tools/ansi_fixture.rs` validates controlled Stage-A container, Stage-B message, and Stage-C attachment shapes (updated to MS-PST leaf BIDs, heap Property Contexts, and subnode `0x692` recipient tables in ROBUST-08). Stage-C attachment discovery still requires a Unicode-width SLBLOCK (#642), and broader ANSI producer/item compatibility remains Partial.

### Scale, performance, and parser robustness (ATT-11, PERF-01..03, SCALE-01, FIXTURE-01, ROBUST-01..08)

- Canonical `email_content.jsonl`, stable attachment storage/retrieval (`archive|disk|both|none`), and opt-in Office Open XML/PDF plain-text extraction (`--attachment-text office-pdf`).
- O(1) NBT/BBT lookup indexes, positional reads, 47× faster 16k-message content output, ~2× lower fixture extraction CPU time, 2.69 MB stripped release binary, and lifted 100,000-item / 262,144-page ceilings.
- Deterministic synthetic Unicode PST generator (`tools/synthetic_pst.rs`) and manifest test suite (`tests/synthetic_pst.rs`), with all original reader-gap exclusions (#622–#626, #629) now closed by subnode and data-tree Property Contexts, general column-tag Table Contexts, NBT-parent folder nesting, Unicode block trailer CRC checks, and attachment-table reconciliation.

### Comparison corpus baseline

PR #491 records the java-libpst fixture's deterministic fail-closed result: 25 folders, 9 message metadata records, 12 body records, 0 recipients, 22 attachment metadata records, 0 materialised payloads, 0 validated `IPM.Note*` classes, and 0 EML files.

## Current milestone

### Tracked parser/scale follow-ups and first controlled Microsoft Purview Unicode export

With the initial synthetic robustness wave (ROBUST-01 through ROBUST-08), output/index performance work (PERF-01 through PERF-03), and scale ceilings (SCALE-01) merged, remaining tracked engineering follow-ups are:

- resolving large Tika body values that remain present-but-unresolved (#639);
- supporting ANSI-width SLBLOCKs in attachment discovery so Stage-C ANSI fixtures become fully spec-valid (#642);
- closing remaining super-linear paths in large-mailbox extraction (#618) and recording scale measurements (#627);
- admitting the first controlled, redistributable Microsoft Purview Unicode PST export (below).

### Readpst parity release gate

RP-M6-01 through RP-M6-03 are merged with controlled input, crypto, hardening, and
determinism evidence. RP-M7-01 reviewed the live matrix, RP-M7-02 recorded the pinned
oracle and E4 admissibility blockers, and RP-M7-03 published the final decision:
NOT PARITY-COMPLETE. The reviewed baseline had 2 Implemented, 54 Partial, and 19 Gap
rows; the maintained matrix is now 11 Implemented, 54 Partial, and 10 Gap after the
post-RP-M7 output parity expansion, easiest-closure wave, attachment metadata closure,
attachment payload extraction, and standalone synthetic body attachment delivery.

The output expansion applies typed `-t[eajc]` routing to named projections, extends
case-insensitive attachment filtering to generated MIME/MSG output, and adds shared
RFC 2047/RFC 2231 encoding for generated headers and filename parameters. Six
policy/projection rows are now Implemented from canonical synthetic evidence; broad
mixed-folder, input, and independent readpst/import evidence remains open for other
rows.

### First controlled Microsoft Purview Unicode export

Admit the smallest redistributable synthetic Purview export that exposes a capability not already proven by current fixtures. The first preference is multiple by-value attachments with exact ownership. If the first approved export instead provides verified inline CID evidence, authoritative Exchange-to-SMTP mapping, another embedded-message layout, or broader HTML/RTF evidence, select the smallest coherent vertical supported by those bytes.

Fixture admission requires:

1. a synthetic source-mailbox manifest containing no private data;
2. a documented Purview export procedure and relevant settings;
3. explicit redistribution basis or reproducible controlled generation;
4. immutable PST bytes, exact length, and SHA-256;
5. header version and encryption classification;
6. an independent inventory from at least one pinned comparison implementation;
7. two PSTD baseline runs with byte-identical semantic output;
8. exact folder, message, recipient, body, attachment, typed-object, diagnostic, and EML counts;
9. exact materialised payload and EML paths, lengths, hashes, ownership, and MIME structure;
10. explicit unavailable, unsupported, ambiguous, corrupt, encrypted, or incomplete statuses.

The detailed corpus plan is `docs/operations/purview-unicode-corpus-plan.md`.

## Purview capability sequence

After the first admitted baseline, prioritise the smallest evidenced incomplete capability in this order:

1. multiple and broader by-value attachment layouts, formats, filenames, and sizes;
2. inline attachments and exact Content-ID/HTML `cid:` correlation;
3. complete multi-folder and multi-message discovery across representative exports;
4. independent plain, HTML, and RTF body forms and encodings;
5. authoritative Exchange-to-SMTP resolution while preserving unresolved native evidence;
6. additional method-5 layouts and bounded nested embedded-message recursion;
7. typed non-mail classification and explicit completeness status;
8. corrupt, truncated, duplicate, cross-scope, encrypted, and ambiguous cases;
9. large-export performance and memory hardening;
10. a narrow stable Rust API after extraction records and diagnostics stabilise.

ANSI traversal remains a later compatibility lane. A deterministic empty ANSI container is useful structural evidence but adds no observable email or EML behaviour and therefore does not outrank Purview Unicode coverage.

## Fixture and dependency boundary

Fixtures may originate from controlled Purview exports, public repositories, or controlled synthetic generation when provenance or generation recipe, redistribution basis, immutable revision or pinned tool version, exact path, byte length, and SHA-256 are documented.

Do not add Outlook, libpff, libpst, java-libpst, Apache Tika, or another PST parser/converter as a required library, build, runtime, normal test-runtime, Docker, Python-wrapper, or end-user dependency. Pinned tools may run in isolated fixture-generation or comparison workflows. PSTD acceptance must be established separately by its own Rust implementation and exact fixture evidence.

Agreement with another implementation is supporting evidence rather than authoritative truth. Parser rules must not be relaxed merely to match another tool. Unsupported, encrypted, malformed, duplicate, ambiguous, out-of-range, or unowned structures remain explicit and emit no guessed EML.

## Stable Rust API boundary

The eventual public API should support:

- opening a PST with explicit parser limits;
- iterating typed mail and non-mail objects;
- reading message, recipient, body, and attachment records;
- generating deterministic EML from admitted evidence;
- reading diagnostics and completeness statuses;
- distinguishing unavailable, unsupported, corrupt, encrypted, and ambiguous evidence.

Internal page, heap, BTH, and Table Context implementations must not become the compatibility contract.

## Completion definition

PSTD must not be described as generally reliable for Purview or production-ready until a representative controlled Purview corpus demonstrates, with exact completeness statuses:

- folder hierarchy and message discovery without silent omissions;
- core headers, dates, identifiers, and transport evidence;
- To/Cc/Bcc recipients and authoritative addresses where available;
- plain text, HTML, and RTF handling across encodings;
- by-value, inline, embedded, and nested attachments within explicit limits;
- typed non-mail classification;
- deterministic structured output and EML assembly;
- fail-closed malformed, encrypted, corrupt, unsupported, and ambiguous behaviour;
- no regressions across all approved fixtures;
- documented performance and memory limits.

## Deferred roadmap

1. ANSI root traversal and message extraction after Purview Unicode coverage is materially broader.
2. Snowflake ingestion.
3. Search and review web application.
4. Semantic search, embeddings, tagging, graph, and LLM/RAG workflows.
5. Distributed orchestration beyond the current local/Docker batch model.
