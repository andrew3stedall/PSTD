//! The PST Name-to-ID Map ([MS-PST] 2.4.7).
//!
//! Named properties use PST-local property IDs from `0x8000` up. The same
//! semantic property, such as `PidLidAppointmentStartWhole`, can have a
//! different local ID in every PST, so local IDs must be translated through
//! the map in node `NID_NAME_TO_ID_MAP` (`0x61`) and never hardcoded.
//!
//! The map is a property context with three binary streams:
//! - `PidTagNameidStreamGuid` (`0x0002_0102`): 16-byte property-set GUIDs;
//! - `PidTagNameidStreamEntry` (`0x0003_0102`): 8-byte `NAMEID` records;
//! - `PidTagNameidStreamString` (`0x0004_0102`): length-prefixed UTF-16LE names.
//!
//! Decoding does not depend on [`known_named_property`]: a custom property set
//! or name keeps its full identity even when PSTD has no name for it.

use std::collections::{HashMap, HashSet};

use crate::pst::bbt::BbtIndex;
use crate::pst::limits::ParserLimits;
use crate::pst::mapi_types::guid_string;
use crate::pst::nbt::NbtIndex;
use crate::pst::primitives::NodeId;
use crate::pst::property_context::{PropertyContext, UNRESOLVED_REFERENCE_STATUS};
use crate::pst::reader::PstByteReader;

pub const NID_NAME_TO_ID_MAP: u64 = 0x61;
const PID_TAG_NAMEID_STREAM_GUID: u32 = 0x0002_0102;
const PID_TAG_NAMEID_STREAM_ENTRY: u32 = 0x0003_0102;
const PID_TAG_NAMEID_STREAM_STRING: u32 = 0x0004_0102;
const PTYP_BINARY: u32 = 0x0102;
const PID_TAG_NAMEID_BUCKET_COUNT: u32 = 0x0001_0003;
const HEAP_CLIENT_PROPERTY_CONTEXT: u8 = 0xbc;
const BTH_HEADER_TYPE: u8 = 0xb5;

const FIRST_NAMED_PROPERTY_ID: u32 = 0x8000;
/// Local IDs run from 0x8000 to 0xfffe, so no map holds more entries.
const MAX_ENTRIES: usize = 0x7fff;
/// wGuid values 3 to 0x7fff index the GUID stream.
const MAX_STREAM_GUIDS: usize = 0x7fff - 3 + 1;

pub const PS_MAPI: &str = "00020328-0000-0000-c000-000000000046";
pub const PS_PUBLIC_STRINGS: &str = "00020329-0000-0000-c000-000000000046";
pub const PSETID_APPOINTMENT: &str = "00062002-0000-0000-c000-000000000046";
pub const PSETID_TASK: &str = "00062003-0000-0000-c000-000000000046";
pub const PSETID_ADDRESS: &str = "00062004-0000-0000-c000-000000000046";
pub const PSETID_COMMON: &str = "00062008-0000-0000-c000-000000000046";
pub const PSETID_LOG: &str = "0006200a-0000-0000-c000-000000000046";
pub const PSETID_NOTE: &str = "0006200e-0000-0000-c000-000000000046";
pub const PSETID_MEETING: &str = "6ed8da90-450b-101b-98da-00aa003f1305";
pub const PS_INTERNET_HEADERS: &str = "00020386-0000-0000-c000-000000000046";

/// A named property's stable identity: a property set plus a numeric LID or a
/// string name. This, not the local ID, is what is equal across PSTs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedKind {
    Lid(u32),
    /// Compared exactly, in the spelling the PST stores. MS-OXPROPS treats
    /// `PS_INTERNET_HEADERS` names as case-insensitive, so a reverse lookup
    /// of such a name must match case-insensitively against stored names.
    Name(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct NamedPropertyKey {
    /// Registry-form GUID of the property set. `None` only for a string
    /// name stored without a GUID, which [MS-PST] 2.4.7.1 permits.
    pub property_set: Option<String>,
    pub kind: NamedKind,
}

impl NamedPropertyKey {
    pub fn lid(property_set: &str, lid: u32) -> Self {
        Self {
            property_set: Some(property_set.to_ascii_lowercase()),
            kind: NamedKind::Lid(lid),
        }
    }

    pub fn name(property_set: &str, name: &str) -> Self {
        Self {
            property_set: Some(property_set.to_ascii_lowercase()),
            kind: NamedKind::Name(name.to_string()),
        }
    }
}

/// How one local named-property ID resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedResolution<'a> {
    Resolved(&'a NamedPropertyKey),
    /// The map was read, but no entry names this local ID.
    Unresolved,
    /// Two or more entries claim this local ID; none is trusted.
    Ambiguous,
    /// The PST has no Name-to-ID map node.
    MapAbsent,
    /// The map node exists but could not be read; see the map status.
    MapMalformed,
}

impl NamedResolution<'_> {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Resolved(_) => "resolved",
            Self::Unresolved => "unresolved_local_id",
            Self::Ambiguous => "ambiguous_local_id",
            Self::MapAbsent => "mapping_absent",
            Self::MapMalformed => "mapping_malformed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapState {
    Loaded,
    Absent,
    Malformed,
}

/// The per-PST translation between local IDs and stable identities.
#[derive(Debug, Clone)]
pub struct NameToIdMap {
    state: MapState,
    by_local: HashMap<u16, NamedPropertyKey>,
    ambiguous_local: Vec<u16>,
    by_key: HashMap<NamedPropertyKey, u16>,
    /// Bounded, payload-free description of how the map was read.
    pub status: String,
    pub entry_count: usize,
    pub skipped_entry_count: usize,
}

