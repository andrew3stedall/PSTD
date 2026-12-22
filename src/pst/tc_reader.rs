//! General Table Context reader (MS-PST 2.3.4).
//!
//! Reads a table by its declared structure instead of selecting evidence from
//! candidate payloads: the heap-on-node may span several data blocks, the row
//! index BTH may have intermediate levels, and the row matrix may live in a
//! subnode whose data blocks each hold whole rows. Cells are addressed by
//! column tag and are present only when the row's existence bitmap says so.
//!
//! The reader fails closed: a table whose heap, row index or row matrix
//! disagree yields an error and no rows. A table it can read but whose column
//! layout, row-matrix blocks or row count are not as [MS-PST] specifies keeps
//! its indexed rows, and [`TcTable::structure_issue`] says why its cells are
//! not evidence.
use std::borrow::Cow;
use std::collections::HashSet;

use crate::error::{PstdError, PstdResult};
use crate::pst::bbt::BbtIndex;
use crate::pst::data_tree::load_attachment_data_payload;
use crate::pst::limits::ParserLimits;
use crate::pst::payload::{payload_for_read, PayloadBlock};
use crate::pst::primitives::BlockId;
use crate::pst::property_source::find_subnode_entry;
use crate::pst::reader::PstByteReader;
use crate::pst::tcinfo::{TcColumnDescriptor, TcInfo};

const BID_INTERNAL_MASK: u64 = 0x02;
const XBLOCK_TYPE: u8 = 0x01;
const XBLOCK_HEADER_BYTES: usize = 8;
const HEAP_SIGNATURE: u8 = 0xec;
const HEAP_CLIENT_TABLE_CONTEXT: u8 = 0x7c;
const BTH_HEADER_TYPE: u8 = 0xb5;
const MAX_BTH_LEVELS: u8 = 8;
const PTYP_STRING: u32 = 0x001f;
const PTYP_STRING8: u32 = 0x001e;

/// Everything needed to read blocks of one PST file.
#[derive(Clone, Copy)]
pub struct TcSource<'a> {
    pub reader: &'a PstByteReader,
    pub bbt: &'a BbtIndex,
    pub limits: ParserLimits,
}

/// One row: its row id from the row index and its fixed-size row bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcRow {
    pub row_id: u32,
    bytes: Vec<u8>,
}

/// One set cell of a row: its column tag and value bytes. For a reference
/// that could not be resolved, or a column whose width disagrees with its
/// type, `raw` holds the stored cell bytes instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcCell {
    pub tag: u32,
    pub raw: Vec<u8>,
    pub status: TcCellStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcCellStatus {
    Present,
    ReferenceUnresolved,
    ColumnWidthMismatch,
}

/// How a column's cell is stored ([MS-PST] 2.3.4.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellStorage {
    /// A fixed-size value of this width in the row.
    Inline(usize),
    /// A 4-byte HNID naming a heap allocation or a subnode.
    Hnid,
    /// A 4-byte value that is either an HID of an object descriptor or a
    /// subnode NID, which is kept as stored.
    Object,
    /// A type PSTD cannot classify; the stored bytes are never dereferenced.
    RawOnly,
}

fn cell_storage(tag: u32) -> CellStorage {
    use crate::pst::mapi_types::PropertyType::*;
    match crate::pst::mapi_types::PropertyType::from_tag(tag) {
        Boolean => CellStorage::Inline(1),
        Integer16 => CellStorage::Inline(2),
        Integer32 | Floating32 | ErrorCode => CellStorage::Inline(4),
        Floating64 | Currency | FloatingTime | Integer64 | Time => CellStorage::Inline(8),
        Object => CellStorage::Object,
        Guid | String8 | String | Binary | ServerId | Restriction | RuleAction | Multiple(_) => {
            CellStorage::Hnid
        }
        Unspecified | Null | Unsupported(_) => CellStorage::RawOnly,
    }
}

/// A fully read table. Rows are in row-matrix order.
#[derive(Debug, Clone)]
pub struct TcTable {
    pub columns: Vec<TcColumnDescriptor>,
    pub rows: Vec<TcRow>,
    /// Why the table's cells cannot be kept as evidence, though its indexed
    /// rows can be read: its columns or cell existence bitmap are not laid out
    /// as [MS-PST] 2.3.4 requires, a row-matrix block is too large or not
    /// full, the blocks hold another total than their data tree declares,
    /// the last block ends with a partial row, the row matrix cannot be
    /// read (with an empty row index) or is stored but holds no rows, or the
    /// row index does not account for the whole row matrix.
    /// `rows` holds only the indexed rows.
    pub structure_issue: Option<String>,
    heap: Vec<Vec<u8>>,
    subnode_root: Option<BlockId>,
    bitmap_offset: usize,
}

/// Read the table stored in a node with the given data and subnode blocks.
pub fn read_table(
    source: TcSource<'_>,
    data_bid: BlockId,
    subnode_root: Option<BlockId>,
) -> PstdResult<TcTable> {
    let heap = load_data_blocks(source, data_bid)?;
    let first = heap
        .first()
        .ok_or_else(|| parse_error("table node has no data blocks"))?;
    if first.len() < 8 || first[2] != HEAP_SIGNATURE || first[3] != HEAP_CLIENT_TABLE_CONTEXT {
        return Err(parse_error("table node is not a table-context heap"));
    }
    let user_root = u32_at(first, 4)?;
    let tcinfo = TcInfo::parse(heap_allocation(&heap, user_root)?, 0)?;

    let row_size = tcinfo.data_region_boundaries[3] as usize;
    let bitmap_offset = tcinfo.data_region_boundaries[2] as usize;
    let bitmap_bytes = tcinfo.columns.len().div_ceil(8);
    // Each row starts with its 4-byte dwRowID, which the cell existence
    // bitmap must not overlap.
    if row_size == 0 || bitmap_offset < 4 || bitmap_offset + bitmap_bytes > row_size {
        return Err(parse_error("table row layout cannot hold its bitmap"));
    }
    let mut tags = HashSet::new();
    for column in &tcinfo.columns {
        // Cells are addressed by tag, so a repeated tag would read one
        // column's cell for both.
        if !tags.insert(column.property_tag) {
            return Err(parse_error(format!(
                "table repeats column 0x{:08x}",
                column.property_tag
            )));
        }
        if column.data_offset as usize + column.data_size as usize > bitmap_offset {
            return Err(parse_error(format!(
                "table column 0x{:08x} extends past the row data area",
                column.property_tag
            )));
        }
    }

    // Some writers place columns where the specification does not; their
    // rows still read by tag, but their cells are not evidence.
    let layout_issue = check_column_layout(&tcinfo.columns, tcinfo.data_region_boundaries)
        .err()
        .or_else(|| {
            // The cell existence bitmap holds one bit per column
            // ([MS-PST] 2.3.4.1).
            (row_size - bitmap_offset != bitmap_bytes).then(|| {
                format!(
                    "row bitmap holds {} bytes, not {bitmap_bytes}",
                    row_size - bitmap_offset
                )
            })
        });
    // Unless another column is stored over them, a row's first four bytes are
    // its dwRowID.
    let row_id_stored = !tcinfo
        .columns
        .iter()
        .any(|column| column.property_tag != PID_TAG_LTP_ROW_ID && column.data_offset < 4);

    let index = read_row_index(&heap, tcinfo.row_index_hid)?;
    let (matrix, total_issue, unreadable) =
        match load_row_matrix(source, &heap, subnode_root, tcinfo.rows_hnid) {
            Ok((matrix, total_issue)) => (matrix, total_issue, None),
            // With no indexed row there is no cell to lose, but the table is
            // not known to be empty either.
            Err(reason) if index.is_empty() => (
                Vec::new(),
                None,
                Some(format!("row matrix unreadable: {reason}")),
            ),
            Err(reason) => return Err(reason),
        };

    // Rows never span blocks: each block contributes the whole rows it holds.
    let mut slots: Vec<&[u8]> = Vec::new();
    for block in &matrix {
        slots.extend(block.chunks_exact(row_size));
    }
    // Loading the table's data blocks has already read the block width.
    let bid_width = source.reader.bid_width()?;
    let block_issue = short_matrix_block(&matrix, row_size, bid_width);
    // A block that is not full shifts later rows into earlier slots, which
    // only each row's stored dwRowID could reveal.
    if let (Some(reason), false) = (&block_issue, row_id_stored) {
        return Err(parse_error(format!(
            "table rows cannot be placed without their row ids: {reason}"
        )));
    }
    // Block sizes and bytes after the last whole row move no row, but may
    // not be a table's.
    let in_heap = tcinfo.rows_hnid & 0x1f == 0;
    let padding_issue = matrix_padding_issue(&matrix, row_size, bid_width, in_heap);
    let structure_issue = layout_issue
        .or(unreadable)
        .or(block_issue)
        .or(total_issue)
        .or(padding_issue)
        .or_else(|| {
            (slots.len() != index.len()).then(|| {
                format!(
                    "row index names {} of the {} matrix rows",
                    index.len(),
                    slots.len()
                )
            })
        })
        .or_else(|| {
            // hnidRows is zero when a table has no rows ([MS-PST] 2.3.4.1).
            (slots.is_empty() && tcinfo.rows_hnid != 0).then(|| {
                format!(
                    "row matrix 0x{:x} is stored but holds no rows",
                    tcinfo.rows_hnid
                )
            })
        });
    let mut ordered = index;
    ordered.sort_by_key(|(_, row_index)| *row_index);
    let mut rows = Vec::with_capacity(ordered.len());
    let mut previous = None;
    for (row_id, row_index) in ordered {
        if previous == Some(row_index) {
            return Err(parse_error(format!(
                "table row index repeats row {row_index}"
            )));
        }
        previous = Some(row_index);
        let bytes = slots.get(row_index as usize).ok_or_else(|| {
            parse_error(format!(
                "table row {row_index} is outside the {}-row matrix",
                slots.len()
            ))
        })?;
        // Every row starts with its dwRowID, which must match the row index.
        // A short block or a gap would shift rows into the wrong slots. Only a
        // layout that stores another column over those bytes skips the check;
        // its rows are still read, but it has a structure issue, so its cells
        // are not evidence.
        if bytes.get(0..4) != Some(&row_id.to_le_bytes()[..]) && row_id_stored {
            return Err(parse_error(format!(
                "table row {row_index} does not carry row id 0x{row_id:x}"
            )));
        }
        rows.push(TcRow {
            row_id,
            bytes: bytes.to_vec(),
        });
    }

    Ok(TcTable {
        columns: tcinfo.columns,
        rows,
        structure_issue,
        heap,
        subnode_root,
        bitmap_offset,
    })
}

