use std::collections::HashMap;

use crate::output::metadata::AttachmentRecord;
use crate::pst::attachment_property_context::resolve_attachment_payload;
use crate::pst::attachments::{
    attachment_metadata_from_properties, attachment_payload, attachment_payload_from_properties,
    unavailable_attachment_record_from_metadata, unavailable_attachment_record_from_properties,
    AttachmentMetadata, AttachmentPayload,
};
use crate::pst::bbt::BbtIndex;
use crate::pst::limits::ParserLimits;
use crate::pst::mapi::{
    decode_string8_with_status, decode_value_with_fallback, property_def, resolve_string8_charset,
    MapiValueType, PR_INTERNET_CPID, PR_MESSAGE_CODEPAGE,
};
use crate::pst::payload::PayloadBlock;
use crate::pst::property_context::{PropertyContext, PropertyValue};
use crate::pst::reader::PstByteReader;
use crate::pst::table_context::{TableContext, TableRow};

const COMPACT_ATTACHMENT_TABLE_MAGIC: &[u8; 4] = b"CATB";
const UTF16_COMPACT_ATTACHMENT_TABLE_MAGIC: &[u8; 4] = b"CATW";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttachmentTableWiringReport {
    pub row_count: usize,
    pub payload_count: usize,
    pub missing_payload_count: usize,
    pub status: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttachmentSubnodeWiringReport {
    pub subnode_block_count: usize,
    pub parsed_table_count: usize,
    pub parse_error_count: usize,
    pub row_count: usize,
    pub payload_count: usize,
    pub missing_payload_count: usize,
    pub parse_error_offsets: Vec<u64>,
    pub parse_error_reasons: Vec<String>,
    pub table_statuses: Vec<String>,
    pub status: String,
}

pub fn attachment_payloads_from_table(
    message_key: &str,
    table: &TableContext,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentTableWiringReport,
) {
    attachment_payloads_from_table_with_fallback_charset(message_key, table, None)
}

pub fn attachment_payloads_from_table_with_fallback_charset(
    message_key: &str,
    table: &TableContext,
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentTableWiringReport,
) {
    attachment_payloads_from_table_with_resolver(message_key, table, None, None, fallback_charset)
}

pub fn attachment_payloads_from_table_with_reader(
    message_key: &str,
    table: &TableContext,
    blocks: &[PayloadBlock],
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentTableWiringReport,
) {
    attachment_payloads_from_table_with_resolver(
        message_key,
        table,
        Some(blocks),
        Some((reader, bbt, limits)),
        fallback_charset,
    )
}

fn attachment_payloads_from_table_with_resolver(
    message_key: &str,
    table: &TableContext,
    blocks: Option<&[PayloadBlock]>,
    resolver: Option<(&PstByteReader, &BbtIndex, ParserLimits)>,
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentTableWiringReport,
) {
    let mut payloads = Vec::new();
    let mut unavailable_records = Vec::new();
    let mut missing_payload_count = 0usize;

    for (ordinal, row) in table.rows.iter().enumerate() {
        let properties =
            property_context_from_table_row_with_fallback_charset(row, fallback_charset);
        let payload = attachment_payload_from_properties(message_key, ordinal, &properties)
            .or_else(|| {
                let (Some(blocks), Some((reader, bbt, limits))) = (blocks, resolver) else {
                    return None;
                };
                attachment_payload_from_reference(
                    message_key,
                    ordinal,
                    &properties,
                    blocks,
                    reader,
                    bbt,
                    limits,
                )
            });
        if let Some(payload) = payload {
            payloads.push(payload);
        } else {
            missing_payload_count += 1;
            unavailable_records.push(unavailable_attachment_record_from_properties(
                message_key,
                ordinal,
                &properties,
                "attachment_payload_property_absent",
            ));
        }
    }

    let status = if missing_payload_count == 0 {
        "attachment_table_payloads_wired"
    } else if payloads.is_empty() {
        "attachment_table_payloads_unavailable"
    } else {
        "attachment_table_payloads_partially_wired"
    };

    let report = AttachmentTableWiringReport {
        row_count: table.rows.len(),
        payload_count: payloads.len(),
        missing_payload_count,
        status: status.to_string(),
    };

    (payloads, unavailable_records, report)
}

pub fn attachment_payloads_from_subnode_blocks(
    message_key: &str,
    blocks: &[PayloadBlock],
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentSubnodeWiringReport,
) {
    attachment_payloads_from_subnode_blocks_with_fallback_charset(message_key, blocks, None)
}

pub fn attachment_payloads_from_subnode_blocks_with_fallback_charset(
    message_key: &str,
    blocks: &[PayloadBlock],
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentSubnodeWiringReport,
) {
    attachment_payloads_from_subnode_blocks_with_resolver(
        message_key,
        blocks,
        None,
        fallback_charset,
    )
}

/// When a property context supplied a filename, the engine discards all
/// unavailable table records if *no* block supplies data. Both inline and
/// indirect data require property 0x3701. Check the entire set before
/// skipping any rows, so mixed sources still retain their original ordinals.
pub(crate) fn message_attachment_tables(
    message_key: &str,
    blocks: &[PayloadBlock],
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
    has_filename: bool,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentSubnodeWiringReport,
) {
    if has_filename {
        if let Some(report) = tables_without_data(blocks) {
            return (Vec::new(), Vec::new(), report);
        }
    }
    let (payloads, mut unavailable, report) = attachment_payloads_from_subnode_blocks_with_reader(
        message_key,
        blocks,
        reader,
        bbt,
        limits,
        fallback_charset,
    );
    if has_filename && payloads.is_empty() {
        unavailable.clear();
    }
    (payloads, unavailable, report)
}

fn tables_without_data(blocks: &[PayloadBlock]) -> Option<AttachmentSubnodeWiringReport> {
    let mut rows = 0usize;
    for block in blocks {
        if block.bytes.starts_with(COMPACT_ATTACHMENT_TABLE_MAGIC)
            || block
                .bytes
                .starts_with(UTF16_COMPACT_ATTACHMENT_TABLE_MAGIC)
        {
            return None;
        }
        rows = rows.checked_add(TableContext::rows_without_property(
            &block.bytes,
            block.block_ref.offset.0,
            crate::pst::mapi::PR_ATTACH_DATA_BIN >> 16,
        )?)?;
    }
    Some(AttachmentSubnodeWiringReport {
        subnode_block_count: blocks.len(),
        parsed_table_count: blocks.len(),
        parse_error_count: 0,
        row_count: rows,
        payload_count: 0,
        missing_payload_count: rows,
        parse_error_offsets: Vec::new(),
        parse_error_reasons: Vec::new(),
        // Message triage consumes only compact decoder prefixes, excluded above.
        table_statuses: Vec::new(),
        status: if blocks.is_empty() {
            "attachment_subnodes_empty"
        } else {
            "attachment_subnode_tables_without_payloads"
        }
        .to_string(),
    })
}

pub fn attachment_payloads_from_subnode_blocks_with_reader(
    message_key: &str,
    blocks: &[PayloadBlock],
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentSubnodeWiringReport,
) {
    attachment_payloads_from_subnode_blocks_with_resolver(
        message_key,
        blocks,
        Some((reader, bbt, limits)),
        fallback_charset,
    )
}

fn attachment_payloads_from_subnode_blocks_with_resolver(
    message_key: &str,
    blocks: &[PayloadBlock],
    resolver: Option<(&PstByteReader, &BbtIndex, ParserLimits)>,
    fallback_charset: Option<&str>,
) -> (
    Vec<AttachmentPayload>,
    Vec<AttachmentRecord>,
    AttachmentSubnodeWiringReport,
) {
    let mut payloads = Vec::new();
    let mut unavailable_records = Vec::new();
    let mut parsed_table_count = 0usize;
    let mut parse_error_count = 0usize;
    let mut row_count = 0usize;
    let mut missing_payload_count = 0usize;
    let mut parse_error_offsets = Vec::new();
    let mut parse_error_reasons = Vec::new();
    let mut table_statuses = Vec::new();
    let mut next_ordinal = 0usize;

    for block in blocks {
        match decode_attachment_block(
            message_key,
            block,
            blocks,
            next_ordinal,
            fallback_charset,
            resolver,
        ) {
            Ok((mut block_payloads, mut block_unavailable_records, report)) => {
                parsed_table_count += 1;
                table_statuses.push(report.status);
                row_count += report.row_count;
                missing_payload_count += report.missing_payload_count;
                next_ordinal += report.row_count;
                payloads.append(&mut block_payloads);
                unavailable_records.append(&mut block_unavailable_records);
            }
            Err(reason) => {
                parse_error_count += 1;
                parse_error_offsets.push(block.block_ref.offset.0);
                parse_error_reasons.push(reason);
            }
        }
    }

    let status = if payloads.is_empty() && parsed_table_count == 0 && parse_error_count == 0 {
        "attachment_subnodes_empty"
    } else if !payloads.is_empty() && parse_error_count == 0 && missing_payload_count == 0 {
        "attachment_subnode_payloads_wired"
    } else if !payloads.is_empty() {
        "attachment_subnode_payloads_partially_wired"
    } else if parsed_table_count > 0 {
        "attachment_subnode_tables_without_payloads"
    } else {
        "attachment_subnode_tables_unavailable"
    };

    let report = AttachmentSubnodeWiringReport {
        subnode_block_count: blocks.len(),
        parsed_table_count,
        parse_error_count,
        row_count,
        payload_count: payloads.len(),
        missing_payload_count,
        parse_error_offsets,
        parse_error_reasons,
        table_statuses,
        status: status.to_string(),
    };

    (payloads, unavailable_records, report)
}

fn attachment_payload_from_reference(
    message_key: &str,
    ordinal: usize,
    properties: &PropertyContext,
    blocks: &[PayloadBlock],
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) -> Option<AttachmentPayload> {
    let (bytes, status) =
        resolve_attachment_payload(properties, blocks, reader, bbt, limits).ok()?;
    let mut payload = attachment_payload(
        message_key,
        ordinal,
        attachment_metadata_from_properties(properties),
        bytes,
    );
    payload.record.extraction_status = status;
    Some(payload)
}

fn decode_attachment_block(
    message_key: &str,
    block: &PayloadBlock,
    blocks: &[PayloadBlock],
    start_ordinal: usize,
    fallback_charset: Option<&str>,
    resolver: Option<(&PstByteReader, &BbtIndex, ParserLimits)>,
) -> Result<
    (
        Vec<AttachmentPayload>,
        Vec<AttachmentRecord>,
        AttachmentTableWiringReport,
    ),
    String,
> {
    if block.bytes.starts_with(COMPACT_ATTACHMENT_TABLE_MAGIC) {
        return decode_compact_attachment_table(message_key, &block.bytes, start_ordinal);
    }
    if block
        .bytes
        .starts_with(UTF16_COMPACT_ATTACHMENT_TABLE_MAGIC)
    {
        return decode_utf16_compact_attachment_table(message_key, &block.bytes, start_ordinal);
    }

    if let Some(status) = TableContext::empty_table_status(&block.bytes, block.block_ref.offset.0)
        .map_err(|error| error.to_string())?
    {
        return Ok((
            Vec::new(),
            Vec::new(),
            AttachmentTableWiringReport {
                row_count: 0,
                payload_count: 0,
                missing_payload_count: 0,
                status,
            },
        ));
    }

    match TableContext::parse_with_report(&block.bytes, block.block_ref.offset.0) {
        Ok(table_report) => {
            let (payloads, unavailable_records, mut report) = match resolver {
                Some((reader, bbt, limits)) => attachment_payloads_from_table_with_resolver(
                    message_key,
                    &table_report.context,
                    Some(blocks),
                    Some((reader, bbt, limits)),
                    fallback_charset,
                ),
                None => attachment_payloads_from_table_with_fallback_charset(
                    message_key,
                    &table_report.context,
                    fallback_charset,
                ),
            };
            report.status = table_report.status;
            Ok((payloads, unavailable_records, report))
        }
        Err(reason) => Err(reason.to_string()),
    }
}

fn decode_compact_attachment_table(
    message_key: &str,
    bytes: &[u8],
    start_ordinal: usize,
) -> Result<
    (
        Vec<AttachmentPayload>,
        Vec<AttachmentRecord>,
        AttachmentTableWiringReport,
    ),
    String,
> {
    if bytes.len() < 8 {
        return Err("compact attachment table buffer too short".to_string());
    }

    let row_count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut cursor = 8usize;
    let mut payloads = Vec::new();
    let mut unavailable_records = Vec::new();
    let mut missing_payload_count = 0usize;

    for ordinal_offset in 0..row_count {
        if cursor + 8 > bytes.len() {
            return Err(format!(
                "compact attachment table row {ordinal_offset} header truncated"
            ));
        }

        let filename_len = u16::from_le_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
        let content_type_len = u16::from_le_bytes([bytes[cursor + 2], bytes[cursor + 3]]) as usize;
        let data_len = u32::from_le_bytes([
            bytes[cursor + 4],
            bytes[cursor + 5],
            bytes[cursor + 6],
            bytes[cursor + 7],
        ]) as usize;
        cursor += 8;

        let row_len = filename_len
            .checked_add(content_type_len)
            .and_then(|value| value.checked_add(data_len))
            .ok_or_else(|| "compact attachment table row length overflow".to_string())?;
        if cursor + row_len > bytes.len() {
            return Err(format!(
                "compact attachment table row {ordinal_offset} data truncated"
            ));
        }

        let filename = decode_utf8_field(&bytes[cursor..cursor + filename_len]);
        cursor += filename_len;
        let content_type = decode_utf8_field(&bytes[cursor..cursor + content_type_len]);
        cursor += content_type_len;
        let data = bytes[cursor..cursor + data_len].to_vec();
        cursor += data_len;

        let metadata = AttachmentMetadata {
            filename_original: filename,
            content_type,
            is_inline: false,
            content_id: None,
            attachment_method: None,
            declared_size_bytes: Some(data_len as u64),
            ..AttachmentMetadata::default()
        };

        if data.is_empty() {
            missing_payload_count += 1;
            unavailable_records.push(unavailable_attachment_record_from_metadata(
                message_key,
                start_ordinal + ordinal_offset,
                metadata,
                "attachment_payload_empty",
            ));
            continue;
        }

        payloads.push(attachment_payload(
            message_key,
            start_ordinal + ordinal_offset,
            metadata,
            data,
        ));
    }

    let status = if missing_payload_count == 0 {
        "compact_attachment_table_payloads_wired"
    } else if payloads.is_empty() {
        "compact_attachment_table_payloads_unavailable"
    } else {
        "compact_attachment_table_payloads_partially_wired"
    };

    Ok((
        payloads,
        unavailable_records,
        AttachmentTableWiringReport {
            row_count,
            payload_count: row_count.saturating_sub(missing_payload_count),
            missing_payload_count,
            status: status.to_string(),
        },
    ))
}

fn decode_utf16_compact_attachment_table(
    message_key: &str,
    bytes: &[u8],
    start_ordinal: usize,
) -> Result<
    (
        Vec<AttachmentPayload>,
        Vec<AttachmentRecord>,
        AttachmentTableWiringReport,
    ),
    String,
> {
    if bytes.len() < 8 {
        return Err("utf16 compact attachment table buffer too short".to_string());
    }

    let row_count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut cursor = 8usize;
    let mut payloads = Vec::new();
    let mut unavailable_records = Vec::new();
    let mut missing_payload_count = 0usize;

    for ordinal_offset in 0..row_count {
        if cursor + 8 > bytes.len() {
            return Err(format!(
                "utf16 compact attachment table row {ordinal_offset} header truncated"
            ));
        }

        let filename_len = u16::from_le_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
        let content_type_len = u16::from_le_bytes([bytes[cursor + 2], bytes[cursor + 3]]) as usize;
        let data_len = u32::from_le_bytes([
            bytes[cursor + 4],
            bytes[cursor + 5],
            bytes[cursor + 6],
            bytes[cursor + 7],
        ]) as usize;
        cursor += 8;

        if !filename_len.is_multiple_of(2) || !content_type_len.is_multiple_of(2) {
            return Err(format!(
                "utf16 compact attachment table row {ordinal_offset} has odd string byte length"
            ));
        }

        let row_len = filename_len
            .checked_add(content_type_len)
            .and_then(|value| value.checked_add(data_len))
            .ok_or_else(|| "utf16 compact attachment table row length overflow".to_string())?;
        if cursor + row_len > bytes.len() {
            return Err(format!(
                "utf16 compact attachment table row {ordinal_offset} data truncated"
            ));
        }

        let filename = decode_utf16_field(&bytes[cursor..cursor + filename_len]);
        cursor += filename_len;
        let content_type = decode_utf16_field(&bytes[cursor..cursor + content_type_len]);
        cursor += content_type_len;
        let data = bytes[cursor..cursor + data_len].to_vec();
        cursor += data_len;

        let metadata = AttachmentMetadata {
            filename_original: filename,
            content_type,
            is_inline: false,
            content_id: None,
            attachment_method: None,
            declared_size_bytes: Some(data_len as u64),
            ..AttachmentMetadata::default()
        };

        if data.is_empty() {
            missing_payload_count += 1;
            unavailable_records.push(unavailable_attachment_record_from_metadata(
                message_key,
                start_ordinal + ordinal_offset,
                metadata,
                "attachment_payload_empty",
            ));
            continue;
        }

        payloads.push(attachment_payload(
            message_key,
            start_ordinal + ordinal_offset,
            metadata,
            data,
        ));
    }

    let status = if missing_payload_count == 0 {
        "utf16_compact_attachment_table_payloads_wired"
    } else if payloads.is_empty() {
        "utf16_compact_attachment_table_payloads_unavailable"
    } else {
        "utf16_compact_attachment_table_payloads_partially_wired"
    };

    Ok((
        payloads,
        unavailable_records,
        AttachmentTableWiringReport {
            row_count,
            payload_count: row_count.saturating_sub(missing_payload_count),
            missing_payload_count,
            status: status.to_string(),
        },
    ))
}

fn decode_utf8_field(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        None
    } else {
        Some(
            String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .to_string(),
        )
    }
}

