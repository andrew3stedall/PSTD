use crate::error::{PstdError, PstdResult};
use crate::pst::binary::{slice_at, u16_le_at};
use crate::pst::mapi::{byte_swapped_tag, has_known_value_type, property_def};

#[derive(Debug, Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct TableColumn {
    pub tag: u32,
    pub offset: u16,
    pub width: u16,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableRow {
    pub row_id: u32,
    pub values: Vec<(u32, Vec<u8>)>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableContext {
    pub columns: Vec<TableColumn>,
    pub rows: Vec<TableRow>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableContextParseReport {
    pub context: TableContext,
    pub declared_column_count: usize,
    pub parsed_column_count: usize,
    pub declared_row_count: usize,
    pub parsed_row_count: usize,
    pub row_width: usize,
    pub truncated_column_count: usize,
    pub truncated_row_count: usize,
    pub omitted_value_count: usize,
    pub selected_column_count: usize,
    pub plausible_column_count: usize,
    pub unknown_column_count: usize,
    pub selected_value_count: usize,
    pub plausible_value_count: usize,
    pub unknown_value_count: usize,
    pub byte_swapped_selected_column_count: usize,
    pub byte_swapped_plausible_column_count: usize,
    pub low_word_known_type_column_count: usize,
    pub high_word_known_type_column_count: usize,
    pub byte_swapped_selected_value_count: usize,
    pub byte_swapped_plausible_value_count: usize,
    pub low_word_known_type_value_count: usize,
    pub high_word_known_type_value_count: usize,
    pub first_unknown_column_tag: u32,
    pub second_unknown_column_tag: u32,
    pub first_unknown_column_tag_low_word: u16,
    pub first_unknown_column_tag_high_word: u16,
    pub second_unknown_column_tag_low_word: u16,
    pub second_unknown_column_tag_high_word: u16,
    pub first_unknown_column_offset: u16,
    pub first_unknown_column_width: u16,
    pub second_unknown_column_offset: u16,
    pub second_unknown_column_width: u16,
    pub status: String,
}

struct TableHeader {
    declared_column_count: usize,
    declared_row_count: usize,
    row_width: usize,
    rows_start: usize,
}

impl TableHeader {
    fn parse(buf: &[u8], base_offset: u64) -> PstdResult<Self> {
        if buf.len() < 8 {
            return Err(PstdError::pst_parse(
                Some(base_offset),
                "table context buffer too short",
            ));
        }
        let declared_column_count = u16_le_at(buf, 0, base_offset)? as usize;
        // Only complete descriptors advance the cursor, including on truncated tables.
        let parsed_columns = declared_column_count.min((buf.len() - 8) / 8);
        Ok(Self {
            declared_column_count,
            declared_row_count: u16_le_at(buf, 2, base_offset)? as usize,
            row_width: u16_le_at(buf, 4, base_offset)? as usize,
            rows_start: 8 + 8 * parsed_columns,
        })
    }

    fn columns<'a>(&self, buf: &'a [u8]) -> impl Iterator<Item = TableColumn> + 'a {
        buf[8..self.rows_start]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|bytes| TableColumn {
                tag: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
                offset: u16::from_le_bytes([bytes[4], bytes[5]]),
                width: u16::from_le_bytes([bytes[6], bytes[7]]),
            })
    }
}

fn first_unknowns(columns: impl Iterator<Item = TableColumn>) -> [Option<TableColumn>; 2] {
    let mut unknown = columns.filter(|column| is_unknown_tag(column.tag));
    [unknown.next(), unknown.next()]
}

