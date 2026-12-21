use sha2::{Digest, Sha256};

use crate::output::ids;
use crate::output::metadata::{EvidenceRecord, NamedPropertyEvidence};
use crate::pst::mapi::property_def;
use crate::pst::mapi_types::{decode_typed, DecodeStatus, PropertyType};
use crate::pst::named_properties::{known_named_property, NameToIdMap, NamedKind, NamedResolution};
use crate::pst::primitives::{BlockId, NodeId};
use crate::pst::property_context::{
    PropertyContext, PropertyValue, PQ10_TRAVERSAL_STATUS_TAG, UNRESOLVED_REFERENCE_STATUS,
};
use crate::pst::subnodes::SubnodeReference;
use crate::pst::tc_reader::{TcCellStatus, TcSource, TcTable};

const MAX_RAW_EVIDENCE_BYTES: usize = 64 * 1024;

/// One record per property, ordered by tag. Each carries its raw bytes and a
/// typed decoding chosen by the tag's datatype alone, so properties outside
/// PSTD's selected registry are as consumable as selected ones.
/// `string8_charset` is the code page resolved for this property context.
pub fn property_records(
    owner_key: &str,
    node_id: NodeId,
    data_block_id: BlockId,
    properties: &PropertyContext,
    string8_charset: Option<&str>,
    names: &NameToIdMap,
) -> Vec<EvidenceRecord> {
    let mut values = properties.values.values().collect::<Vec<_>>();
    values.sort_by_key(|value| value.tag);
    values
        .into_iter()
        .map(|value| {
            let source_ref = format!(
                "node_{:x}:data_block_0x{:x}:property_0x{:08x}",
                node_id.0, data_block_id.0, value.tag
            );
            let evidence_key = ids::stable_id(
                "evidence",
                &[owner_key, "property", &format!("{:08x}", value.tag)],
            );
            let (raw_size_bytes, raw_sha256, raw_bytes_hex) = raw_fields(&value.raw);
            EvidenceRecord {
                evidence_key,
                owner_key: owner_key.to_string(),
                evidence_kind: "property".to_string(),
                source_ref,
                property_tag: Some(value.tag),
                raw_size_bytes,
                raw_sha256,
                raw_bytes_hex,
                status: value.status.clone(),
                // The traversal status is PSTD's own row, not a property.
                ..if value.tag == PQ10_TRAVERSAL_STATUS_TAG {
                    EvidenceRecord::default()
                } else {
                    typed_fields(value, string8_charset, names)
                }
            }
        })
        .collect()
}

fn typed_fields(
    value: &PropertyValue,
    string8_charset: Option<&str>,
    names: &NameToIdMap,
) -> EvidenceRecord {
    let mut record = EvidenceRecord::default();
    let property_id = (value.tag >> 16) as u16;
    record.property_id = Some(format!("0x{property_id:04x}"));
    record.property_type = Some(PropertyType::from_tag(value.tag).name());
    if !NameToIdMap::is_named_property_id(property_id) {
        record.property_name = property_def(value.tag).map(|def| def.name.to_string());
    } else {
        let resolution = names.resolve(property_id);
        let mut named = NamedPropertyEvidence {
            status: resolution.status().to_string(),
            ..NamedPropertyEvidence::default()
        };
        if let NamedResolution::Resolved(key) = resolution {
            named.property_set = key.property_set.clone();
            match &key.kind {
                NamedKind::Lid(lid) => named.lid = Some(*lid),
                NamedKind::Name(name) => named.name = Some(name.clone()),
            }
            record.property_name = known_named_property(key).map(str::to_string);
        }
        record.named_property = Some(named);
    }
    let (decoded, status) = if value.status == UNRESOLVED_REFERENCE_STATUS {
        (None, DecodeStatus::HnidUnresolved)
    } else if value.raw.len() > MAX_RAW_EVIDENCE_BYTES
        && matches!(
            PropertyType::from_tag(value.tag),
            PropertyType::String | PropertyType::String8 | PropertyType::Multiple(_)
        )
    {
        // The row carries at most this many raw bytes, so it carries no
        // decoded value that would restate more of them. Other types are
        // bounded already: binary is only a size, fixed widths are tiny,
        // and opaque types are never decoded.
        (None, DecodeStatus::ExceedsEvidenceLimit)
    } else {
        decode_typed(value.tag, &value.raw, string8_charset)
    };
    record.decoded_value = decoded;
    record.decode_status = Some(status.as_str().to_string());
    record
}

