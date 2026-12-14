use crate::error::{PstdError, PstdResult};
use crate::pst::binary::{slice_at, u16_le_at, u32_le_at, u8_at};
use crate::pst::heap::HeapOnNode;

const BTH_HEADER_TYPE: u8 = 0xb5;
const MAX_BTH_ENTRIES: usize = 4096;
const MAX_BTH_INDEX_LEVELS: u8 = 8;
const PTYP_OBJECT: u16 = 0x000d;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BthHeader {
    pub key_size: u8,
    pub value_size: u8,
    pub entry_count: u16,
    pub root_allocation: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BthEntry {
    /// Unresolved out-of-line value, never payload bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_hnid: Option<u32>,
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BthMap {
    pub header: BthHeader,
    pub entries: Vec<BthEntry>,
}

impl BthMap {
    pub fn parse(buf: &[u8], base_offset: u64) -> PstdResult<Self> {
        if buf.len() < 8 {
            return Err(PstdError::pst_parse(
                Some(base_offset),
                "BTH buffer too short",
            ));
        }
        let header = BthHeader {
            key_size: u8_at(buf, 0, base_offset)?,
            value_size: u8_at(buf, 1, base_offset)?,
            entry_count: u16_le_at(buf, 2, base_offset)?,
            root_allocation: u32_le_at(buf, 4, base_offset)?,
        };
        let entries = parse_flat_entries(buf, 8, &header, base_offset)?;
        Ok(Self { header, entries })
    }

    pub fn parse_property_context_from_heap(
        heap: &HeapOnNode,
        buf: &[u8],
        base_offset: u64,
    ) -> PstdResult<Self> {
        Ok(HeapProperties::parse(heap, buf, base_offset)?.into_owned())
    }

    pub fn lookup(&self, key: &[u8]) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|entry| entry.key.as_slice() == key)
            .map(|entry| entry.value.as_slice())
    }
}

/// Single-heap PC leaves can refer directly to the verified block. Keep the
/// original non-PC key shape for the public evidence path and legacy inputs.
pub(super) struct HeapProperties<'a> {
    header: BthHeader,
    pub entries: Vec<HeapProperty<'a>>,
}

pub(super) struct HeapProperty<'a> {
    key: HeapKey<'a>,
    pub value: std::borrow::Cow<'a, [u8]>,
    pub unresolved_hnid: Option<u32>,
}

enum HeapKey<'a> {
    Tag(u32),
    Raw(&'a [u8]),
}

impl HeapProperty<'_> {
    pub(super) fn tag(&self) -> Option<u32> {
        match self.key {
            HeapKey::Tag(tag) => Some(tag),
            HeapKey::Raw(key) => Some(u32::from_le_bytes(key.get(..4)?.try_into().ok()?)),
        }
    }

    fn into_owned(self) -> BthEntry {
        BthEntry {
            key: match self.key {
                HeapKey::Tag(tag) => tag.to_le_bytes().to_vec(),
                HeapKey::Raw(key) => key.to_vec(),
            },
            value: self.value.into_owned(),
            unresolved_hnid: self.unresolved_hnid,
        }
    }
}

impl<'a> HeapProperties<'a> {
    pub(super) fn into_owned(self) -> BthMap {
        BthMap {
            header: self.header,
            entries: self
                .entries
                .into_iter()
                .map(HeapProperty::into_owned)
                .collect(),
        }
    }

    pub(super) fn parse(heap: &HeapOnNode, buf: &'a [u8], base_offset: u64) -> PstdResult<Self> {
        let bth_header = heap.allocation_by_hid(buf, heap.header.user_root, base_offset)?;
        if bth_header.len() < 8 {
            return Err(PstdError::pst_parse(
                Some(base_offset),
                "heap BTH header too short",
            ));
        }
        let bth_type = bth_header[0];
        if bth_type != BTH_HEADER_TYPE {
            return Err(PstdError::pst_parse(
                Some(base_offset),
                format!("unexpected heap BTH type 0x{bth_type:02x}"),
            ));
        }
        let key_size = bth_header[1];
        let value_size = bth_header[2];
        let index_levels = bth_header[3];
        if index_levels > MAX_BTH_INDEX_LEVELS {
            return Err(PstdError::pst_parse(
                Some(base_offset),
                format!("heap BTH index levels exceed limit: {index_levels}"),
            ));
        }
        let root_allocation =
            u32::from_le_bytes([bth_header[4], bth_header[5], bth_header[6], bth_header[7]]);

        let root = heap.allocation_by_hid(buf, root_allocation, base_offset)?;
        let entries = parse_heap_entries(
            heap,
            buf,
            root,
            key_size,
            value_size,
            index_levels,
            base_offset,
        )?;

        Ok(Self {
            header: BthHeader {
                key_size: 4,
                value_size,
                entry_count: entries.len() as u16,
                root_allocation,
            },
            entries,
        })
    }
}

