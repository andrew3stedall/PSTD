use crate::error::PstdResult;
use crate::pst::bbt::BbtIndex;
use crate::pst::bth::{BthHeader, BthMap, HeapProperties};
use crate::pst::heap::{
    heap_candidates, heap_signature_offsets_with_limit, HeapOnNode, PQ12_MAX_HEAP_SCAN_OFFSET,
};
use crate::pst::limits::ParserLimits;
use crate::pst::nbt::{NbtEntry, NbtIndex};
use crate::pst::payload::{load_payload_block, PayloadBlock};
use crate::pst::pc_tree::read_property_context_tree;
use crate::pst::primitives::NodeId;
use crate::pst::property_context::{
    MessageProperties, PropertyContext, PropertyContextParseReport,
};
use crate::pst::reader::PstByteReader;
use crate::pst::subnodes::SubnodeReference;
use crate::pst::tc_reader::TcSource;

/// A BID with this bit set names an XBLOCK/XXBLOCK, not a data block.
const BID_INTERNAL_MASK: u64 = 0x02;
const XBLOCK_TYPE: u8 = 0x01;

/// A node's data is a data tree when its BID is internal and the block is an
/// XBLOCK (level 1) or XXBLOCK (level 2). Both must agree: the deterministic
/// ANSI fixtures label flat data blocks with internal BIDs, and those keep
/// the single-block path.
fn is_data_tree_root(bid: u64, bytes: &[u8]) -> bool {
    bid & BID_INTERNAL_MASK != 0
        && bytes.len() >= 8
        && bytes[0] == XBLOCK_TYPE
        && matches!(bytes[1], 1 | 2)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NodePayloadReport {
    pub node_id: u64,
    pub data_block_id: u64,
    pub payload_size_bytes: u64,
    pub property_count: usize,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct LoadedNodePayload {
    pub payload: PayloadBlock,
    pub properties: PropertyContext,
    pub property_report: PropertyContextParseReport,
    pub report: NodePayloadReport,
}

pub fn load_node_property_context(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    entry: &NbtEntry,
    limits: ParserLimits,
) -> PstdResult<LoadedNodePayload> {
    load_node_property_context_with_fallback_charset(reader, bbt, entry, limits, None)
}

pub fn load_node_property_context_with_fallback_charset(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    entry: &NbtEntry,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
) -> PstdResult<LoadedNodePayload> {
    let payload = load_payload_block(reader, bbt, entry.data_block_id, limits)?;
    let (bth, traversal_status) = load_node_bth(reader, bbt, entry, limits, &payload)?;
    let property_report = node_properties(
        reader,
        bbt,
        entry,
        limits,
        fallback_charset,
        bth.into_owned(),
        &traversal_status,
    )?;
    let properties = property_report
        .context
        .clone()
        .with_pq10_traversal_status(&traversal_status);
    let report = NodePayloadReport {
        node_id: entry.node_id.0,
        data_block_id: entry.data_block_id.0,
        payload_size_bytes: payload.bytes.len() as u64,
        property_count: property_report.parsed_property_count,
        status: format!("node_property_context_loaded; traversal={traversal_status}"),
    };

    Ok(LoadedNodePayload {
        payload,
        properties,
        property_report,
        report,
    })
}

/// The property context of the one node with `node_id`, read only when it is
/// structurally trustworthy: the node is unique, every BTH record is a unique
/// readable key, and the heap was read at the block start or through the
/// node's data tree. `Ok(None)` means the node is absent. Errors are bounded
/// status codes, so a caller never mistakes an unreadable context for an
/// empty one.
pub fn load_structured_property_context(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    nbt: &NbtIndex,
    node_id: u64,
    limits: ParserLimits,
) -> Result<Option<PropertyContext>, &'static str> {
    let Some(entry) = nbt.lookup(NodeId(node_id)) else {
        return Ok(None);
    };
    if nbt
        .entries
        .iter()
        .filter(|candidate| candidate.node_id.0 == node_id)
        .count()
        > 1
    {
        return Err("duplicate_nodes");
    }
    let loaded = load_node_property_context(reader, bbt, entry, limits)
        .map_err(|_| "property_context_unreadable")?;
    // A repeated or unreadable key would let one record silently replace
    // another.
    if loaded.property_report.bth_entry_count != loaded.property_report.parsed_property_count {
        return Err("property_context_keys_not_unique");
    }
    // An unreadable data tree yields an empty context, and a heap found by
    // probing later offsets is not structural evidence.
    match loaded
        .report
        .status
        .split_once("traversal=")
        .map(|(_, t)| t)
    {
        // The data-tree reader already requires the PC heap signature and
        // the 2-byte key, 6-byte value layout.
        Some(t) if t.starts_with("heap_bth_property_context_data_tree") => {}
        Some("heap_bth_property_context") if is_property_context_heap(&loaded.payload.bytes) => {}
        _ => return Err("property_context_traversal_unstructured"),
    }
    // A PC key is the 16-bit property ID; the type lives in the record. Two
    // records for one ID with different types would both survive under
    // their full tags, and either could answer a lookup.
    let context = loaded.property_report.context;
    let ids: std::collections::HashSet<u32> = context.values.keys().map(|tag| tag >> 16).collect();
    if ids.len() != context.values.len() {
        return Err("property_context_keys_not_unique");
    }
    // The parsed context, without the synthetic traversal row.
    Ok(Some(context))
}

const HEAP_CLIENT_PROPERTY_CONTEXT: u8 = 0xbc;
const BTH_HEADER_TYPE: u8 = 0xb5;

/// A single-block heap at the block start whose client is a property context
/// and whose BTH has the PC layout: 2-byte keys, 6-byte values ([MS-PST]
/// 2.3.3), with every BTH node a whole number of records. A generic BTH must
/// not be read as a property context, and the shared reader would drop a partial record.
fn is_property_context_heap(block: &[u8]) -> bool {
    let Ok(heap) = crate::pst::heap::HeapOnNode::parse(block, 0) else {
        return false;
    };
    // Every reference must be a heap ID: hidType 0 ([MS-PST] 2.3.1.1). The
    // shared reader ignores those bits, so 0x42 would read allocation 2.
    let is_hid = |hid: u32| hid & 0x1f == 0;
    if heap.header.client_signature != HEAP_CLIENT_PROPERTY_CONTEXT
        || !is_hid(heap.header.user_root)
    {
        return false;
    }
    let Ok(header) = heap.allocation_by_hid(block, heap.header.user_root, 0) else {
        return false;
    };
    let Some(&[BTH_HEADER_TYPE, 2, 6, levels, a, b, c, d]) = header.get(0..8) else {
        return false;
    };
    // Each allocation is visited at most once per level, which bounds the walk.
    let mut budget = usize::from(heap.header.allocation_count) * (usize::from(levels) + 1);
    let mut nodes = vec![(u32::from_le_bytes([a, b, c, d]), levels)];
    while let Some((hid, level)) = nodes.pop() {
        if hid == 0 && level == levels {
            continue; // an empty BTH has no root
        }
        let Some(rest) = budget.checked_sub(1).filter(|_| is_hid(hid)) else {
            return false;
        };
        budget = rest;
        let Ok(node) = heap.allocation_by_hid(block, hid, 0) else {
            return false;
        };
        let record = if level == 0 { 8 } else { 6 };
        if !node.len().is_multiple_of(record) {
            return false;
        }
        if level > 0 {
            for entry in node.as_chunks::<6>().0 {
                let child = u32::from_le_bytes([entry[2], entry[3], entry[4], entry[5]]);
                nodes.push((child, level - 1));
            }
        }
    }
    true
}

/// Only the public node loader needs both the original report and a
/// traversal-annotated copy. Message extraction consumes the annotated context.
pub(crate) fn load_message_properties(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    entry: &NbtEntry,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
    reference: Option<&SubnodeReference>,
    archive: bool,
) -> PstdResult<(MessageProperties, bool, PstByteReader)> {
    let payload = load_payload_block(reader, bbt, entry.data_block_id, limits)?;
    let (bth, traversal) = load_node_bth(reader, bbt, entry, limits, &payload)?;
    // Only probe subnodes after the primary PC has passed its structural parse.
    // The probe reference and the PC's own namespace can differ (duplicate NIDs).
    let reader = reader.for_message(bbt, reference, limits);
    let is_heap = traversal.starts_with("heap_bth");
    let report = match bth {
        NodeBth::Heap(mut heap) if !archive => {
            crate::pst::property_source::resolve_heap_values(
                &mut heap,
                entry.subnode_block_id,
                &reader,
                bbt,
                limits,
            );
            MessageProperties::project(heap, fallback_charset, traversal)
        }
        other => MessageProperties::full(
            node_properties(
                &reader,
                bbt,
                entry,
                limits,
                fallback_charset,
                other.into_owned(),
                &traversal,
            )?,
            traversal,
        ),
    };
    Ok((report, is_heap, reader))
}

enum NodeBth<'a> {
    Heap(HeapProperties<'a>),
    Owned(BthMap),
}

impl NodeBth<'_> {
    fn into_owned(self) -> BthMap {
        match self {
            Self::Heap(heap) => heap.into_owned(),
            Self::Owned(bth) => bth,
        }
    }
}