pub fn property_failure_record(
    owner_key: &str,
    node_id: NodeId,
    data_block_id: BlockId,
    status: &str,
) -> EvidenceRecord {
    evidence_record(
        owner_key,
        "property_context",
        format!("node_{:x}:data_block_0x{:x}", node_id.0, data_block_id.0),
        None,
        None,
        status,
    )
}

/// Evidence for one Table Context of a message: a `table_context` row with the
/// structural status, then one `table_cell` row per set cell, in row then
/// column order, decoded by the column's datatype like a property row.
///
/// A table whose structure cannot be read gives only the status row, so a
/// structural failure is never mistaken for a cell decode failure.
#[allow(clippy::too_many_arguments)]
pub fn table_records(
    owner_key: &str,
    node_id: NodeId,
    table_nid: u32,
    table_name: &str,
    table: Result<&TcTable, String>,
    source: TcSource<'_>,
    string8_charset: Option<&str>,
    names: &NameToIdMap,
) -> Vec<EvidenceRecord> {
    let table_ref = format!("node_{:x}:subnode_0x{table_nid:x}:{table_name}", node_id.0);
    // A table whose layout or rows are not as specified keeps no cells.
    let table = table.and_then(|table| match &table.structure_issue {
        Some(reason) => Err(reason.clone()),
        None => Ok(table),
    });
    let table = match table {
        Ok(table) => table,
        Err(reason) => {
            return vec![evidence_record(
                owner_key,
                "table_context",
                table_ref,
                None,
                None,
                &format!(
                    "table_structure_unreadable; reason={}",
                    bounded_reason(&reason)
                ),
            )]
        }
    };
    let mut cells = Vec::new();
    let (mut unresolved, mut mismatched) = (0usize, 0usize);
    for (index, row) in table.rows.iter().enumerate() {
        for cell in table.row_cells(source, row) {
            let (status, value_status) = match cell.status {
                TcCellStatus::Present => ("cell_present", String::new()),
                TcCellStatus::ReferenceUnresolved => {
                    unresolved += 1;
                    (
                        "cell_reference_unresolved",
                        UNRESOLVED_REFERENCE_STATUS.to_string(),
                    )
                }
                TcCellStatus::ColumnWidthMismatch => {
                    mismatched += 1;
                    ("cell_column_width_mismatch", String::new())
                }
            };
            let value = PropertyValue {
                tag: cell.tag,
                name: String::new(),
                raw: cell.raw,
                decoded: None,
                status: value_status,
            };
            let source_ref = format!(
                "{table_ref}:row_{index}:row_id_0x{:x}:column_0x{:08x}",
                row.row_id, cell.tag
            );
            let (raw_size_bytes, raw_sha256, raw_bytes_hex) = raw_fields(&value.raw);
            let mut record = EvidenceRecord {
                evidence_key: ids::stable_id(
                    "evidence",
                    &[
                        owner_key,
                        table_name,
                        &index.to_string(),
                        &format!("{:08x}", cell.tag),
                    ],
                ),
                owner_key: owner_key.to_string(),
                evidence_kind: "table_cell".to_string(),
                source_ref,
                property_tag: Some(cell.tag),
                raw_size_bytes,
                raw_sha256,
                raw_bytes_hex,
                status: status.to_string(),
                ..typed_fields(&value, string8_charset, names)
            };
            if cell.status == TcCellStatus::ColumnWidthMismatch {
                record.decoded_value = None;
                record.decode_status = Some(DecodeStatus::MalformedLength.as_str().to_string());
            }
            cells.push(record);
        }
    }
    let mut records = Vec::with_capacity(cells.len() + 1);
    records.push(evidence_record(
        owner_key,
        "table_context",
        table_ref,
        None,
        None,
        &format!(
            "table_parsed; rows={}; columns={}; cells={}; unresolved_cells={unresolved}; width_mismatch_cells={mismatched}",
            table.rows.len(),
            table.columns.len(),
            cells.len()
        ),
    ));
    records.extend(cells);
    records
}

/// Parser messages are structural descriptions, never payload bytes; keep
/// them to one bounded line.
fn bounded_reason(reason: &str) -> String {
    reason
        .chars()
        .map(|c| if c.is_control() || c == ';' { ' ' } else { c })
        .take(200)
        .collect()
}

/// One row per PST saying whether and how this PST's Name-to-ID map was read.
pub fn name_to_id_map_record(pst_id: &str, names: &NameToIdMap) -> EvidenceRecord {
    evidence_record(
        pst_id,
        "name_to_id_map",
        format!(
            "node_{:x}",
            crate::pst::named_properties::NID_NAME_TO_ID_MAP
        ),
        None,
        None,
        &names.status,
    )
}