#[allow(unknown_lints)]
#[allow(clippy::chunks_exact_to_as_chunks)]
fn decode_utf16_field(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let units = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|unit| *unit != 0)
        .collect::<Vec<_>>();
    if units.is_empty() {
        None
    } else {
        Some(String::from_utf16_lossy(&units))
    }
}

pub fn property_context_from_table_row(row: &TableRow) -> PropertyContext {
    property_context_from_table_row_with_fallback_charset(row, None)
}

pub fn property_context_from_table_row_with_fallback_charset(
    row: &TableRow,
    fallback_charset: Option<&str>,
) -> PropertyContext {
    let mut values = HashMap::new();
    let charset_resolution = resolve_string8_charset(
        row.values
            .iter()
            .find(|(tag, _)| *tag == PR_MESSAGE_CODEPAGE)
            .map(|(_, raw)| raw.as_slice()),
        row.values
            .iter()
            .find(|(tag, _)| *tag == PR_INTERNET_CPID)
            .map(|(_, raw)| raw.as_slice()),
        fallback_charset,
    );

    for (tag, raw) in &row.values {
        let (name, decoded, status) = if let Some(def) = property_def(*tag) {
            let decoded = decode_value_with_fallback(
                def.value_type,
                raw,
                Some(charset_resolution.charset.as_str()),
            )
            .ok();
            let conversion_error = def.value_type == MapiValueType::String8
                && decode_string8_with_status(raw, Some(charset_resolution.charset.as_str())).1;
            let status = if conversion_error {
                "selected_charset_conversion_error"
            } else {
                "selected"
            };
            (def.name.to_string(), decoded, status.to_string())
        } else {
            (
                format!("unknown_0x{tag:08x}"),
                None,
                "not_selected".to_string(),
            )
        };

        values.insert(
            *tag,
            PropertyValue {
                tag: *tag,
                name,
                raw: raw.clone(),
                decoded,
                status,
            },
        );
    }

    PropertyContext { values }
}