const PID_TAG_LTP_ROW_ID: u32 = 0x67f2_0003;
const PID_TAG_LTP_ROW_VER: u32 = 0x67f3_0003;

/// Why the row matrix's blocks cannot hold its rows in order: a block larger
/// than a data block, rows larger than any block, or a block other than the
/// last that does not hold as many whole rows as fit, which would shift later
/// rows into earlier slots. [MS-PST] 2.3.4.4.1: rows fill each block's 8,176
/// bytes (Unicode) or 8,180 bytes (ANSI), and the bytes after the last whole
/// row are unused. A matrix stored in the heap is one allocation. Files with
/// 8-byte block ids are taken to use 8 KiB blocks, as [MS-PST] 2.3.4.4.1
/// gives no other row-matrix block size.
fn short_matrix_block(matrix: &[Vec<u8>], row_size: usize, bid_width: usize) -> Option<String> {
    let limit = if bid_width == 4 { 8180 } else { 8176 };
    if let Some(index) = matrix.iter().position(|block| block.len() > limit) {
        return Some(format!(
            "row matrix block {index} holds {} bytes, more than {limit}",
            matrix[index].len()
        ));
    }
    let rows = limit / row_size;
    if rows == 0 && !matrix.is_empty() {
        return Some(format!(
            "rows of {row_size} bytes fit in no {limit}-byte block"
        ));
    }
    let (_, full) = matrix.split_last()?;
    // A full block holds exactly as many whole rows as fit, which is all a
    // row's place depends on.
    full.iter()
        .position(|block| block.len() / row_size != rows)
        .map(|index| {
            format!(
                "row matrix block {index} holds {} bytes, not a full block of {rows} rows",
                matrix[index].len()
            )
        })
}

/// Why the row matrix's blocks, though they place every row, are not as
/// [MS-PST] 2.3.4.4 writes them: a block other than the last that is not
/// 8,192 bytes once its trailer and 64-byte alignment are added (so its
/// rows and dead space hold more than 8,112 bytes, or 8,116 in ANSI files),
/// or a last block that ends with part of a row. A last data block may end
/// with dead space, too few bytes for another row in the block its trailer
/// and 64-byte alignment make, which readers ignore; a matrix stored in the
/// heap is one allocation, so any bytes after its last whole row are a
/// partial row.
fn matrix_padding_issue(
    matrix: &[Vec<u8>],
    row_size: usize,
    bid_width: usize,
    in_heap: bool,
) -> Option<String> {
    let limit = if bid_width == 4 { 8180 } else { 8176 };
    let (last, full) = matrix.split_last()?;
    if let Some(index) = full.iter().position(|block| block.len() + 64 <= limit) {
        return Some(format!(
            "row matrix block {index} holds {} bytes, too few for an 8,192-byte block",
            matrix[index].len()
        ));
    }
    // The last block's own size, with its trailer and 64-byte alignment,
    // gives the rows it can hold; bytes too few for another are dead space.
    let partial = last.len() % row_size;
    let trailer = 8192 - limit;
    let extent = (last.len() + trailer).div_ceil(64) * 64;
    let dead_space =
        !in_heap && last.len() <= limit && last.len() / row_size == (extent - trailer) / row_size;
    (partial != 0 && !dead_space).then(|| {
        format!(
            "row matrix block {} ends with a partial row of length {partial}",
            matrix.len() - 1
        )
    })
}

/// Every column has its own bytes in the TCINFO region for its width, and the
/// row id and row version columns are present where [MS-PST] 2.3.4.4.1 fixes
/// them. Otherwise one column's cell could be read as another's.
/// [`TcInfo::parse`] already gives each its own existence bit.
fn check_column_layout(columns: &[TcColumnDescriptor], boundaries: [u16; 4]) -> Result<(), String> {
    for (tag, place) in [
        (PID_TAG_LTP_ROW_ID, (0, 4, 0)),
        (PID_TAG_LTP_ROW_VER, (4, 4, 1)),
    ] {
        let found = columns
            .iter()
            .find(|column| column.property_tag == tag)
            .map(|column| (column.data_offset, column.data_size, column.bitmap_bit));
        if found != Some(place) {
            return Err(format!(
                "table column 0x{tag:08x} is missing or not at its fixed place"
            ));
        }
    }
    // TCINFO lists its columns in ascending tag order ([MS-PST] 2.3.4.1).
    if let Some(pair) = columns
        .windows(2)
        .find(|pair| pair[0].property_tag >= pair[1].property_tag)
    {
        return Err(format!(
            "table columns 0x{:08x} and 0x{:08x} are out of tag order",
            pair[0].property_tag, pair[1].property_tag
        ));
    }
    let mut ranges = Vec::with_capacity(columns.len());
    for column in columns {
        let tag = column.property_tag;
        let start = usize::from(column.data_offset);
        if start < 4 && tag != PID_TAG_LTP_ROW_ID {
            return Err(format!("table column 0x{tag:08x} overlaps the row id"));
        }
        ranges.push((start, start + usize::from(column.data_size), tag));
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(format!(
                "table columns 0x{:08x} and 0x{:08x} overlap",
                pair[0].2, pair[1].2
            ));
        }
    }
    // 8- and 4-byte cells end by TCI_4b, 2-byte cells by TCI_2b and 1-byte
    // cells by TCI_1b, each region starting where the last ends ([MS-PST]
    // 2.3.4.1); [`TcInfo::parse`] already keeps the regions in order.
    let [four, two, one, _] = boundaries.map(usize::from);
    // So the 4-byte region ends on a 4-byte boundary and the 2-byte region
    // holds whole 2-byte cells.
    if !four.is_multiple_of(4) || !(two - four).is_multiple_of(2) {
        return Err(format!(
            "table regions end at {four} and {two}, not after whole 4- and 2-byte cells"
        ));
    }
    for column in columns {
        let start = usize::from(column.data_offset);
        let end = start + usize::from(column.data_size);
        let region = match column.data_size {
            8 | 4 => Some(0..four),
            2 => Some(four..two),
            1 => Some(two..one),
            _ => None,
        };
        let Some(region) = region else {
            return Err(format!(
                "table column 0x{:08x} has no region for a {}-byte cell",
                column.property_tag, column.data_size
            ));
        };
        if start < region.start || end > region.end {
            return Err(format!(
                "table column 0x{:08x} of {} bytes lies outside its width's region",
                column.property_tag, column.data_size
            ));
        }
        // Cells are packed from the row's start in width order, so 8- and
        // 4-byte cells start on a 4-byte boundary and 2-byte cells on a
        // 2-byte one ([MS-PST] 2.3.4.4.1).
        let alignment = usize::from(column.data_size.min(4));
        if !start.is_multiple_of(alignment) {
            return Err(format!(
                "table column 0x{:08x} of {} bytes starts at {start}, not on a {alignment}-byte boundary",
                column.property_tag, column.data_size
            ));
        }
    }
    Ok(())
}

/// Read only the row ids of a table, in row-index order.
///
/// Folder membership needs nothing but the ids, so a damaged row matrix does
/// not cost a folder its messages.
pub fn read_row_ids(source: TcSource<'_>, data_bid: BlockId) -> PstdResult<Vec<u32>> {
    let heap = load_data_blocks(source, data_bid)?;
    let first = heap
        .first()
        .ok_or_else(|| parse_error("table node has no data blocks"))?;
    if first.len() < 8 || first[2] != HEAP_SIGNATURE || first[3] != HEAP_CLIENT_TABLE_CONTEXT {
        return Err(parse_error("table node is not a table-context heap"));
    }
    let tcinfo = TcInfo::parse(heap_allocation(&heap, u32_at(first, 4)?)?, 0)?;
    Ok(read_row_index(&heap, tcinfo.row_index_hid)?
        .into_iter()
        .map(|(row_id, _)| row_id)
        .collect())
}

impl TcTable {
    fn column(&self, tag: u32) -> Option<&TcColumnDescriptor> {
        self.columns
            .iter()
            .find(|column| column.property_tag == tag)
    }

