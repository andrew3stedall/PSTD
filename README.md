# PSTD

PSTD is a Rust-first tool for extracting email data from Microsoft Outlook PST files. The immediate objective is reliable, evidence-backed PST-to-EML coverage for Microsoft Purview Unicode exports. Downstream Snowflake, search, UI, analytics, and graph work remain parked until extraction fidelity is substantially broader.

## Current position

_Last reviewed: 14 December 2026._

| Area | State on `main` | Current result |
|---|---|---|
| Product foundation | Complete through M25 | Rust CLI, Python wrapper, Docker packaging, structured TAR/JSONL output, batch/resume support, diagnostics, and operator guidance. |
| Parser-quality sequence | Complete through PQ74 | Bounded PST traversal, Heap-on-Node/BTH/Table Context parsing, validated row transport, fixed-width value decoding, and production diagnostics. |
| Vertical extraction & content | Complete through Vertical 39 + ATT-10/ATT-11 | Canonical `email_content.jsonl`, stable attachment IDs, `archive\|disk\|both\|none` storage, ID-based retrieval, opt-in Office/PDF text projection, and synthetic body attachments in `pstd-eml`. |
| Scale & performance | SCALE-01 + PERF-01..PERF-03 | 100,000-item candidate ceiling, 262,144-page B-tree limit, O(1) NBT/BBT lookups, positional reads, 47× faster 16k-message content output, ~2× lower fixture CPU time, and 2.69 MB stripped release binary. |
| Parser robustness | FIXTURE-01 + ROBUST-01..ROBUST-08 | Subnode-backed and XBLOCK/XXBLOCK data-tree Property Contexts, general column-tag Table Context reader, NBT-parent folder nesting, Unicode block trailer CRC verification, attachment-table reconciliation, and spec-valid ANSI Stage-B/C heap layouts. All `tests/synthetic_pst.rs` manifest exclusions (#622–#626, #629) are resolved. |
| EML reconstruction | Deterministic inline and external assembly | The original fixture retains its historical 956-byte plain/HTML baseline; current standalone `pstd-eml` adds validated synthetic body attachment parts when present. Tika emits the parent and recovered 17,032-byte child with their validated attachments; external mode writes the same payloads beside linked EML records. |
| Readpst parity workboard | NOT PARITY-COMPLETE (11 Implemented, 54 Partial, 10 Gap) | Canonical typed records feed deterministic output projections; broad input/producer/differential/import evidence is still required before any general parity claim. |

### RP-M4-03

The canonical path now preserves journals, tasks, sticky notes, unknown classes, and
missing message classes as `NonMailRecord` evidence with distinct readpst and PSTD
statuses. Journals have a deterministic Partial `vjournal` profile; unsupported
classes remain typed evidence and are never promoted to ordinary email.

### RP-M5-01

The first mailbox adapter slice now projects canonical message, header, body, recipient,
and available attachment evidence into deterministic default mbox, recursive mbox, MH,
extended EML, and separate message-file outputs. Header MIME fields are normalized before
PSTD-owned MIME fields are added; mbox streams use mboxrd escaping and message files omit
the separator. Missing body evidence and non-mail classes remain explicit unavailable or
skipped decisions, and each emitted archive path is recorded in the adapter manifest.
KMail now uses a deterministic `.<folder>.directory/<folder>.mbox` projection with an
explicit index-invalidation policy. Separate profiles publish every resolved binary
payload, including zero-length and recovered embedded-message payloads, retain
filtered/unavailable/integrity decisions, and apply normalized extension allow-lists and
collision-safe names. Thunderbird sidecars, and MSG remain downstream work units.

### RP-M5-02

The attachment/KMail slice is integrated over canonical `AttachmentRecord` evidence.
The `separate` profile emits readpst-shaped `<message-file>-<filename>` binary files
for every resolved payload, including zero-length and recovered embedded-message bytes;
filtered, missing, unsafe, and integrity-failed cases remain explicit decisions. The
`kmail` profile emits safe relative
`.<folder>.directory/<folder>.mbox` paths and records the readpst index invalidation
policy without producing a mutable index. Repeated profile output and the adapter
manifest are deterministic.

### RP-M5-03

The Thunderbird profile now emits recursive mbox streams with deterministic `.type` and
`.size` sidecars linked to canonical folder identity. Typed contact, appointment, journal,
task, sticky-note, unknown, and missing-class evidence is published through independent
vCard, iCalendar, vJournal, or JSONL projections; unsupported folder type remains explicit
instead of being guessed. Sidecars, typed files, and adapter manifests are repeat-run
deterministic and archive-path safe.

### RP-M5-04

The `msg` profile now emits valid Rust-native CFB/OLE `.msg` files plus the readpst
`-e` compatibility `.eml` companion from canonical message, recipient, body, and
attachment records. A supported MAPI property map, deterministic recipient and
attachment storages, explicit method-5/method-6 decisions, and an independent
`olefile` round-trip workflow keep unsupported values visible without using an EML
file disguised as MSG.

### RP-M6-01 and RP-M6-02

The production parser now selects variant-correct ANSI v14/v15 and OST 2013 layouts for
headers, roots, BBT/NBT pages, inspect, and canonical metadata loading. The dedicated
workflow proves controlled positive traversal, method-2 `ready`, unknown-method
`unsupported`, truncation and malformed-short failure, fixture hashes, pinned method-1/
method-2 vectors, and repeat-run equality. This is a Partial structural/crypto input
contract; broader family-specific item/output corpus coverage, hardening, and final
parity promotion remain open. The pinned NDB transforms do not use passwords, so no
wrong-password result is fabricated.

### RP-M7-01

The conservative matrix promotion review is complete on main commit
`57fbcaf1a83e2ddc79fff300be812a23cc66bb53`: 2 rows are Implemented, 54 remain Partial,
and 19 remain Gap. The Gap set is explicit in `docs/readpst-gaps/10-parity-matrix.md`;
RP-M7-02 and RP-M7-03 must complete before any parity or release claim.

### RP-M7-02

The pinned readpst differential workflow passed run `32512518536` with 18 harness tests
and artifact `9457584897` for the approved Unicode fixture. This is executable E2/Partial
evidence; the release-wide E4 claim remains not proven because the profile/input corpus
table in `docs/readpst-gaps/rp-m7-02-e4-report.md` records admissibility blockers.

### RP-M7-03 final decision

The final release decision is [documented here](docs/readpst-gaps/rp-m7-03-parity-decision.md): PSTD is **not parity-complete** at the reviewed baseline. It names all 54 Partial and 19 Gap rows, records the green executable gates, and preserves stronger-equivalent safety and determinism improvements without overclaiming feature parity.

### Post-RP-M7 output parity expansion

The output path now applies an explicit `-t[eajc]` selection to mailbox, MSG/EML,
vCard, iCalendar, vJournal, and Thunderbird typed projections while retaining all
source records and routing decisions in canonical JSONL. Extension allow-lists apply
to generated mailbox/MSG MIME attachments as well as separate files, with filtered
decisions retained. Generated non-ASCII subjects and display names use RFC 2047 UTF-8
encoded words, and MIME filename/name parameters use RFC 2231 UTF-8 encoding with
ASCII fallbacks and long-value continuations. These rows are Partial until broad
mixed-folder corpora and independent readpst/import differentials pass.

## Export NDJSON, EML and separate attachments

```sh
cargo build --release --bin pstd
target/release/pstd export-files --input mailbox.pst --output exported
```

Use a **new directory**. PSTD writes one canonical email record per line in
`email_content.ndjson`, one body-only `eml/<message_key>.eml` per renderable
message, and validated payloads under `attachments/`. Join `attachments.jsonl`
by `attachment_key` and read `materialized_path` relative to the export root.
`message_status.ndjson` explains skipped and unavailable mail. Check
`run_summary.json` for counts and parser limits.

The command defaults to at most eight workers. Use `--jobs 1` to run serially
or specify a limit from 1 to 64. Add `--pack-emails` to write all emails into one
`eml.tar` with an index instead of one file each. Add `--deduplicate-attachments`
to store identical attachment bytes once per export under
`attachments/sha256/<sha256>` while preserving per-message metadata and retrieval by `attachment_key`. See
[direct export behavior and measurements](docs/operations/direct-export.md).

## Performance and scale

- **Mailbox export (#646)** reuses message and payload indexes. On a synthetic 16,000-message PST, full CLI extraction was 6.74× faster for EML and 31.24× faster for MSG. Default canonical extraction improved 1.36×. See [measurements and limits](docs/operations/mailbox-performance.md).
- **Content output scaling (PERF-01):** Canonical email and attachment output uses borrowed ownership/ID indexes and serializes one expanded record at a time (47.09× faster 16k-message content output, 32.95× faster attachment text joins). Attachment retrieval streams manifests and validates payload bytes without cloning; duplicate attachment payload IDs and cross-message body-key collisions fail closed. See the [PERF-01 measurements and boundaries](docs/operations/perf-01-content-output.md).
- **Index lookups, I/O, and release footprint (PERF-02):** NBT and BBT lookups use lazily built O(1) first-occurrence indexes (~440× faster on 100k-entry indexes), PST reads use single-syscall positional reads, and LTO/stripped release builds shrink the binary from 4.03 MB to 2.69 MB on aarch64 Linux.
- **Scale ceilings (SCALE-01):** Silent 1,000-item candidate caps and the 1,024-page B-tree limit are lifted to 100,000 candidates and 262,144 pages, truncation warnings are prioritised ahead of the diagnostic budget, and embedded-child node budgets count only embedded children rather than all mailbox messages. Remaining super-linear paths are tracked in #618.
- **CPU hot spots (PERF-03):** Single-pass status-marker counting, O(1) MAPI property lookup, 256 KiB buffered TAR writes, lookup-table hex encoding (dropping the `hex` crate), and `sha2` 0.11 hardware acceleration roughly halve fixture extraction user CPU time (18.2 ms → 10.0 ms on `tika-testPST.pst`).

## Intent

PSTD is intended to become a dependable PST-to-email extraction engine that:

- preserves folder and message relationships;
- extracts message metadata, bodies, recipients, threading data, and attachments;
- fails closed when a PST structure is unsupported or ambiguous;
- records explicit diagnostics instead of silently guessing;
- produces deterministic structured output suitable for later EML generation or downstream loading;
- validates every material parser change against synthetic tests and approved public or controlled PST fixtures;
- remains self-contained rather than delegating PST parsing or conversion to another implementation.

## Synthetic robustness fixtures

A [dependency-free Unicode PST generator](docs/fixtures/synthetic-pst-generation.md)
creates reproducible mailboxes with Drafts, Deleted Items, nested and non-ASCII folders,
large bodies, 300-recipient messages, and deliberately damaged messages or attachments.
Manifest comparisons in `tests/synthetic_pst.rs` verify 72-message and 1,200-message
mailboxes end-to-end; all original reader-gap exclusions (#622–#626, #629) have been
resolved by ROBUST-01 through ROBUST-05 and are now actively asserted.
Independent libpff/readpst probes support fixture readability without establishing
Outlook or general PST compatibility.

## Validated fixture evidence

The existing approved fixtures establish two material Unicode paths, but neither is a Microsoft Purview export and neither establishes broad Purview compatibility.

The original public fixture currently yields:

| Metric | Validated result |
|---|---:|
| BBT entries | 50 |
| NBT entries | 63 |
| Folders | 11 |
| True message candidates | 1 |
| Extracted messages | 1 |
| Body payloads | 2 |
| Attachments emitted | 0 |
| Selected properties | 19 |
| Unknown properties | 16 |

The Table Context path validates four 52-byte rows. The fixture has separately produced:

- recipient roles: `to`, `to`, `cc`, `cc`;
- display names: `Recipient 1` through `Recipient 4`;
- native email-address values: `to1@domain.com`, `to2@domain.com`, `cc1@domain.com`, and `cc2@domain.com`.

On `main`, these values are published as four complete row-aligned recipient records and assembled into the original fixture's readable EML.

The Tika attachment fixture emits eight folders (with `Éléments supprimés` nested under `/Début du fichier de données Outlook` via NBT parent IDs), seven top-level messages assigned by exact contents-table rows to `/Début du fichier de données Outlook` (including two messages whose XBLOCK data-tree Property Contexts now recover subject, sender, and recipient-table entries), one separately linked embedded child, nine directly owned SMTP recipient records read by column tag, 11 body records, four valid body payloads totalling 816 bytes, three attachment records, three exact attachment payloads totalling 40,756 bytes, and two deterministic EML files. The method-`5` payload is byte-identical to the 17,032-byte standalone child EML and uses `message/rfc822`; inline assembly includes the validated attachments in both parent and child MIME trees, while external assembly writes them at manifest-linked paths. The current canonical extraction TAR is 796,160 bytes (`messages.jsonl` 30,302 B, `bodies.jsonl` 3,348 B, `recipients.jsonl` 2,601 B, `attachments.jsonl` 2,073 B, `headers.jsonl` 4,638 B).

The dedicated inline-CID fixture adds a deterministic Unicode PST with three messages and five attachment payloads. It validates one unique HTML `cid:` match, duplicate and unmatched relationships, direct HTML-body preservation, and inline EML `Content-ID`/disposition output against `readpst`; the fixture is synthetic, uses only `example.test` addresses, and is documented under `fixtures/inline-cid/`.

The java-libpst comparison fixture remains a deterministic fail-closed baseline: 25 folders, 9 message metadata records, 12 body records, 0 recipients, 22 attachment metadata records, 0 materialised attachment payloads, 0 validated `IPM.Note*` classes, and 0 EML files. It is comparison evidence rather than an email capability milestone.

## Progress over time

| Phase | Outcome |
|---|---|
| M1-M25 | Built the local/Docker product foundation, command surface, structured output contract, batch operations, diagnostics, and handoff documentation. |
| PQ1-PQ35 | Corrected root and index traversal, identified real folders/messages, investigated property and subnode paths, and replaced invalid table assumptions with measured evidence. |
| PQ36 | Produced the first major fidelity improvement by decoding permitted blocks, rejecting false table declarations, recovering text/RTF bodies, and reducing unknown properties. |
| PQ37-PQ57 | Resolved the real Table Context heap, row-index BTH, subnode-backed row storage, four 52-byte rows, and exact bounded bitmap masks. |
| PQ58-PQ74 | Validated descriptor mapping, constructed bounded row transport, decoded supported fixed-width MAPI values, and integrated fail-closed diagnostics into production reporting. |
| Vertical 1-28 | Progressed from recipient property classification to structured recipients, readable body forms, and one deterministic plain/HTML EML. |
| Vertical 29-31 | Recovered `attachment.docx` metadata, its data-tree reference, and the exact validated 11,862-byte DOCX payload. |
| Vertical 32 / #452 | Bridged heap-backed row matrices into production and emitted eight Tika recipients with direct message ownership. |
| Vertical 33 / #454 | Assembled the first deterministic Tika attachment EML from validated Date, recipient, plain-text body, and DOCX evidence. |
| Vertical 34 / #455 | Parsed the exact PtypObject wrapper, resolved one unique normal-message NID, and emitted the linked child message, one recipient, and two raw body records without changing the outer EML. |
| Vertical 35 / #457 | Emitted the linked child as an exact 453-byte attachmentless `text/plain` EML, authorised from attachment metadata and excluding unrelated unvalidated plain-only messages. |
| Vertical 36 / #461 | Materialised those exact bytes as the method-`5` `message/rfc822` payload, preserved the parent EML/DOCX, and added fail-closed link and nesting tests. |
| Vertical 37 / #464 | Corrected table NID classification, decoded seven exact physical contents-table rows, assigned every top-level Tika message to its authoritative Unicode folder, and retained explicit unassigned behavior for unsupported evidence. |
| Vertical 38 / #470 | Rejected four-byte binary body locators, emitted explicit unavailable HTML records, retained valid plain-text siblings, and kept attachment and EML payloads byte-identical. |
| Vertical 39 / #473 | Decoded ANSI NBT/BBT root offsets as 32-bit fields and the ANSI crypt-method byte for diagnostics only; synthetic version-14/15 tests ensure those values cannot enable traversal. |
| RP-M0–RP-M7 & post-M7 waves | Built the `readpst` parity gap register, differential runner, ANSI/OST structural dispatch, NDB crypto transforms, typed output adapters (mbox/MH/KMail/Thunderbird/MSG/vCard/iCalendar/vJournal), generic data-tree attachment extraction, RFC 2047/2231 headers, and String8 code-page support; release decision remains NOT PARITY-COMPLETE (11 Implemented, 54 Partial, 10 Gap). |
| ATT-10 & ATT-11 / #592, #593 | Added synthetic body attachment delivery in `pstd-eml`, canonical `email_content.jsonl`, stable attachment storage/retrieval (`archive\|disk\|both\|none`), and opt-in Office Open XML/PDF plain-text extraction. |
| PERF-01–03 & SCALE-01 / #596, #615, #617, #620 | Replaced quadratic content joins and linear NBT/BBT scans with O(1) indexes, switched to positional reads, lifted silent 1,000-item / 1,024-page caps to 100,000 / 262,144, halved fixture CPU time, and shrunk the release binary to 2.69 MB. |
| FIXTURE-01 & ROBUST-01–08 / #628–#643 | Added a deterministic synthetic Unicode PST generator and manifest suite, then closed subnode/data-tree Property Contexts, general column-tag Table Contexts, NBT-parent folder nesting, Unicode block trailer CRC checks, attachment-table reconciliation, and spec-valid ANSI Stage-B/C heap fixtures. |

Detailed point-in-time milestone and experiment records are retained under `docs/`. They are historical evidence, not the current roadmap.

## What works

```text
pstd version
pstd inspect --input <pst-file>
pstd inspect --input <pst-file> --json
pstd extract --input <pst-file> --output <output-dir>
pstd batch --input <pst-file-or-directory> --output <output-dir>
python -m pstd --help
```

Implemented capabilities include bounded parsing of PST headers, typed Unicode/ANSI/OST/unknown input capability classification, crypt/root readiness diagnostics, file/read/resource budgets, O(1)-indexed BBT/NBT pages, Unicode block trailer CRC verification, blocks, subnodes, Heap-on-Node allocations, BTH structures, single-block and XBLOCK/XXBLOCK data-tree Property Contexts, general column-tag Table Contexts, NBT-parent folder nesting, attachment-table reconciliation, selected MAPI values, class-aware item routing statuses, bodies, table-only recipient records, structured folder/item envelope outputs, canonical `email_content.jsonl` and attachment storage/text projections, batch state, deterministic output adapters, end-to-end typed output filtering, attachment allow-lists, and standards-aware generated MIME headers. Controlled ANSI Stage-A/B/C fixtures are validated, though Stage-C attachment discovery still requires Unicode-width SLBLOCKs (#642) and broad ANSI/producer compatibility remains Partial.

## Microsoft Purview corpus target

Purview is the primary producer target, but no controlled Purview export has yet been admitted. The first fixture must use a synthetic mailbox, retain immutable original PST bytes, and record its exact byte length, SHA-256, header/encryption classification, independent inventory, repeated PSTD result, completeness counts, ownership, payload hashes, MIME structure, and explicit unavailable or unsupported evidence.

The preferred first new capability is multiple by-value attachments with exact ownership. If the first admissible export instead proves inline Content-ID correlation, authoritative Exchange-to-SMTP mapping, another embedded-message layout, or broader HTML/RTF evidence, the implementation should select the smallest coherent vertical supported by those bytes.

Purview coverage must be reported by fixture and capability. PSTD must not be described as generally reliable for Purview exports until a representative controlled corpus passes without silent data loss.

## Dependency boundary

PSTD must not add java-libpst, libpst, libpff, Apache Tika, Outlook, or another PST parser/converter as a required library, build, runtime, normal test-runtime, Docker, Python-wrapper, or end-user dependency. Pinned external implementations may be used offline or in explicitly isolated fixture-generation and comparison workflows to create controlled fixtures and independently inventory counts, ownership, properties, payload bytes, hashes, and MIME structure. Any committed fixture still requires documented provenance or a reproducible generation recipe, redistribution permission, immutable bytes, byte length, and SHA-256. PSTD acceptance must come from its own Rust implementation and exact fixture output; agreement with another parser is supporting evidence, not authoritative truth.

## Important limitations

PSTD is not yet a general-purpose or absolute-coverage PST-to-EML converter. Current evidence is fixture-limited and no approved Microsoft Purview export fixture is committed. Open tracked parser/scale gaps include large Tika bodies that remain present but unresolved (#639), ANSI-width SLBLOCK attachment discovery (#642), remaining super-linear paths (#618), and attachment-table reconciliation inside embedded messages. Unicode block trailer checksum verification (#624) does not yet cover ANSI/4K-page files or raw reads bypassing the payload loader. The Tika parent sender remains a raw native Exchange distinguished name rather than resolved SMTP, and broad producer/corrupt/ANSI/OST/non-mail coverage remains incomplete. Do not infer broad compatibility from the milestone count.

## Validation gate

```text
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all
cargo run -- --help
cargo run -- version
cargo run -- inspect --help
cargo run -- batch --help
python -m pstd --help
docker build -t pstd:local -f docker/Dockerfile .
```

Approved fixtures must also pass inspect, extract, batch, deterministic output, and exact artifact checks. Never commit private PST data.

## Documentation

- [Documentation index](docs/README.md)
- [Current project status](docs/product/project-status.md)
- [Compatibility matrix](docs/product/compatibility-matrix.md)
- [Microsoft Purview Unicode corpus plan](docs/operations/purview-unicode-corpus-plan.md)
- [Public PST progress log](docs/operations/public-pst-progress-log.md)
- [Extraction roadmap](docs/product/pstd-v1-roadmap.md)
- [System overview](docs/architecture/system-overview.md)
- [Codebase map](docs/engineering/codebase-map.md)
- [Developer guide](docs/engineering/developer-guide.md)
- [Local validation](docs/operations/local-validation.md)
- [Output contract](docs/data/pstd-v1-output-contract-summary.md)
- [Unsupported and deferred areas](docs/operations/v1-unsupported-deferred-areas.md)
- [readpst parity gap register](docs/readpst-gaps/README.md)
  The RP-M0-01 evidence contract and approved Unicode baseline, RP-M0-02 semantic differential runner, and RP-M0-03 reviewed upstream source ledger/drift boundary are CI-validated; parity remains open until downstream evidence and adapter gates pass.
- [Synthetic Unicode PST generation](docs/fixtures/synthetic-pst-generation.md)
- [Controlled ANSI PST fixture generation](docs/fixtures/ansi-pst-generation.md)
- [Documentation status and history policy](docs/DOCUMENTATION_STATUS.md)


### ROBUST-01: Property Context value sources (#622)

Variable-size Property Context values now resolve through the owning node's
subnode tree and the existing bounded direct/XBLOCK data loader. Large text bodies
are recovered exactly, HNID zero represents an empty value, and unresolved references
retain raw evidence with an unavailable status rather than becoming payload bytes.
Synthetic regression coverage checks large bodies, zero-byte attachments, and missing
attachment blocks. This does not close the separate table-row, checksum, or corrupt
attachment robustness issues, nor establish broad producer compatibility.

### ROBUST-02: Table Context rows read by structure (#623)

A general Table Context reader follows the heap-on-node across data blocks,
multi-level row-index BTHs, and a row matrix stored either in the heap or in a
subnode whose blocks each hold whole rows. Cells are read by column tag and only
when the row's existence bitmap sets them. Folder membership and message recipients
use it: a 300-recipient message yields 300 recipients, and a 1,200-message mailbox
keeps every message's folder. A table whose index, matrix or layout disagree yields
no rows. Recipients are not read for a message whose own Property Context is not a
resolved heap; since ROBUST-07 (#633) such messages get no recipients. This does not
close checksum (#624), damaged-attachment (#625) or folder-nesting (#626) gaps, nor
establish broad producer compatibility.

### ROBUST-05: Folder nesting from NBT parents (#626)

Folder paths are rebuilt from each folder node's NBT parent: `Archive/2023` is
reported as `/…/Archive/2023` with `parent_folder_key` naming the containing
folder, so same-named folders no longer collide. The self-parented mailbox root
adds no path segment. A folder whose parent is not a discovered folder, or whose
parent chain loops, keeps its previous flat path. Message `folder_path` follows the
nested folder path. Fixture expectations that hard-code flat paths change with this.

### ROBUST-04: Attachment-table rows without a readable attachment (#625)

A message's attachment table is read by column tag and compared with the attachment
records already emitted. When the table lists more attachments than were emitted,
each uncovered row gets a record with its filename, declared size and method, no
payload, and the status `attachment_table_row_without_readable_attachment`, so an
attachment whose property context is unreadable or whose node is absent is no longer
silently dropped. If rows cannot be paired with emitted records unambiguously, the
missing attachments are reported without row metadata rather than attributed by
guesswork. Nothing changes for a message whose table and records agree in count.
Attachments nested inside embedded messages are not reconciled yet, and checksum
or truncated-tree damage (#624) is separate.

### ROBUST-03: Block trailer checksums are verified (#624)

Every payload block of a Unicode PST is checked against its 16-byte trailer before
its bytes are used: the trailer's data size must equal the block-index size and its
CRC must match the stored bytes. A block that fails is withheld, not emitted: the
load returns `block_checksum_mismatch` or `block_trailer_size_mismatch`, the item
that needed the block reports it (an attachment keeps its record with
`data_tree_error=…block_checksum_mismatch`, no payload), and the run continues.
ANSI and 4K-page files are not checked, nor is a block whose aligned extent runs
past the end of the file. The trailer's block id and signature are not compared.
Raw block reads that bypass the payload loader are not covered.

### ROBUST-07: Property Contexts stored in a data tree (#633)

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

### ROBUST-08: ANSI stage-B and stage-C fixtures with leaf BIDs and heap Property Contexts (#638)

`tools/ansi_fixture.rs` now gives every data block a leaf BID; only the SLBLOCK keeps
an internal BID. Folder and message nodes are heap-on-node Property Contexts, with
BTH leaves sorted by property ID and a full 12-byte heap header. The recipient table
sits at the fixed subnode NID `0x692`, and its cell existence bitmap is
most-significant-bit first. The stage-B SLBLOCK uses the ANSI layout (4-byte header,
12-byte entries), and the stage-B message again reads one `to` recipient,
`Recipient <recipient@example.test>`, from its recipient table. Stage-C attachment
variants share this layout except for the SLBLOCK, which intentionally stays
Unicode-width because PSTD's attachment discovery reads Unicode-width SLBLOCKs only
(#642), and still stores the attachment Property Context at subnode `0x31` without an
attachment table.