fn load_node_bth<'a>(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    entry: &NbtEntry,
    limits: ParserLimits,
    payload: &'a PayloadBlock,
) -> PstdResult<(NodeBth<'a>, String)> {
    let payload_base_offset = payload.block_ref.offset.0;
    let (bth, traversal_status) = if is_data_tree_root(entry.data_block_id.0, &payload.bytes) {
        // The heap spans a data tree: read it by structure, never by probing
        // the XBLOCK's own bytes for something that looks like a heap.
        let source = TcSource {
            reader,
            bbt,
            limits,
        };
        match read_property_context_tree(source, payload) {
            Ok((bth, blocks)) => (
                NodeBth::Owned(bth),
                format!("heap_bth_property_context_data_tree; data_tree_blocks={blocks}"),
            ),
            Err(reason) => (
                NodeBth::Owned(BthMap {
                    header: BthHeader {
                        key_size: 0,
                        value_size: 0,
                        entry_count: 0,
                        root_allocation: 0,
                    },
                    entries: Vec::new(),
                }),
                format!(
                    "data_tree_property_context_unreadable; reason={}",
                    sanitized_reason(&reason.to_string())
                ),
            ),
        }
    } else {
        match load_heap_bth_from_candidates(&payload.bytes, payload_base_offset) {
            Ok((bth, status)) => (NodeBth::Heap(bth), status),
            Err(reason) => (
                NodeBth::Owned(BthMap::parse(&payload.bytes, payload_base_offset)?),
                format!("legacy_flat_bth_property_context; pq11_heap_probe={reason}"),
            ),
        }
    };
    Ok((bth, traversal_status))
}