pub fn subnode_record(reference: &SubnodeReference) -> EvidenceRecord {
    evidence_record(
        &format!("node_{:x}", reference.node_id.0),
        "subnode_reference",
        format!(
            "node_{:x}:subnode_block_0x{:x}",
            reference.node_id.0, reference.subnode_block_id.0
        ),
        None,
        None,
        &reference.status,
    )
}

pub fn payload_record(
    owner_key: &str,
    evidence_kind: &str,
    source_ref: String,
    archive_path: &str,
    bytes: Option<&[u8]>,
    status: &str,
) -> EvidenceRecord {
    let mut record = evidence_record(owner_key, evidence_kind, source_ref, None, bytes, status);
    record.source_ref = format!("{}; archive_path={archive_path}", record.source_ref);
    record
}

fn evidence_record(
    owner_key: &str,
    evidence_kind: &str,
    source_ref: String,
    property_tag: Option<u32>,
    bytes: Option<&[u8]>,
    status: &str,
) -> EvidenceRecord {
    let (raw_size_bytes, raw_sha256, raw_bytes_hex) =
        bytes.map(raw_fields).unwrap_or((0, None, None));
    let evidence_key = ids::stable_id("evidence", &[owner_key, evidence_kind, &source_ref]);
    EvidenceRecord {
        evidence_key,
        owner_key: owner_key.to_string(),
        evidence_kind: evidence_kind.to_string(),
        source_ref,
        property_tag,
        raw_size_bytes,
        raw_sha256,
        raw_bytes_hex,
        status: status.to_string(),
        ..EvidenceRecord::default()
    }
}

fn raw_fields(bytes: &[u8]) -> (u64, Option<String>, Option<String>) {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let raw_sha256 = crate::hexenc::encode(hasher.finalize());
    let raw_bytes_hex = if bytes.len() <= MAX_RAW_EVIDENCE_BYTES {
        Some(crate::hexenc::encode(bytes))
    } else {
        Some(crate::hexenc::encode(&bytes[..MAX_RAW_EVIDENCE_BYTES]))
    };
    (bytes.len() as u64, Some(raw_sha256), raw_bytes_hex)
}

#[cfg(test)]
mod tests {
    use crate::pst::bth::{BthEntry, BthHeader, BthMap};
    use serde_json::json;

    fn bth(entries: Vec<(u32, Vec<u8>)>) -> BthMap {
        BthMap {
            header: BthHeader {
                key_size: 4,
                value_size: 0,
                entry_count: entries.len() as u16,
                root_allocation: 0,
            },
            entries: entries
                .into_iter()
                .map(|(tag, value)| BthEntry {
                    unresolved_hnid: None,
                    key: tag.to_le_bytes().to_vec(),
                    value,
                })
                .collect(),
        }
    }

    fn rows_for(entries: Vec<(u32, Vec<u8>)>) -> Vec<serde_json::Value> {
        let report = PropertyContext::from_bth_with_fallback_charset(&bth(entries), None).unwrap();
        property_records(
            "msg-test",
            NodeId(0x24),
            BlockId(0x80),
            &report.context,
            Some(report.charset_resolution.charset.as_str()),
            &crate::pst::named_properties::NameToIdMap::absent(),
        )
        .into_iter()
        .map(|record| serde_json::to_value(record).unwrap())
        .collect()
    }

    fn row(rows: &[serde_json::Value], tag: u32) -> &serde_json::Value {
        let id = format!("0x{:04x}", tag >> 16);
        rows.iter()
            .find(|row| row["property_id"] == id)
            .unwrap_or_else(|| panic!("row {id}"))
    }

    #[test]
    fn string8_rows_use_the_code_page_the_context_resolves() {
        // PidTagMessageCodepage 1252 selects windows-1252 for String8 values,
        // registered or not: 0x80 is the euro sign there, not U+0080.
        let rows = rows_for(vec![
            (0x3ffd_0003, 1252u32.to_le_bytes().to_vec()),
            (0x0037_001e, vec![0x80, b'1', 0]),
            (0x8123_001e, vec![0x93, b'q', 0x94, 0]),
            (0x8124_101e, {
                let mut mv = 1u32.to_le_bytes().to_vec();
                mv.extend(8u32.to_le_bytes());
                mv.extend([0x80, 0]);
                mv
            }),
        ]);
        assert_eq!(
            row(&rows, 0x0037_001e)["decoded_value"],
            json!({"kind": "string", "value": "\u{20ac}1"})
        );
        assert_eq!(row(&rows, 0x0037_001e)["property_name"], "subject");
        assert_eq!(
            row(&rows, 0x8123_001e)["decoded_value"],
            json!({"kind": "string", "value": "\u{201c}q\u{201d}"})
        );
        assert!(row(&rows, 0x8123_001e).get("property_name").is_none());
        assert_eq!(
            row(&rows, 0x8124_101e)["decoded_value"],
            json!({"kind": "multiple_string", "value": ["\u{20ac}"]})
        );
    }