fn parse_flat_entries(
    buf: &[u8],
    start: usize,
    header: &BthHeader,
    base_offset: u64,
) -> PstdResult<Vec<BthEntry>> {
    let entry_size = header.key_size as usize + header.value_size as usize;
    if entry_size == 0 {
        return Err(PstdError::pst_parse(
            Some(base_offset),
            "BTH entry size is zero",
        ));
    }

    let mut entries = Vec::new();
    let mut cursor = start;
    for _ in 0..header.entry_count {
        if cursor + entry_size > buf.len() {
            break;
        }
        let key = slice_at(buf, cursor, header.key_size as usize, base_offset)?.to_vec();
        let value = slice_at(
            buf,
            cursor + header.key_size as usize,
            header.value_size as usize,
            base_offset,
        )?
        .to_vec();
        entries.push(BthEntry {
            unresolved_hnid: None,
            key,
            value,
        });
        cursor += entry_size;
    }
    Ok(entries)
}

fn parse_heap_entries<'a>(
    heap: &HeapOnNode,
    heap_buf: &'a [u8],
    allocation: &'a [u8],
    key_size: u8,
    value_size: u8,
    index_levels: u8,
    base_offset: u64,
) -> PstdResult<Vec<HeapProperty<'a>>> {
    if index_levels == 0 {
        return parse_heap_leaf_entries(
            heap,
            heap_buf,
            allocation,
            key_size,
            value_size,
            base_offset,
        );
    }

    let entry_size = key_size as usize + 4;
    if entry_size == 0 {
        return Err(PstdError::pst_parse(
            Some(base_offset),
            "heap BTH index entry size is zero",
        ));
    }

    let entry_count = allocation.len() / entry_size;
    let mut entries = Vec::with_capacity(entry_count.min(MAX_BTH_ENTRIES));
    for idx in 0..entry_count.min(MAX_BTH_ENTRIES) {
        let cursor = idx * entry_size;
        let child_hid = u32::from_le_bytes([
            allocation[cursor + key_size as usize],
            allocation[cursor + key_size as usize + 1],
            allocation[cursor + key_size as usize + 2],
            allocation[cursor + key_size as usize + 3],
        ]);
        let child = heap.allocation_by_hid(heap_buf, child_hid, base_offset)?;
        let mut child_entries = parse_heap_entries(
            heap,
            heap_buf,
            child,
            key_size,
            value_size,
            index_levels - 1,
            base_offset,
        )?;
        entries.append(&mut child_entries);
        if entries.len() >= MAX_BTH_ENTRIES {
            entries.truncate(MAX_BTH_ENTRIES);
            break;
        }
    }
    Ok(entries)
}

fn parse_heap_leaf_entries<'a>(
    heap: &HeapOnNode,
    heap_buf: &'a [u8],
    allocation: &'a [u8],
    key_size: u8,
    value_size: u8,
    base_offset: u64,
) -> PstdResult<Vec<HeapProperty<'a>>> {
    let entry_size = key_size as usize + value_size as usize;
    if entry_size == 0 {
        return Err(PstdError::pst_parse(
            Some(base_offset),
            "heap BTH entry size is zero",
        ));
    }

    let entry_count = allocation.len() / entry_size;
    let mut entries = Vec::with_capacity(entry_count.min(MAX_BTH_ENTRIES));
    for idx in 0..entry_count.min(MAX_BTH_ENTRIES) {
        let cursor = idx * entry_size;
        let raw_key = slice_at(allocation, cursor, key_size as usize, base_offset)?;
        let raw_value = slice_at(
            allocation,
            cursor + key_size as usize,
            value_size as usize,
            base_offset,
        )?;
        entries.push(property_context_entry(
            heap,
            heap_buf,
            raw_key,
            raw_value,
            base_offset,
        ));
    }
    Ok(entries)
}

