# PSTD Project Status

_Last reviewed: 18 December 2026._

## Purpose

Provide the authoritative view of the merged extraction baseline and the next evidence-led boundary.

## Current implementation state

| Area | Current state | Evidence and limitations |
|---|---|---|
| Product foundation | Complete through M25 | Rust CLI, Python wrapper, Docker packaging, structured TAR/JSONL output, batch/resume, diagnostics, and operator guidance. |
| Bounded PST parser | Validated foundation through PQ74 + ROBUST-01..08 | O(1)-indexed BBT/NBT, positional reads, Unicode block trailer CRC checks, subnode and XBLOCK/XXBLOCK data-tree Property Contexts, general column-tag Table Contexts, NBT-parent folder nesting, attachment-table reconciliation, and lifted scale limits (100,000 items / 262,144 pages). |
| Original public fixture | Material readable-email path | One message, four structured recipients, text and recovered HTML, 19 selected / 16 unknown properties; the historical plain/HTML projection is 956 bytes, while current `pstd-eml` adds validated synthetic body attachment parts when present. |
| Tika DOCX attachment | Exact | One 11,862-byte DOCX payload with validated ownership, length, hash, ZIP/CRC evidence, and deterministic parent EML placement. |
| Tika recipients | Exact (9/9 SMTP via recipient tables) | All nine directly owned recipients across the fixture resolve as authoritative SMTP from recipient tables read by column tag (including `lfcnassif@gmail.com` via MSB-first bitmap in ROBUST-02 and `Hong-Thai.Nguyen@polyspot.com` via data-tree Property Context in ROBUST-07). |
| Embedded message | Partial bounded recovery | One separately linked child remains exact for the approved layout (17,032-byte EML including its validated attachment); child attachment subnodes and nested method-5 children are walked under the depth budget, while additional producer layouts and nested attachment-table reconciliation remain unproven. |
| Folder/message ownership | Exact on the Tika fixture (nested) | Eight folders (with `Éléments supprimés` nested under `/Début du fichier de données Outlook` via NBT parent IDs) and seven top-level physical message owners resolved from authoritative contents-table rows; the embedded child remains isolated. |
| Scale & performance | SCALE-01 + PERF-01..03 | 100k candidate / 262,144 B-tree page ceilings, O(1) NBT/BBT lookups, positional reads, 47× faster 16k-message content output, ~2× lower fixture extraction CPU time, and 2.69 MB stripped release binary; remaining super-linear paths tracked in #618. |
| Independent body forms | Exact on approved fixtures | Four-byte Property Context body locators remain explicit unavailable forms; valid plain-text siblings are retained independently. Encrypted text/HTML source bytes are now retained as opaque hashed body artefacts with base64 MIME projection and fail-closed reference handling. |
| ANSI input baseline | Stage B message plus Stage C direct/indirect method-1, method-2, method-3, method-4, and external-ID2 attachment exact for seven controlled shapes | Deterministic Linux Rust v14 fixtures cover one `Synthetic Mail` folder/message with a plain-text body and structured To row, plus direct and HNID/SLBLOCK-resolved ANSI/String8 property-context method-1 variants and method-2/method-3/method-4 reference variants with exact method metadata, filename, MIME, payload hash, canonical bytes, inline MIME/base64, external raw-file/manifest, and independent validation. Stage-C attachments are found only through a Unicode-width SLBLOCK, which is not the ANSI layout (#642). Broad ANSI producers, external ID2/path references, embedded/OLE attachments, HTML/RTF, and typed items remain unproven. |
| Microsoft Purview Unicode exports | Active corpus target | No approved Purview export fixture is yet committed. Compatibility must be established capability-by-capability on controlled synthetic Purview exports rather than inferred from the existing fixtures. |
| External PST implementations | Comparison-only tooling | Pinned external tools may generate or independently inventory controlled fixtures, but PSTD acceptance must come from its own Rust implementation and exact deterministic output. |
| Downstream systems | Parked | Snowflake, UI, search, analytics, semantic search, and graph work remain out of scope. |
| Readpst parity release gate | Attachment payload extraction wave | RP-M7-03 remains NOT PARITY-COMPLETE for its reviewed baseline; the maintained matrix is now 11 Implemented, 54 Partial, and 10 Gap after generic direct/data-tree extraction, method-aware metadata, MIME sequence ordering, bounded nested-child recovery, and standalone synthetic body attachment delivery. |
| Pinned semantic differential | RP-M7-02 evidence collected | Run `32512518536` passed the 18-test readpst/PSTD harness for the approved Unicode fixture; release-wide E4 remains not proven because admissible profile/input corpus coverage is incomplete. |

## Exact Tika baseline

| Metric | Current result |
|---|---:|
| Folders | 8 exact (with nested `/Début du fichier de données Outlook/Éléments supprimés`) |
| Messages | 8, including one embedded child and two recovered data-tree PC messages |
| Body records | 11 |
| Valid body payload files / bytes | 4 / 816 |
| Recipient records | 9 (9/9 SMTP via column-tag recipient tables) |
| Attachment records | 3 |
| Attachment payload files / bytes | 3 / 40,756 |
| EML files / bytes | 2 / deterministic; inline parent carries both recovered payloads |
| Messages JSONL bytes | 30,302 |
| Bodies JSONL bytes | 3,348 |
| Recipients JSONL bytes | 2,601 |
| Attachments JSONL bytes | 2,073 |
| Headers JSONL bytes | 4,638 |
| Extraction TAR bytes | 796,160 |

The method-5 record `att_a9c94a13d70f1cb3` publishes a 17,032-byte `message/rfc822` payload with SHA-256 `44f7e7bd7d8fbb8a8b7c506ffd6283024a86721f27870dd7dfb9da62065588db`. The recovered child now includes its validated attachment; the older 453-byte child baseline is historical. Those bytes are identical to standalone child `msg_0ff529af59d373d5.eml`. Inline parent EML now carries both the validated DOCX and recovered embedded-message payload; external mode publishes the same bytes at manifest-linked paths.

## Synthetic robustness evidence — FIXTURE-01 & ROBUST-01..08

The [Unicode fixture generator](../fixtures/synthetic-pst-generation.md) adds
configurable deterministic mailboxes including drafts, deleted mail, nested/non-ASCII
folders, 300-recipient messages, and deliberately damaged messages and attachments.
All original manifest-test exclusions in `tests/synthetic_pst.rs` — subnode Property
Context values (#622), table rows and recipient columns (#623, #629), Unicode block
checksums (#624), damaged-attachment records (#625), and folder nesting (#626) — have
been resolved by ROBUST-01 through ROBUST-05 and are actively asserted on 72-message
and 1,200-message mailboxes. Scale measurements are tracked under #627.
Independent libpff/readpst probes are documented separately from PSTD acceptance and
do not establish general producer compatibility.

## Latest completed work

Attachment reference resolution now accepts the validated compact 4-byte SLENTRY form as well as the existing Unicode wide-entry form, with ambiguity and truncation remaining explicit failures. Method-6 `PR_ATTACH_DATA_OBJ` property-context references now have exact-byte wide/compact OLE data-tree regression coverage and reject duplicate mappings; broad reference/OLE producer coverage remains Partial.

Generic PC property resolution preserves inline, HID, and NID provenance, resolves owner-scoped subnodes and data trees, and leaves missing or ambiguous HNIDs explicit. For attachment extraction, an unresolved `PR_ATTACH_DATA_BIN` reference can still use a unique validated SLBLOCK-to-BID mapping; unresolved four-byte references are never emitted as inline payloads. The Tika fixture recovers the exact 11,862-byte DOCX and 17,032-byte embedded EML in archive and EML workflows.

Validated property-context attachments now survive missing or blank filename properties, retaining metadata and using deterministic fallback archive names while keeping method/size validation strict. Standalone `pstd-eml` now also materializes validated RTF and opaque encrypted body payloads as exact synthetic inline or external attachment-like artifacts, while invalid or unavailable sources remain explicit metadata-only records. Broader attachment methods and producer coverage remain Partial.

The MAPI String8 conversion boundary now preserves legacy high-bit bytes through the documented ISO-8859-1 fallback and selects supported per-context `PR_MESSAGE_CODEPAGE`/`PR_INTERNET_CPID` declarations for UTF-8, Windows-1252, ISO-8859-1, Shift-JIS, GBK, EUC-KR, or Big5. Raw declarations and charset provenance are retained; malformed, unsupported, and conflicting metadata fails closed to the configured fallback, and `-C` remains authoritative. Malformed multibyte sequences remain raw-backed and publish explicit conversion-error counts. Broader producer-specific charset parity remains open.

The CLI fallback charset override is now effective across message, folder, attachment table/property-context, and nested embedded-message decoding. Supported names include `iso-8859-1`, `windows-1252`/`cp1252`, `utf-8`, Shift-JIS/`cp932`, GBK/`cp936`, EUC-KR/`cp949`, and Big5/`cp950`; unsupported values fail closed during policy validation.

The ANSI Stage-A structural fixture remains admitted from `tools/ansi_fixture.rs`: exact 2,048-byte length, SHA-256 `b5de1ce4cebacc2ea4cefddb4ab9c4d32e5fed04b81cd681e8831faf1323c765`, independent weak-CRC/page-trailer validation, repeat-run equality, PSTD fail-closed empty traversal, and libpff acceptance. Stage B adds a separate deterministic one-folder/one-message ANSI fixture with exact node/property/table validation, one structured recipient, a plain-text body, and EML evidence. Stage C adds direct and HNID/SLBLOCK-indirect method-1 property-context attachment variants plus one method-2 reference variant, all with exact method/payload hash and inline/external output evidence. These are controlled shape claims only; no broad ANSI compatibility claim is made.

The java-libpst comparison fixture has a deterministic fail-closed baseline: 25 folders, 9 message metadata records, 12 body records, 0 recipients, 22 attachment metadata records, 0 materialised attachment payloads, 0 validated `IPM.Note*` classes, and 0 EML files. It is comparison evidence, not an email capability milestone.

## Performance and scale (PERF-01..03, SCALE-01)

- **Direct file export (#648, #650)** writes canonical NDJSON, separate EML and attachment files with a bounded worker count, plus opt-in `--deduplicate-attachments` SHA-256 storage within an export run. [Contract and measurements](../operations/direct-export.md).
- **Mailbox export (#646)** reuses message and payload indexes. On a synthetic 16,000-message PST, full CLI extraction was 6.74× faster for EML and 31.24× faster for MSG. Default canonical extraction improved 1.36×. See [measurements and limits](../operations/mailbox-performance.md).
- **PERF-01:** Email-content joins and attachment text/disk lookup use borrowed indexes and stream one expanded record at a time (47.09× faster 16k-message content output, 32.95× faster attachment text joins). Duplicate attachment payload IDs fail disk export before writes; body-key collisions cannot inject another message's payload. See [PERF-01](../operations/perf-01-content-output.md).
- **PERF-02:** NBT/BBT lookups use lazily built O(1) first-occurrence indexes (~440× faster at 100k entries), PST reads use single-syscall positional reads, and LTO/stripped release builds shrink the binary from 4.03 MB to 2.69 MB on aarch64 Linux.
- **SCALE-01:** Candidate caps lifted from 1,000 to 100,000 and B-tree page limit from 1,024 to 262,144 (`max_pages=262144`); truncation warnings are placed ahead of the diagnostic budget, embedded-child node budgets count only embedded children, and remaining super-linear paths are tracked in #618.
- **PERF-03:** Single-pass status-marker counting, O(1) MAPI property lookup, 256 KiB buffered TAR writes, table-based hex encoding (dropping `hex`), and `sha2` 0.11 hardware acceleration roughly halve fixture extraction CPU time (18.2 ms → 10.0 ms on `tika-testPST.pst`).

## Next evidence-based milestone

Admit the first controlled, redistributable Microsoft Purview Unicode PST export and lock its exact baseline before changing parser behaviour. The source mailbox must be synthetic and the export must have documented procedure, immutable bytes, length, SHA-256, header classification, independent inventory, repeated PSTD output, and exact completeness statuses.

The first fixture should expose the smallest capability not already proven by current fixtures, preferably:

1. multiple by-value attachments with exact ownership;
2. inline attachment and verified HTML `cid:` correlation;
3. authoritative Exchange-to-SMTP mapping;
4. another embedded-message layout or bounded recursion;
5. broader independent HTML/RTF body evidence.

The complete admission and fixture-family plan is in `docs/operations/purview-unicode-corpus-plan.md`.

ANSI Stage A is complete as a structural baseline. Stage B proves one controlled message extraction shape and Stage C proves direct/indirect method-1 plus method-2, method-3, and method-4 controlled attachment shapes; all remain below representative Purview Unicode coverage. Additional ANSI work must use separate fixtures for external ID2/path references, embedded/OLE attachments, HTML/RTF bodies, non-mail items, malformed derivatives, and producer-specific layouts.

Attachment reference recovery now covers both property-context and attachment-table
subnode paths through the same bounded resolver. This is still a controlled layout
claim: external ID2/path producer variants and broad corpus completeness remain open.

## Validation expectations

Every extraction PR must pass formatting, clippy with warnings denied, all Rust tests, CLI checks, Python wrapper checks, Docker build, approved fixture workflows, and exact artifact review. Unsupported or ambiguous candidates must remain unavailable rather than producing partial or guessed records.

Comparison workflows must identify the external implementation and pinned version used, retain raw evidence where licensing permits, and separately verify PSTD's own deterministic output. Agreement with another parser is supporting evidence, not sufficient proof when the format specification or fixture bytes contradict it.

## Risk statement

The current result is material evidence for two approved Unicode fixture paths, not broad Microsoft Purview or general PST compatibility. Purview exports may contain producer-specific folder layouts, associated contents, Exchange identities, attachment combinations, embedded messages, non-mail objects, and large-file characteristics not represented by the current fixtures. Capability claims must remain fixture-specific until a representative controlled Purview corpus passes without silent data loss.

## ATT-04 external ID2 attachment evidence — 1 September 2026

The ANSI attachment workflow now includes a deterministic external-ID2-style
method-2 variant (reference `0x31f`, low nibble `0xf`) that resolves through the
owning SLBLOCK to exact payload bytes. Canonical, inline MIME/base64, external
manifest/raw-file, repeatability, overwrite-refusal, truncation, and independent
reader outcomes are captured. This is one validated external layout; broad
producer/path coverage remains Partial.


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
a heap, such as the flat ANSI stage-B synthetic message, has no recipient records
(#638 makes those fixtures spec-valid). The two recovered Tika messages' bodies stay
present but unresolved, like other large Tika bodies (#639).

### ROBUST-08: ANSI stage-B and stage-C fixtures with leaf BIDs and heap Property Contexts (#638)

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
