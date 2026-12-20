# Active implementation checkpoint

- Active issue: #601 (parent epic #599)
- Branch: `coverage-601-generic-mapi-types`
- Scope: generic typed decoding of every MAPI property by tag datatype, emitted on `data/evidence.jsonl` property rows.
- Out of scope: named-property identity (#602), Table Context cells (#603), new output files.
- Established: storage resolution (inline/HID/NID) is already type-driven in `bth.rs`/`property_source.rs`; the gap was decoding and output only.
- Changed: `src/pst/mapi_types.rs` (new), `src/pst/evidence.rs`, `src/output/metadata.rs` (`EvidenceRecord` optional fields), `src/engine/metadata.rs` (charset passed).
- Tests: `cargo test --all` passed; `tests/mapi_property_evidence.rs` passed; clippy clean.
- Next exact change: council review, then merge.