fn table_status(
    truncated_column_count: usize,
    truncated_row_count: usize,
    omitted_value_count: usize,
    unknown: &[Option<TableColumn>; 2],
) -> String {
    let base_status = if truncated_column_count == 0
        && truncated_row_count == 0
        && omitted_value_count == 0
    {
        "table_context_parsed".to_string()
    } else {
        format!(
                "table_context_parsed_with_issues; truncated_columns={truncated_column_count}; truncated_rows={truncated_row_count}; omitted_values={omitted_value_count}"
            )
    };
    if let Some(first) = unknown[0] {
        let second = unknown[1].unwrap_or_default();
        let first_unknown_column_tag = first.tag;
        let second_unknown_column_tag = second.tag;
        let first_unknown_column_tag_low_word = first.tag as u16;
        let first_unknown_column_tag_high_word = (first.tag >> 16) as u16;
        let second_unknown_column_tag_low_word = second.tag as u16;
        let second_unknown_column_tag_high_word = (second.tag >> 16) as u16;
        let first_unknown_column_offset = first.offset;
        let first_unknown_column_width = first.width;
        let second_unknown_column_offset = second.offset;
        let second_unknown_column_width = second.width;
        format!(
                "{base_status}; subnode_table_first_unknown_tag={first_unknown_column_tag}; subnode_table_second_unknown_tag={second_unknown_column_tag}; subnode_table_first_unknown_tag_low_word={first_unknown_column_tag_low_word}; subnode_table_first_unknown_tag_high_word={first_unknown_column_tag_high_word}; subnode_table_second_unknown_tag_low_word={second_unknown_column_tag_low_word}; subnode_table_second_unknown_tag_high_word={second_unknown_column_tag_high_word}; subnode_table_first_unknown_offset={first_unknown_column_offset}; subnode_table_first_unknown_width={first_unknown_column_width}; subnode_table_second_unknown_offset={second_unknown_column_offset}; subnode_table_second_unknown_width={second_unknown_column_width}"
            )
    } else {
        base_status
    }
}

impl TableContext {
    pub fn parse(buf: &[u8], base_offset: u64) -> PstdResult<Self> {
        Ok(Self::parse_with_report(buf, base_offset)?.context)
    }

    /// Count complete rows only when none of the complete descriptors can
    /// provide a requested property. Zero-width rows consume no bytes.
    pub(crate) fn rows_without_property(
        buf: &[u8],
        base_offset: u64,
        property_id: u32,
    ) -> Option<usize> {
        let header = TableHeader::parse(buf, base_offset).ok()?;
        let rows = (buf.len() - header.rows_start)
            .checked_div(header.row_width)
            .unwrap_or(header.declared_row_count)
            .min(header.declared_row_count);
        if rows != 0
            && header
                .columns(buf)
                .any(|column| column.tag >> 16 == property_id)
        {
            return None;
        }
        Some(rows)
    }

    /// A fallback probe only consumes rows and status. When no complete row
    /// fits, only the first two unknown descriptors contribute to that status.
    /// A zero-width row still counts as a row in the flat format.
    pub(crate) fn empty_table_status(buf: &[u8], base_offset: u64) -> PstdResult<Option<String>> {
        let header = TableHeader::parse(buf, base_offset)?;
        if header.declared_row_count > 0 && header.row_width <= buf.len() - header.rows_start {
            return Ok(None);
        }
        let parsed_columns = (header.rows_start - 8) / 8;
        Ok(Some(table_status(
            header.declared_column_count - parsed_columns,
            header.declared_row_count,
            0,
            &first_unknowns(header.columns(buf)),
        )))
    }

