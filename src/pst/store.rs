//! The message store property context ([MS-PST] 2.4.3, node `0x21`).
//!
//! Outlook names the Deleted Items folder in the user's language, so a folder
//! name is not evidence that a folder is the wastebasket. The store records
//! the wastebasket in `PidTagIpmWastebasketEntryId`, an EntryID whose provider
//! UID must equal the store's `PidTagRecordKey` and whose NID names a folder.

use crate::pst::bbt::BbtIndex;
use crate::pst::folder_tree::{folder_node_type, FolderNodeType};
use crate::pst::limits::ParserLimits;
use crate::pst::nbt::NbtIndex;
use crate::pst::primitives::NodeId;
use crate::pst::property_context::{PropertyContext, UNRESOLVED_REFERENCE_STATUS};
use crate::pst::reader::PstByteReader;

pub const NID_MESSAGE_STORE: u64 = 0x21;
const NID_ROOT_FOLDER: u64 = 0x122;
const PID_TAG_RECORD_KEY: u32 = 0x0ff9_0102;
const PID_TAG_IPM_WASTEBASKET_ENTRY_ID: u32 = 0x35e3_0102;
/// rgbFlags (4), the provider UID (16) and the NID (4) ([MS-PST] 2.4.3.2).
const ENTRY_ID_LEN: usize = 24;

