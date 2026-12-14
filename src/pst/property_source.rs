//! Resolve PC out-of-line values in the owning node's subnode namespace.
use std::collections::HashSet;

use crate::pst::bbt::BbtIndex;
use crate::pst::bth::BthMap;
use crate::pst::data_tree::load_attachment_data_payload;
use crate::pst::limits::ParserLimits;
use crate::pst::payload::{payload_for_read, PayloadBlock};
use crate::pst::primitives::BlockId;
use crate::pst::reader::PstByteReader;

pub(crate) fn resolve_values(
    bth: &mut BthMap,
    root: Option<BlockId>,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) {
    for entry in &mut bth.entries {
        if let Some(bytes) = resolve_value(entry.unresolved_hnid, root, reader, bbt, limits) {
            entry.value = bytes;
            entry.unresolved_hnid = None;
        }
    }
}

pub(super) fn resolve_heap_values(
    properties: &mut crate::pst::bth::HeapProperties<'_>,
    root: Option<BlockId>,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) {
    for entry in &mut properties.entries {
        if let Some(bytes) = resolve_value(entry.unresolved_hnid, root, reader, bbt, limits) {
            entry.value = std::borrow::Cow::Owned(bytes);
            entry.unresolved_hnid = None;
        }
    }
}

fn resolve_value(
    hnid: Option<u32>,
    root: Option<BlockId>,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) -> Option<Vec<u8>> {
    let hnid = hnid?;
    // A heap ID cannot serve as a subnode reference.
    if hnid & 0x1f == 0 {
        return None;
    }
    let bid = find_data_bid(root?, hnid, reader, bbt, limits)?;
    Some(
        load_attachment_data_payload(reader, bbt, bid, None, limits)
            .ok()?
            .bytes,
    )
}

/// Identify a PC's own namespace, never a sibling attachment's data tree.
pub(crate) fn owning_subnode_root(
    block: &PayloadBlock,
    blocks: &[PayloadBlock],
) -> Option<BlockId> {
    let mut owner = None;
    for payload in blocks {
        let bytes = &payload.bytes;
        if bytes.len() < 8 || bytes[0..2] != [2, 0] || bytes[4..8] != [0; 4] {
            continue;
        }
        let count = u16::from_le_bytes(bytes[2..4].try_into().ok()?) as usize;
        let Some(entries) = bytes.get(8..8 + count * 24) else {
            continue;
        };
        for entry in entries.as_chunks::<24>().0 {
            if entry[8..16] == block.block_id.0.to_le_bytes() {
                // A zero sub-BID is still an owner for ambiguity checks.
                if owner.is_some() {
                    return None;
                }
                owner = Some(BlockId(u64::from_le_bytes(entry[16..24].try_into().ok()?)));
            }
        }
    }
    owner.filter(|bid| bid.0 != 0)
}

fn find_data_bid(
    root: BlockId,
    nid: u32,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) -> Option<BlockId> {
    find_subnode_entry(root, nid, reader, bbt, limits).map(|(data, _)| data)
}

/// Parsed once for the common single Unicode leaf. The recursive layout
/// classifier permits partial evidence, whereas typed lookups require a
/// complete leaf. Keep wide keys, duplicate entries and zero BIDs until lookup.
#[derive(Debug)]
pub(super) struct RootLeaf {
    reference: crate::pst::primitives::BlockRef,
    entries: Vec<(u64, BlockId, BlockId)>,
}

impl RootLeaf {
    pub(super) fn parse(block: &PayloadBlock) -> Option<Self> {
        let bytes = &block.bytes;
        if bytes.len() < 8 || bytes[..2] != [2, 0] {
            return None;
        }
        let count = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
        if count == 0 {
            return None;
        }
        let records = bytes.get(8..8 + count * 24)?.as_chunks::<24>().0;
        let mut entries = Vec::with_capacity(records.len());
        for entry in records {
            let word =
                |i: usize| u64::from_le_bytes(entry[i..i + 8].try_into().expect("8 byte field"));
            entries.push((word(0), BlockId(word(8)), BlockId(word(16))));
        }
        entries.sort_unstable_by_key(|e| e.0);
        Some(Self {
            reference: block.block_ref,
            entries,
        })
    }