    pub fn parse_with_report(buf: &[u8], base_offset: u64) -> PstdResult<TableContextParseReport> {
        let header = TableHeader::parse(buf, base_offset)?;
        let TableHeader {
            declared_column_count,
            declared_row_count,
            row_width,
            ..
        } = header;
        let mut cursor = header.rows_start;
        let columns = header.columns(buf).collect::<Vec<_>>();

        let parsed_column_count = columns.len();
        let truncated_column_count = declared_column_count.saturating_sub(parsed_column_count);
        let mut rows = Vec::new();
        let mut omitted_value_count = 0usize;
        for row_index in 0..declared_row_count {
            if cursor + row_width > buf.len() {
                break;
            }
            let row_buf = slice_at(buf, cursor, row_width, base_offset)?;
            let row_id = row_index as u32;
            let mut values = Vec::new();
            for column in &columns {
                let start = column.offset as usize;
                let width = column.width as usize;
                if start + width <= row_buf.len() {
                    values.push((column.tag, row_buf[start..start + width].to_vec()));
                } else {
                    omitted_value_count += 1;
                }
            }
            rows.push(TableRow { row_id, values });
            cursor += row_width;
        }

        // Every row has the same width, so a column has a value in all rows or in none.
        // Each pair is (columns, values).
        let mut selected = (0usize, 0usize);
        let mut plausible = (0, 0);
        let mut swapped_selected = (0, 0);
        let mut swapped_plausible = (0, 0);
        let mut low_word_known = (0, 0);
        let mut high_word_known = (0, 0);
        for column in &columns {
            let tag = column.tag;
            let values = if column.offset as usize + column.width as usize <= row_width {
                rows.len()
            } else {
                0
            };
            let add = |count: &mut (usize, usize)| {
                count.0 += 1;
                count.1 += values;
            };
            if property_def(tag).is_some() {
                add(&mut selected);
                continue;
            }
            if has_known_value_type(tag) {
                add(&mut plausible);
                continue;
            }
            let swapped = byte_swapped_tag(tag);
            if property_def(swapped).is_some() {
                add(&mut swapped_selected);
            } else if has_known_value_type(swapped) {
                add(&mut swapped_plausible);
            }
            if known_value_type_code((tag & 0xffff) as u16) {
                add(&mut low_word_known);
            }
            if known_value_type_code((tag >> 16) as u16) {
                add(&mut high_word_known);
            }
        }
        let (selected_column_count, selected_value_count) = selected;
        let (plausible_column_count, plausible_value_count) = plausible;
        let (byte_swapped_selected_column_count, byte_swapped_selected_value_count) =
            swapped_selected;
        let (byte_swapped_plausible_column_count, byte_swapped_plausible_value_count) =
            swapped_plausible;
        let (low_word_known_type_column_count, low_word_known_type_value_count) = low_word_known;
        let (high_word_known_type_column_count, high_word_known_type_value_count) = high_word_known;
        let unknown_column_count = parsed_column_count
            .saturating_sub(selected_column_count)
            .saturating_sub(plausible_column_count);
        let value_count = rows.iter().map(|row| row.values.len()).sum::<usize>();
        let unknown_value_count = value_count
            .saturating_sub(selected_value_count)
            .saturating_sub(plausible_value_count);
        let unknown = first_unknowns(columns.iter().copied());
        let first = unknown[0].unwrap_or_default();
        let second = unknown[1].unwrap_or_default();
        let parsed_row_count = rows.len();
        let truncated_row_count = declared_row_count.saturating_sub(parsed_row_count);
        let status = table_status(
            truncated_column_count,
            truncated_row_count,
            omitted_value_count,
            &unknown,
        );

        Ok(TableContextParseReport {
            context: Self { columns, rows },
            declared_column_count,
            parsed_column_count,
            declared_row_count,
            parsed_row_count,
            row_width,
            truncated_column_count,
            truncated_row_count,
            omitted_value_count,
            selected_column_count,
            plausible_column_count,
            unknown_column_count,
            selected_value_count,
            plausible_value_count,
            unknown_value_count,
            byte_swapped_selected_column_count,
            byte_swapped_plausible_column_count,
            low_word_known_type_column_count,
            high_word_known_type_column_count,
            byte_swapped_selected_value_count,
            byte_swapped_plausible_value_count,
            low_word_known_type_value_count,
            high_word_known_type_value_count,
            first_unknown_column_tag: first.tag,
            second_unknown_column_tag: second.tag,
            first_unknown_column_tag_low_word: first.tag as u16,
            first_unknown_column_tag_high_word: (first.tag >> 16) as u16,
            second_unknown_column_tag_low_word: second.tag as u16,
            second_unknown_column_tag_high_word: (second.tag >> 16) as u16,
            first_unknown_column_offset: first.offset,
            first_unknown_column_width: first.width,
            second_unknown_column_offset: second.offset,
            second_unknown_column_width: second.width,
            status,
        })
    }
}

fn is_unknown_tag(tag: u32) -> bool {
    property_def(tag).is_none() && !has_known_value_type(tag)
}