/// How the wastebasket folder was identified, or why it was not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wastebasket {
    Folder(NodeId),
    /// The store gives no wastebasket; nothing is marked deleted.
    Absent(&'static str),
    /// The store names a wastebasket that cannot be trusted.
    Rejected(&'static str),
}

impl Wastebasket {
    pub fn status(&self) -> String {
        match self {
            Self::Folder(node) => {
                format!("wastebasket_from_store_entry_id; node=node_{:x}", node.0)
            }
            Self::Absent(reason) => format!("wastebasket_absent; reason={reason}"),
            Self::Rejected(reason) => format!("wastebasket_rejected; reason={reason}"),
        }
    }

    pub fn folder(&self) -> Option<NodeId> {
        match self {
            Self::Folder(node) => Some(*node),
            _ => None,
        }
    }
}

pub fn load_wastebasket(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    nbt: &NbtIndex,
    limits: ParserLimits,
) -> Wastebasket {
    let Some(entry) = nbt.lookup(NodeId(NID_MESSAGE_STORE)) else {
        return Wastebasket::Absent("store_node_absent");
    };
    if nbt
        .entries
        .iter()
        .filter(|candidate| candidate.node_id.0 == NID_MESSAGE_STORE)
        .count()
        > 1
    {
        return Wastebasket::Rejected("duplicate_store_nodes");
    }
    match crate::pst::node_payload::load_node_property_context(reader, bbt, entry, limits) {
        Ok(loaded) => wastebasket_from_store(&loaded.properties),
        Err(_) => Wastebasket::Rejected("store_property_context_unreadable"),
    }
}

pub fn wastebasket_from_store(store: &PropertyContext) -> Wastebasket {
    let raw = |tag| {
        store
            .value(tag)
            .map(|value| (value.status != UNRESOLVED_REFERENCE_STATUS).then_some(&value.raw[..]))
    };
    let entry_id = match raw(PID_TAG_IPM_WASTEBASKET_ENTRY_ID) {
        None => return Wastebasket::Absent("entry_id_absent"),
        Some(None) => return Wastebasket::Rejected("entry_id_unresolved"),
        Some(Some(bytes)) => bytes,
    };
    let Ok(entry_id) = <&[u8; ENTRY_ID_LEN]>::try_from(entry_id) else {
        return Wastebasket::Rejected("entry_id_length");
    };
    if entry_id[0..4] != [0; 4] {
        return Wastebasket::Rejected("entry_id_flags");
    }
    // Without the store's own UID the EntryID could name another store.
    let Some(Some(record_key)) = raw(PID_TAG_RECORD_KEY) else {
        return Wastebasket::Rejected("record_key_unavailable");
    };
    if record_key != &entry_id[4..20] {
        return Wastebasket::Rejected("provider_uid_mismatch");
    }
    let node = NodeId(u64::from(u32::from_le_bytes(
        entry_id[20..24].try_into().expect("4 bytes"),
    )));
    if folder_node_type(node) != Some(FolderNodeType::NormalFolder) || node.0 >> 5 == 0 {
        return Wastebasket::Rejected("entry_id_not_a_normal_folder");
    }
    // Every folder descends from the root folder, so naming it would mark the
    // whole store deleted.
    if node.0 == NID_ROOT_FOLDER {
        return Wastebasket::Rejected("entry_id_root_folder");
    }
    Wastebasket::Folder(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::property_context::PropertyValue;

    const UID: [u8; 16] = [7; 16];

    fn store(values: &[(u32, Vec<u8>, &str)]) -> PropertyContext {
        let mut context = PropertyContext::default();
        for (tag, raw, status) in values {
            context.values.insert(
                *tag,
                PropertyValue {
                    tag: *tag,
                    name: String::new(),
                    raw: raw.clone(),
                    decoded: None,
                    status: (*status).to_string(),
                },
            );
        }
        context
    }

    fn entry_id(flags: [u8; 4], uid: [u8; 16], nid: u32) -> Vec<u8> {
        [&flags[..], &uid, &nid.to_le_bytes()].concat()
    }

    #[test]
    fn the_wastebasket_is_the_folder_the_store_entry_id_names() {
        let context = store(&[
            (PID_TAG_RECORD_KEY, UID.to_vec(), "ok"),
            (
                PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                entry_id([0; 4], UID, 0x8062),
                "ok",
            ),
        ]);
        let found = wastebasket_from_store(&context);
        assert_eq!(found, Wastebasket::Folder(NodeId(0x8062)));
        assert_eq!(
            found.status(),
            "wastebasket_from_store_entry_id; node=node_8062"
        );
    }

    #[test]
    fn an_untrusted_entry_id_names_no_wastebasket() {
        let key = (PID_TAG_RECORD_KEY, UID.to_vec(), "ok");
        let with = |entry: Vec<u8>| {
            wastebasket_from_store(&store(&[
                key.clone(),
                (PID_TAG_IPM_WASTEBASKET_ENTRY_ID, entry, "ok"),
            ]))
        };
        assert_eq!(
            wastebasket_from_store(&store(std::slice::from_ref(&key))),
            Wastebasket::Absent("entry_id_absent")
        );
        assert_eq!(with(vec![0; 23]), Wastebasket::Rejected("entry_id_length"));
        assert_eq!(
            with(entry_id([1, 0, 0, 0], UID, 0x8062)),
            Wastebasket::Rejected("entry_id_flags")
        );
        assert_eq!(
            with(entry_id([0; 4], [8; 16], 0x8062)),
            Wastebasket::Rejected("provider_uid_mismatch")
        );
        // A message NID, a search folder and a zero-index NID are not a
        // wastebasket.
        for nid in [0x200024, 0x8063, 0x02] {
            assert_eq!(
                with(entry_id([0; 4], UID, nid)),
                Wastebasket::Rejected("entry_id_not_a_normal_folder")
            );
        }
        assert_eq!(
            with(entry_id([0; 4], UID, 0x122)),
            Wastebasket::Rejected("entry_id_root_folder")
        );
        assert_eq!(
            wastebasket_from_store(&store(&[(
                PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                entry_id([0; 4], UID, 0x8062),
                "ok",
            )])),
            Wastebasket::Rejected("record_key_unavailable")
        );
        assert_eq!(
            wastebasket_from_store(&store(&[
                key,
                (
                    PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                    Vec::new(),
                    UNRESOLVED_REFERENCE_STATUS
                ),
            ])),
            Wastebasket::Rejected("entry_id_unresolved")
        );
    }
}
