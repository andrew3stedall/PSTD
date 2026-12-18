use std::collections::{HashSet, VecDeque};

use crate::error::{PstdError, PstdResult};
use crate::pst::binary::{u32_le_at, u64_le_at};
use crate::pst::layout::PstLayout;
use crate::pst::limits::ParserLimits;
use crate::pst::lookup_index::FirstKeyIndex;
use crate::pst::primitives::{BlockId, ByteOffset, NodeId, PageRef, PstVariant};
use crate::pst::reader::PstByteReader;
use crate::pst::trailer::PageTrailer;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NbtEntry {
    pub node_id: NodeId,
    pub data_block_id: BlockId,
    pub subnode_block_id: Option<BlockId>,
    /// `nidParent` of the leaf entry: the folder that contains this node.
    #[serde(default)]
    pub parent_node_id: Option<NodeId>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NbtChildPageRef {
    pub node_id: NodeId,
    pub offset: ByteOffset,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NbtPageDiagnostic {
    pub source_offset: u64,
    pub entry_count: u16,
    pub entry_capacity: u16,
    pub entry_size: u16,
    pub parsed_entry_count: usize,
    pub truncated_entry_count: usize,
    pub page_type: Option<u8>,
    pub page_level: u8,
    pub status: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NbtPage {
    pub source_offset: u64,
    pub entry_count: u16,
    pub entry_capacity: u16,
    pub entry_size: u16,
    pub parsed_entry_count: usize,
    pub truncated_entry_count: usize,
    pub page_type: Option<u8>,
    pub page_level: Option<u8>,
    pub entries: Vec<NbtEntry>,
    pub child_page_refs: Vec<NbtChildPageRef>,
    pub trailer: Option<PageTrailer>,
    pub status: String,
}

impl NbtPage {
    pub fn parse(page: &[u8], source_offset: u64) -> PstdResult<Self> {
        Self::parse_with_layout(
            page,
            source_offset,
            PstLayout::for_variant(PstVariant::Unicode),
        )
    }

    pub fn parse_with_layout(
        page: &[u8],
        source_offset: u64,
        layout: PstLayout,
    ) -> PstdResult<Self> {
        if page.len() < PageTrailer::LEN + 4 {
            return Err(PstdError::pst_parse(
                Some(source_offset),
                "node page too short",
            ));
        }
        if page.len() < layout.page_size {
            return Err(PstdError::pst_parse(
                Some(source_offset),
                format!("node page shorter than {} bytes", layout.page_size),
            ));
        }

        let metadata = layout.metadata_offset;
        let entry_count = layout.read_count(page, metadata, source_offset)?;
        let entry_capacity =
            layout.read_count(page, metadata + layout.count_width, source_offset)?;
        let entry_size =
            layout.read_count(page, metadata + layout.count_width * 2, source_offset)?;
        let page_level =
            layout.read_level(page, metadata + layout.count_width * 3, source_offset)?;
        let trailer = if layout.has_unicode_page_trailer() {
            PageTrailer::parse_from_page(page, source_offset).ok()
        } else {
            None
        };
        let page_type = trailer.as_ref().map(|value| value.page_type);

        if entry_size == 0 {
            return Ok(Self::unsupported(
                source_offset,
                entry_count,
                entry_capacity,
                entry_size,
                page_type,
                page_level,
                trailer,
                "zero_entry_size",
            ));
        }

        let capacity_by_size = layout.entry_area_bytes / entry_size as usize;
        let entries_to_parse = (entry_count as usize)
            .min(entry_capacity as usize)
            .min(capacity_by_size);
        let truncated_entry_count = (entry_count as usize).saturating_sub(entries_to_parse);
        let mut entries = Vec::new();
        let mut child_page_refs = Vec::new();

        for idx in 0..entries_to_parse {
            let start = idx * entry_size as usize;
            if page_level > 0 {
                if (entry_size as usize) < layout.id_width * 3 {
                    return Ok(Self::unsupported(
                        source_offset,
                        entry_count,
                        entry_capacity,
                        entry_size,
                        page_type,
                        page_level,
                        trailer,
                        "small_internal_entry",
                    ));
                }
                let node_id = NodeId(read_uint(page, start, layout.id_width, source_offset)?);
                let offset = ByteOffset(read_uint(
                    page,
                    start + layout.id_width * 2,
                    layout.id_width,
                    source_offset,
                )?);
                child_page_refs.push(NbtChildPageRef { node_id, offset });
            } else {
                if (entry_size as usize) < layout.id_width * 3 {
                    return Ok(Self::unsupported(
                        source_offset,
                        entry_count,
                        entry_capacity,
                        entry_size,
                        page_type,
                        page_level,
                        trailer,
                        "small_leaf_entry",
                    ));
                }
                let node_id = NodeId(read_uint(page, start, layout.id_width, source_offset)?);
                let data_block_id = BlockId(read_uint(
                    page,
                    start + layout.id_width,
                    layout.id_width,
                    source_offset,
                )?);
                let raw_subnode = read_uint(
                    page,
                    start + layout.id_width * 2,
                    layout.id_width,
                    source_offset,
                )?;
                let subnode_block_id = if raw_subnode == 0 {
                    None
                } else {
                    Some(BlockId(raw_subnode))
                };
                // nidParent is a 4-byte NID after the three ids in both layouts.
                let parent_offset = layout.id_width * 3;
                let parent_node_id = if entry_size as usize >= parent_offset + 4 {
                    Some(NodeId(read_uint(
                        page,
                        start + parent_offset,
                        4,
                        source_offset,
                    )?))
                } else {
                    None
                };
                entries.push(NbtEntry {
                    node_id,
                    data_block_id,
                    subnode_block_id,
                    parent_node_id,
                });
            }
        }

        let parsed_entry_count = if page_level > 0 {
            child_page_refs.len()
        } else {
            entries.len()
        };
        let status = match (truncated_entry_count == 0, page_level > 0) {
            (true, true) => "complete_internal".to_string(),
            (true, false) => "complete_leaf".to_string(),
            (false, true) => "truncated_internal_entries".to_string(),
            (false, false) => "truncated_leaf_entries".to_string(),
        };

        Ok(Self {
            source_offset,
            entry_count,
            entry_capacity,
            entry_size,
            parsed_entry_count,
            truncated_entry_count,
            page_type,
            page_level: Some(page_level),
            entries,
            child_page_refs,
            trailer,
            status,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn unsupported(
        source_offset: u64,
        entry_count: u16,
        entry_capacity: u16,
        entry_size: u16,
        page_type: Option<u8>,
        page_level: u8,
        trailer: Option<PageTrailer>,
        status: &str,
    ) -> Self {
        Self {
            source_offset,
            entry_count,
            entry_capacity,
            entry_size,
            parsed_entry_count: 0,
            truncated_entry_count: entry_count as usize,
            page_type,
            page_level: Some(page_level),
            entries: Vec::new(),
            child_page_refs: Vec::new(),
            trailer,
            status: status.to_string(),
        }
    }

    pub fn is_internal(&self) -> bool {
        self.page_level.unwrap_or(0) > 0
    }

    pub fn diagnostic(&self) -> NbtPageDiagnostic {
        NbtPageDiagnostic {
            source_offset: self.source_offset,
            entry_count: self.entry_count,
            entry_capacity: self.entry_capacity,
            entry_size: self.entry_size,
            parsed_entry_count: self.parsed_entry_count,
            truncated_entry_count: self.truncated_entry_count,
            page_type: self.page_type,
            page_level: self.page_level.unwrap_or(0),
            status: self.status.clone(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NbtIndex {
    pub root: Option<PageRef>,
    pub entries: Vec<NbtEntry>,
    pub parsed_pages: u64,
    pub discovered_child_pages: u64,
    pub traversal_error_count: u64,
    pub duplicate_entry_count: u64,
    pub truncated_entry_count: u64,
    pub page_diagnostics: Vec<NbtPageDiagnostic>,
    pub status: String,
    /// Derived lookup cache; never serialized. See [`FirstKeyIndex`].
    #[serde(skip)]
    pub lookup_index: FirstKeyIndex,
    /// True when traversal stopped at `max_btree_pages` with an unvisited page
    /// still queued, so the index is known to be incomplete.
    #[serde(default)]
    pub page_limit_reached: bool,
    /// Pages that are damaged or could not be reached. Entries may be missing.
    #[serde(default)]
    pub damaged_pages: u64,
}

impl NbtIndex {
    pub fn load_root(reader: &PstByteReader, root: Option<PageRef>) -> PstdResult<Self> {
        Self::load_root_with_limits(reader, root, ParserLimits::default())
    }

    pub fn load_root_with_limits(
        reader: &PstByteReader,
        root: Option<PageRef>,
        limits: ParserLimits,
    ) -> PstdResult<Self> {
        Self::load_root_with_limits_for_variant(reader, root, limits, PstVariant::Unicode)
    }

    pub fn load_root_with_limits_for_variant(
        reader: &PstByteReader,
        root: Option<PageRef>,
        limits: ParserLimits,
        variant: PstVariant,
    ) -> PstdResult<Self> {
        let layout = PstLayout::for_variant(variant);
        let Some(root_ref) = root else {
            return Ok(Self {
                root,
                entries: Vec::new(),
                parsed_pages: 0,
                discovered_child_pages: 0,
                traversal_error_count: 0,
                duplicate_entry_count: 0,
                truncated_entry_count: 0,
                page_diagnostics: Vec::new(),
                status: "root_unavailable".to_string(),
                lookup_index: FirstKeyIndex::new(),
                page_limit_reached: false,
                damaged_pages: 0,
            });
        };
        if root_ref.offset.0 >= reader.file_size() {
            return Err(PstdError::pst_parse(
                Some(root_ref.offset.0),
                "node root offset beyond file size",
            ));
        }

        let mut entries = Vec::new();
        let mut parsed_pages = 0u64;
        let mut discovered_child_pages = 0u64;
        let mut traversal_error_count = 0u64;
        let mut truncated_entry_count = 0u64;
        let mut page_diagnostics = Vec::new();
        let mut seen_offsets = HashSet::new();
        let mut queue = VecDeque::from([root_ref]);
        let mut page_limit_reached = false;
        let mut damaged_pages = 0u64;

        while let Some(page_ref) = queue.pop_front() {
            if seen_offsets.contains(&page_ref.offset.0) {
                continue;
            }
            if parsed_pages as usize >= limits.max_btree_pages {
                traversal_error_count += 1;
                page_limit_reached = true;
                break;
            }
            seen_offsets.insert(page_ref.offset.0);
            if page_ref.offset.0 >= reader.file_size() {
                traversal_error_count += 1;
                continue;
            }

            let page_size =
                (reader.file_size() - page_ref.offset.0).min(layout.page_size as u64) as usize;
            let page = reader.read_at(page_ref.offset.0, page_size)?;
            let parsed = match NbtPage::parse_with_layout(&page, page_ref.offset.0, layout) {
                Ok(parsed) => parsed,
                Err(error) if parsed_pages == 0 => return Err(error),
                Err(_) => {
                    traversal_error_count += 1;
                    continue;
                }
            };

            parsed_pages += 1;
            if !parsed.status.starts_with("complete") || !layout.page_checksum_matches(&page) {
                damaged_pages += 1;
            }
            truncated_entry_count += parsed.truncated_entry_count as u64;
            page_diagnostics.push(parsed.diagnostic());

            if parsed.is_internal() {
                for child in parsed.child_page_refs {
                    discovered_child_pages += 1;
                    if child.offset.0 < reader.file_size()
                        && !seen_offsets.contains(&child.offset.0)
                    {
                        queue.push_back(PageRef {
                            offset: child.offset,
                        });
                    } else {
                        traversal_error_count += 1;
                    }
                }
            } else {
                entries.extend(parsed.entries);
            }
        }

        let duplicate_entry_count = duplicate_node_count(&entries);
        damaged_pages += traversal_error_count - u64::from(page_limit_reached);
        let mut status = format!(
            "tree_traversed; parsed_pages={}; discovered_child_pages={}; entries={}; truncated_entries={}; duplicate_entries={}; traversal_errors={}; max_pages={}",
            parsed_pages,
            discovered_child_pages,
            entries.len(),
            truncated_entry_count,
            duplicate_entry_count,
            traversal_error_count,
            limits.max_btree_pages
        );
        if damaged_pages > 0 {
            status.push_str(&format!("; damaged_pages={damaged_pages}"));
        }

        Ok(Self {
            root,
            entries,
            parsed_pages,
            discovered_child_pages,
            traversal_error_count,
            duplicate_entry_count,
            truncated_entry_count,
            page_diagnostics,
            status,
            lookup_index: FirstKeyIndex::new(),
            page_limit_reached,
            damaged_pages,
        })
    }

    pub fn lookup(&self, node_id: NodeId) -> Option<&NbtEntry> {
        self.lookup_index
            .first_position(&self.entries, node_id.0, |entry| entry.node_id.0)
            .map(|position| &self.entries[position])
    }
}

fn read_uint(page: &[u8], offset: usize, width: usize, source_offset: u64) -> PstdResult<u64> {
    match width {
        4 => Ok(u32_le_at(page, offset, source_offset)? as u64),
        8 => u64_le_at(page, offset, source_offset),
        _ => Err(PstdError::pst_parse(
            Some(source_offset + offset as u64),
            format!("unsupported NBT integer width {width}"),
        )),
    }
}

fn duplicate_node_count(entries: &[NbtEntry]) -> u64 {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|entry| !seen.insert(entry.node_id))
        .count() as u64
}