#[cfg(test)]
mod tests {
    use super::{
        attachment_payloads_from_subnode_blocks, attachment_payloads_from_table,
        attachment_payloads_from_table_with_reader,
        property_context_from_table_row_with_fallback_charset,
    };
    use crate::pst::mapi::{
        PR_ATTACH_DATA_BIN, PR_ATTACH_LONG_FILENAME, PR_ATTACH_METHOD, PR_ATTACH_MIME_TAG,
        PR_ATTACH_SIZE, PR_MESSAGE_CODEPAGE, PR_SUBJECT_A,
    };
    use crate::pst::payload::PayloadBlock;
    use crate::pst::primitives::{BlockId, BlockRef, ByteOffset};
    use crate::pst::table_context::{TableContext, TableRow};

    #[test]
    fn applies_row_codepage_to_string8_attachment_metadata() {
        let row = TableRow {
            row_id: 0,
            values: vec![
                (PR_MESSAGE_CODEPAGE, 1252i32.to_le_bytes().to_vec()),
                (PR_SUBJECT_A, vec![0x80, 0]),
            ],
        };
        let context = property_context_from_table_row_with_fallback_charset(&row, None);
        assert_eq!(context.string_value(PR_SUBJECT_A).as_deref(), Some("€"));
    }

    #[test]
    fn wires_attachment_payloads_from_table_rows() {
        let table = TableContext {
            columns: Vec::new(),
            rows: vec![TableRow {
                row_id: 0,
                values: vec![
                    (PR_ATTACH_DATA_BIN, b"attachment bytes".to_vec()),
                    (PR_ATTACH_LONG_FILENAME, utf16le("report.pdf")),
                    (PR_ATTACH_MIME_TAG, utf16le("application/pdf")),
                    (PR_ATTACH_SIZE, 16i32.to_le_bytes().to_vec()),
                    (PR_ATTACH_METHOD, 1i32.to_le_bytes().to_vec()),
                ],
            }],
        };

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_table("msg_123", &table);
        assert_eq!(payloads.len(), 1);
        assert!(unavailable_records.is_empty());
        assert_eq!(payloads[0].record.filename_safe, "report.pdf");
        assert_eq!(
            payloads[0].record.content_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(payloads[0].record.declared_size_bytes, Some(16));
        assert_eq!(payloads[0].record.size_status, "size_matched");
        assert_eq!(payloads[0].record.attachment_method, Some(1));
        assert_eq!(payloads[0].bytes, b"attachment bytes");
        assert_eq!(report.row_count, 1);
        assert_eq!(report.payload_count, 1);
        assert_eq!(report.missing_payload_count, 0);
        assert_eq!(report.status, "attachment_table_payloads_wired");
    }

    #[test]
    fn resolves_table_row_hnid_reference_through_slblock() {
        let payload = b"table row reference payload";
        let payload_offset = 4096u64;
        let tempdir = tempfile::tempdir().unwrap();
        let path = tempdir.path().join("table-row-reference.pst");
        let mut file_bytes = vec![0u8; payload_offset as usize + payload.len()];
        file_bytes[payload_offset as usize..].copy_from_slice(payload);
        std::fs::write(&path, file_bytes).unwrap();
        let reader = crate::pst::reader::PstByteReader::open(&path).unwrap();
        let bbt = crate::pst::bbt::BbtIndex {
            root: None,
            entries: vec![crate::pst::bbt::BbtEntry {
                block_id: BlockId(0x10c),
                offset: ByteOffset(payload_offset),
                size: payload.len() as u64,
            }],
            parsed_pages: 0,
            discovered_child_pages: 0,
            traversal_error_count: 0,
            duplicate_entry_count: 0,
            truncated_entry_count: 0,
            status: "test".to_string(),
            lookup_index: Default::default(),
            page_limit_reached: false,
            damaged_pages: 0,
        };
        let slblock = {
            let mut bytes = vec![0x02, 0x00, 0x01, 0x00, 0, 0, 0, 0];
            bytes.extend_from_slice(&0x311u64.to_le_bytes());
            bytes.extend_from_slice(&0x10cu64.to_le_bytes());
            bytes.extend_from_slice(&0u64.to_le_bytes());
            bytes
        };
        let blocks = vec![
            PayloadBlock {
                bid_width: 8,
                block_id: BlockId(0x106),
                block_ref: BlockRef {
                    block_id: BlockId(0x106),
                    offset: ByteOffset(1024),
                    size: slblock.len() as u64,
                },
                bytes: slblock,
                status: "test".to_string(),
            },
            PayloadBlock {
                bid_width: 8,
                block_id: BlockId(0x10c),
                block_ref: BlockRef {
                    block_id: BlockId(0x10c),
                    offset: ByteOffset(payload_offset),
                    size: payload.len() as u64,
                },
                bytes: payload.to_vec(),
                status: "test".to_string(),
            },
        ];
        let table = TableContext {
            columns: Vec::new(),
            rows: vec![TableRow {
                row_id: 0,
                values: vec![
                    (PR_ATTACH_DATA_BIN, 0x311u32.to_le_bytes().to_vec()),
                    (PR_ATTACH_LONG_FILENAME, utf16le("reference.bin")),
                    (PR_ATTACH_MIME_TAG, utf16le("application/octet-stream")),
                    (
                        PR_ATTACH_SIZE,
                        (payload.len() as i32).to_le_bytes().to_vec(),
                    ),
                    (PR_ATTACH_METHOD, 2i32.to_le_bytes().to_vec()),
                ],
            }],
        };
        let (payloads, unavailable_records, report) = attachment_payloads_from_table_with_reader(
            "msg_reference",
            &table,
            &blocks,
            &reader,
            &bbt,
            crate::pst::limits::ParserLimits::default(),
            None,
        );
        assert!(unavailable_records.is_empty());
        assert_eq!(report.payload_count, 1);
        assert_eq!(payloads[0].bytes, payload);
        assert_eq!(payloads[0].record.attachment_method, Some(2));
        assert_eq!(payloads[0].record.size_status, "size_matched");
        assert!(payloads[0]
            .record
            .extraction_status
            .starts_with("attachment_payload_extracted_data_tree"));
    }

    #[test]
    fn reports_missing_attachment_payloads_with_metadata_records() {
        let table = TableContext {
            columns: Vec::new(),
            rows: vec![TableRow {
                row_id: 0,
                values: vec![
                    (PR_ATTACH_LONG_FILENAME, utf16le("missing.pdf")),
                    (PR_ATTACH_MIME_TAG, utf16le("application/pdf")),
                    (PR_ATTACH_SIZE, 42i32.to_le_bytes().to_vec()),
                    (PR_ATTACH_METHOD, 5i32.to_le_bytes().to_vec()),
                ],
            }],
        };

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_table("msg_123", &table);
        assert!(payloads.is_empty());
        assert_eq!(unavailable_records.len(), 1);
        assert_eq!(unavailable_records[0].filename_safe, "missing.pdf");
        assert_eq!(
            unavailable_records[0].content_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(unavailable_records[0].declared_size_bytes, Some(42));
        assert_eq!(
            unavailable_records[0].size_status,
            "payload_unavailable_declared_size_present"
        );
        assert_eq!(unavailable_records[0].attachment_method, Some(5));
        assert_eq!(
            unavailable_records[0].extraction_status,
            "embedded_message_payload_deferred"
        );
        assert_eq!(report.missing_payload_count, 1);
        assert_eq!(report.status, "attachment_table_payloads_unavailable");
    }

    #[test]
    fn filename_fallback_counts_complete_rows_and_defers_every_possible_payload() {
        for width in [0, 1, 3, 4, 12] {
            for len in 8..=27 {
                let mut buf = vec![1, 0, 4, 0, width, 0, 0, 0];
                buf.resize(len, 0);
                let blocks = [payload_block(1, 0, buf)];
                let (_, records, full) = attachment_payloads_from_subnode_blocks("msg", &blocks);
                let fast = super::tables_without_data(&blocks).unwrap();
                assert_eq!(fast.status, full.status);
                assert_eq!(fast.missing_payload_count, records.len());
                assert_eq!(fast.row_count, full.row_count);
            }
        }
        for bytes in [
            table_buf(),
            compact_attachment_table_buf(),
            b"CATW0000".to_vec(),
            vec![0; 7],
        ] {
            let blocks = [payload_block(1, 0, vec![0; 8]), payload_block(2, 0, bytes)];
            assert!(super::tables_without_data(&blocks).is_none());
        }
    }

    #[test]
    fn wires_attachment_payloads_from_subnode_table_blocks() {
        let block = payload_block(100, 0, table_buf());

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert_eq!(payloads.len(), 1);
        assert!(unavailable_records.is_empty());
        assert_eq!(payloads[0].record.filename_safe, "report.pdf");
        assert_eq!(payloads[0].bytes, b"attachment bytes");
        assert_eq!(report.subnode_block_count, 1);
        assert_eq!(report.parsed_table_count, 1);
        assert_eq!(report.payload_count, 1);
        assert_eq!(report.table_statuses, vec!["table_context_parsed"]);
        assert_eq!(report.status, "attachment_subnode_payloads_wired");
    }

    #[test]
    fn wires_compact_attachment_table_blocks() {
        let block = payload_block(100, 0, compact_attachment_table_buf());

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert_eq!(payloads.len(), 1);
        assert!(unavailable_records.is_empty());
        assert_eq!(payloads[0].record.filename_safe, "compact.txt");
        assert_eq!(
            payloads[0].record.content_type.as_deref(),
            Some("text/plain")
        );
        assert_eq!(payloads[0].record.declared_size_bytes, Some(13));
        assert_eq!(payloads[0].record.size_status, "size_matched");
        assert_eq!(payloads[0].bytes, b"compact bytes");
        assert_eq!(report.subnode_block_count, 1);
        assert_eq!(report.parsed_table_count, 1);
        assert_eq!(
            report.table_statuses,
            vec!["compact_attachment_table_payloads_wired"]
        );
        assert_eq!(report.status, "attachment_subnode_payloads_wired");
    }

    #[test]
    fn wires_utf16_compact_attachment_table_blocks() {
        let block = payload_block(100, 0, utf16_compact_attachment_table_buf());

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert_eq!(payloads.len(), 1);
        assert!(unavailable_records.is_empty());
        assert_eq!(payloads[0].record.filename_safe, "utf16-report.pdf");
        assert_eq!(
            payloads[0].record.content_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(payloads[0].record.declared_size_bytes, Some(19));
        assert_eq!(payloads[0].record.size_status, "size_matched");
        assert_eq!(payloads[0].bytes, b"utf16 compact bytes");
        assert_eq!(report.subnode_block_count, 1);
        assert_eq!(report.parsed_table_count, 1);
        assert_eq!(
            report.table_statuses,
            vec!["utf16_compact_attachment_table_payloads_wired"]
        );
        assert_eq!(report.status, "attachment_subnode_payloads_wired");
    }

    #[test]
    fn preserves_parse_error_fallback_for_invalid_utf16_compact_rows() {
        let block = payload_block(100, 4096, invalid_utf16_compact_attachment_table_buf());

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert!(payloads.is_empty());
        assert!(unavailable_records.is_empty());
        assert_eq!(report.parse_error_count, 1);
        assert_eq!(report.parse_error_offsets, vec![4096]);
        assert!(report.parse_error_reasons[0].contains("odd string byte length"));
        assert_eq!(report.status, "attachment_subnode_tables_unavailable");
    }

    #[test]
    fn reports_compact_attachment_table_missing_payloads_with_metadata_records() {
        let block = payload_block(100, 0, compact_attachment_table_missing_payload_buf());

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert!(payloads.is_empty());
        assert_eq!(unavailable_records.len(), 1);
        assert_eq!(unavailable_records[0].filename_safe, "compact-missing.txt");
        assert_eq!(
            unavailable_records[0].content_type.as_deref(),
            Some("text/plain")
        );
        assert_eq!(unavailable_records[0].declared_size_bytes, Some(0));
        assert_eq!(
            unavailable_records[0].size_status,
            "payload_unavailable_declared_size_present"
        );
        assert_eq!(
            unavailable_records[0].extraction_status,
            "attachment_payload_empty"
        );
        assert_eq!(report.parsed_table_count, 1);
        assert_eq!(report.missing_payload_count, 1);
        assert_eq!(
            report.table_statuses,
            vec!["compact_attachment_table_payloads_unavailable"]
        );
        assert_eq!(report.status, "attachment_subnode_tables_without_payloads");
    }

    #[test]
    fn reports_unparseable_subnode_table_blocks() {
        let block = payload_block(100, 4096, vec![1, 2, 3]);

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &[block]);
        assert!(payloads.is_empty());
        assert!(unavailable_records.is_empty());
        assert_eq!(report.parse_error_count, 1);
        assert_eq!(report.parse_error_offsets, vec![4096]);
        assert_eq!(report.parse_error_reasons.len(), 1);
        assert!(report.parse_error_reasons[0].contains("table context buffer too short"));
        assert_eq!(report.status, "attachment_subnode_tables_unavailable");
    }

    #[test]
    fn reports_partial_subnode_attachment_compatibility() {
        let blocks = vec![
            payload_block(100, 0, table_buf()),
            payload_block(101, 8192, vec![1, 2, 3]),
            payload_block(102, 16384, missing_payload_table_buf()),
        ];

        let (payloads, unavailable_records, report) =
            attachment_payloads_from_subnode_blocks("msg_123", &blocks);
        assert_eq!(payloads.len(), 1);
        assert_eq!(unavailable_records.len(), 1);
        assert_eq!(unavailable_records[0].filename_safe, "missing.pdf");
        assert_eq!(report.subnode_block_count, 3);
        assert_eq!(report.parsed_table_count, 2);
        assert_eq!(report.parse_error_count, 1);
        assert_eq!(report.row_count, 2);
        assert_eq!(report.payload_count, 1);
        assert_eq!(report.missing_payload_count, 1);
        assert_eq!(report.parse_error_offsets, vec![8192]);
        assert_eq!(report.status, "attachment_subnode_payloads_partially_wired");
    }

    fn payload_block(block_id: u64, offset: u64, bytes: Vec<u8>) -> PayloadBlock {
        PayloadBlock {
            bid_width: 8,
            block_id: BlockId(block_id),
            block_ref: BlockRef {
                block_id: BlockId(block_id),
                offset: ByteOffset(offset),
                size: bytes.len() as u64,
            },
            bytes,
            status: "payload_loaded".to_string(),
        }
    }

    fn table_buf() -> Vec<u8> {
        let attachment_bytes = b"attachment bytes";
        let filename = utf16le_fixed("report.pdf", 24);
        let mime = utf16le_fixed("application/pdf", 32);
        let size = 16i32.to_le_bytes();
        let method = 1i32.to_le_bytes();
        let row_width =
            attachment_bytes.len() + filename.len() + mime.len() + size.len() + method.len();
        let mut buf = Vec::new();
        buf.extend_from_slice(&5u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&(row_width as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_DATA_BIN.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(attachment_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_LONG_FILENAME.to_le_bytes());
        buf.extend_from_slice(&(attachment_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_MIME_TAG.to_le_bytes());
        buf.extend_from_slice(&((attachment_bytes.len() + filename.len()) as u16).to_le_bytes());
        buf.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_SIZE.to_le_bytes());
        buf.extend_from_slice(
            &((attachment_bytes.len() + filename.len() + mime.len()) as u16).to_le_bytes(),
        );
        buf.extend_from_slice(&(size.len() as u16).to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_METHOD.to_le_bytes());
        buf.extend_from_slice(
            &((attachment_bytes.len() + filename.len() + mime.len() + size.len()) as u16)
                .to_le_bytes(),
        );
        buf.extend_from_slice(&(method.len() as u16).to_le_bytes());
        buf.extend_from_slice(attachment_bytes);
        buf.extend_from_slice(&filename);
        buf.extend_from_slice(&mime);
        buf.extend_from_slice(&size);
        buf.extend_from_slice(&method);
        buf
    }

    fn missing_payload_table_buf() -> Vec<u8> {
        let filename = utf16le_fixed("missing.pdf", 24);
        let row_width = filename.len();
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&(row_width as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&PR_ATTACH_LONG_FILENAME.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&filename);
        buf
    }

    fn compact_attachment_table_buf() -> Vec<u8> {
        let filename = b"compact.txt";
        let mime = b"text/plain";
        let payload = b"compact bytes";
        let mut buf = Vec::new();
        buf.extend_from_slice(b"CATB");
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(filename);
        buf.extend_from_slice(mime);
        buf.extend_from_slice(payload);
        buf
    }

    fn compact_attachment_table_missing_payload_buf() -> Vec<u8> {
        let filename = b"compact-missing.txt";
        let mime = b"text/plain";
        let mut buf = Vec::new();
        buf.extend_from_slice(b"CATB");
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(filename);
        buf.extend_from_slice(mime);
        buf
    }

    fn utf16_compact_attachment_table_buf() -> Vec<u8> {
        let filename = utf16le("utf16-report.pdf");
        let mime = utf16le("application/pdf");
        let payload = b"utf16 compact bytes";
        let mut buf = Vec::new();
        buf.extend_from_slice(b"CATW");
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&filename);
        buf.extend_from_slice(&mime);
        buf.extend_from_slice(payload);
        buf
    }

    fn invalid_utf16_compact_attachment_table_buf() -> Vec<u8> {
        let filename = b"x";
        let mime = utf16le("text/plain");
        let payload = b"payload";
        let mut buf = Vec::new();
        buf.extend_from_slice(b"CATW");
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(mime.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(filename);
        buf.extend_from_slice(&mime);
        buf.extend_from_slice(payload);
        buf
    }

    fn utf16le(value: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        for unit in value.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes
    }

    fn utf16le_fixed(value: &str, len: usize) -> Vec<u8> {
        let mut bytes = utf16le(value);
        bytes.resize(len, 0);
        bytes
    }
}