fn property_context_entry<'a>(
    heap: &HeapOnNode,
    buf: &'a [u8],
    raw_key: &'a [u8],
    raw_value: &'a [u8],
    base_offset: u64,
) -> HeapProperty<'a> {
    if raw_key.len() == 2 && raw_value.len() >= 6 {
        let prop_id = u16::from_le_bytes([raw_key[0], raw_key[1]]);
        let prop_type = u16::from_le_bytes([raw_value[0], raw_value[1]]);
        let value_hnid =
            u32::from_le_bytes([raw_value[2], raw_value[3], raw_value[4], raw_value[5]]);
        let tag = ((prop_id as u32) << 16) | prop_type as u32;
        let inline = matches!(prop_type, 0x0002 | 0x0003 | 0x0004 | 0x000a | 0x000b);
        let mut unresolved_hnid = None;
        let value = if prop_type == PTYP_OBJECT || inline {
            &raw_value[2..6]
        } else if value_hnid == 0 {
            &[][..]
        } else if let Some(bytes) = heap.try_allocation_by_hnid(buf, value_hnid, base_offset) {
            bytes
        } else {
            unresolved_hnid = Some(value_hnid);
            &raw_value[2..6]
        };
        return HeapProperty {
            unresolved_hnid,
            key: HeapKey::Tag(tag),
            value: std::borrow::Cow::Borrowed(value),
        };
    }

    HeapProperty {
        unresolved_hnid: None,
        key: HeapKey::Raw(raw_key),
        value: std::borrow::Cow::Borrowed(raw_value),
    }
}

#[cfg(test)]
mod tests {
    use super::{property_context_entry, BthMap};
    use crate::pst::heap::{HeapAllocation, HeapHeader, HeapOnNode};
    use crate::pst::mapi::{PR_ATTACH_DATA_OBJ, PR_SUBJECT};