fn node_properties(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    entry: &NbtEntry,
    limits: ParserLimits,
    fallback_charset: Option<&str>,
    mut bth: BthMap,
    traversal_status: &str,
) -> PstdResult<PropertyContextParseReport> {
    if traversal_status.starts_with("heap_bth") {
        crate::pst::property_source::resolve_values(
            &mut bth,
            entry.subnode_block_id,
            reader,
            bbt,
            limits,
        );
    }
    PropertyContext::from_owned_bth(bth, fallback_charset)
}

fn load_heap_bth_from_candidates(
    buf: &[u8],
    base_offset: u64,
) -> Result<(HeapProperties<'_>, String), String> {
    let mut candidates = heap_candidates(buf, PQ12_MAX_HEAP_SCAN_OFFSET).peekable();
    if candidates.peek().is_none() {
        return Err(candidate_not_found_reason(buf));
    }

    let mut last_error = "candidate_not_parsed".to_string();
    for candidate_offset in candidates {
        let candidate_buf = &buf[candidate_offset..];
        let candidate_base_offset = base_offset + candidate_offset as u64;
        match HeapOnNode::parse(candidate_buf, candidate_base_offset) {
            Ok(heap) => match HeapProperties::parse(&heap, candidate_buf, candidate_base_offset) {
                Ok(bth) => {
                    let status = if candidate_offset == 0 {
                        "heap_bth_property_context".to_string()
                    } else {
                        format!("heap_bth_property_context_at_offset_{candidate_offset}")
                    };
                    return Ok((bth, status));
                }
                Err(reason) => {
                    last_error = format!(
                        "candidate_bth_failed_at_offset_{candidate_offset}:{}; pq12_boundary=candidate_bth_failed; pq12_payload_bucket={}",
                        sanitized_reason(&reason.to_string()),
                        payload_size_bucket(buf.len())
                    );
                }
            },
            Err(reason) => {
                last_error = format!(
                    "candidate_heap_failed_at_offset_{candidate_offset}:{}; pq12_boundary=candidate_heap_failed; pq12_payload_bucket={}",
                    sanitized_reason(&reason.to_string()),
                    payload_size_bucket(buf.len())
                );
            }
        }
    }

    Err(last_error)
}

