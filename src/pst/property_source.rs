//! Resolve PC out-of-line values in the owning node's subnode namespace.
use std::collections::HashSet;

use crate::pst::bbt::BbtIndex;
use crate::pst::bth::BthMap;
use crate::pst::data_tree::load_attachment_data_payload;
use crate::pst::limits::ParserLimits;
use crate::pst::payload::{payload_for_read, PayloadBlock};
use crate::pst::primitives::BlockId;
use crate::pst::reader::PstByteReader;
use crate::pst::subnodes::{subnode_entries, SubnodeEntry};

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
    let mut owners = blocks
        .iter()
        .filter_map(subnode_entries)
        .flatten()
        .filter(|entry| entry.data_block_id == block.block_id);
    // A zero sub-BID is still an owner for ambiguity checks.
    let owner = owners.next()?;
    if owners.next().is_some() {
        return None;
    }
    owner.subnode_block_id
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

// The local NID is 32 bits. Unicode SLENTRYs reserve an eight-byte slot
// for it, and the approved Tika fixture has nonzero bytes above the NID.
// Keep BIDs full width and treat entries sharing a local NID as ambiguous.
fn local_nid(entry: &SubnodeEntry) -> u32 {
    entry.node_id as u32
}

/// Parsed once for the common single leaf. Preserve duplicate entries and
/// zero BIDs until lookup.
#[derive(Debug)]
pub(super) struct RootLeaf {
    reference: crate::pst::primitives::BlockRef,
    entries: Vec<SubnodeEntry>,
}

impl RootLeaf {
    pub(super) fn parse(block: &PayloadBlock) -> Option<Self> {
        let mut entries = subnode_entries(block)?;
        entries.sort_unstable_by_key(local_nid);
        Some(Self {
            reference: block.block_ref,
            entries,
        })
    }

    /// The same answers as the tree walk in `lookup_subnode_entry`: absent,
    /// found once, or an error for a repeated NID or a zero data block.
    fn lookup(&self, nid: u32) -> Result<Option<(BlockId, Option<BlockId>)>, &'static str> {
        let i = self.entries.partition_point(|entry| local_nid(entry) < nid);
        let matches: Vec<&SubnodeEntry> = self.entries[i..]
            .iter()
            .take_while(|entry| local_nid(entry) == nid)
            .collect();
        // The tree walk stops at the first zero data block, so that error
        // wins over a repeat here too.
        if matches.iter().any(|entry| entry.data_block_id.0 == 0) {
            return Err("subnode_entry_zero_data_block");
        }
        match matches.as_slice() {
            [] => Ok(None),
            [entry] => Ok(Some((entry.data_block_id, entry.subnode_block_id))),
            _ => Err("subnode_nid_repeated"),
        }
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
    lookup_subnode_entry(root, nid, reader, bbt, limits)
        .ok()
        .flatten()
}