impl Default for NameToIdMap {
    fn default() -> Self {
        Self::absent()
    }
}

impl NameToIdMap {
    pub fn absent() -> Self {
        Self::empty(MapState::Absent, "name_to_id_map_absent".to_string())
    }

    /// Whether the PST's own map was read. An absent or malformed map
    /// translates nothing, which is not evidence that a property is absent.
    pub fn is_loaded(&self) -> bool {
        self.state == MapState::Loaded
    }

    fn malformed(reason: &str) -> Self {
        Self::empty(
            MapState::Malformed,
            format!("name_to_id_map_malformed; reason={reason}"),
        )
    }

    fn empty(state: MapState, status: String) -> Self {
        Self {
            state,
            by_local: HashMap::new(),
            ambiguous_local: Vec::new(),
            by_key: HashMap::new(),
            status,
            entry_count: 0,
            skipped_entry_count: 0,
        }
    }

    /// Read the map node from a PST. A missing node is not an error.
    pub fn load(
        reader: &PstByteReader,
        bbt: &BbtIndex,
        nbt: &NbtIndex,
        limits: ParserLimits,
    ) -> Self {
        let Some(entry) = nbt.lookup(NodeId(NID_NAME_TO_ID_MAP)) else {
            return Self::absent();
        };
        // Two map nodes would leave the choice of map to NBT order.
        if nbt
            .entries
            .iter()
            .filter(|candidate| candidate.node_id.0 == NID_NAME_TO_ID_MAP)
            .count()
            > 1
        {
            return Self::malformed("duplicate_map_nodes");
        }
        match crate::pst::node_payload::load_node_property_context(reader, bbt, entry, limits) {
            // A repeated or unreadable key would let one declaration of a
            // stream silently replace another.
            Ok(loaded)
                if loaded.property_report.bth_entry_count
                    != loaded.property_report.parsed_property_count =>
            {
                Self::malformed("property_context_keys_not_unique")
            }
            // Only a heap read at the block start, or through its data tree,
            // is trusted. An unreadable data tree yields an empty context that
            // must not look like an empty map, and a heap found by probing
            // later offsets is not structural evidence.
            Ok(loaded) => {
                match loaded
                    .report
                    .status
                    .split_once("traversal=")
                    .map(|(_, t)| t)
                {
                    // The data-tree reader already requires the PC heap
                    // signature and the 2-byte key, 6-byte value layout.
                    Some(t) if t.starts_with("heap_bth_property_context_data_tree") => {}
                    Some("heap_bth_property_context")
                        if is_property_context_heap(&loaded.payload.bytes) => {}
                    _ => return Self::malformed("property_context_traversal_unstructured"),
                }
                // The parsed context, without the synthetic traversal row.
                Self::from_property_context(&loaded.property_report.context)
            }
            Err(_) => Self::malformed("property_context_unreadable"),
        }
    }

    /// Build the map from the map node's property context. A map holding only
    /// its bucket count is a valid empty map; a stream that is declared but
    /// cannot be read makes the map malformed rather than empty.
    pub fn from_property_context(context: &PropertyContext) -> Self {
        // A PC key is the 16-bit property ID; the type lives in the record.
        // Two records for one ID, or a stream ID with another type, cannot
        // be trusted to say which declaration is the stream.
        let ids: HashSet<u32> = context.values.keys().map(|tag| tag >> 16).collect();
        if ids.len() != context.values.len() {
            return Self::malformed("property_ids_not_unique");
        }
        if context
            .values
            .keys()
            .any(|tag| matches!(tag >> 16, 0x0002..=0x0004) && tag & 0xffff != PTYP_BINARY)
        {
            return Self::malformed("stream_type");
        }
        // [MS-PST] 2.4.7: every map holds its bucket count, so a context
        // without one is not a map, even an empty one.
        // The bucket count indexes the map's hash buckets, so zero is invalid.
        match context
            .value(PID_TAG_NAMEID_BUCKET_COUNT)
            .and_then(|value| <[u8; 4]>::try_from(value.raw.as_slice()).ok())
        {
            None => return Self::malformed("bucket_count_missing"),
            Some(count) if u32::from_le_bytes(count) == 0 => {
                return Self::malformed("bucket_count_zero")
            }
            Some(_) => {}
        }
        let tags = [
            PID_TAG_NAMEID_STREAM_GUID,
            PID_TAG_NAMEID_STREAM_ENTRY,
            PID_TAG_NAMEID_STREAM_STRING,
        ];
        if tags.iter().any(|tag| {
            context
                .value(*tag)
                .is_some_and(|value| value.status == UNRESOLVED_REFERENCE_STATUS)
        }) {
            return Self::malformed("stream_reference_unresolved");
        }
        let stream = |tag| context.value(tag).map(|value| value.raw.as_slice());
        let entries = stream(PID_TAG_NAMEID_STREAM_ENTRY);
        if entries.is_none()
            && (stream(PID_TAG_NAMEID_STREAM_GUID).is_some()
                || stream(PID_TAG_NAMEID_STREAM_STRING).is_some())
        {
            return Self::malformed("entry_stream_missing");
        }
        Self::from_streams(
            stream(PID_TAG_NAMEID_STREAM_GUID).unwrap_or_default(),
            entries.unwrap_or_default(),
            stream(PID_TAG_NAMEID_STREAM_STRING).unwrap_or_default(),
        )
    }