    /// The raw cell bytes, or `None` when the column is absent from the table
    /// or the row's existence bitmap marks the cell as not set.
    fn cell<'a>(&self, row: &'a TcRow, tag: u32) -> Option<&'a [u8]> {
        self.column_cell(row, self.column(tag)?)
    }

    fn column_cell<'a>(&self, row: &'a TcRow, column: &TcColumnDescriptor) -> Option<&'a [u8]> {
        let bit = column.bitmap_bit as usize;
        let flags = *row.bytes.get(self.bitmap_offset + bit / 8)?;
        if flags & (0x80 >> (bit % 8)) == 0 {
            return None;
        }
        let start = column.data_offset as usize;
        row.bytes.get(start..start + column.data_size as usize)
    }

    /// Every cell the row's existence bitmap marks as set, in column order,
    /// with its value bytes. A cell that is not set is absent from the list,
    /// so a missing value is never confused with zero or empty.
    ///
    /// Fixed-width types ([MS-PST] 2.3.4.4: 1, 2, 4 or 8 bytes) are stored in
    /// the row; every other type is a 4-byte HNID resolved through the heap or
    /// the table's subnodes. A column whose width disagrees with its type, or
    /// a reference that cannot be resolved, gives an explicit cell status.
    pub fn row_cells<'a>(
        &'a self,
        source: TcSource<'a>,
        row: &'a TcRow,
    ) -> impl Iterator<Item = TcCell> + 'a {
        self.columns.iter().filter_map(move |column| {
            let cell = self.column_cell(row, column)?;
            let tag = column.property_tag;
            let (raw, status) = match self.cell_value(source, tag, cell) {
                Ok(raw) => (raw.into_owned(), TcCellStatus::Present),
                Err(status) => (cell.to_vec(), status),
            };
            Some(TcCell { tag, raw, status })
        })
    }

    /// The value bytes of a set cell, or why they cannot be read.
    fn cell_value<'a>(
        &'a self,
        source: TcSource<'_>,
        tag: u32,
        cell: &'a [u8],
    ) -> Result<Cow<'a, [u8]>, TcCellStatus> {
        let storage = cell_storage(tag);
        let width = match storage {
            CellStorage::Inline(width) => width,
            CellStorage::Hnid | CellStorage::Object => 4,
            CellStorage::RawOnly => cell.len(),
        };
        if cell.len() != width {
            return Err(TcCellStatus::ColumnWidthMismatch);
        }
        match storage {
            CellStorage::Inline(_) | CellStorage::RawOnly => Ok(Cow::Borrowed(cell)),
            CellStorage::Hnid => self
                .resolve_reference(source, cell)
                .map_err(|_| TcCellStatus::ReferenceUnresolved),
            CellStorage::Object => {
                let hnid = u32::from_le_bytes(cell.try_into().expect("4 bytes"));
                if hnid & 0x1f != 0 {
                    return Ok(Cow::Borrowed(cell)); // a subnode NID, kept as stored
                }
                // An object descriptor is a NID and a size.
                match heap_allocation(&self.heap, hnid) {
                    Ok(descriptor) if descriptor.len() == 8 => Ok(Cow::Borrowed(descriptor)),
                    Ok(_) => Err(TcCellStatus::ColumnWidthMismatch),
                    Err(_) => Err(TcCellStatus::ReferenceUnresolved),
                }
            }
        }
    }

    /// A 32-bit integer cell.
    pub fn u32(&self, row: &TcRow, tag: u32) -> Option<u32> {
        let cell = self.cell(row, tag)?;
        Some(u32::from_le_bytes(cell.try_into().ok()?))
    }

    /// A variable-size cell, resolved through the heap or the table's subnodes.
    /// `Ok(None)` means the cell is not set; an unresolvable reference is an error.
    pub fn bytes(
        &self,
        source: TcSource<'_>,
        row: &TcRow,
        tag: u32,
    ) -> PstdResult<Option<Vec<u8>>> {
        Ok(self.cell_bytes(source, row, tag)?.map(Cow::into_owned))
    }

    // Strings can decode heap allocations in place. Subnode payloads still
    // own their data and pass through the full tree and integrity checks.
    fn cell_bytes(
        &self,
        source: TcSource<'_>,
        row: &TcRow,
        tag: u32,
    ) -> PstdResult<Option<Cow<'_, [u8]>>> {
        self.cell(row, tag)
            .map(|cell| self.resolve_reference(source, cell))
            .transpose()
    }

    /// The value a 4-byte HNID cell refers to.
    fn resolve_reference(&self, source: TcSource<'_>, cell: &[u8]) -> PstdResult<Cow<'_, [u8]>> {
        let hnid = u32::from_le_bytes(
            cell.try_into()
                .map_err(|_| parse_error("variable-size table cell is not a 4-byte reference"))?,
        );
        if hnid == 0 {
            return Ok(Cow::Borrowed(&[]));
        }
        if hnid & 0x1f == 0 {
            return Ok(Cow::Borrowed(heap_allocation(&self.heap, hnid)?));
        }
        let (data_bid, _) = self
            .subnode_root
            .and_then(|root| {
                find_subnode_entry(root, hnid, source.reader, source.bbt, source.limits)
            })
            .ok_or_else(|| parse_error(format!("table cell subnode 0x{hnid:x} not found")))?;
        let payload =
            load_attachment_data_payload(source.reader, source.bbt, data_bid, None, source.limits)?;
        Ok(Cow::Owned(payload.bytes))
    }

    /// A string cell by property id, whichever string type the column uses.
    /// `decode_string8` decodes non-Unicode columns.
    pub fn string(
        &self,
        source: TcSource<'_>,
        row: &TcRow,
        property_id: u16,
        decode_string8: impl Fn(&[u8]) -> String,
    ) -> PstdResult<Option<String>> {
        let base = u32::from(property_id) << 16;
        if let Some(raw) = self.cell_bytes(source, row, base | PTYP_STRING)? {
            if raw.len() % 2 != 0 {
                return Err(parse_error("UTF-16 table cell has an odd length"));
            }
            return Ok(Some(crate::pst::mapi::utf16le_lossy(&raw, false)));
        }
        Ok(self
            .cell_bytes(source, row, base | PTYP_STRING8)?
            .map(|raw| decode_string8(&raw)))
    }
}

fn parse_error(message: impl Into<String>) -> PstdError {
    PstdError::pst_parse(None, message.into())
}

fn u16_at(bytes: &[u8], offset: usize) -> PstdResult<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|field| u16::from_le_bytes([field[0], field[1]]))
        .ok_or_else(|| parse_error("table heap field outside its block"))
}

fn u32_at(bytes: &[u8], offset: usize) -> PstdResult<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|field| u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
        .ok_or_else(|| parse_error("table heap field outside its block"))
}

/// Load the leaf data blocks of a data tree, one buffer per block, in order.
pub(crate) fn load_data_blocks(source: TcSource<'_>, root: BlockId) -> PstdResult<Vec<Vec<u8>>> {
    load_data_blocks_with_totals(source, root).map(|(blocks, _)| blocks)
}

/// The leaf data blocks of a data tree, with each XBLOCK's declared total
/// (`lcbTotal`, [MS-PST] 2.2.2.8.3.2) and the bytes its leaves hold.
fn load_data_blocks_with_totals(
    source: TcSource<'_>,
    root: BlockId,
) -> PstdResult<(Vec<Vec<u8>>, Vec<XblockTotal>)> {
    let bid_width = source.reader.bid_width()?;
    let mut tree = DataTree::default();
    let mut seen = HashSet::new();
    append_data_blocks(source, root, bid_width, 0, &mut seen, &mut tree)?;
    Ok((tree.blocks, tree.totals))
}

/// An XBLOCK's declared total and the bytes its leaf blocks hold.
struct XblockTotal {
    bid: BlockId,
    declared: u64,
    held: u64,
}

#[derive(Default)]
struct DataTree {
    blocks: Vec<Vec<u8>>,
    totals: Vec<XblockTotal>,
}

fn append_data_blocks(
    source: TcSource<'_>,
    bid: BlockId,
    bid_width: usize,
    depth: usize,
    seen: &mut HashSet<BlockId>,
    tree: &mut DataTree,
) -> PstdResult<()> {
    if depth > source.limits.max_subnode_depth || !seen.insert(bid) {
        return Err(parse_error(format!(
            "table data tree is too deep or repeats block 0x{:x}",
            bid.0
        )));
    }
    let payload = payload_for_read(source.reader, source.bbt, bid, source.limits)?;
    if bid.0 & BID_INTERNAL_MASK == 0 {
        tree.blocks.push(match payload {
            Cow::Owned(block) => block.bytes,
            Cow::Borrowed(block) => block.bytes.clone(),
        });
        return Ok(());
    }
    append_children(source, &payload, bid_width, depth, seen, tree)
}

/// The PC probe already verified the root and identified an internal BID.
/// Seed the same duplicate guard and validate the same XBLOCK structure.
pub(super) fn load_tree_children(
    source: TcSource<'_>,
    root: &PayloadBlock,
) -> PstdResult<Vec<Vec<u8>>> {
    let mut tree = DataTree::default();
    let mut seen = HashSet::from([root.block_id]);
    append_children(
        source,
        root,
        source.reader.bid_width()?,
        0,
        &mut seen,
        &mut tree,
    )?;
    Ok(tree.blocks)
}

