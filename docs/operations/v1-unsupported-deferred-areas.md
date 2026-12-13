# PSTD Unsupported and Deferred Areas

_Last reviewed: 14 December 2026._

## Purpose

Record current extraction limitations and intentionally deferred systems. These are explicit boundaries, not capabilities implied by the completed milestone count.

## Current extraction limitations

| Area | Current handling |
|---|---|
| General PST compatibility | Not established. Current claims are based on unit tests, deterministic synthetic fixtures, and a small set of approved public fixtures; no Microsoft Purview export is yet admitted. |
| ANSI PST & OST variants | Partial structural and controlled-fixture support (Stage A/B/C). Stage-C attachment discovery still requires a Unicode-width SLBLOCK (#642), and broad external ANSI/OST producer coverage is unproven. |
| Uncommon or corrupt layouts | Unicode block trailer CRC checks (#624), attachment-table reconciliation (#625), and synthetic fault scenarios are verified, but ANSI/4K-page block checksums, raw reads bypassing the payload loader, and exhaustive corruption coverage remain open. |
| Complete message metadata | Partial. Single-block and XBLOCK/XXBLOCK data-tree Property Contexts are supported, but coverage must be evaluated field by field from fixture output. |
| Recipient publication | Recipients are read strictly from recipient tables by column tag (`tc_reader`). Validated on the original fixture (4 rows), Tika (9/9 SMTP), ANSI Stage B, and 300-recipient synthetic tables; broad producer layout coverage remains incomplete. |
| SMTP resolution | Native email-address values remain classified as native unless authoritative SMTP properties are present (e.g., Tika's parent sender remains a raw Exchange DN). No heuristic conversion is allowed. |
| Body formats and encodings | Plain text, RTF-derived HTML, direct HTML, String8 code pages (ISO-8859-1, Windows-1252, UTF-8, Shift-JIS, GBK, EUC-KR, Big5), and opaque encrypted body bytes are supported; some large Tika bodies remain present-but-unresolved (#639) and broad producer fidelity is not established. |
| Attachments | Generic direct and bounded `0x0101`/`0x0201` data-tree extraction, method-2/3/4/6 reference layouts, unnamed attachments, and top-level attachment-table reconciliation are implemented; nested attachment-table reconciliation inside embedded messages and broad producer/OLE coverage remain open. |
| Embedded-message attachments | Bounded method-`5` child recovery and `message/rfc822` payload materialization (17,032-byte Tika child with attachment) are validated; broader producer layouts and nested attachment reconciliation remain incomplete. |
| Full MAPI property dump | Not implemented as a general feature. The parser supports an evidence-backed selected subset. |
| Exact-preservation archive | Not implemented. Structured extraction and `email_content.jsonl` are not equivalent to byte-for-byte or lossless MIME-preserving archival across arbitrary PSTs. |
| Scale and memory | Candidate and B-tree page ceilings are lifted to 100,000 / 262,144 and key joins/lookups are O(1), but remaining super-linear paths (#618) and whole-PST memory bounds remain open. |
| Broad fixture corpus | Needed before release-quality compatibility claims; `readpst` parity release gate (`RP-M7-03`) remains NOT PARITY-COMPLETE (11 Implemented, 54 Partial, 10 Gap). |

## Deferred systems

| Area | Status | Start condition |
|---|---|---|
| Snowflake ingestion | Parked | Extraction output is sufficiently complete and stable to load without institutionalising gaps. |
| Snowpark Container Services | Parked | A justified Snowflake execution model exists after ingestion design. |
| Web UI and review workflow | Parked | Stable storage/query and extraction completeness exist. |
| Keyword and semantic search | Parked | Downstream data is reliable and search requirements are defined. |
| Embeddings and LLM/RAG | Parked | Privacy, model, cost, retrieval, and evaluation decisions are complete. |
| Knowledge graph | Parked | Entity, recipient, threading, and reference extraction are stable. |
| Tagging | Parked | Storage and UI ownership are defined. |
| Distributed orchestration | Parked | Local/Docker batch limits are measured and justify added complexity. |

## Active priority

The current priority is conversion coverage, robustness, and Purview corpus readiness:

1. admit the first controlled, redistributable Microsoft Purview Unicode PST export and lock its baseline;
2. resolve large Tika body values that remain present-but-unresolved (#639);
3. support ANSI-width SLBLOCKs in attachment discovery (#642);
4. close remaining super-linear extraction paths (#618) and record large-mailbox scale evidence (#627).

## Non-negotiable boundaries

- Do not label unsupported data as successfully extracted.
- Do not guess property meaning, address type, encoding, or row alignment.
- Do not combine values from separate executions into one claimed record.
- Do not use downstream systems to hide parser incompleteness.
- Do not treat one public fixture as representative of the full PST ecosystem.
- Do not commit private PST data or expose payloads in CI diagnostics.

## Release language

PSTD may be described as a developing local/Docker PST extractor with bounded parser foundations and fixture-validated message, recipient, body, DOCX, embedded-message, and EML paths. It should not be described as a complete PST converter, a generally reliable PST-to-EML tool, or broadly production-ready until representative corpus results support those claims.
