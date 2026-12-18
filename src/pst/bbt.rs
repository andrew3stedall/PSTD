use std::collections::{HashSet, VecDeque};

use crate::error::{PstdError, PstdResult};
use crate::pst::binary::{u16_le_at, u32_le_at, u64_le_at};
use crate::pst::layout::PstLayout;
use crate::pst::limits::ParserLimits;
use crate::pst::lookup_index::FirstKeyIndex;
use crate::pst::primitives::{BlockId, BlockRef, ByteOffset, PageRef, PstVariant};
use crate::pst::reader::PstByteReader;
use crate::pst::trailer::PageTrailer;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BbtEntry {
    pub block_id: BlockId,
    pub offset: ByteOffset,
    pub size: u64,
}

impl BbtEntry {
    pub fn block_ref(&self) -> BlockRef {
        BlockRef {
            block_id: self.block_id,
            offset: self.offset,
            size: self.size,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BbtChildPageRef {
    pub block_id: BlockId,
    pub offset: ByteOffset,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BbtPageDiagnostic {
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
pub struct BbtPage {
    pub source_offset: u64,
    pub entry_count: u16,
    pub entry_capacity: u16,
    pub entry_size: u16,
    pub parsed_entry_count: usize,
    pub truncated_entry_count: usize,
    pub page_type: Option<u8>,
    pub page_level: Option<u8>,
    pub entries: Vec<BbtEntry>,
    pub child_page_refs: Vec<BbtChildPageRef>,
    pub trailer: Option<PageTrailer>,
    pub status: String,
}

impl BbtPage {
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
                "BBT page too short",
            ));
        }
        if page.len() < layout.page_size {
            return Err(PstdError::pst_parse(
                Some(source_offset),
                format!("BBT page shorter than {} bytes", layout.page_size),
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
                "unsupported_zero_entry_size",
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
                        "unsupported_internal_entry_size",
                    ));
                }
                let block_id = BlockId(read_uint(
                    page,
                    start + layout.id_width,
                    layout.id_width,
                    source_offset,
                )?);
                let offset = ByteOffset(read_uint(
                    page,
                    start + layout.id_width * 2,
                    layout.id_width,
                    source_offset,
                )?);
                child_page_refs.push(BbtChildPageRef { block_id, offset });
            } else {
                if (entry_size as usize) < layout.id_width * 2 + 2 {
                    return Ok(Self::unsupported(
                        source_offset,
                        entry_count,
                        entry_capacity,
                        entry_size,
                        page_type,
                        page_level,
                        trailer,
                        "unsupported_leaf_entry_size",
                    ));
                }
                let block_id = BlockId(read_uint(page, start, layout.id_width, source_offset)?);
                let offset = ByteOffset(read_uint(
                    page,
                    start + layout.id_width,
                    layout.id_width,
                    source_offset,
                )?);
                let size = u16_le_at(page, start + layout.id_width * 2, source_offset)? as u64;
                entries.push(BbtEntry {
                    block_id,
                    offset,
                    size,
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

    pub fn diagnostic(&self) -> BbtPageDiagnostic {
        BbtPageDiagnostic {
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
pub struct BbtIndex {
    pub root: Option<PageRef>,
    pub entries: Vec<BbtEntry>,
    pub parsed_pages: u64,
    pub discovered_child_pages: u64,
    pub traversal_error_count: u64,
    pub duplicate_entry_count: u64,
    pub truncated_entry_count: u64,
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

impl BbtIndex {
    pub fn load_root(reader: &PstByteReader, root: Option<PageRef>) -> PstdResult<Self> {
        Self::load_root_with_limits(reader, root, ParserLimits::default())
    }

    pub fn load_root_with_diagnostics(
        reader: &PstByteReader,
        root: Option<PageRef>,
    ) -> PstdResult<(Self, Vec<BbtPageDiagnostic>)> {
        Self::load_root_with_limits_and_diagnostics(
            reader,
            root,
            ParserLimits::default(),
            PstLayout::for_variant(PstVariant::Unicode),
        )
    }

    pub fn load_root_with_diagnostics_for_variant(
        reader: &PstByteReader,
        root: Option<PageRef>,
        variant: PstVariant,
    ) -> PstdResult<(Self, Vec<BbtPageDiagnostic>)> {
        Self::load_root_with_limits_and_diagnostics(
            reader,
            root,
            ParserLimits::default(),
            PstLayout::for_variant(variant),
        )
    }

    pub fn load_root_with_limits(
        reader: &PstByteReader,
        root: Option<PageRef>,
        limits: ParserLimits,
    ) -> PstdResult<Self> {
        Self::load_root_with_limits_and_diagnostics(
            reader,
            root,
            limits,
            PstLayout::for_variant(PstVariant::Unicode),
        )
        .map(|(index, _)| index)
    }

    pub fn load_root_with_limits_for_variant(
        reader: &PstByteReader,
        root: Option<PageRef>,
        limits: ParserLimits,
        variant: PstVariant,
    ) -> PstdResult<Self> {
        Self::load_root_with_limits_and_diagnostics(
            reader,
            root,
            limits,
            PstLayout::for_variant(variant),
        )
        .map(|(index, _)| index)
    }

    fn load_root_with_limits_and_diagnostics(
        reader: &PstByteReader,
        root: Option<PageRef>,
        limits: ParserLimits,
        layout: PstLayout,
    ) -> PstdResult<(Self, Vec<BbtPageDiagnostic>)> {
        let Some(root_ref) = root else {
            return Ok((
                Self {
                    root,
                    entries: Vec::new(),
                    parsed_pages: 0,
                    discovered_child_pages: 0,
                    traversal_error_count: 0,
                    duplicate_entry_count: 0,
                    truncated_entry_count: 0,
                    status: "root_unavailable".to_string(),
                    lookup_index: FirstKeyIndex::new(),
                    page_limit_reached: false,
                    damaged_pages: 0,
                },
                Vec::new(),
            ));
        };

        if root_ref.offset.0 >= reader.file_size() {
            return Err(PstdError::pst_parse(
                Some(root_ref.offset.0),
                "BBT root offset is beyond file size",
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

            let remaining = reader.file_size() - page_ref.offset.0;
            let page_size = remaining.min(layout.page_size as u64) as usize;
            let page = reader.read_at(page_ref.offset.0, page_size)?;
            let parsed = match BbtPage::parse_with_layout(&page, page_ref.offset.0, layout) {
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

        let duplicate_entry_count = duplicate_block_count(&entries);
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

        Ok((
            Self {
                root,
                entries,
                parsed_pages,
                discovered_child_pages,
                traversal_error_count,
                duplicate_entry_count,
                truncated_entry_count,
                status,
                lookup_index: FirstKeyIndex::new(),
                page_limit_reached,
                damaged_pages,
            },
            page_diagnostics,
        ))
    }

    pub fn lookup(&self, block_id: BlockId) -> Option<BlockRef> {
        self.lookup_index
            .first_position(&self.entries, block_id.0, |entry| entry.block_id.0)
            .map(|position| self.entries[position].block_ref())
    }
}

fn read_uint(page: &[u8], offset: usize, width: usize, source_offset: u64) -> PstdResult<u64> {
    match width {
        4 => Ok(u32_le_at(page, offset, source_offset)? as u64),
        8 => u64_le_at(page, offset, source_offset),
        _ => Err(PstdError::pst_parse(
            Some(source_offset + offset as u64),
            format!("unsupported BBT integer width {width}"),
        )),
    }
}

fn duplicate_block_count(entries: &[BbtEntry]) -> u64 {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|entry| !seen.insert(entry.block_id))
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(count: u64) -> BbtIndex {
        BbtIndex {
            root: None,
            // Every key appears twice so first-occurrence resolution is observable.
            entries: (0..count)
                .map(|ordinal| BbtEntry {
                    block_id: BlockId((ordinal % (count / 2)) * 4),
                    offset: ByteOffset(ordinal * 512),
                    size: 64,
                })
                .collect(),
            parsed_pages: 0,
            discovered_child_pages: 0,
            traversal_error_count: 0,
            duplicate_entry_count: 0,
            truncated_entry_count: 0,
            status: "test".to_string(),
            lookup_index: FirstKeyIndex::new(),
            page_limit_reached: false,
            damaged_pages: 0,
        }
    }

    #[test]
    fn lookup_returns_first_duplicate_and_survives_serde_round_trip() {
        let original = index(200);
        for ordinal in 0..100u64 {
            let found = original.lookup(BlockId(ordinal * 4)).unwrap();
            assert_eq!(found.offset.0, ordinal * 512);
        }
        assert!(original.lookup(BlockId(1)).is_none());

        let json = serde_json::to_string(&original).unwrap();
        assert!(!json.contains("lookup_index"));
        let restored: BbtIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.entries.len(), 200);
        assert_eq!(restored.lookup(BlockId(396)).unwrap().offset.0, 99 * 512);
        assert_eq!(
            original.clone().lookup(BlockId(8)).unwrap().offset.0,
            2 * 512
        );
    }
}