    #[test]
    fn projected_heap_preserves_last_tag_shape_errors_and_raw_headers() {
        use super::{HeapKey, HeapProperties, HeapProperty};
        use crate::pst::mapi::{PR_BODY, PR_MESSAGE_FLAGS, PR_TRANSPORT_MESSAGE_HEADERS};
        use crate::pst::property_context::{MessageProperties, PropertyContext};
        let make = || {
            let entry = |tag, bytes: &'static [u8], unresolved_hnid| HeapProperty {
                key: HeapKey::Tag(tag),
                value: std::borrow::Cow::Borrowed(bytes),
                unresolved_hnid,
            };
            HeapProperties {
                header: super::BthHeader {
                    key_size: 4,
                    value_size: 6,
                    entry_count: 9,
                    root_allocation: 0,
                },
                entries: vec![
                    entry(PR_SUBJECT, b"a\0", None),
                    entry(PR_SUBJECT.swap_bytes(), b"b\0", None),
                    entry(PR_BODY, b"x\0", None),
                    entry(PR_BODY, &[0x3f, 0, 0, 0], Some(0x3f)),
                    entry(PR_TRANSPORT_MESSAGE_HEADERS, b"H\0", None),
                    entry(PR_MESSAGE_FLAGS, &[1], None),
                    entry(0x7654_001f, b"p", None),
                    entry(0xdead_beef, b"s", None),
                    entry(0xffff_fffe, b"overwritten", None),
                ],
            }
        };
        let full = MessageProperties::full(
            PropertyContext::from_owned_bth(make().into_owned(), None).unwrap(),
            "heap_bth".into(),
        );
        let lean = MessageProperties::project(make(), None, "heap_bth".into());
        assert_eq!(lean.parsed_property_count, full.parsed_property_count);
        assert_eq!(lean.unknown_property_count, full.unknown_property_count);
        assert_eq!(lean.selected_property_count, full.selected_property_count);
        assert_eq!(lean.decode_error_count, full.decode_error_count);
        assert_eq!(lean.metadata_only_status(), full.metadata_only_status());
        assert_eq!(
            lean.context.string_value(PR_SUBJECT),
            full.context.string_value(PR_SUBJECT)
        );
        assert_eq!(
            lean.context
                .value(PR_TRANSPORT_MESSAGE_HEADERS)
                .unwrap()
                .raw,
            b"H\0"
        );
        assert!(lean.context.value(PR_BODY).unwrap().decoded.is_none());
        assert_eq!(
            lean.context.value(PR_BODY).unwrap().status,
            "property_value_reference_unresolved"
        );
    }

    #[test]
    fn attachment_projection_moves_binary_and_preserves_embedded_family_evidence() {
        use super::{HeapKey, HeapProperties, HeapProperty};
        use crate::pst::mapi::{MapiValue, PR_ATTACH_DATA_BIN, PR_ATTACH_METHOD};
        use crate::pst::property_context::attachment_properties;
        for (method, archive) in [(1i32, false), (1, true), (5, false)] {
            let bytes = vec![0xab; 1024];
            let allocation = bytes.as_ptr();
            let heap = HeapProperties {
                header: super::BthHeader {
                    key_size: 4,
                    value_size: 6,
                    entry_count: 2,
                    root_allocation: 0,
                },
                entries: vec![
                    HeapProperty {
                        key: HeapKey::Tag(PR_ATTACH_METHOD),
                        value: std::borrow::Cow::Owned(method.to_le_bytes().to_vec()),
                        unresolved_hnid: None,
                    },
                    HeapProperty {
                        key: HeapKey::Tag(PR_ATTACH_DATA_BIN),
                        value: std::borrow::Cow::Owned(bytes),
                        unresolved_hnid: None,
                    },
                ],
            };
            let context = attachment_properties(heap, None, archive).unwrap();
            let value = context.value(PR_ATTACH_DATA_BIN).unwrap();
            let Some(MapiValue::Binary(decoded)) = &value.decoded else {
                panic!("binary value missing")
            };
            if archive || method == 5 {
                assert_eq!(&value.raw, decoded);
                assert!(!value.name.is_empty());
            } else {
                assert!(value.raw.is_empty());
                assert!(value.name.is_empty());
                assert_eq!(decoded.as_ptr(), allocation);
            }
        }
    }

    #[test]
    fn parses_legacy_flat_bth_entries() {
        let mut body = Vec::new();
        body.push(4);
        body.push(4);
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&PR_SUBJECT.to_le_bytes());
        body.extend_from_slice(&123u32.to_le_bytes());

        let bth = BthMap::parse(&body, 0).unwrap();
        assert_eq!(bth.header.key_size, 4);
        assert_eq!(bth.header.value_size, 4);
        assert_eq!(bth.entries.len(), 1);
        assert_eq!(bth.entries[0].key, PR_SUBJECT.to_le_bytes());
        assert_eq!(bth.entries[0].value, 123u32.to_le_bytes());
    }

    #[test]
    fn parses_heap_property_context_entries() {
        let heap_bytes = property_context_heap();
        let heap = HeapOnNode::parse(&heap_bytes, 0).unwrap();
        let bth = BthMap::parse_property_context_from_heap(&heap, &heap_bytes, 0).unwrap();

        assert_eq!(bth.entries.len(), 1);
        assert_eq!(bth.entries[0].key, PR_SUBJECT.to_le_bytes());
        assert_eq!(bth.entries[0].value, utf16le("Heap subject"));
    }

    #[test]
    fn parses_indexed_heap_property_context_entries() {
        let heap_bytes = indexed_property_context_heap();
        let heap = HeapOnNode::parse(&heap_bytes, 0).unwrap();
        let bth = BthMap::parse_property_context_from_heap(&heap, &heap_bytes, 0).unwrap();

        assert_eq!(bth.entries.len(), 1);
        assert_eq!(bth.entries[0].key, PR_SUBJECT.to_le_bytes());
        assert_eq!(bth.entries[0].value, utf16le("Indexed heap subject"));
    }

    #[test]
    fn preserves_object_nid_even_when_it_aliases_a_heap_allocation() {
        let heap = HeapOnNode {
            header: HeapHeader {
                page_map_offset: 0,
                signature: 0xec,
                client_signature: 0xbc,
                user_root: 0,
                allocation_count: 52,
                free_allocation_count: 0,
            },
            allocations: vec![HeapAllocation {
                id: 52,
                offset: 0,
                size: 7,
            }],
        };
        let mut raw_value = 0x000du16.to_le_bytes().to_vec();
        raw_value.extend_from_slice(&0x684u32.to_le_bytes());

        let entry =
            property_context_entry(&heap, b"aliased", &0x3701u16.to_le_bytes(), &raw_value, 0)
                .into_owned();

        assert_eq!(entry.key, PR_ATTACH_DATA_OBJ.to_le_bytes());
        assert_eq!(entry.value, 0x684u32.to_le_bytes());
    }

    #[test]
    fn distinguishes_empty_unresolved_and_inline_values_from_heap_ids() {
        let bytes = property_context_heap();
        let heap = HeapOnNode::parse(&bytes, 0).unwrap();
        let entry = |ty: u16, hnid: u32| {
            let mut raw = ty.to_le_bytes().to_vec();
            raw.extend(hnid.to_le_bytes());
            property_context_entry(&heap, &bytes, &0x1000u16.to_le_bytes(), &raw, 0).into_owned()
        };
        for ty in [0x001e, 0x001f, 0x0102] {
            let empty = entry(ty, 0);
            assert!(empty.value.is_empty());
            assert_eq!(empty.unresolved_hnid, None);
            let missing = entry(ty, 0x31f);
            assert_eq!(missing.unresolved_hnid, Some(0x31f));
        }
        // An integer that happens to equal a valid HID remains inline.
        let integer = entry(0x0003, 0x60);
        assert_eq!(integer.value, 0x60u32.to_le_bytes());
        assert_eq!(integer.unresolved_hnid, None);
    }

    fn property_context_heap() -> Vec<u8> {
        let subject = utf16le("Heap subject");
        let subject_end = 32u16 + subject.len() as u16;
        let mut buf = vec![0; 160];
        buf[0..2].copy_from_slice(&144u16.to_le_bytes());
        buf[2] = 0xec;
        buf[3] = 0xbc;
        buf[4..8].copy_from_slice(&0x20u32.to_le_bytes());

        buf[16] = 0xb5;
        buf[17] = 2;
        buf[18] = 6;
        buf[19] = 0;
        buf[20..24].copy_from_slice(&0x40u32.to_le_bytes());

        buf[24..26].copy_from_slice(&0x0037u16.to_le_bytes());
        buf[26..28].copy_from_slice(&0x001fu16.to_le_bytes());
        buf[28..32].copy_from_slice(&0x60u32.to_le_bytes());

        buf[32..subject_end as usize].copy_from_slice(&subject);

        buf[144..146].copy_from_slice(&3u16.to_le_bytes());
        buf[146..148].copy_from_slice(&0u16.to_le_bytes());
        buf[148..150].copy_from_slice(&16u16.to_le_bytes());
        buf[150..152].copy_from_slice(&24u16.to_le_bytes());
        buf[152..154].copy_from_slice(&32u16.to_le_bytes());
        buf[154..156].copy_from_slice(&subject_end.to_le_bytes());
        buf
    }

    fn indexed_property_context_heap() -> Vec<u8> {
        let subject = utf16le("Indexed heap subject");
        let subject_start = 40u16;
        let subject_end = subject_start + subject.len() as u16;
        let page_map_offset = 176u16;
        let mut buf = vec![0; 192];
        buf[0..2].copy_from_slice(&page_map_offset.to_le_bytes());
        buf[2] = 0xec;
        buf[3] = 0xbc;
        buf[4..8].copy_from_slice(&0x20u32.to_le_bytes());

        buf[16] = 0xb5;
        buf[17] = 2;
        buf[18] = 6;
        buf[19] = 1;
        buf[20..24].copy_from_slice(&0x40u32.to_le_bytes());

        buf[24..26].copy_from_slice(&0x0037u16.to_le_bytes());
        buf[26..30].copy_from_slice(&0x60u32.to_le_bytes());

        buf[32..34].copy_from_slice(&0x0037u16.to_le_bytes());
        buf[34..36].copy_from_slice(&0x001fu16.to_le_bytes());
        buf[36..40].copy_from_slice(&0x80u32.to_le_bytes());

        buf[subject_start as usize..subject_end as usize].copy_from_slice(&subject);

        buf[176..178].copy_from_slice(&4u16.to_le_bytes());
        buf[178..180].copy_from_slice(&0u16.to_le_bytes());
        buf[180..182].copy_from_slice(&16u16.to_le_bytes());
        buf[182..184].copy_from_slice(&24u16.to_le_bytes());
        buf[184..186].copy_from_slice(&32u16.to_le_bytes());
        buf[186..188].copy_from_slice(&40u16.to_le_bytes());
        buf[188..190].copy_from_slice(&subject_end.to_le_bytes());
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
}