fn append_children(
    source: TcSource<'_>,
    payload: &PayloadBlock,
    bid_width: usize,
    depth: usize,
    seen: &mut HashSet<BlockId>,
    tree: &mut DataTree,
) -> PstdResult<()> {
    let bid = payload.block_id;
    let bytes = &payload.bytes;
    if bytes.len() < XBLOCK_HEADER_BYTES || bytes[0] != XBLOCK_TYPE || !matches!(bytes[1], 1 | 2) {
        return Err(parse_error(format!(
            "table data tree block 0x{:x} is not an XBLOCK",
            bid.0
        )));
    }
    let count = u16_at(bytes, 2)? as usize;
    let children = bytes
        .get(XBLOCK_HEADER_BYTES..XBLOCK_HEADER_BYTES + count * bid_width)
        .ok_or_else(|| parse_error("table data tree child array is truncated"))?;
    let leaves_before = tree.blocks.len();
    for child in children.chunks_exact(bid_width) {
        let child = if bid_width == 4 {
            u64::from(u32::from_le_bytes([child[0], child[1], child[2], child[3]]))
        } else {
            u64::from_le_bytes(child.try_into().expect("8-byte chunk"))
        };
        append_data_blocks(source, BlockId(child), bid_width, depth + 1, seen, tree)?;
    }
    let held = tree.blocks[leaves_before..]
        .iter()
        .map(|block| block.len() as u64)
        .sum();
    tree.totals.push(XblockTotal {
        bid,
        declared: u64::from(u32_at(bytes, 4)?),
        held,
    });
    Ok(())
}

/// Resolve a heap id across the blocks of a heap-on-node. Every block starts
/// with the offset of its own page map, whatever header it carries.
pub(crate) fn heap_allocation(heap: &[Vec<u8>], hid: u32) -> PstdResult<&[u8]> {
    let missing = || parse_error(format!("table heap id 0x{hid:08x} does not resolve"));
    let index = ((hid >> 5) & 0x7ff) as usize;
    if hid & 0x1f != 0 || index == 0 {
        return Err(missing());
    }
    let block = heap.get((hid >> 16) as usize).ok_or_else(missing)?;
    let page_map = u16_at(block, 0)? as usize;
    let count = u16_at(block, page_map)? as usize;
    if index > count {
        return Err(missing());
    }
    let start = u16_at(block, page_map + 4 + (index - 1) * 2)? as usize;
    let end = u16_at(block, page_map + 4 + index * 2)? as usize;
    if end < start || end > page_map {
        return Err(missing());
    }
    Ok(&block[start..end])
}

/// Read the row index BTH as `(row id, row index)` pairs in key order.
fn read_row_index(heap: &[Vec<u8>], header_hid: u32) -> PstdResult<Vec<(u32, u32)>> {
    let header = heap_allocation(heap, header_hid)?;
    if header.len() < 8 || header[0] != BTH_HEADER_TYPE {
        return Err(parse_error("table row index is not a BTH"));
    }
    let (key_size, value_size, levels) = (header[1], header[2], header[3]);
    if key_size != 4 || !matches!(value_size, 2 | 4) || levels > MAX_BTH_LEVELS {
        return Err(parse_error(format!(
            "unsupported table row index: key={key_size}, value={value_size}, levels={levels}"
        )));
    }
    let root = u32_at(header, 4)?;
    let mut entries = Vec::new();
    if root != 0 {
        let mut seen = HashSet::new();
        append_row_index(
            heap,
            root,
            levels,
            value_size as usize,
            &mut seen,
            &mut entries,
        )?;
    }
    let mut ids = HashSet::with_capacity(entries.len());
    if let Some((row_id, _)) = entries.iter().find(|(row_id, _)| !ids.insert(*row_id)) {
        return Err(parse_error(format!(
            "table row index repeats row id 0x{row_id:08x}"
        )));
    }
    Ok(entries)
}

fn append_row_index(
    heap: &[Vec<u8>],
    hid: u32,
    level: u8,
    value_size: usize,
    seen: &mut HashSet<u32>,
    entries: &mut Vec<(u32, u32)>,
) -> PstdResult<()> {
    if !seen.insert(hid) {
        return Err(parse_error(format!(
            "table row index revisits heap id 0x{hid:08x}"
        )));
    }
    let allocation = heap_allocation(heap, hid)?;
    let record = 4 + if level == 0 { value_size } else { 4 };
    if allocation.len() % record != 0 {
        return Err(parse_error("table row index node has a partial record"));
    }
    for chunk in allocation.chunks_exact(record) {
        let key = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if level > 0 {
            let child = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            append_row_index(heap, child, level - 1, value_size, seen, entries)?;
        } else if value_size == 2 {
            entries.push((key, u32::from(u16::from_le_bytes([chunk[4], chunk[5]]))));
        } else {
            entries.push((
                key,
                u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            ));
        }
    }
    Ok(())
}