/// Find a subnode's data and child-subnode blocks. `Ok(None)` means the tree
/// was read whole and has no entry for `nid`; an error means the tree could
/// not be read, or names `nid` more than once, so absence is not proven.
pub(crate) fn lookup_subnode_entry(
    root: BlockId,
    nid: u32,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
) -> Result<Option<(BlockId, Option<BlockId>)>, &'static str> {
    const MALFORMED: &str = "subnode_block_malformed";
    if let Some(leaf) = reader
        .message_blocks()
        .and_then(|blocks| blocks.root_leaf.as_ref())
    {
        if leaf.reference.block_id == root
            && bbt.lookup(root).ok_or("subnode_root_not_in_bbt")? == leaf.reference
        {
            if leaf.reference.size > limits.max_block_bytes {
                return Err("subnode_block_exceeds_limit");
            }
            return leaf.lookup(nid);
        }
    }
    let width = reader.bid_width().map_err(|_| "bid_width_unknown")?;
    let header = if width == 4 { 4 } else { 8 };
    let mut pending = vec![(root, 0)];
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    while let Some((bid, depth)) = pending.pop() {
        if depth > limits.max_subnode_depth || !seen.insert(bid) {
            return Err("subnode_tree_depth_or_cycle");
        }
        let payload =
            payload_for_read(reader, bbt, bid, limits).map_err(|_| "subnode_block_unreadable")?;
        let bytes = &payload.bytes;
        if bytes.len() < header || bytes[0] != 2 || bytes[1] > 1 {
            return Err(MALFORMED);
        }
        if bytes[1] == 0 {
            for entry in subnode_entries(&payload).ok_or(MALFORMED)? {
                if local_nid(&entry) == nid {
                    if entry.data_block_id.0 == 0 {
                        return Err("subnode_entry_zero_data_block");
                    }
                    matches.push((entry.data_block_id, entry.subnode_block_id));
                }
            }
            continue;
        }
        let count = u16::from_le_bytes(bytes[2..4].try_into().map_err(|_| MALFORMED)?) as usize;
        let stride = width * 2;
        if count == 0 || header + count * stride != bytes.len() {
            return Err(MALFORMED);
        }
        for entry in bytes[header..].chunks_exact(stride) {
            let field = &entry[width..];
            let child = if width == 4 {
                u64::from(u32::from_le_bytes(field.try_into().map_err(|_| MALFORMED)?))
            } else {
                u64::from_le_bytes(field.try_into().map_err(|_| MALFORMED)?)
            };
            if child == 0 {
                return Err(MALFORMED);
            }
            pending.push((BlockId(child), depth + 1));
        }
    }
    match matches.as_slice() {
        [] => Ok(None),
        [found] => Ok(Some(*found)),
        _ => Err("subnode_nid_repeated"),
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
            (0x39f, 0x200),
            (0x39f, 0),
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
        for nid in [0x31f, 0x33f, 0x35f, 0x37f, 0x39f] {
            assert_eq!(
                find_subnode_entry(root, nid, &scoped, &bbt, limits),
                find_subnode_entry(root, nid, &reader, &bbt, limits)
            );
        }
        // The cached leaf and the tree walk give the same fallible answers:
        // a repeated NID or a zero data block is an error, not an absence.
        for (nid, expected) in [
            (0x31f, Err("subnode_nid_repeated")),
            (0x33f, Err("subnode_entry_zero_data_block")),
            (0x35f, Err("subnode_nid_repeated")),
            // A repeated NID with a zero data block reports the zero block.
            (0x39f, Err("subnode_entry_zero_data_block")),
            (0x37f, Ok(None)),
        ] {
            assert_eq!(
                lookup_subnode_entry(root, nid, &scoped, &bbt, limits),
                expected
            );
            assert_eq!(
                lookup_subnode_entry(root, nid, &reader, &bbt, limits),
                expected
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
    fn truncated_leaf_never_loads_children_or_supplies_a_typed_reference() {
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
        assert_eq!(blocks.loaded().payloads.len(), 1);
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
    fn resolves_32_bit_nids_with_nonzero_upper_bytes_and_rejects_aliases() {
        let mut values = leaf(&[(0x31f, 0x200), (0x33f, 0)]);
        values[12..16].copy_from_slice(&1u32.to_le_bytes());
        let mut owner = leaf(&[(0x8021, 0x200), (0x805f, 0)]);
        owner[24..32].copy_from_slice(&0x102u64.to_le_bytes());
        let mut aliases = leaf(&[(0x31f, 0x200), (0x31f, 0x204)]);
        aliases[36..40].copy_from_slice(&1u32.to_le_bytes());
        let (file, bbt) = fixture(&[
            (0x102, values),
            (0x106, aliases),
            (0x10a, owner),
            (0x200, b"owned".to_vec()),
            (0x204, b"ambiguous".to_vec()),
        ]);
        let reader = PstByteReader::open(file.path()).unwrap();
        let limits = ParserLimits::default();
        let pc = load_payload_block(&reader, &bbt, BlockId(0x200), limits).unwrap();
        let owner = load_payload_block(&reader, &bbt, BlockId(0x10a), limits).unwrap();
        assert_eq!(owning_subnode_root(&pc, &[owner]), Some(BlockId(0x102)));
        for root in [BlockId(0x102), BlockId(0x106)] {
            let scoped = reader.for_message(
                &bbt,
                Some(&crate::pst::subnodes::SubnodeReference {
                    node_id: crate::pst::primitives::NodeId(1),
                    subnode_block_id: root,
                    status: String::new(),
                }),
                limits,
            );
            assert!(scoped.message_blocks().unwrap().root_leaf.is_some());
            let expected = (root == BlockId(0x102)).then_some((BlockId(0x200), None));
            for source in [&reader, &scoped] {
                assert_eq!(
                    find_subnode_entry(root, 0x31f, source, &bbt, limits),
                    expected
                );
            }
        }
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