    /// Parse the three streams. A stream whose length is not a whole number
    /// of records makes the map malformed. A bad entry is skipped and counted;
    /// if its local ID can still be read, that ID becomes ambiguous, because
    /// the map disagrees with itself about it.
    pub fn from_streams(guids: &[u8], entries: &[u8], strings: &[u8]) -> Self {
        if !guids.len().is_multiple_of(16) {
            return Self::malformed("guid_stream_length");
        }
        if !entries.len().is_multiple_of(8) {
            return Self::malformed("entry_stream_length");
        }
        if entries.len() / 8 > MAX_ENTRIES {
            return Self::malformed("entry_stream_too_large");
        }
        // A 15-bit wGuid addresses at most this many stream GUIDs; the rest
        // are unreachable and never decoded.
        let guid_list: Vec<String> = guids
            .as_chunks::<16>()
            .0
            .iter()
            .take(MAX_STREAM_GUIDS)
            .map(|chunk| guid_string(*chunk))
            .collect();
        let records = entries.as_chunks::<8>().0;
        let requested = records
            .iter()
            .filter(|record| record[4] & 1 == 1)
            .map(|record| u32::from_le_bytes(record[0..4].try_into().expect("4 bytes")) as usize)
            .collect();
        let names = StringStream::new(strings, requested);
        // `None` marks a claim by an entry that could not be read.
        let mut claims: HashMap<u16, Vec<Option<NamedPropertyKey>>> = HashMap::new();
        let mut skipped = 0usize;
        let mut count = 0usize;
        for record in records {
            count += 1;
            let property_id = u32::from_le_bytes(record[0..4].try_into().expect("4 bytes"));
            let flags = u16::from_le_bytes([record[4], record[5]]);
            let prop_index = u16::from_le_bytes([record[6], record[7]]);
            let is_string = flags & 1 == 1;
            let guid_index = flags >> 1;
            let Some(local) = u16::try_from(FIRST_NAMED_PROPERTY_ID + u32::from(prop_index))
                .ok()
                .filter(|local| *local != 0xffff)
            else {
                skipped += 1;
                continue;
            };
            let property_set = match guid_index {
                // [MS-PST] 2.4.7.1: a string name may carry no GUID.
                0 if is_string => Some(None),
                1 => Some(Some(PS_MAPI.to_string())),
                2 => Some(Some(PS_PUBLIC_STRINGS.to_string())),
                index if index >= 3 => guid_list.get(usize::from(index - 3)).cloned().map(Some),
                _ => None,
            };
            let kind = if is_string {
                names.name_at(property_id as usize).map(NamedKind::Name)
            } else {
                Some(NamedKind::Lid(property_id))
            };
            let claim = match (property_set, kind) {
                (Some(property_set), Some(kind)) => Some(NamedPropertyKey { property_set, kind }),
                _ => {
                    skipped += 1;
                    None
                }
            };
            claims.entry(local).or_default().push(claim);
        }

        let mut by_local = HashMap::with_capacity(claims.len());
        let mut ambiguous_local = Vec::new();
        let mut key_claims: HashMap<NamedPropertyKey, Vec<u16>> = HashMap::new();
        for (local, mut keys) in claims {
            keys.sort();
            keys.dedup();
            for key in keys.iter().flatten() {
                key_claims.entry(key.clone()).or_default().push(local);
            }
            match keys.as_slice() {
                [Some(key)] => {
                    by_local.insert(local, key.clone());
                }
                _ => ambiguous_local.push(local),
            }
        }
        ambiguous_local.sort_unstable();
        // An identity has a reverse mapping only if exactly one local ID
        // claims it and that local ID is itself unambiguous. Every local ID
        // that resolves unambiguously still resolves forwards.
        let by_key = key_claims
            .into_iter()
            .filter_map(|(key, locals)| match locals.as_slice() {
                [local] if by_local.contains_key(local) => Some((key, *local)),
                _ => None,
            })
            .collect();
        let status = format!(
            "name_to_id_map_loaded; entries={count}; resolved_local_ids={}; ambiguous_local_ids={}; skipped_entries={skipped}; property_sets={}",
            by_local.len(),
            ambiguous_local.len(),
            guid_list.len()
        );
        Self {
            state: MapState::Loaded,
            by_local,
            ambiguous_local,
            by_key,
            status,
            entry_count: count,
            skipped_entry_count: skipped,
        }
    }

    /// Resolve the property ID part (high 16 bits) of a tag.
    pub fn resolve(&self, property_id: u16) -> NamedResolution<'_> {
        match self.state {
            MapState::Absent => return NamedResolution::MapAbsent,
            MapState::Malformed => return NamedResolution::MapMalformed,
            MapState::Loaded => {}
        }
        if let Some(key) = self.by_local.get(&property_id) {
            NamedResolution::Resolved(key)
        } else if self.ambiguous_local.binary_search(&property_id).is_ok() {
            NamedResolution::Ambiguous
        } else {
            NamedResolution::Unresolved
        }
    }

    /// The local property ID this PST uses for a stable identity, if unique.
    /// Projections combine it with the expected datatype to form a tag.
    pub fn local_id(&self, key: &NamedPropertyKey) -> Option<u16> {
        self.by_key.get(key).copied()
    }

    /// The full local tag for a named property with the given datatype code.
    pub fn local_tag(&self, key: &NamedPropertyKey, type_code: u16) -> Option<u32> {
        self.local_id(key)
            .map(|id| (u32::from(id) << 16) | u32::from(type_code))
    }

    pub fn is_named_property_id(property_id: u16) -> bool {
        u32::from(property_id) >= FIRST_NAMED_PROPERTY_ID
    }
}