fn known_value_type_code(code: u16) -> bool {
    matches!(
        code,
        0x0002
            | 0x0003
            | 0x0005
            | 0x000b
            | 0x0014
            | 0x001e
            | 0x001f
            | 0x0040
            | 0x0048
            | 0x0102
            | 0x1002
            | 0x1003
            | 0x101e
            | 0x101f
            | 0x1040
            | 0x1102
    )
}

#[cfg(test)]
mod tests {
    use super::TableContext;

    #[test]
    fn empty_probe_matches_full_parser_at_descriptor_and_row_boundaries() {
        for width in [0u16, 1, 4, 32] {
            for rows in [0u16, 1, 3] {
                let mut buf = vec![4, 0];
                buf.extend(rows.to_le_bytes());
                buf.extend(width.to_le_bytes());
                buf.extend([0, 0]);
                for tag in [0x0037_001fu32, 0x9000_9999, 0x1234_aaaa, 0x0000_abcd] {
                    buf.extend(tag.to_le_bytes());
                    buf.extend([0, 0, 4, 0]);
                }
                buf.extend([0; 12]);
                for end in 0..=buf.len() {
                    let probe = TableContext::empty_table_status(&buf[..end], 17);
                    match TableContext::parse_with_report(&buf[..end], 17) {
                        Err(err) => assert_eq!(probe.unwrap_err().to_string(), err.to_string()),
                        Ok(full) => assert_eq!(
                            probe.unwrap(),
                            full.context.rows.is_empty().then_some(full.status)
                        ),
                    }
                }
            }
        }
    }

    #[test]
    fn reports_table_parse_diagnostics() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0x0037_001fu32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);

        let report = TableContext::parse_with_report(&buf, 0).unwrap();
        assert_eq!(report.declared_column_count, 1);
        assert_eq!(report.parsed_column_count, 1);
        assert_eq!(report.declared_row_count, 2);
        assert_eq!(report.parsed_row_count, 1);
        assert_eq!(report.truncated_row_count, 1);
        assert_eq!(report.omitted_value_count, 0);
        assert_eq!(report.selected_column_count, 1);
        assert_eq!(report.selected_value_count, 1);
        assert!(report.status.contains("truncated_rows=1"));
        assert_eq!(report.context.rows[0].values[0].1, vec![1, 2, 3, 4]);
    }

    #[test]
    fn reports_omitted_values() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0x0037_001fu32.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);

        let report = TableContext::parse_with_report(&buf, 0).unwrap();
        assert_eq!(report.parsed_row_count, 1);
        assert_eq!(report.omitted_value_count, 1);
        assert!(report.context.rows[0].values.is_empty());
    }

    #[test]
    fn separates_plausible_and_unknown_columns() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&8u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0x9000_001fu32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&0x9000_9999u32.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let report = TableContext::parse_with_report(&buf, 0).unwrap();
        assert_eq!(report.selected_column_count, 0);
        assert_eq!(report.plausible_column_count, 1);
        assert_eq!(report.unknown_column_count, 1);
        assert_eq!(report.plausible_value_count, 1);
        assert_eq!(report.unknown_value_count, 1);
        assert_eq!(report.first_unknown_column_tag, 0x9000_9999);
        assert_eq!(report.second_unknown_column_tag, 0);
        assert_eq!(report.first_unknown_column_offset, 4);
        assert_eq!(report.first_unknown_column_width, 4);
        assert!(report
            .status
            .contains("subnode_table_first_unknown_offset=4"));
    }

    #[test]
    fn reports_unknown_tag_word_shape() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0x001f_9000u32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);

        let report = TableContext::parse_with_report(&buf, 0).unwrap();
        assert_eq!(report.unknown_column_count, 1);
        assert_eq!(report.high_word_known_type_column_count, 1);
        assert_eq!(report.high_word_known_type_value_count, 1);
        assert_eq!(report.first_unknown_column_tag, 0x001f_9000);
        assert_eq!(report.first_unknown_column_tag_low_word, 0x9000);
        assert_eq!(report.first_unknown_column_tag_high_word, 0x001f);
    }
}