fn candidate_not_found_reason(buf: &[u8]) -> String {
    let signatures = heap_signature_offsets_with_limit(buf, PQ12_MAX_HEAP_SCAN_OFFSET);
    if let Some(first_offset) = signatures.first() {
        format!(
            "candidate_not_found; pq12_boundary=signature_without_valid_page_map; pq12_first_signature_offset_{first_offset}; pq12_signature_count={}; pq12_payload_bucket={}",
            signatures.len(),
            payload_size_bucket(buf.len())
        )
    } else {
        format!(
            "candidate_not_found; pq12_boundary=no_signature_in_first_4096; pq12_payload_bucket={}",
            payload_size_bucket(buf.len())
        )
    }
}

fn payload_size_bucket(len: usize) -> &'static str {
    match len {
        0..=127 => "lt_128",
        128..=511 => "lt_512",
        512..=4095 => "lt_4096",
        4096..=65535 => "lt_65536",
        _ => "gte_65536",
    }
}

fn sanitized_reason(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => ch,
            _ => '_',
        })
        .collect::<String>()
        .trim_matches('_')
        .chars()
        .take(80)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::NamedTempFile;

    use super::{is_property_context_heap, load_node_property_context, BTH_HEADER_TYPE};
    use crate::pst::bbt::{BbtEntry, BbtIndex};
    use crate::pst::limits::ParserLimits;
    use crate::pst::mapi::PR_SUBJECT;
    use crate::pst::nbt::NbtEntry;
    use crate::pst::primitives::{BlockId, ByteOffset, NodeId};
    use crate::pst::reader::PstByteReader;

    #[test]
    fn loads_node_property_context_from_legacy_flat_data_block() {
        let mut bytes = bth_with_subject("Hello from node");
        let offset = 16usize;
        let mut file_bytes = vec![0; offset];
        file_bytes.append(&mut bytes);

        let file = NamedTempFile::new().unwrap();
        fs::write(file.path(), file_bytes).unwrap();
        let reader = PstByteReader::open(file.path()).unwrap();
        let bbt = index_with_entry(BlockId(100), offset as u64, 44);
        let entry = NbtEntry {
            node_id: NodeId(200),
            data_block_id: BlockId(100),
            subnode_block_id: None,
            parent_node_id: None,
        };

        let loaded =
            load_node_property_context(&reader, &bbt, &entry, ParserLimits::default()).unwrap();
        let (message, heap, _) = super::load_message_properties(
            &reader,
            &bbt,
            &entry,
            ParserLimits::default(),
            None,
            None,
            true,
        )
        .unwrap();
        assert!(!heap);
        assert_eq!(
            serde_json::to_value(&message.context).unwrap(),
            serde_json::to_value(&loaded.properties).unwrap()
        );
        assert_eq!(
            message.parsed_property_count,
            loaded.property_report.parsed_property_count
        );
        assert_eq!(loaded.report.node_id, 200);
        assert_eq!(loaded.report.data_block_id, 100);
        assert_eq!(loaded.report.property_count, 1);
        assert_eq!(
            loaded.properties.string_value(PR_SUBJECT).as_deref(),
            Some("Hello from node")
        );
        assert_eq!(
            loaded.properties.pq10_status(),
            "pq10_traversal=legacy_flat_bth_property_context; pq11_heap_probe=candidate_not_found; pq12_boundary=no_signature_in_first_4096; pq12_payload_bucket=lt_128"
        );
        assert_eq!(
            loaded.report.status,
            "node_property_context_loaded; traversal=legacy_flat_bth_property_context; pq11_heap_probe=candidate_not_found; pq12_boundary=no_signature_in_first_4096; pq12_payload_bucket=lt_128"
        );
    }

    #[test]
    fn loads_node_property_context_from_heap_bth_data_block() {
        let mut bytes = heap_bth_with_subject("Hello from heap");
        let offset = 32usize;
        let size = bytes.len() as u64;
        let mut file_bytes = vec![0; offset];
        file_bytes.append(&mut bytes);

        let file = NamedTempFile::new().unwrap();
        fs::write(file.path(), file_bytes).unwrap();
        let reader = PstByteReader::open(file.path()).unwrap();
        let bbt = index_with_entry(BlockId(100), offset as u64, size);
        let entry = NbtEntry {
            node_id: NodeId(200),
            data_block_id: BlockId(100),
            subnode_block_id: None,
            parent_node_id: None,
        };

        let loaded =
            load_node_property_context(&reader, &bbt, &entry, ParserLimits::default()).unwrap();
        let (message, heap, _) = super::load_message_properties(
            &reader,
            &bbt,
            &entry,
            ParserLimits::default(),
            None,
            None,
            true,
        )
        .unwrap();
        assert!(heap);
        assert_eq!(
            serde_json::to_value(&message.context).unwrap(),
            serde_json::to_value(&loaded.properties).unwrap()
        );
        assert_eq!(loaded.report.property_count, 1);
        assert_eq!(
            loaded.properties.string_value(PR_SUBJECT).as_deref(),
            Some("Hello from heap")
        );
        assert_eq!(
            loaded.properties.pq10_status(),
            "pq10_traversal=heap_bth_property_context"
        );
        assert_eq!(
            loaded.report.status,
            "node_property_context_loaded; traversal=heap_bth_property_context"
        );
    }

    #[test]
    fn loads_node_property_context_from_offset_heap_bth_data_block() {
        let mut bytes = vec![0; 16];
        bytes.extend_from_slice(&heap_bth_with_subject("Hello from offset heap"));
        let offset = 32usize;
        let size = bytes.len() as u64;
        let mut file_bytes = vec![0; offset];
        file_bytes.append(&mut bytes);

        let file = NamedTempFile::new().unwrap();
        fs::write(file.path(), file_bytes).unwrap();
        let reader = PstByteReader::open(file.path()).unwrap();
        let bbt = index_with_entry(BlockId(100), offset as u64, size);
        let entry = NbtEntry {
            node_id: NodeId(200),
            data_block_id: BlockId(100),
            subnode_block_id: None,
            parent_node_id: None,
        };

        let loaded =
            load_node_property_context(&reader, &bbt, &entry, ParserLimits::default()).unwrap();
        assert_eq!(
            loaded.properties.string_value(PR_SUBJECT).as_deref(),
            Some("Hello from offset heap")
        );
        assert_eq!(
            loaded.properties.pq10_status(),
            "pq10_traversal=heap_bth_property_context_at_offset_16"
        );
    }

    fn bth_with_subject(value: &str) -> Vec<u8> {
        let mut body = Vec::new();
        let mut value_bytes = utf16le_fixed(value, 32);
        body.push(4);
        body.push(32);
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&PR_SUBJECT.to_le_bytes());
        body.append(&mut value_bytes);
        body
    }

    fn heap_bth_with_subject(value: &str) -> Vec<u8> {
        let subject = utf16le(value);
        let subject_end = 32u16 + subject.len() as u16;
        let page_map_offset = 144u16;
        let mut body = vec![0; page_map_offset as usize + 16];
        body[0..2].copy_from_slice(&page_map_offset.to_le_bytes());
        body[2] = 0xec;
        body[3] = 0xbc;
        body[4..8].copy_from_slice(&0x20u32.to_le_bytes());

        body[16] = 0xb5;
        body[17] = 2;
        body[18] = 6;
        body[19] = 0;
        body[20..24].copy_from_slice(&0x40u32.to_le_bytes());

        body[24..26].copy_from_slice(&0x0037u16.to_le_bytes());
        body[26..28].copy_from_slice(&0x001fu16.to_le_bytes());
        body[28..32].copy_from_slice(&0x60u32.to_le_bytes());

        body[32..subject_end as usize].copy_from_slice(&subject);

        body[144..146].copy_from_slice(&3u16.to_le_bytes());
        body[146..148].copy_from_slice(&0u16.to_le_bytes());
        body[148..150].copy_from_slice(&16u16.to_le_bytes());
        body[150..152].copy_from_slice(&24u16.to_le_bytes());
        body[152..154].copy_from_slice(&32u16.to_le_bytes());
        body[154..156].copy_from_slice(&subject_end.to_le_bytes());
        body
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

    fn index_with_entry(block_id: BlockId, offset: u64, size: u64) -> BbtIndex {
        BbtIndex {
            root: None,
            entries: vec![BbtEntry {
                block_id,
                offset: ByteOffset(offset),
                size,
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
        }
    }

    #[test]
    fn only_a_property_context_heap_layout_is_read_as_the_map() {
        // A heap with one allocation holding a BTH header, then a root.
        let heap = |client: u8, key: u8, value: u8| {
            let mut block = vec![0u8; 12];
            block[2] = 0xec;
            block[3] = client;
            block[4..8].copy_from_slice(&0x20u32.to_le_bytes());
            block.extend([BTH_HEADER_TYPE, key, value, 0, 0, 0, 0, 0]);
            let map_offset = block.len() as u16;
            block[0..2].copy_from_slice(&map_offset.to_le_bytes());
            block.extend(1u16.to_le_bytes()); // one allocation
            block.extend(0u16.to_le_bytes());
            block.extend(12u16.to_le_bytes()); // allocation 1 starts at 12
            block.extend(20u16.to_le_bytes()); // and ends at 20
            block
        };
        assert!(is_property_context_heap(&heap(0xbc, 2, 6)));
        // A leaf that is not a whole number of 8-byte records.
        let mut partial = heap(0xbc, 2, 6);
        partial[16..20].copy_from_slice(&0x40u32.to_le_bytes()); // root hid 0x40
        let map_offset = u16::from_le_bytes([partial[0], partial[1]]) as usize;
        partial.truncate(map_offset);
        partial.extend([0u8; 7]); // allocation 2: seven bytes
        let map_offset = partial.len() as u16;
        partial[0..2].copy_from_slice(&map_offset.to_le_bytes());
        partial.extend(2u16.to_le_bytes());
        partial.extend(0u16.to_le_bytes());
        partial.extend(12u16.to_le_bytes());
        partial.extend(20u16.to_le_bytes());
        partial.extend(27u16.to_le_bytes());
        assert!(!is_property_context_heap(&partial));
        partial.splice(26..26, [0u8]); // eight bytes: one whole record
        let map_offset = u16::from_le_bytes([partial[0], partial[1]]) + 1;
        partial[0..2].copy_from_slice(&map_offset.to_le_bytes());
        let last = partial.len() - 2;
        partial[last..].copy_from_slice(&28u16.to_le_bytes());
        assert!(is_property_context_heap(&partial));
        assert!(!is_property_context_heap(&heap(0xb5, 2, 6)));
        assert!(!is_property_context_heap(&heap(0xbc, 4, 6)));
        assert!(!is_property_context_heap(&[0; 8]));
        // A root reference with non-zero type bits is not a heap ID.
        let mut typed = partial.clone();
        typed[16..20].copy_from_slice(&0x42u32.to_le_bytes());
        assert!(!is_property_context_heap(&typed));
    }
}