/// A single-block heap at the block start whose client is a property context
/// and whose BTH has the PC layout: 2-byte keys, 6-byte values ([MS-PST]
/// 2.3.3), with every BTH node a whole number of records. A generic BTH must
/// not be read as the map, and the shared reader would drop a partial record.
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

/// The longest name, in UTF-16 bytes, that a NAMEID may carry. MS-OXPROPS
/// names are far shorter; the cap bounds the memory one string stream can
/// cost when thousands of entries refer to the same long record.
const MAX_NAME_BYTES: usize = 1024;

/// The string stream ([MS-PST] 2.4.7.4): records of a 4-byte byte length then
/// UTF-16LE text, each padded to a 4-byte boundary. A name is read only at the
/// start of a record, so an offset into the middle of another record cannot
/// produce a plausible-looking name.
struct StringStream<'a> {
    bytes: &'a [u8],
    starts: HashSet<usize>,
}

impl<'a> StringStream<'a> {
    /// Walk the records, keeping only the starts some entry asks for, so the
    /// index is bounded by the entry count rather than the stream size.
    fn new(bytes: &'a [u8], mut requested: HashSet<usize>) -> Self {
        let last = requested.iter().copied().max();
        let mut starts = HashSet::with_capacity(requested.len());
        let mut offset = 0usize;
        while let Some(len) = last
            .filter(|last| offset <= *last)
            .and_then(|_| bytes.get(offset..offset.saturating_add(4)))
            .and_then(|b| b.try_into().ok())
            .map(|b| u32::from_le_bytes(b) as usize)
        {
            let Some(end) = (offset + 4)
                .checked_add(len)
                .filter(|end| *end <= bytes.len())
            else {
                break;
            };
            if requested.remove(&offset) {
                starts.insert(offset);
            }
            offset = end.next_multiple_of(4);
        }
        Self { bytes, starts }
    }

    fn name_at(&self, offset: usize) -> Option<String> {
        if !self.starts.contains(&offset) {
            return None;
        }
        string_at(self.bytes, offset)
    }
}

/// A string-stream record at `offset`: a 4-byte byte length, then UTF-16LE.
fn string_at(strings: &[u8], offset: usize) -> Option<String> {
    let len = u32::from_le_bytes(
        strings
            .get(offset..offset.checked_add(4)?)?
            .try_into()
            .ok()?,
    ) as usize;
    if !len.is_multiple_of(2) || len > MAX_NAME_BYTES {
        return None;
    }
    let start = offset + 4;
    let bytes = strings.get(start..start.checked_add(len)?)?;
    String::from_utf16(
        &bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect::<Vec<_>>(),
    )
    .ok()
}