    #[test]
    fn lossy_and_failed_decodes_reach_the_row_with_raw_bytes() {
        let rows = rows_for(vec![
            (0x3ffd_0003, 65001u32.to_le_bytes().to_vec()), // UTF-8
            (0x8001_001e, vec![0xc3, 0x28, 0]),
            (0x8002_0003, vec![1, 2, 3]),
            (0x8003_000b, vec![7, 0, 0, 0]),
        ]);
        assert_eq!(row(&rows, 0x8001_001e)["decode_status"], "decoded_lossy");
        assert_eq!(row(&rows, 0x8001_001e)["raw_bytes_hex"], "c32800");
        assert_eq!(row(&rows, 0x8002_0003)["decode_status"], "malformed_length");
        assert!(row(&rows, 0x8002_0003).get("decoded_value").is_none());
        assert_eq!(row(&rows, 0x8002_0003)["raw_bytes_hex"], "010203");
        assert_eq!(row(&rows, 0x8003_000b)["decode_status"], "invalid_value");
    }

    #[test]
    fn values_beyond_the_evidence_limit_are_not_decoded_into_the_row() {
        let large_text: Vec<u8> = "x"
            .repeat(super::MAX_RAW_EVIDENCE_BYTES)
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let rows = rows_for(vec![
            (0x1000_001f, large_text),
            (0x8001_0102, vec![0; super::MAX_RAW_EVIDENCE_BYTES + 1]),
            (0x8002_0003, vec![0; super::MAX_RAW_EVIDENCE_BYTES + 1]),
            (0x8003_1003, vec![0; super::MAX_RAW_EVIDENCE_BYTES + 4]),
            (0x8004_00fd, vec![0; super::MAX_RAW_EVIDENCE_BYTES + 1]),
        ]);
        // Only strings and multi-values are held back; other types keep their
        // own status at any size.
        assert_eq!(row(&rows, 0x8002_0003)["decode_status"], "malformed_length");
        assert_eq!(
            row(&rows, 0x8003_1003)["decode_status"],
            "exceeds_evidence_limit"
        );
        assert_eq!(
            row(&rows, 0x8004_00fd)["decode_status"],
            "opaque_type_raw_only"
        );
        let body = row(&rows, 0x1000_001f);
        assert_eq!(body["decode_status"], "exceeds_evidence_limit");
        assert!(body.get("decoded_value").is_none());
        assert_eq!(
            body["raw_bytes_hex"].as_str().unwrap().len(),
            2 * super::MAX_RAW_EVIDENCE_BYTES
        );
        // A scalar binary value is described by size only, at any length.
        assert_eq!(
            row(&rows, 0x8001_0102)["decoded_value"],
            json!({"kind": "binary", "value": {"size_bytes": super::MAX_RAW_EVIDENCE_BYTES + 1}})
        );
    }

    use std::collections::HashMap;

    use super::property_records;
    use crate::pst::mapi::PR_SUBJECT;
    use crate::pst::primitives::{BlockId, NodeId};
    use crate::pst::property_context::{PropertyContext, PropertyValue};

    #[test]
    fn preserves_raw_property_bytes_and_orders_evidence_by_tag() {
        let mut values = HashMap::new();
        values.insert(
            PR_SUBJECT,
            PropertyValue {
                tag: PR_SUBJECT,
                name: "subject".to_string(),
                raw: vec![0x41, 0x00],
                decoded: None,
                status: "decode_failed".to_string(),
            },
        );
        let records = property_records(
            "msg-test",
            NodeId(0x24),
            BlockId(0x80),
            &PropertyContext::from_values(values),
            None,
            &crate::pst::named_properties::NameToIdMap::absent(),
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].raw_size_bytes, 2);
        assert_eq!(records[0].raw_bytes_hex.as_deref(), Some("4100"));
        assert!(records[0].raw_sha256.is_some());
        assert!(records[0].source_ref.contains("data_block_0x80"));
    }
}