/// Load the row matrix as one buffer per block: a single heap allocation, or
/// the data blocks of the subnode `hnidRows` names. With them comes why the
/// blocks disagree with the total their data tree declares (`lcbTotal`,
/// [MS-PST] 2.2.2.8.3.2.1), which places no row but may mean a block is
/// not the table's.
fn load_row_matrix(
    source: TcSource<'_>,
    heap: &[Vec<u8>],
    subnode_root: Option<BlockId>,
    rows_hnid: u32,
) -> PstdResult<(Vec<Vec<u8>>, Option<String>)> {
    if rows_hnid == 0 {
        return Ok((Vec::new(), None));
    }
    if rows_hnid & 0x1f == 0 {
        return Ok((vec![heap_allocation(heap, rows_hnid)?.to_vec()], None));
    }
    let (data_bid, _) = subnode_root
        .and_then(|root| {
            find_subnode_entry(root, rows_hnid, source.reader, source.bbt, source.limits)
        })
        .ok_or_else(|| parse_error(format!("table row subnode 0x{rows_hnid:x} not found")))?;
    let (blocks, totals) = load_data_blocks_with_totals(source, data_bid)?;
    // Every XBLOCK, the root and any under an XXBLOCK, declares the bytes
    // its leaves hold.
    let total_issue = totals
        .iter()
        .find(|total| total.declared != total.held)
        .map(|total| {
            format!(
                "row matrix XBLOCK 0x{:x} declares {} bytes but its blocks hold {}",
                total.bid.0, total.declared, total.held
            )
        });
    Ok((blocks, total_issue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::bbt::BbtEntry;
    use crate::pst::primitives::ByteOffset;

    const TAG_TYPE: u32 = 0x0c15_0003;
    const TAG_NAME: u32 = 0x3001_001f;
    const ROW_BYTES: usize = 13;

    struct Fixture {
        file: tempfile::NamedTempFile,
        bbt: BbtIndex,
        reader: Option<PstByteReader>,
    }

    impl Fixture {
        fn new(blocks: &[(u64, Vec<u8>)]) -> Self {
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
                bbt.entries.push(BbtEntry {
                    block_id: BlockId(*bid),
                    offset: ByteOffset(bytes.len() as u64),
                    size: payload.len() as u64,
                });
                bytes.extend(crate::pst::payload::unicode_block_for_tests(payload));
            }
            std::fs::write(file.path(), bytes).unwrap();
            let reader = PstByteReader::open(file.path()).unwrap();
            Self {
                file,
                bbt,
                reader: Some(reader),
            }
        }

        fn source(&self) -> TcSource<'_> {
            let _ = &self.file;
            TcSource {
                reader: self.reader.as_ref().unwrap(),
                bbt: &self.bbt,
                limits: ParserLimits::default(),
            }
        }
    }

    /// One heap block: `header` bytes, the allocations, then the page map.
    fn heap_block(header: &[u8], allocations: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = header.to_vec();
        let mut offsets = vec![bytes.len() as u16];
        for allocation in allocations {
            bytes.extend(allocation);
            offsets.push(bytes.len() as u16);
        }
        let page_map = bytes.len() as u16;
        bytes[0..2].copy_from_slice(&page_map.to_le_bytes());
        bytes.extend((allocations.len() as u16).to_le_bytes());
        bytes.extend(0u16.to_le_bytes());
        for offset in offsets {
            bytes.extend(offset.to_le_bytes());
        }
        bytes
    }

    fn first_header() -> Vec<u8> {
        let mut header = vec![0, 0, HEAP_SIGNATURE, HEAP_CLIENT_TABLE_CONTEXT];
        header.extend(0x20u32.to_le_bytes());
        header.extend([0; 4]);
        header
    }

    fn tcinfo(rows_hnid: u32) -> Vec<u8> {
        let mut bytes = vec![0x7c, 2];
        for boundary in [12u16, 12, 12, ROW_BYTES as u16] {
            bytes.extend(boundary.to_le_bytes());
        }
        bytes.extend(0x40u32.to_le_bytes());
        bytes.extend(rows_hnid.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        for (tag, offset, bit) in [(TAG_TYPE, 4u16, 0u8), (TAG_NAME, 8, 1)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(offset.to_le_bytes());
            bytes.extend([4, bit]);
        }
        bytes
    }

    fn bth_header(levels: u8, root: u32) -> Vec<u8> {
        let mut bytes = vec![BTH_HEADER_TYPE, 4, 4, levels];
        bytes.extend(root.to_le_bytes());
        bytes
    }

    fn pairs(entries: &[(u32, u32)]) -> Vec<u8> {
        entries
            .iter()
            .flat_map(|(key, value)| [key.to_le_bytes(), value.to_le_bytes()].concat())
            .collect()
    }

    /// A row: dwRowID, then the type and name cells, then the bitmap.
    fn row(row_id: u32, kind: u32, name_hnid: u32, bitmap: u8) -> Vec<u8> {
        let mut bytes = row_id.to_le_bytes().to_vec();
        bytes.extend(kind.to_le_bytes());
        bytes.extend(name_hnid.to_le_bytes());
        bytes.push(bitmap);
        bytes
    }

    fn utf16(value: &str) -> Vec<u8> {
        value.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn sl_leaf(entries: &[(u32, u64)]) -> Vec<u8> {
        let mut bytes = vec![2, 0, entries.len() as u8, 0, 0, 0, 0, 0];
        for (nid, bid) in entries {
            bytes.extend(u64::from(*nid).to_le_bytes());
            bytes.extend(bid.to_le_bytes());
            bytes.extend(0u64.to_le_bytes());
        }
        bytes
    }

    /// An XBLOCK naming `children`, declaring `total` bytes beneath it.
    fn xblock(children: &[u64], total: usize) -> Vec<u8> {
        let mut bytes = vec![XBLOCK_TYPE, 1];
        bytes.extend((children.len() as u16).to_le_bytes());
        bytes.extend((total as u32).to_le_bytes());
        for child in children {
            bytes.extend(child.to_le_bytes());
        }
        bytes
    }

    fn name(table: &TcTable, source: TcSource<'_>, row: &TcRow) -> Option<String> {
        table
            .string(source, row, 0x3001, |_| unreachable!())
            .unwrap()
    }

    #[test]
    fn row_cells_list_only_set_cells_and_flag_unreadable_ones() {
        let heap = heap_block(
            &first_header(),
            &[
                tcinfo(0x80),
                bth_header(0, 0x60),
                pairs(&[(7, 0), (8, 1), (9, 2)]),
                [
                    row(7, 1, 0xa0, 0xc0),
                    row(8, 0, 0xa0, 0x80),
                    // A subnode reference in a table with no subnodes.
                    row(9, 3, 0x41, 0xc0),
                ]
                .concat(),
                utf16("Ada"),
            ],
        );
        let fixture = Fixture::new(&[(0x10, heap)]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        let cells: Vec<_> = table
            .rows
            .iter()
            .map(|row| table.row_cells(fixture.source(), row).collect::<Vec<_>>())
            .collect();
        assert_eq!(
            cells[0],
            vec![
                TcCell {
                    tag: TAG_TYPE,
                    raw: 1u32.to_le_bytes().to_vec(),
                    status: TcCellStatus::Present
                },
                TcCell {
                    tag: TAG_NAME,
                    raw: utf16("Ada"),
                    status: TcCellStatus::Present
                },
            ]
        );
        // An unset cell is absent, never a zero value: the type here is 0.
        assert_eq!(
            cells[1],
            vec![TcCell {
                tag: TAG_TYPE,
                raw: vec![0; 4],
                status: TcCellStatus::Present
            }]
        );
        assert_eq!(cells[2][1].status, TcCellStatus::ReferenceUnresolved);
        assert_eq!(cells[2][1].raw, 0x41u32.to_le_bytes());

        // A fixed-width column whose declared width disagrees with its type.
        let mismatched = TcTable {
            columns: vec![TcColumnDescriptor {
                property_tag: 0x0e06_0040,
                data_offset: 0,
                data_size: 4,
                bitmap_bit: 0,
            }],
            rows: vec![TcRow {
                row_id: 1,
                bytes: vec![1, 2, 3, 4, 0x80],
            }],
            structure_issue: None,
            heap: Vec::new(),
            subnode_root: None,
            bitmap_offset: 4,
        };
        assert_eq!(
            mismatched
                .row_cells(fixture.source(), &mismatched.rows[0])
                .map(|cell| cell.status)
                .collect::<Vec<_>>(),
            [TcCellStatus::ColumnWidthMismatch]
        );
    }

    #[test]
    fn reads_heap_rows_by_column_tag_and_honours_the_existence_bitmap() {
        let heap = heap_block(
            &first_header(),
            &[
                tcinfo(0x80),
                bth_header(0, 0x60),
                pairs(&[(7, 1), (9, 0)]),
                [row(9, 1, 0xa0, 0xc0), row(7, 2, 0xa0, 0x80)].concat(),
                utf16("Ada"),
            ],
        );
        let fixture = Fixture::new(&[(0x10, heap)]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();

        assert!(matches!(
            table
                .cell_bytes(fixture.source(), &table.rows[0], TAG_NAME)
                .unwrap(),
            Some(std::borrow::Cow::Borrowed(_))
        ));
        assert_eq!(
            table
                .bytes(fixture.source(), &table.rows[0], TAG_NAME)
                .unwrap(),
            Some(utf16("Ada"))
        );

        // Row-matrix order, not key order.
        assert_eq!(table.rows[0].row_id, 9);
        assert_eq!(table.u32(&table.rows[0], TAG_TYPE), Some(1));
        assert_eq!(
            name(&table, fixture.source(), &table.rows[0]).as_deref(),
            Some("Ada")
        );
        assert_eq!(table.u32(&table.rows[1], TAG_TYPE), Some(2));
        assert_eq!(name(&table, fixture.source(), &table.rows[1]), None);
        assert_eq!(
            read_row_ids(fixture.source(), BlockId(0x10)).unwrap(),
            vec![7, 9]
        );
    }

    #[test]
    fn follows_a_multi_block_heap_a_two_level_index_and_subnode_rows() {
        // Block 0 holds the table header; block 1 the index leaves and a string.
        let block0 = heap_block(
            &first_header(),
            &[
                tcinfo(0x7f),
                bth_header(1, 0x60),
                pairs(&[(1, 0x0001_0020), (3, 0x0001_0040)]),
            ],
        );
        let block1 = heap_block(
            &[0, 0],
            &[pairs(&[(1, 0), (2, 1)]), pairs(&[(3, 2)]), utf16("Bo")],
        );
        // Two rows fit the first row block with a byte to spare; the third row
        // starts the next block.
        // Row 2's name lives in its own subnode.
        let mut rows0 = [row(1, 1, 0, 0x80), row(2, 2, 0x41, 0xc0)].concat();
        rows0.push(0xff);
        let rows1 = row(3, 3, 0x0001_0060, 0xc0);
        let (heap_total, rows_total) = (block0.len() + block1.len(), rows0.len() + rows1.len());
        let fixture = Fixture::new(&[
            (0x12, xblock(&[0x10, 0x14], heap_total)),
            (0x10, block0),
            (0x14, block1),
            (0x22, sl_leaf(&[(0x41, 0x40), (0x7f, 0x32)])),
            (0x40, utf16("Cy")),
            (0x32, xblock(&[0x30, 0x34], rows_total)),
            (0x30, rows0),
            (0x34, rows1),
        ]);
        let table = read_table(fixture.source(), BlockId(0x12), Some(BlockId(0x22))).unwrap();

        let kinds: Vec<_> = table
            .rows
            .iter()
            .map(|row| table.u32(row, TAG_TYPE))
            .collect();
        assert_eq!(kinds, vec![Some(1), Some(2), Some(3)]);
        assert_eq!(
            name(&table, fixture.source(), &table.rows[2]).as_deref(),
            Some("Bo")
        );
        assert_eq!(
            table.row_cells(fixture.source(), &table.rows[1]).nth(1),
            Some(TcCell {
                tag: TAG_NAME,
                raw: utf16("Cy"),
                status: TcCellStatus::Present
            })
        );
    }

    #[test]
    fn a_short_row_block_is_fatal_only_without_row_ids() {
        let read = |tcinfo: Vec<u8>, [first, second]: [Vec<u8>; 2]| {
            let fixture = Fixture::new(&[
                (0x10, one_block_table(tcinfo, &[(1, 0), (2, 1)], vec![0])),
                (0x22, sl_leaf(&[(0x7f, 0x32)])),
                (0x32, xblock(&[0x30, 0x34], first.len() + second.len())),
                // The first block holds one row of the hundreds that fit.
                (0x30, first),
                (0x34, second),
            ]);
            read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22)))
        };
        // Each row's dwRowID shows it is in its slot, so the rows are read.
        let table = read(ltp_tcinfo(0x7f), [ltp_row(1, 1), ltp_row(2, 2)]).unwrap();
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table.structure_issue.as_deref(),
            Some("row matrix block 0 holds 17 bytes, not a full block of 480 rows")
        );
        // With another column stored over the row id nothing shows that.
        let mut type_first = tcinfo(0x7f);
        let type_tag = TAG_TYPE.to_le_bytes();
        let at = type_first.windows(4).position(|w| w == type_tag).unwrap();
        type_first[at + 4..at + 6].copy_from_slice(&0u16.to_le_bytes());
        let rows = [row(1, 1, 0, 0x80), row(2, 2, 0, 0x80)];
        let error = read(type_first.clone(), rows.clone()).unwrap_err();
        assert!(error
            .to_string()
            .contains("table rows cannot be placed without their row ids"));
        // So is a block larger than a data block.
        let error = read(type_first.clone(), [vec![0; 8177], rows[1].clone()]).unwrap_err();
        assert!(error.to_string().contains(
            "without their row ids: row matrix block 0 holds 8177 bytes, more than 8176"
        ));
        // A partial row after the last whole one moves no row, so the rows
        // are read, but not as evidence.
        let mut heap_first = type_first;
        heap_first[14..18].copy_from_slice(&0x80u32.to_le_bytes());
        let fixture = Fixture::new(&[(
            0x10,
            one_block_table(heap_first, &[(1, 0)], [rows[0].clone(), vec![0]].concat()),
        )]);
        // Its structure issue is the layout's.
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        assert_eq!(table.rows.len(), 1);
        assert!(table
            .structure_issue
            .unwrap()
            .contains("not at its fixed place"));
    }

    #[test]
    fn a_row_block_under_8192_bytes_keeps_its_rows_but_not_its_cells() {
        // 128-byte rows: the four LTP columns, then a bitmap at byte 127.
        let mut tcinfo = ltp_tcinfo(0x7f);
        for (at, boundary) in [124u16, 124, 127, 128].into_iter().enumerate() {
            tcinfo[2 + 2 * at..4 + 2 * at].copy_from_slice(&boundary.to_le_bytes());
        }
        let row = |row_id: u32| {
            let mut bytes = vec![0; 128];
            bytes[0..4].copy_from_slice(&row_id.to_le_bytes());
            bytes[127] = 0xe0;
            bytes
        };
        let index: Vec<(u32, u32)> = (0..64).map(|slot| (slot + 1, slot)).collect();
        let fixture = Fixture::new(&[
            (0x10, one_block_table(tcinfo, &index, vec![0])),
            (0x22, sl_leaf(&[(0x7f, 0x32)])),
            (0x32, xblock(&[0x30, 0x34], 64 * 128)),
            // 63 whole rows, all that fit, but 8,064 bytes.
            (0x30, (1..=63).flat_map(row).collect()),
            (0x34, row(64)),
        ]);
        let table = read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22))).unwrap();
        assert_eq!(table.rows.len(), 64);
        assert_eq!(
            table.structure_issue.as_deref(),
            Some("row matrix block 0 holds 8064 bytes, too few for an 8,192-byte block")
        );
    }

    #[test]
    fn a_full_last_row_block_may_end_with_dead_space() {
        let index: Vec<(u32, u32)> = (0..480).map(|row| (row + 1, row)).collect();
        let mut rows: Vec<u8> = (0..480).flat_map(|row| ltp_row(row + 1, 1)).collect();
        rows.extend([0; 16]);
        let fixture = Fixture::new(&[
            (0x10, one_block_table(ltp_tcinfo(0x7f), &index, vec![0])),
            (0x22, sl_leaf(&[(0x7f, 0x30)])),
            (0x30, rows),
        ]);
        let table = read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22))).unwrap();
        assert_eq!(table.rows.len(), 480);
        assert_eq!(table.structure_issue, None);

        // So may a last block of two 17-byte rows, whatever its dead bytes
        // hold: with its trailer it is a 64-byte block with room for no
        // third row.
        let mut rows = [ltp_row(1, 1), ltp_row(2, 1)].concat();
        rows.extend([0xaa; 3]);
        let fixture = Fixture::new(&[
            (
                0x10,
                one_block_table(ltp_tcinfo(0x7f), &[(1, 0), (2, 1)], vec![0]),
            ),
            (0x22, sl_leaf(&[(0x7f, 0x30)])),
            (0x30, rows),
        ]);
        let table = read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22))).unwrap();
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.structure_issue, None);
    }

    #[test]
    fn a_row_matrix_must_hold_the_bytes_its_data_tree_declares() {
        let read = |total: usize| {
            let rows: Vec<u8> = (0..480).flat_map(|row| ltp_row(row + 1, 1)).collect();
            let index: Vec<(u32, u32)> = (0..481).map(|row| (row + 1, row)).collect();
            let fixture = Fixture::new(&[
                (0x10, one_block_table(ltp_tcinfo(0x7f), &index, vec![0])),
                (0x22, sl_leaf(&[(0x7f, 0x32)])),
                (0x32, xblock(&[0x30, 0x34], total)),
                (0x30, rows),
                (0x34, ltp_row(481, 1)),
            ]);
            let table = read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22))).unwrap();
            (table.rows.len(), table.structure_issue)
        };
        assert_eq!(read(481 * 17), (481, None));
        assert_eq!(
            read(480 * 17),
            (
                481,
                Some("row matrix XBLOCK 0x32 declares 8160 bytes but its blocks hold 8177".into())
            )
        );

        // Under an XXBLOCK whose own total is right, each XBLOCK's must be
        // too.
        let read = |second_total: usize| {
            let rows: Vec<u8> = (0..480).flat_map(|row| ltp_row(row + 1, 1)).collect();
            let index: Vec<(u32, u32)> = (0..481).map(|row| (row + 1, row)).collect();
            let mut root = xblock(&[0x32, 0x36], 481 * 17);
            root[1] = 2;
            let fixture = Fixture::new(&[
                (0x10, one_block_table(ltp_tcinfo(0x7f), &index, vec![0])),
                (0x22, sl_leaf(&[(0x7f, 0x3a)])),
                (0x3a, root),
                (0x32, xblock(&[0x30], 480 * 17)),
                (0x36, xblock(&[0x34], second_total)),
                (0x30, rows),
                (0x34, ltp_row(481, 1)),
            ]);
            let table = read_table(fixture.source(), BlockId(0x10), Some(BlockId(0x22))).unwrap();
            (table.rows.len(), table.structure_issue)
        };
        assert_eq!(read(17), (481, None));
        assert_eq!(
            read(0),
            (
                481,
                Some("row matrix XBLOCK 0x36 declares 0 bytes but its blocks hold 17".into())
            )
        );
    }

    #[test]
    fn a_stored_row_matrix_holds_rows() {
        let read = |rows_hnid: u32, rows: Vec<u8>| {
            let fixture =
                Fixture::new(&[(0x10, one_block_table(ltp_tcinfo(rows_hnid), &[], rows))]);
            read_table(fixture.source(), BlockId(0x10), None)
                .unwrap()
                .structure_issue
        };
        assert_eq!(read(0, Vec::new()), None);
        assert_eq!(
            read(0x80, Vec::new()).as_deref(),
            Some("row matrix 0x80 is stored but holds no rows")
        );
        assert_eq!(
            read(0x80, vec![0]).as_deref(),
            Some("row matrix block 0 ends with a partial row of length 1")
        );
        // An indexed row before the partial one is still read.
        let fixture = Fixture::new(&[(
            0x10,
            one_block_table(
                ltp_tcinfo(0x80),
                &[(1, 0)],
                [ltp_row(1, 1), vec![0]].concat(),
            ),
        )]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        assert_eq!(table.rows.len(), 1);
        assert_eq!(
            table.structure_issue.as_deref(),
            Some("row matrix block 0 ends with a partial row of length 1")
        );
    }

    #[test]
    fn returns_no_rows_when_the_index_points_outside_the_matrix() {
        let heap = heap_block(
            &first_header(),
            &[
                tcinfo(0x80),
                bth_header(0, 0x60),
                pairs(&[(7, 0), (9, 5)]),
                row(7, 1, 0, 0x80),
            ],
        );
        let fixture = Fixture::new(&[(0x10, heap)]);
        let error = read_table(fixture.source(), BlockId(0x10), None).unwrap_err();
        assert!(error.to_string().contains("outside the 1-row matrix"));
    }

    #[test]
    fn rejects_rows_that_do_not_carry_their_row_id_and_repeated_columns() {
        // Row index 0 is labelled 7, but the row in slot 0 carries 8.
        let fixture = Fixture::new(&[(
            0x10,
            one_block_table(ltp_tcinfo(0x80), &[(7, 0)], ltp_row(8, 1)),
        )]);
        let error = read_table(fixture.source(), BlockId(0x10), None).unwrap_err();
        assert!(error.to_string().contains("does not carry row id 0x7"));
        // Even when the index also skips a matrix row: rows have shifted.
        let fixture = Fixture::new(&[(
            0x10,
            one_block_table(
                ltp_tcinfo(0x80),
                &[(7, 0), (9, 1)],
                [ltp_row(7, 1), ltp_row(8, 2), ltp_row(9, 3)].concat(),
            ),
        )]);
        let error = read_table(fixture.source(), BlockId(0x10), None).unwrap_err();
        assert!(error.to_string().contains("does not carry row id 0x9"));
        // A table that stores another column over the row id, as some
        // writers do, has its row read, but its cells are not evidence.
        let mut type_first = tcinfo(0x80);
        let type_tag = TAG_TYPE.to_le_bytes();
        let at = type_first.windows(4).position(|w| w == type_tag).unwrap();
        type_first[at + 4..at + 6].copy_from_slice(&0u16.to_le_bytes());
        let fixture = Fixture::new(&[(
            0x10,
            one_block_table(type_first, &[(7, 0)], row(2, 0, 0, 0x80)),
        )]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        assert_eq!(table.u32(&table.rows[0], TAG_TYPE), Some(2));
        assert!(table.structure_issue.is_some());

        let mut repeated = tcinfo(0x80);
        let name_tag = TAG_NAME.to_le_bytes();
        let at = repeated.windows(4).position(|w| w == name_tag).unwrap();
        repeated[at..at + 4].copy_from_slice(&TAG_TYPE.to_le_bytes());
        let heap = heap_block(
            &first_header(),
            &[
                repeated,
                bth_header(0, 0x60),
                pairs(&[(7, 0)]),
                row(7, 1, 0, 0x80),
            ],
        );
        let fixture = Fixture::new(&[(0x10, heap)]);
        let error = read_table(fixture.source(), BlockId(0x10), None).unwrap_err();
        assert!(error.to_string().contains("repeats column"));
    }

    /// One heap block holding `tcinfo` and these index pairs and rows.
    fn one_block_table(tcinfo: Vec<u8>, index: &[(u32, u32)], rows: Vec<u8>) -> Vec<u8> {
        let root = if index.is_empty() { 0 } else { 0x60 };
        heap_block(
            &first_header(),
            &[tcinfo, bth_header(0, root), pairs(index), rows],
        )
    }

    #[test]
    fn columns_may_not_share_bytes_or_the_row_id() {
        let descriptor = |tag: u32, offset: u16, size: u8, bit: u8| TcColumnDescriptor {
            property_tag: tag,
            data_offset: offset,
            data_size: size,
            bitmap_bit: bit,
        };
        let row_id = descriptor(PID_TAG_LTP_ROW_ID, 0, 4, 0);
        let row_ver = descriptor(PID_TAG_LTP_ROW_VER, 4, 4, 1);
        // In ascending tag order.
        let good = [
            descriptor(TAG_TYPE, 8, 4, 2),
            descriptor(TAG_NAME, 12, 4, 3),
            row_id.clone(),
            row_ver.clone(),
        ];
        assert!(check_column_layout(&good, [16, 16, 16, 17]).is_ok());
        // The 4-byte region ends on a 4-byte boundary, the 2-byte one after
        // whole cells.
        for boundaries in [[17, 17, 17, 18], [16, 17, 17, 18]] {
            assert!(check_column_layout(&good, boundaries)
                .unwrap_err()
                .contains("not after whole 4- and 2-byte cells"));
        }
        for (bad, reason) in [
            (descriptor(TAG_TYPE, 10, 4, 4), "overlap"),
            (descriptor(TAG_TYPE, 0, 4, 4), "overlaps the row id"),
            (descriptor(0x3002_001f, 8, 4, 2), "out of tag order"),
            // A 2-byte cell in the 4-byte region, and a 3-byte cell.
            (descriptor(TAG_TYPE, 8, 2, 2), "outside its width's region"),
            (descriptor(TAG_TYPE, 8, 3, 2), "no region for a 3-byte cell"),
        ] {
            let mut columns = good.to_vec();
            columns[0] = bad;
            let error = check_column_layout(&columns, [16, 16, 16, 17]).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        let error = check_column_layout(&good, [8, 16, 16, 17]).unwrap_err();
        assert!(error.contains("outside its width's region"), "{error}");
        // A 2-byte and a 1-byte column each in their own region, but not in
        // the other's; and the regions must end in order.
        let narrow = |two: u16, one: u16| {
            let mut columns = good.to_vec();
            columns.push(descriptor(0x6800_0002, two, 2, 4));
            columns.push(descriptor(0x6801_000b, one, 1, 5));
            check_column_layout(&columns, [16, 18, 19, 20])
        };
        assert!(narrow(16, 18).is_ok());
        assert!(narrow(17, 16)
            .unwrap_err()
            .contains("outside its width's region"));
        // In their regions and overlapping nothing, but not aligned.
        let row = [
            descriptor(PID_TAG_LTP_ROW_ID, 0, 4, 0),
            descriptor(PID_TAG_LTP_ROW_VER, 4, 4, 1),
        ];
        for (bad, boundaries) in [
            (descriptor(0x6802_0003, 9, 4, 2), [16, 16, 16, 17]),
            (descriptor(0x6802_0014, 10, 8, 2), [24, 24, 24, 25]),
            (descriptor(0x6800_0002, 9, 2, 2), [8, 12, 12, 13]),
        ] {
            let mut columns = row.to_vec();
            columns.push(bad);
            let error = check_column_layout(&columns, boundaries).unwrap_err();
            assert!(error.contains("-byte boundary"), "{error}");
        }
        for (index, moved) in [
            (2, descriptor(PID_TAG_LTP_ROW_ID, 16, 4, 0)),
            (2, descriptor(PID_TAG_LTP_ROW_ID, 0, 4, 1)),
            (3, descriptor(PID_TAG_LTP_ROW_VER, 4, 4, 0)),
            (3, descriptor(PID_TAG_LTP_ROW_VER, 4, 2, 1)),
            // An ordinary column in the slot of a missing row version.
            (3, descriptor(0x6800_0003, 4, 4, 1)),
        ] {
            let mut columns = good.to_vec();
            columns[index] = moved;
            let error = check_column_layout(&columns, [16, 16, 16, 17]).unwrap_err();
            assert!(
                error.contains("missing or not at its fixed place"),
                "{error}"
            );
        }

        // The reader still reads such a table's rows by tag, but records why
        // its cells are not evidence: the name column moved onto the type's.
        let mut overlapping = ltp_tcinfo(0x80);
        let name_tag = TAG_NAME.to_le_bytes();
        let at = overlapping.windows(4).position(|w| w == name_tag).unwrap();
        overlapping[at + 4..at + 6].copy_from_slice(&10u16.to_le_bytes());
        let fixture =
            Fixture::new(&[(0x10, one_block_table(overlapping, &[(7, 0)], ltp_row(7, 1)))]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        assert_eq!(table.u32(&table.rows[0], TAG_TYPE), Some(1));
        assert!(table
            .structure_issue
            .is_some_and(|issue| issue.contains("overlap")));
    }

    /// A `TcInfo` laid out as [MS-PST] 2.3.4.4.1 requires: the row id and
    /// row version first in each row, then the type and name, with the
    /// columns listed in tag order.
    fn ltp_tcinfo(rows_hnid: u32) -> Vec<u8> {
        let mut bytes = vec![0x7c, 4];
        for boundary in [16u16, 16, 16, 17] {
            bytes.extend(boundary.to_le_bytes());
        }
        bytes.extend(0x40u32.to_le_bytes());
        bytes.extend(rows_hnid.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        for (tag, offset, bit) in [
            (TAG_TYPE, 8u16, 2u8),
            (TAG_NAME, 12, 3),
            (PID_TAG_LTP_ROW_ID, 0, 0),
            (PID_TAG_LTP_ROW_VER, 4, 1),
        ] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(offset.to_le_bytes());
            bytes.extend([4, bit]);
        }
        bytes
    }

    fn ltp_row(row_id: u32, kind: u32) -> Vec<u8> {
        let mut bytes = row_id.to_le_bytes().to_vec();
        bytes.extend([0; 4]);
        bytes.extend(kind.to_le_bytes());
        bytes.extend([0; 4]);
        bytes.push(0xe0);
        bytes
    }

    #[test]
    fn matrix_rows_the_index_does_not_name_are_reported() {
        let rows = [ltp_row(7, 1), ltp_row(8, 2)].concat();
        let read = |tcinfo, index: &[(u32, u32)], rows| {
            let fixture = Fixture::new(&[(0x10, one_block_table(tcinfo, index, rows))]);
            read_table(fixture.source(), BlockId(0x10), None).unwrap()
        };
        let whole = read(ltp_tcinfo(0x80), &[(7, 0), (8, 1)], rows.clone());
        assert_eq!(whole.structure_issue, None);
        assert_eq!(whole.u32(&whole.rows[1], TAG_TYPE), Some(2));
        let partial = read(ltp_tcinfo(0x80), &[(7, 0)], rows.clone());
        assert_eq!(partial.rows.len(), 1);
        assert_eq!(
            partial.structure_issue.as_deref(),
            Some("row index names 1 of the 2 matrix rows")
        );
        // An empty index over a matrix that has rows, or cannot be read.
        assert_eq!(
            read(ltp_tcinfo(0x80), &[], rows.clone())
                .structure_issue
                .as_deref(),
            Some("row index names 0 of the 2 matrix rows")
        );
        assert!(read(ltp_tcinfo(0x9f), &[], rows.clone())
            .structure_issue
            .is_some_and(|issue| issue.starts_with("row matrix unreadable: ")));
        assert_eq!(read(ltp_tcinfo(0), &[], rows).structure_issue, None);
        // A cell existence bitmap one byte wider than its columns need.
        let mut wide = ltp_tcinfo(0x80);
        wide[8..10].copy_from_slice(&18u16.to_le_bytes());
        let padded = [ltp_row(7, 1), vec![0]].concat();
        let table = read(wide, &[(7, 0)], padded);
        assert_eq!(table.u32(&table.rows[0], TAG_TYPE), Some(1));
        assert_eq!(
            table.structure_issue.as_deref(),
            Some("row bitmap holds 2 bytes, not 1")
        );
    }

    #[test]
    fn every_row_block_but_the_last_is_full() {
        let row = 17;
        let full = vec![0; 8176 / row * row];
        let short = vec![0; 2 * row];
        assert_eq!(
            short_matrix_block(&[full.clone(), short.clone()], row, 8),
            None
        );
        assert_eq!(
            short_matrix_block(std::slice::from_ref(&short), row, 8),
            None
        );
        assert_eq!(
            short_matrix_block(&[short.clone(), full.clone()], row, 8).as_deref(),
            Some("row matrix block 0 holds 34 bytes, not a full block of 480 rows")
        );
        // The unused bytes after the last whole row may be stored, but no more.
        assert_eq!(
            short_matrix_block(&[vec![0; 8176], short.clone()], row, 8),
            None
        );
        assert!(short_matrix_block(&[vec![0; 8177], short.clone()], row, 8).is_some());
        // ANSI blocks hold 8,180 bytes.
        assert_eq!(
            short_matrix_block(&[full, short.clone()], row, 4).as_deref(),
            Some("row matrix block 0 holds 8160 bytes, not a full block of 481 rows")
        );
        assert_eq!(short_matrix_block(&[vec![0; 8180], short], row, 4), None);
        // A partial row in the last block shifts no row.
        assert_eq!(
            short_matrix_block(&[vec![0; 8176 / row * row], vec![0; 20]], row, 8),
            None
        );
        // A block full of whole rows places every row, however many bytes
        // they leave unused; one row fewer does not.
        assert!(short_matrix_block(&[vec![0; 63 * 128], vec![0; 128]], 128, 8).is_none());
        assert!(short_matrix_block(&[vec![0; 62 * 128], vec![0; 128]], 128, 8).is_some());
        assert!(short_matrix_block(&[vec![0; 63 * 128], vec![0; 128]], 128, 4).is_none());
        // But a block other than the last is 8,192 bytes with its trailer and
        // alignment, so it holds more than 8,112 (Unicode) or 8,116 (ANSI)
        // bytes.
        let padding = |blocks: &[Vec<u8>], width| matrix_padding_issue(blocks, 128, width, false);
        assert_eq!(
            padding(&[vec![0; 63 * 128], vec![0; 128]], 8).as_deref(),
            Some("row matrix block 0 holds 8064 bytes, too few for an 8,192-byte block")
        );
        assert!(padding(&[vec![0; 8112], vec![0; 128]], 8).is_some());
        assert!(padding(&[vec![0; 8113], vec![0; 128]], 8).is_none());
        assert!(padding(&[vec![0; 8116], vec![0; 128]], 4).is_some());
        assert!(padding(&[vec![0; 8117], vec![0; 128]], 4).is_none());
        // A last data block may end with dead space, too few bytes for
        // another row in its 64-byte-aligned block; a matrix in the heap may
        // not.
        let row = 17;
        let full_last = vec![0; 480 * row + 16];
        assert_eq!(
            matrix_padding_issue(std::slice::from_ref(&full_last), row, 8, false),
            None
        );
        // Two rows and 3 or 14 dead bytes fit a 64-byte block with its 16-byte
        // trailer; three rows and 5 bytes leave room for more rows in 128.
        for dead in [3, 14] {
            assert_eq!(
                matrix_padding_issue(&[vec![0; 2 * row + dead]], row, 8, false),
                None
            );
        }
        assert_eq!(
            matrix_padding_issue(&[vec![0; 3 * row + 5]], row, 8, false).as_deref(),
            Some("row matrix block 0 ends with a partial row of length 5")
        );
        assert_eq!(
            matrix_padding_issue(&[full_last], row, 8, true).as_deref(),
            Some("row matrix block 0 ends with a partial row of length 16")
        );
        // No block, the last or only one included, holds more than a block's
        // bytes, and rows larger than a block fit in none.
        assert_eq!(
            short_matrix_block(&[vec![0; 8177]], row, 8).as_deref(),
            Some("row matrix block 0 holds 8177 bytes, more than 8176")
        );
        assert!(short_matrix_block(&[vec![0; 8176], vec![0; 8177]], row, 8).is_some());
        assert_eq!(
            short_matrix_block(&[vec![0; 100]], 9000, 8).as_deref(),
            Some("rows of 9000 bytes fit in no 8176-byte block")
        );
        assert!(short_matrix_block(&[vec![0; 8176], vec![0; 128]], 128, 8).is_none());
        // A row longer than a block fits in none.
        assert!(short_matrix_block(&[vec![0; 8176], vec![0; 9000]], 9000, 8).is_some());
    }

    #[test]
    fn cells_are_read_by_their_storage_class() {
        // Allocation 1 (HID 0x20) is an object descriptor: NID and size.
        let descriptor = [0x41u32.to_le_bytes(), 9u32.to_le_bytes()].concat();
        // Allocation 2 (HID 0x40) is too short to be a descriptor.
        let heap = vec![heap_block(
            &first_header(),
            &[descriptor.clone(), vec![1, 2, 3, 4]],
        )];
        let column = |tag: u32, offset: u16, bit: u8| TcColumnDescriptor {
            property_tag: tag,
            data_offset: offset,
            data_size: 4,
            bitmap_bit: bit,
        };
        // Bit 9 lives in the second bitmap byte.
        let mut columns = vec![
            column(0x3701_000d, 0, 0),
            column(0x3702_000d, 4, 1),
            column(0x6600_0000, 8, 2),
            column(0x6601_7777, 12, 3),
        ];
        columns.extend((4..9).map(|bit| column(0x6700_0003 + (bit << 16), 16, bit as u8)));
        columns.push(column(0x6610_0003, 16, 9));
        // Object heap IDs that do not resolve: a missing allocation, and 0.
        columns.push(column(0x6611_000d, 20, 10));
        columns.push(column(0x6612_000d, 24, 11));
        // An object heap ID whose allocation is not 8 bytes.
        columns.push(column(0x6613_000d, 28, 12));
        let mut bytes = [0x20u32, 0x41, 0x20, 0x20, 5, 0x60, 0, 0x40]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        bytes.extend([0xf0, 0x78]);
        let table = TcTable {
            columns,
            rows: vec![TcRow { row_id: 1, bytes }],
            structure_issue: None,
            heap,
            subnode_root: None,
            bitmap_offset: 32,
        };
        let fixture = Fixture::new(&[]);
        let cells: Vec<_> = table.row_cells(fixture.source(), &table.rows[0]).collect();
        let (present, unresolved): (Vec<_>, Vec<_>) = cells
            .iter()
            .partition(|cell| cell.status == TcCellStatus::Present);
        assert_eq!(
            unresolved
                .iter()
                .map(|cell| (cell.tag, cell.status, cell.raw.clone()))
                .collect::<Vec<_>>(),
            vec![
                (
                    0x6611_000d,
                    TcCellStatus::ReferenceUnresolved,
                    0x60u32.to_le_bytes().to_vec()
                ),
                (0x6612_000d, TcCellStatus::ReferenceUnresolved, vec![0; 4]),
                (
                    0x6613_000d,
                    TcCellStatus::ColumnWidthMismatch,
                    0x40u32.to_le_bytes().to_vec()
                ),
            ]
        );
        let raw: Vec<(u32, Vec<u8>)> = present
            .iter()
            .map(|cell| (cell.tag, cell.raw.clone()))
            .collect();
        assert_eq!(
            raw,
            vec![
                // An object HID resolves to its descriptor.
                (0x3701_000d, descriptor),
                // An object subnode NID is kept as stored.
                (0x3702_000d, 0x41u32.to_le_bytes().to_vec()),
                // Unclassified types are never dereferenced.
                (0x6600_0000, 0x20u32.to_le_bytes().to_vec()),
                (0x6601_7777, 0x20u32.to_le_bytes().to_vec()),
                (0x6610_0003, 5u32.to_le_bytes().to_vec()),
            ]
        );
    }

    #[test]
    fn table_evidence_keeps_structure_and_cell_failures_apart() {
        use crate::pst::evidence::table_records;
        use crate::pst::named_properties::NameToIdMap;
        let names = NameToIdMap::absent();
        let fixture = Fixture::new(&[]);
        let records = |table: Result<&TcTable, String>| {
            table_records(
                "msg",
                crate::pst::primitives::NodeId(0x200024),
                0x692,
                "recipient_table",
                table,
                fixture.source(),
                None,
                &names,
            )
        };
        // A structural failure is one bounded status row and no cells.
        let failed = records(Err("bad;\nrow ".repeat(100)));
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].evidence_kind, "table_context");
        let reason = failed[0]
            .status
            .strip_prefix("table_structure_unreadable; reason=")
            .unwrap();
        assert_eq!(reason.chars().count(), 200);
        assert!(!reason.contains(';') && !reason.contains('\n'));

        // A width mismatch and an unresolved reference stay cell failures.
        let column = |tag: u32, offset: u16, bit: u8| TcColumnDescriptor {
            property_tag: tag,
            data_offset: offset,
            data_size: 4,
            bitmap_bit: bit,
        };
        let mut bytes = [3u32, 0, 0x41]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        bytes.push(0xe0);
        let table = TcTable {
            columns: vec![
                column(TAG_TYPE, 0, 0),
                column(0x0e06_0040, 4, 1),
                column(0x0ff9_0102, 8, 2),
            ],
            rows: vec![TcRow { row_id: 1, bytes }],
            structure_issue: None,
            heap: Vec::new(),
            subnode_root: None,
            bitmap_offset: 12,
        };
        let mut partial = table.clone();
        partial.structure_issue = Some("row index names 1 of the 2 matrix rows".to_string());
        let partial = records(Ok(&partial));
        assert_eq!(partial.len(), 1);
        assert_eq!(
            partial[0].status,
            "table_structure_unreadable; reason=row index names 1 of the 2 matrix rows"
        );
        let parsed = records(Ok(&table));
        assert_eq!(
            parsed[0].status,
            "table_parsed; rows=1; columns=3; cells=3; unresolved_cells=1; width_mismatch_cells=1"
        );
        let statuses: Vec<_> = parsed[1..]
            .iter()
            .map(|cell| (cell.status.as_str(), cell.decode_status.as_deref()))
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("cell_present", Some("decoded")),
                ("cell_column_width_mismatch", Some("malformed_length")),
                ("cell_reference_unresolved", Some("hnid_unresolved")),
            ]
        );
        assert!(parsed[1..]
            .iter()
            .all(|cell| cell.evidence_kind == "table_cell"));
    }

    #[test]
    fn reads_an_empty_table() {
        let heap = heap_block(&first_header(), &[tcinfo(0), bth_header(0, 0)]);
        let fixture = Fixture::new(&[(0x10, heap)]);
        let table = read_table(fixture.source(), BlockId(0x10), None).unwrap();
        assert!(table.rows.is_empty());
    }
}