/// Canonical [MS-OXPROPS] names for well-known named properties. This table
/// only labels identities; resolution and decoding never depend on it.
const KNOWN_LIDS: &[(&str, u32, &str)] = &[
    (PSETID_APPOINTMENT, 0x8201, "PidLidAppointmentSequence"),
    (PSETID_APPOINTMENT, 0x8205, "PidLidBusyStatus"),
    (PSETID_APPOINTMENT, 0x8208, "PidLidLocation"),
    (PSETID_APPOINTMENT, 0x820d, "PidLidAppointmentStartWhole"),
    (PSETID_APPOINTMENT, 0x820e, "PidLidAppointmentEndWhole"),
    (PSETID_APPOINTMENT, 0x8213, "PidLidAppointmentDuration"),
    (PSETID_APPOINTMENT, 0x8214, "PidLidAppointmentColor"),
    (PSETID_APPOINTMENT, 0x8215, "PidLidAppointmentSubType"),
    (PSETID_APPOINTMENT, 0x8216, "PidLidAppointmentRecur"),
    (PSETID_APPOINTMENT, 0x8217, "PidLidAppointmentStateFlags"),
    (PSETID_APPOINTMENT, 0x8218, "PidLidResponseStatus"),
    (PSETID_APPOINTMENT, 0x8223, "PidLidRecurring"),
    (PSETID_APPOINTMENT, 0x8228, "PidLidExceptionReplaceTime"),
    (PSETID_APPOINTMENT, 0x8229, "PidLidFInvited"),
    (PSETID_APPOINTMENT, 0x8232, "PidLidRecurrencePattern"),
    (PSETID_APPOINTMENT, 0x8233, "PidLidTimeZoneStruct"),
    (PSETID_APPOINTMENT, 0x8234, "PidLidTimeZoneDescription"),
    (PSETID_APPOINTMENT, 0x8235, "PidLidClipStart"),
    (PSETID_APPOINTMENT, 0x8236, "PidLidClipEnd"),
    (PSETID_APPOINTMENT, 0x8238, "PidLidAllAttendeesString"),
    (PSETID_APPOINTMENT, 0x823b, "PidLidToAttendeesString"),
    (PSETID_APPOINTMENT, 0x823c, "PidLidCcAttendeesString"),
    (
        PSETID_APPOINTMENT,
        0x825e,
        "PidLidAppointmentTimeZoneDefinitionStartDisplay",
    ),
    (
        PSETID_APPOINTMENT,
        0x825f,
        "PidLidAppointmentTimeZoneDefinitionEndDisplay",
    ),
    (
        PSETID_APPOINTMENT,
        0x8260,
        "PidLidAppointmentTimeZoneDefinitionRecur",
    ),
    (PSETID_COMMON, 0x8501, "PidLidReminderDelta"),
    (PSETID_COMMON, 0x8502, "PidLidReminderTime"),
    (PSETID_COMMON, 0x8503, "PidLidReminderSet"),
    (PSETID_COMMON, 0x8506, "PidLidPrivate"),
    (PSETID_COMMON, 0x8510, "PidLidSideEffects"),
    (PSETID_COMMON, 0x8516, "PidLidCommonStart"),
    (PSETID_COMMON, 0x8517, "PidLidCommonEnd"),
    (PSETID_COMMON, 0x851c, "PidLidReminderOverride"),
    (PSETID_COMMON, 0x8530, "PidLidFlagRequest"),
    (PSETID_COMMON, 0x8539, "PidLidCompanies"),
    (PSETID_COMMON, 0x853a, "PidLidContacts"),
    (PSETID_COMMON, 0x8552, "PidLidCurrentVersion"),
    (PSETID_COMMON, 0x8554, "PidLidCurrentVersionName"),
    (PSETID_COMMON, 0x8560, "PidLidReminderSignalTime"),
    (PSETID_COMMON, 0x8580, "PidLidInternetAccountName"),
    (PSETID_COMMON, 0x8581, "PidLidInternetAccountStamp"),
    (PSETID_TASK, 0x8101, "PidLidTaskStatus"),
    (PSETID_TASK, 0x8102, "PidLidPercentComplete"),
    (PSETID_TASK, 0x8103, "PidLidTeamTask"),
    (PSETID_TASK, 0x8104, "PidLidTaskStartDate"),
    (PSETID_TASK, 0x8105, "PidLidTaskDueDate"),
    (PSETID_TASK, 0x810f, "PidLidTaskDateCompleted"),
    (PSETID_TASK, 0x8110, "PidLidTaskActualEffort"),
    (PSETID_TASK, 0x8111, "PidLidTaskEstimatedEffort"),
    (PSETID_TASK, 0x8113, "PidLidTaskState"),
    (PSETID_TASK, 0x8116, "PidLidTaskRecurrence"),
    (PSETID_TASK, 0x811c, "PidLidTaskComplete"),
    (PSETID_TASK, 0x811f, "PidLidTaskOwner"),
    (PSETID_TASK, 0x8121, "PidLidTaskAssigner"),
    (PSETID_TASK, 0x8126, "PidLidTaskFRecurring"),
    (PSETID_TASK, 0x8129, "PidLidTaskOwnership"),
    (PSETID_TASK, 0x812a, "PidLidTaskAcceptanceState"),
    (PSETID_ADDRESS, 0x8005, "PidLidFileUnder"),
    (PSETID_ADDRESS, 0x8006, "PidLidFileUnderId"),
    (PSETID_ADDRESS, 0x8015, "PidLidHasPicture"),
    (PSETID_ADDRESS, 0x801a, "PidLidHomeAddress"),
    (PSETID_ADDRESS, 0x801b, "PidLidWorkAddress"),
    (PSETID_ADDRESS, 0x801c, "PidLidOtherAddress"),
    (PSETID_ADDRESS, 0x8022, "PidLidPostalAddressId"),
    (PSETID_ADDRESS, 0x802b, "PidLidHtml"),
    (PSETID_ADDRESS, 0x8045, "PidLidWorkAddressStreet"),
    (PSETID_ADDRESS, 0x8046, "PidLidWorkAddressCity"),
    (PSETID_ADDRESS, 0x8047, "PidLidWorkAddressState"),
    (PSETID_ADDRESS, 0x8048, "PidLidWorkAddressPostalCode"),
    (PSETID_ADDRESS, 0x8049, "PidLidWorkAddressCountry"),
    (PSETID_ADDRESS, 0x804c, "PidLidDistributionListChecksum"),
    (PSETID_ADDRESS, 0x8053, "PidLidDistributionListName"),
    (
        PSETID_ADDRESS,
        0x8054,
        "PidLidDistributionListOneOffMembers",
    ),
    (PSETID_ADDRESS, 0x8055, "PidLidDistributionListMembers"),
    (PSETID_ADDRESS, 0x8062, "PidLidInstantMessagingAddress"),
    (PSETID_ADDRESS, 0x8064, "PidLidDistributionListStream"),
    (PSETID_ADDRESS, 0x8080, "PidLidEmail1DisplayName"),
    (PSETID_ADDRESS, 0x8082, "PidLidEmail1AddressType"),
    (PSETID_ADDRESS, 0x8083, "PidLidEmail1EmailAddress"),
    (PSETID_ADDRESS, 0x8084, "PidLidEmail1OriginalDisplayName"),
    (PSETID_ADDRESS, 0x8085, "PidLidEmail1OriginalEntryId"),
    (PSETID_ADDRESS, 0x8090, "PidLidEmail2DisplayName"),
    (PSETID_ADDRESS, 0x8092, "PidLidEmail2AddressType"),
    (PSETID_ADDRESS, 0x8093, "PidLidEmail2EmailAddress"),
    (PSETID_ADDRESS, 0x80a0, "PidLidEmail3DisplayName"),
    (PSETID_ADDRESS, 0x80a2, "PidLidEmail3AddressType"),
    (PSETID_ADDRESS, 0x80a3, "PidLidEmail3EmailAddress"),
    (PSETID_MEETING, 0x0001, "PidLidAttendeeCriticalChange"),
    (PSETID_MEETING, 0x0002, "PidLidWhere"),
    (PSETID_MEETING, 0x0003, "PidLidGlobalObjectId"),
    (PSETID_MEETING, 0x0005, "PidLidIsRecurring"),
    (PSETID_MEETING, 0x000a, "PidLidIsException"),
    (PSETID_MEETING, 0x001a, "PidLidOwnerCriticalChange"),
    (PSETID_MEETING, 0x0023, "PidLidCleanGlobalObjectId"),
    (PSETID_MEETING, 0x0024, "PidLidAppointmentMessageClass"),
    (PSETID_MEETING, 0x0026, "PidLidMeetingType"),
];