    fn lookup(&self, nid: u32) -> Option<(BlockId, Option<BlockId>)> {
        let key = u64::from(nid);
        let i = self.entries.partition_point(|entry| entry.0 < key);
        let &(found, data, sub) = self.entries.get(i)?;
        if found != key
            || data.0 == 0
            || self.entries.get(i + 1).is_some_and(|entry| entry.0 == key)
        {
            return None;
        }
        Some((data, (sub.0 != 0).then_some(sub)))
    }
}

/// Find the one subnode with this NID under `root`: its data block and, when it
/// has one, its own subnode block.
pub(crate) fn find_subnode_entry(
    root: BlockId,
    nid: u32,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) -> Option<(BlockId, Option<BlockId>)> {
    if let Some(leaf) = reader
        .message_blocks()
        .and_then(|blocks| blocks.root_leaf.as_ref())
    {
        if leaf.reference.block_id == root && bbt.lookup(root)? == leaf.reference {
            if leaf.reference.size > limits.max_block_bytes {
                return None;
            }
            return leaf.lookup(nid);
        }
    }
    let width = reader.bid_width().ok()?;
    let header = if width == 4 { 4 } else { 8 };
    let mut pending = vec![(root, 0)];
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    while let Some((bid, depth)) = pending.pop() {
        if depth > limits.max_subnode_depth || !seen.insert(bid) {
            return None;
        }
        let payload = payload_for_read(reader, bbt, bid, limits).ok()?;
        let bytes = &payload.bytes;
        if bytes.len() < header || bytes[0] != 2 || bytes[1] > 1 {
            return None;
        }
        let level = bytes[1];
        let count = u16::from_le_bytes(bytes[2..4].try_into().ok()?) as usize;
        let stride = width * if level == 0 { 3 } else { 2 };
        if count == 0 || header + count * stride > bytes.len() {
            return None;
        }
        for index in 0..count {
            let start = header + index * stride;
            let number = |offset| -> Option<u64> {
                let field = bytes.get(offset..offset + width)?;
                Some(if width == 4 {
                    u32::from_le_bytes(field.try_into().ok()?) as u64
                } else {
                    u64::from_le_bytes(field.try_into().ok()?)
                })
            };
            // Compare the complete stored key. An unrelated wide key must not
            // be truncated or mistaken for the requested local NID.
            let key = number(start)?;
            let data = BlockId(number(start + width)?);
            if data.0 == 0 {
                if level == 1 || key == u64::from(nid) {
                    return None;
                }
                continue;
            }
            if level == 1 {
                pending.push((data, depth + 1));
            } else if key == u64::from(nid) {
                let sub = number(start + 2 * width)?;
                matches.push((data, (sub != 0).then_some(BlockId(sub))));
            }
        }
    }
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::bbt::BbtEntry;
    use crate::pst::bth::{BthEntry, BthHeader};
    use crate::pst::payload::load_payload_block;
    use crate::pst::primitives::ByteOffset;

    fn fixture(blocks: &[(u64, Vec<u8>)]) -> (tempfile::NamedTempFile, BbtIndex) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut bytes = vec![0; 1024];
        bytes[10..12].copy_from_slice(&23u16.to_le_bytes());
        let mut bbt = BbtIndex {
            root: None,
            entries: Vec::new(),
            parsed_pages: 0,
            discovered_child_pages: 0,
            traversal_error_count: 0,
            duplicate_entry_count: 0,
            truncated_entry_count: 0,
            status: "test".into(),
            lookup_index: Default::default(),
            page_limit_reached: false,
            damaged_pages: 0,
        };
        for (bid, payload) in blocks {
            let offset = bytes.len();
            bytes.extend(crate::pst::payload::unicode_block_for_tests(payload));
            bbt.entries.push(BbtEntry {
                block_id: BlockId(*bid),
                offset: ByteOffset(offset as u64),
                size: payload.len() as u64,
            });
        }
        std::fs::write(file.path(), bytes).unwrap();
        (file, bbt)
    }

    fn leaf(entries: &[(u32, u64)]) -> Vec<u8> {
        let mut bytes = vec![2, 0, entries.len() as u8, 0, 0, 0, 0, 0];
        for (nid, bid) in entries {
            bytes.extend((*nid as u64).to_le_bytes());
            bytes.extend(bid.to_le_bytes());
            bytes.extend(0u64.to_le_bytes());
        }
        bytes
    }

    fn map(hnid: u32) -> BthMap {
        BthMap {
            header: BthHeader {
                key_size: 4,
                value_size: 6,
                entry_count: 1,
                root_allocation: 0,
            },
            entries: vec![BthEntry {
                key: 0x1000001eu32.to_le_bytes().to_vec(),
                value: hnid.to_le_bytes().to_vec(),
                unresolved_hnid: Some(hnid),
            }],
        }
    }

    #[test]
    fn verified_message_lookup_preserves_namespace_limits_and_full_block_identity() {
        let mut entries = leaf(&[
            (0x31f, 0x200),
            (0x31f, 0x204),
            (0x33f, 0),
            (0x35f, 0x204),
            (0x35f, 0x204),
        ]);
        entries[36..40].copy_from_slice(&1u32.to_le_bytes());
        let (file, mut bbt) = fixture(&[
            (0x102, entries),
            (0x200, b"owner".to_vec()),
            (0x204, b"other".to_vec()),
        ]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let limits = ParserLimits::default();
        let root = BlockId(0x102);
        let reference = crate::pst::subnodes::SubnodeReference {
            node_id: crate::pst::primitives::NodeId(1),
            subnode_block_id: root,
            status: String::new(),
        };
        let scoped = reader.for_message(&bbt, Some(&reference), limits);
        assert!(scoped.message_blocks().unwrap().root_leaf.is_some());
        for nid in [0x31f, 0x33f, 0x35f, 0x37f] {
            assert_eq!(
                find_subnode_entry(root, nid, &scoped, &bbt, limits),
                find_subnode_entry(root, nid, &reader, &bbt, limits)
            );
        }
        let strict = ParserLimits {
            max_block_bytes: 4,
            ..limits
        };
        assert_eq!(find_subnode_entry(root, 0x31f, &scoped, &bbt, strict), None);
        assert!(payload_for_read(&scoped, &bbt, BlockId(0x200), strict).is_err());
        assert!(matches!(
            payload_for_read(&scoped, &bbt, BlockId(0x200), limits).unwrap(),
            std::borrow::Cow::Borrowed(_)
        ));
        bbt.entries[1].offset = bbt.entries[2].offset;
        assert_eq!(
            payload_for_read(&scoped, &bbt, BlockId(0x200), limits)
                .unwrap()
                .bytes,
            b"other"
        );
        bbt.entries[0].size -= 1;
        assert_eq!(find_subnode_entry(root, 0x31f, &scoped, &bbt, limits), None);
    }

    #[test]
    fn truncated_leaf_can_supply_layout_evidence_but_never_a_typed_reference() {
        let mut entries = leaf(&[(0x31f, 0x200)]);
        entries[2] = 2;
        let (file, bbt) = fixture(&[(0x102, entries), (0x200, b"data".to_vec())]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let root = BlockId(0x102);
        let limits = ParserLimits::default();
        let reference = crate::pst::subnodes::SubnodeReference {
            node_id: crate::pst::primitives::NodeId(1),
            subnode_block_id: root,
            status: String::new(),
        };
        let scoped = reader.for_message(&bbt, Some(&reference), limits);
        let blocks = scoped.message_blocks().unwrap();
        assert_eq!(blocks.loaded().payloads.len(), 2);
        assert!(blocks.root_leaf.is_none());
        assert_eq!(find_subnode_entry(root, 0x31f, &scoped, &bbt, limits), None);
    }

    #[test]
    fn resolves_only_the_owning_namespace_and_rejects_missing_duplicate_and_bad_heap_ids() {
        let (file, bbt) = fixture(&[
            (0x102, leaf(&[(0x31f, 0x200)])),
            (0x106, leaf(&[(0x31f, 0x204)])),
            (0x10a, leaf(&[(0x31f, 0x200), (0x31f, 0x204)])),
            (0x200, b"owner".to_vec()),
            (0x204, b"sibling".to_vec()),
        ]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let limits = ParserLimits::default();
        let mut bth = map(0x31f);
        resolve_values(&mut bth, Some(BlockId(0x102)), &reader, &bbt, limits);
        assert_eq!(bth.entries[0].value, b"owner");
        assert_eq!(bth.entries[0].unresolved_hnid, None);
        for (root, hnid) in [
            (None, 0x31f),
            (Some(BlockId(0x10a)), 0x31f),
            (Some(BlockId(0x102)), 0x33f),
            (Some(BlockId(0x102)), 0x20),
        ] {
            let mut bth = map(hnid);
            resolve_values(&mut bth, root, &reader, &bbt, limits);
            assert_eq!(bth.entries[0].unresolved_hnid, Some(hnid));
        }
    }

    #[test]
    fn preserves_exact_wide_keys_and_ignores_unrelated_empty_siblings() {
        let mut values = leaf(&[(0x31f, 0x200), (0x31f, 0x204), (0x33f, 0)]);
        // This unrelated wide key must neither abort resolution nor alias 0x31f.
        values[36..40].copy_from_slice(&1u32.to_le_bytes());
        let mut owner = leaf(&[(0x8021, 0x200), (0x805f, 0)]);
        owner[24..32].copy_from_slice(&0x102u64.to_le_bytes());
        let (file, bbt) = fixture(&[
            (0x102, values),
            (0x106, owner),
            (0x200, b"exact".to_vec()),
            (0x204, b"other".to_vec()),
        ]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let limits = ParserLimits::default();
        let pc = load_payload_block(&reader, &bbt, BlockId(0x200), limits).unwrap();
        let owners = vec![load_payload_block(&reader, &bbt, BlockId(0x106), limits).unwrap()];
        assert_eq!(owning_subnode_root(&pc, &owners), Some(BlockId(0x102)));
        let mut bth = map(0x31f);
        resolve_values(&mut bth, Some(BlockId(0x102)), &reader, &bbt, limits);
        assert_eq!(bth.entries[0].value, b"exact");
        assert_eq!(bth.entries[0].unresolved_hnid, None);
    }

    #[test]
    fn resolves_subnode_index_and_rejects_cycle_or_truncated_stream() {
        let mut index = vec![2, 1, 1, 0, 0, 0, 0, 0];
        index.extend(0x31fu64.to_le_bytes());
        index.extend(0x106u64.to_le_bytes());
        let mut cycle = index.clone();
        cycle[16..24].copy_from_slice(&0x10au64.to_le_bytes());
        let truncated_tree = vec![1, 1, 1, 0, 100, 0, 0, 0];
        let (file, bbt) = fixture(&[
            (0x102, index),
            (0x106, leaf(&[(0x31f, 0x200)])),
            (0x10a, cycle),
            (0x10e, leaf(&[(0x31f, 0x202)])),
            (0x200, b"indexed".to_vec()),
            (0x202, truncated_tree),
        ]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let mut bth = map(0x31f);
        resolve_values(
            &mut bth,
            Some(BlockId(0x102)),
            &reader,
            &bbt,
            ParserLimits::default(),
        );
        assert_eq!(bth.entries[0].value, b"indexed");
        for root in [0x10a, 0x10e] {
            let mut bth = map(0x31f);
            resolve_values(
                &mut bth,
                Some(BlockId(root)),
                &reader,
                &bbt,
                ParserLimits::default(),
            );
            assert_eq!(bth.entries[0].unresolved_hnid, Some(0x31f));
        }
    }
}