const KNOWN_NAMES: &[(&str, &str, &str)] = &[(PS_PUBLIC_STRINGS, "Keywords", "PidNameKeywords")];

/// The canonical name of a well-known named property, if PSTD knows it.
pub fn known_named_property(key: &NamedPropertyKey) -> Option<&'static str> {
    match &key.kind {
        NamedKind::Lid(lid) => KNOWN_LIDS
            .iter()
            .find(|(set, known, _)| *known == *lid && key.property_set.as_deref() == Some(*set))
            .map(|entry| entry.2),
        NamedKind::Name(name) => KNOWN_NAMES
            .iter()
            .find(|(set, known, _)| *known == name && key.property_set.as_deref() == Some(*set))
            .map(|entry| entry.2),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn guid_bytes(guid: &str) -> [u8; 16] {
        let hex: String = guid.chars().filter(|c| *c != '-').collect();
        let b: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&[b[3], b[2], b[1], b[0]]);
        out[4..6].copy_from_slice(&[b[5], b[4]]);
        out[6..8].copy_from_slice(&[b[7], b[6]]);
        out[8..].copy_from_slice(&b[8..]);
        out
    }

    pub(crate) fn entry(property_id: u32, is_string: bool, guid_index: u16, index: u16) -> Vec<u8> {
        let mut out = property_id.to_le_bytes().to_vec();
        out.extend(((guid_index << 1) | u16::from(is_string)).to_le_bytes());
        out.extend(index.to_le_bytes());
        out
    }

    pub(crate) fn string_entry(name: &str) -> Vec<u8> {
        let text: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut out = (text.len() as u32).to_le_bytes().to_vec();
        out.extend(text);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out
    }

    #[test]
    fn guid_bytes_round_trip_through_registry_form() {
        assert_eq!(guid_string(guid_bytes(PSETID_MEETING)), PSETID_MEETING);
    }

    #[test]
    fn resolves_lid_string_and_well_known_sets() {
        let guids = [guid_bytes(PSETID_APPOINTMENT), guid_bytes(PSETID_COMMON)].concat();
        let mut strings = string_entry("Keywords");
        let custom_offset = strings.len() as u32;
        strings.extend(string_entry("X-Custom-Field"));
        let entries = [
            entry(0x820d, false, 3, 0x05),       // 0x8005 Appointment LID
            entry(0x8503, false, 4, 0x06),       // 0x8006 Common LID
            entry(0, true, 2, 0x07),             // 0x8007 PS_PUBLIC_STRINGS "Keywords"
            entry(custom_offset, true, 2, 0x08), // 0x8008 custom name
            entry(0x1234, false, 1, 0x09),       // 0x8009 PS_MAPI LID
        ]
        .concat();
        let map = NameToIdMap::from_streams(&guids, &entries, &strings);
        assert_eq!(map.entry_count, 5);
        assert_eq!(map.skipped_entry_count, 0);
        let resolved = |id| match map.resolve(id) {
            NamedResolution::Resolved(key) => key.clone(),
            other => panic!("0x{id:04x} unresolved: {other:?}"),
        };
        let start = resolved(0x8005);
        assert_eq!(start, NamedPropertyKey::lid(PSETID_APPOINTMENT, 0x820d));
        assert_eq!(
            known_named_property(&start),
            Some("PidLidAppointmentStartWhole")
        );
        assert_eq!(
            resolved(0x8006),
            NamedPropertyKey::lid(PSETID_COMMON, 0x8503)
        );
        let keywords = resolved(0x8007);
        assert_eq!(
            keywords,
            NamedPropertyKey::name(PS_PUBLIC_STRINGS, "Keywords")
        );
        assert_eq!(known_named_property(&keywords), Some("PidNameKeywords"));
        let custom = resolved(0x8008);
        assert_eq!(
            custom,
            NamedPropertyKey::name(PS_PUBLIC_STRINGS, "X-Custom-Field")
        );
        assert_eq!(known_named_property(&custom), None);
        assert_eq!(resolved(0x8009), NamedPropertyKey::lid(PS_MAPI, 0x1234));
        assert_eq!(map.resolve(0x800a), NamedResolution::Unresolved);
        assert_eq!(
            map.local_tag(&NamedPropertyKey::lid(PSETID_APPOINTMENT, 0x820d), 0x0040),
            Some(0x8005_0040)
        );
    }

    #[test]
    fn the_same_identity_resolves_in_two_psts_with_different_local_ids() {
        let guids = guid_bytes(PSETID_APPOINTMENT).to_vec();
        let first = NameToIdMap::from_streams(&guids, &entry(0x820d, false, 3, 0x10), &[]);
        let second = NameToIdMap::from_streams(&guids, &entry(0x820d, false, 3, 0x2a), &[]);
        let key = NamedPropertyKey::lid(PSETID_APPOINTMENT, 0x820d);
        assert_eq!(first.local_id(&key), Some(0x8010));
        assert_eq!(second.local_id(&key), Some(0x802a));
        assert_eq!(first.resolve(0x8010), NamedResolution::Resolved(&key));
        assert_eq!(second.resolve(0x802a), NamedResolution::Resolved(&key));
    }

    #[test]
    fn duplicate_and_corrupt_entries_fail_closed_per_entry() {
        let guids = guid_bytes(PSETID_TASK).to_vec();
        let entries = [
            entry(0x8101, false, 3, 0x01), // 0x8001 claimed twice, differently
            entry(0x8102, false, 3, 0x01),
            entry(0x8104, false, 3, 0x02), // 0x8002 duplicated identically: fine
            entry(0x8104, false, 3, 0x02),
            entry(0x8105, false, 3, 0x03), // same identity as 0x8004
            entry(0x8105, false, 3, 0x04),
            entry(0x9999, false, 9, 0x05),   // GUID index out of range
            entry(0x0040, true, 2, 0x06),    // string offset out of range
            entry(0x0001, false, 0, 0x07),   // GUID index 0 needs a name
            entry(0x0001, false, 1, 0x7fff), // local ID 0xffff is reserved
            entry(0x0003, false, 1, 0x08),   // valid, but 0x8008 is also
            entry(0x0050, true, 2, 0x08),    // claimed by an unreadable entry
        ]
        .concat();
        let map = NameToIdMap::from_streams(&guids, &entries, &[]);
        assert_eq!(map.entry_count, 12);
        assert_eq!(map.skipped_entry_count, 5);
        assert_eq!(map.resolve(0x8001), NamedResolution::Ambiguous);
        assert_eq!(map.resolve(0x8001).status(), "ambiguous_local_id");
        assert!(matches!(map.resolve(0x8002), NamedResolution::Resolved(_)));
        // Both local IDs resolve forwards; the reverse lookup is not unique.
        assert!(matches!(map.resolve(0x8003), NamedResolution::Resolved(_)));
        assert!(matches!(map.resolve(0x8004), NamedResolution::Resolved(_)));
        assert_eq!(
            map.local_id(&NamedPropertyKey::lid(PSETID_TASK, 0x8105)),
            None
        );
        // An unreadable claim makes its local ID ambiguous, not unresolved,
        // and keeps a valid claim on the same ID from being trusted.
        for id in [0x8005, 0x8006, 0x8007, 0x8008] {
            assert_eq!(map.resolve(id), NamedResolution::Ambiguous);
        }
        assert_eq!(map.local_id(&NamedPropertyKey::lid(PS_MAPI, 0x0003)), None);
        assert!(map.status.contains("skipped_entries=5"));
    }

    #[test]
    fn an_identity_claimed_by_an_ambiguous_local_id_has_no_reverse_mapping() {
        let guids = guid_bytes(PSETID_TASK).to_vec();
        let entries = [
            entry(0x8101, false, 3, 0x01), // 0x8001 claims A and B
            entry(0x8102, false, 3, 0x01),
            entry(0x8101, false, 3, 0x02), // 0x8002 claims only A
            entry(0x8103, false, 3, 0x03), // 0x8003 claims only C
        ]
        .concat();
        let map = NameToIdMap::from_streams(&guids, &entries, &[]);
        assert!(matches!(map.resolve(0x8002), NamedResolution::Resolved(_)));
        assert_eq!(
            map.local_id(&NamedPropertyKey::lid(PSETID_TASK, 0x8101)),
            None
        );
        assert_eq!(
            map.local_id(&NamedPropertyKey::lid(PSETID_TASK, 0x8102)),
            None
        );
        assert_eq!(
            map.local_id(&NamedPropertyKey::lid(PSETID_TASK, 0x8103)),
            Some(0x8003)
        );
    }

    #[test]
    fn a_string_name_without_a_guid_keeps_its_name() {
        let strings = string_entry("x-ms-exchange-organization-authas");
        let map = NameToIdMap::from_streams(&[], &entry(0, true, 0, 0x01), &strings);
        let key = NamedPropertyKey {
            property_set: None,
            kind: NamedKind::Name("x-ms-exchange-organization-authas".to_string()),
        };
        assert_eq!(map.resolve(0x8001), NamedResolution::Resolved(&key));
        assert_eq!(map.local_id(&key), Some(0x8001));
        assert_eq!(known_named_property(&key), None);
    }

    #[test]
    fn names_are_read_only_at_record_starts_and_within_the_size_cap() {
        // The first record's text holds bytes that read as a whole record
        // ("hi") from offset 4.
        let mut strings = string_entry("\u{4}\u{0}hi");
        assert_eq!(string_at(&strings, 4).as_deref(), Some("hi"));
        let second = strings.len() as u32;
        strings.extend(string_entry("defg"));
        let long = strings.len() as u32;
        strings.extend(string_entry(&"n".repeat(MAX_NAME_BYTES / 2 + 1)));
        let entries = [
            entry(0, true, 2, 0x01),
            entry(second, true, 2, 0x02),
            // Offset 4 is inside the first record, so it must not resolve.
            entry(4, true, 2, 0x03),
            entry(long, true, 2, 0x04),
        ]
        .concat();
        let map = NameToIdMap::from_streams(&[], &entries, &strings);
        assert_eq!(
            map.resolve(0x8001),
            NamedResolution::Resolved(&NamedPropertyKey::name(PS_PUBLIC_STRINGS, "\u{4}\u{0}hi"))
        );
        assert_eq!(
            map.resolve(0x8002),
            NamedResolution::Resolved(&NamedPropertyKey::name(PS_PUBLIC_STRINGS, "defg"))
        );
        assert_eq!(map.resolve(0x8003), NamedResolution::Ambiguous);
        assert_eq!(map.resolve(0x8004), NamedResolution::Ambiguous);
        assert_eq!(map.skipped_entry_count, 2);
    }

    #[test]
    fn unknown_property_sets_keep_their_guid() {
        let custom = "11112222-3333-4444-5555-666677778888";
        let map =
            NameToIdMap::from_streams(&guid_bytes(custom), &entry(0x0042, false, 3, 0x00), &[]);
        assert_eq!(
            map.resolve(0x8000),
            NamedResolution::Resolved(&NamedPropertyKey::lid(custom, 0x42))
        );
    }

    #[test]
    fn absent_and_malformed_maps_are_distinguished() {
        assert_eq!(
            NameToIdMap::absent().resolve(0x8000).status(),
            "mapping_absent"
        );
        let malformed = NameToIdMap::from_streams(&[0; 15], &[], &[]);
        assert_eq!(malformed.resolve(0x8000).status(), "mapping_malformed");
        assert!(malformed.status.contains("guid_stream_length"));
        let malformed = NameToIdMap::from_streams(&[], &[0; 7], &[]);
        assert!(malformed.status.contains("entry_stream_length"));
        // A map with its bucket count and no streams is a valid empty map;
        // without the bucket count the context is not a map at all.
        let empty = NameToIdMap::from_property_context(&context(&[]));
        assert!(empty.status.starts_with("name_to_id_map_loaded; entries=0"));
        assert_eq!(empty.resolve(0x8000).status(), "unresolved_local_id");
        let not_a_map = NameToIdMap::from_property_context(&PropertyContext::default());
        assert!(not_a_map.status.contains("bucket_count_missing"));
        let mut zero = context(&[]);
        zero.values
            .get_mut(&PID_TAG_NAMEID_BUCKET_COUNT)
            .unwrap()
            .raw = vec![0; 4];
        let zero = NameToIdMap::from_property_context(&zero);
        assert!(zero.status.contains("bucket_count_zero"));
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

    fn context(values: &[(u32, &[u8], &str)]) -> PropertyContext {
        let mut context = PropertyContext::default();
        let bucket_count = 251u32.to_le_bytes();
        let bucket = [(PID_TAG_NAMEID_BUCKET_COUNT, &bucket_count[..], "ok")];
        for (tag, raw, status) in bucket.iter().chain(values) {
            context.values.insert(
                *tag,
                crate::pst::property_context::PropertyValue {
                    tag: *tag,
                    name: String::new(),
                    raw: raw.to_vec(),
                    decoded: None,
                    status: (*status).to_string(),
                },
            );
        }
        context
    }

    #[test]
    fn declared_streams_that_cannot_be_read_make_the_map_malformed() {
        let entries = entry(0x0001, false, 1, 0x00);
        let unreadable_guids = context(&[
            (PID_TAG_NAMEID_STREAM_ENTRY, &entries, "ok"),
            (PID_TAG_NAMEID_STREAM_GUID, &[], UNRESOLVED_REFERENCE_STATUS),
        ]);
        let map = NameToIdMap::from_property_context(&unreadable_guids);
        assert!(map.status.contains("stream_reference_unresolved"));
        assert_eq!(map.resolve(0x8000).status(), "mapping_malformed");
        let guids_without_entries = context(&[(PID_TAG_NAMEID_STREAM_GUID, &[0; 16], "ok")]);
        let map = NameToIdMap::from_property_context(&guids_without_entries);
        assert!(map.status.contains("entry_stream_missing"));
        // One property ID declared twice, or a stream ID with another type.
        let twice = context(&[
            (PID_TAG_NAMEID_STREAM_ENTRY, &entries, "ok"),
            (0x0003_0003, &[0; 4], "ok"),
        ]);
        let map = NameToIdMap::from_property_context(&twice);
        assert!(map.status.contains("property_ids_not_unique"));
        let mistyped = context(&[(0x0003_0003, &[0; 4], "ok")]);
        let map = NameToIdMap::from_property_context(&mistyped);
        assert!(map.status.contains("stream_type"));
        let loaded = NameToIdMap::from_property_context(&context(&[(
            PID_TAG_NAMEID_STREAM_ENTRY,
            &entries,
            "ok",
        )]));
        assert_eq!(
            loaded.resolve(0x8000),
            NamedResolution::Resolved(&NamedPropertyKey::lid(PS_MAPI, 1))
        );
    }

    #[test]
    fn string_names_must_be_whole_utf16_in_bounds() {
        let mut odd = 3u32.to_le_bytes().to_vec();
        odd.extend([b'a', 0, b'b']);
        assert_eq!(string_at(&odd, 0), None);
        assert_eq!(string_at(&string_entry("ok"), 0).as_deref(), Some("ok"));
        assert_eq!(string_at(&string_entry("ok"), usize::MAX), None);
        let long = string_entry(&"n".repeat(MAX_NAME_BYTES / 2 + 1));
        assert_eq!(string_at(&long, 0), None);
    }
}
