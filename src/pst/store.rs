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
pub const NID_ROOT_FOLDER: u64 = 0x122;
const PID_TAG_RECORD_KEY: u32 = 0x0ff9_0102;
const PID_TAG_IPM_WASTEBASKET_ENTRY_ID: u32 = 0x35e3_0102;
const PID_TAG_IPM_SUBTREE_ENTRY_ID: u32 = 0x35e0_0102;
/// rgbFlags (4), the provider UID (16) and the NID (4) ([MS-PST] 2.4.3.2).
const ENTRY_ID_LEN: usize = 24;

/// How the wastebasket folder was identified, or why it was not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wastebasket {
    /// The wastebasket folder, and the top of the mailbox ([MS-PST] 2.4.3.1)
    /// it must be found below.
    Folder { node: NodeId, ipm_subtree: NodeId },
    /// The store gives no wastebasket; nothing is marked deleted.
    Absent(&'static str),
    /// The store names a wastebasket that cannot be trusted.
    Rejected(&'static str),
}

impl Wastebasket {
    pub fn status(&self) -> String {
        match self {
            Self::Folder { node, .. } => {
                format!("wastebasket_from_store_entry_id; node=node_{:x}", node.0)
            }
            Self::Absent(reason) => format!("wastebasket_absent; reason={reason}"),
            Self::Rejected(reason) => format!("wastebasket_rejected; reason={reason}"),
        }
    }

    /// The wastebasket folder and the IPM subtree folder.
    pub fn folder(&self) -> Option<(NodeId, NodeId)> {
        match self {
            Self::Folder { node, ipm_subtree } => Some((*node, *ipm_subtree)),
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
    // Two entries for one block make the store's bytes depend on index order,
    // and an index read only in part could hide one. Either is enough:
    // showing deleted mail is the safe outcome.
    if bbt.duplicate_entry_count > 0 || bbt.page_limit_reached || bbt.damaged_pages > 0 {
        return Wastebasket::Rejected("block_index_ambiguous");
    }
    // Without the whole node index, a repeated folder or message node, or a
    // parent outside Deleted Items, could go unseen.
    if nbt.page_limit_reached || nbt.damaged_pages > 0 {
        return Wastebasket::Rejected("node_index_incomplete");
    }
    match crate::pst::node_payload::load_structured_property_context(
        reader,
        bbt,
        nbt,
        NID_MESSAGE_STORE,
        limits,
    ) {
        Ok(Some(store)) => wastebasket_from_store(&store),
        Ok(None) => Wastebasket::Absent("store_node_absent"),
        Err("duplicate_nodes") => Wastebasket::Rejected("duplicate_store_nodes"),
        Err(reason) => Wastebasket::Rejected(reason),
    }
}

pub fn wastebasket_from_store(store: &PropertyContext) -> Wastebasket {
    let raw = |tag| {
        store
            .value(tag)
            .map(|value| (value.status != UNRESOLVED_REFERENCE_STATUS).then_some(&value.raw[..]))
    };
    // The property under any other type is not an EntryID, but it is not
    // evidence that the store has no wastebasket either.
    if store.values.keys().any(|tag| {
        tag >> 16 == PID_TAG_IPM_WASTEBASKET_ENTRY_ID >> 16
            && *tag != PID_TAG_IPM_WASTEBASKET_ENTRY_ID
    }) {
        return Wastebasket::Rejected("entry_id_type");
    }
    let entry_id = match raw(PID_TAG_IPM_WASTEBASKET_ENTRY_ID) {
        None => return Wastebasket::Absent("entry_id_absent"),
        Some(None) => return Wastebasket::Rejected("entry_id_unresolved"),
        Some(Some(bytes)) => bytes,
    };
    // Without the store's own UID the EntryID could name another store.
    let Some(Some(record_key)) = raw(PID_TAG_RECORD_KEY) else {
        return Wastebasket::Rejected("record_key_unavailable");
    };
    let node = match folder_entry_id(entry_id, record_key) {
        Ok(node) => node,
        Err(reason) => return Wastebasket::Rejected(reason),
    };
    // Every folder descends from the root folder, so naming it would mark the
    // whole store deleted.
    if node.0 == NID_ROOT_FOLDER {
        return Wastebasket::Rejected("entry_id_root_folder");
    }
    // Naming the top of the mailbox would hide all of its mail. Every store
    // names that folder ([MS-PST] 2.4.3.1), so without a usable name the
    // wastebasket cannot be told apart from it.
    let subtree = raw(PID_TAG_IPM_SUBTREE_ENTRY_ID)
        .flatten()
        .and_then(|subtree| folder_entry_id(subtree, record_key).ok());
    match subtree {
        None => Wastebasket::Rejected("ipm_subtree_unavailable"),
        Some(subtree) if subtree.0 == NID_ROOT_FOLDER => {
            Wastebasket::Rejected("ipm_subtree_root_folder")
        }
        Some(subtree) if subtree == node => Wastebasket::Rejected("entry_id_ipm_subtree"),
        Some(ipm_subtree) => Wastebasket::Folder { node, ipm_subtree },
    }
}

/// The normal folder a store EntryID names in the store with `record_key`.
fn folder_entry_id(entry_id: &[u8], record_key: &[u8]) -> Result<NodeId, &'static str> {
    let entry_id = <&[u8; ENTRY_ID_LEN]>::try_from(entry_id).map_err(|_| "entry_id_length")?;
    if entry_id[0..4] != [0; 4] {
        return Err("entry_id_flags");
    }
    if record_key != &entry_id[4..20] {
        return Err("provider_uid_mismatch");
    }
    let node = NodeId(u64::from(u32::from_le_bytes(
        entry_id[20..24].try_into().expect("4 bytes"),
    )));
    if folder_node_type(node) != Some(FolderNodeType::NormalFolder) || node.0 >> 5 == 0 {
        return Err("entry_id_not_a_normal_folder");
    }
    Ok(node)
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

    fn subtree(nid: u32) -> (u32, Vec<u8>, &'static str) {
        let entry = entry_id([0; 4], UID, nid);
        (PID_TAG_IPM_SUBTREE_ENTRY_ID, entry, "ok")
    }

    #[test]
    fn a_repeated_block_makes_the_store_untrusted() {
        use crate::pst::header::PstHeader;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/upstream/tika-testPST.pst"
        );
        let reader = PstByteReader::open(path).unwrap();
        let header = PstHeader::parse(&reader).unwrap();
        let limits = ParserLimits::default();
        let mut bbt = BbtIndex::load_root_with_limits_for_variant(
            &reader,
            header.roots.bbt_root,
            limits,
            header.variant,
        )
        .unwrap();
        let nbt = NbtIndex::load_root_with_limits_for_variant(
            &reader,
            header.roots.nbt_root,
            limits,
            header.variant,
        )
        .unwrap();
        assert_eq!(bbt.duplicate_entry_count, 0);
        assert!(load_wastebasket(&reader, &bbt, &nbt, limits)
            .folder()
            .is_some());
        let mut damaged = nbt.clone();
        damaged.damaged_pages = 1;
        let mut capped = nbt.clone();
        capped.page_limit_reached = true;
        for nbt in [damaged, capped] {
            assert_eq!(
                load_wastebasket(&reader, &bbt, &nbt, limits),
                Wastebasket::Rejected("node_index_incomplete")
            );
        }
        let mut damaged = bbt.clone();
        damaged.damaged_pages = 1;
        let mut capped = bbt.clone();
        capped.page_limit_reached = true;
        for bbt in [damaged, capped] {
            assert_eq!(
                load_wastebasket(&reader, &bbt, &nbt, limits),
                Wastebasket::Rejected("block_index_ambiguous")
            );
        }
        bbt.duplicate_entry_count = 1;
        assert_eq!(
            load_wastebasket(&reader, &bbt, &nbt, limits),
            Wastebasket::Rejected("block_index_ambiguous")
        );
    }

    #[test]
    fn a_wastebasket_needs_a_usable_ipm_subtree_to_differ_from() {
        let named = |values: &[(u32, Vec<u8>, &str)]| {
            let mut all = vec![
                (PID_TAG_RECORD_KEY, UID.to_vec(), "ok"),
                (
                    PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                    entry_id([0; 4], UID, 0x8062),
                    "ok",
                ),
            ];
            all.extend_from_slice(values);
            wastebasket_from_store(&store(&all))
        };
        let unavailable = Wastebasket::Rejected("ipm_subtree_unavailable");
        assert_eq!(named(&[]), unavailable);
        let tag = PID_TAG_IPM_SUBTREE_ENTRY_ID;
        for (raw, status) in [
            (vec![0; 23], "ok"),
            (entry_id([0; 4], [8; 16], 0x8022), "ok"),
            (entry_id([0; 4], UID, 0x200024), "ok"),
            (entry_id([0; 4], UID, 0x8022), UNRESOLVED_REFERENCE_STATUS),
        ] {
            assert_eq!(named(&[(tag, raw, status)]), unavailable);
        }
        // The root folder is above the mailbox top, never it.
        assert_eq!(
            named(&[subtree(0x122)]),
            Wastebasket::Rejected("ipm_subtree_root_folder")
        );
        assert_eq!(
            named(&[subtree(0x8022)]),
            Wastebasket::Folder {
                node: NodeId(0x8062),
                ipm_subtree: NodeId(0x8022)
            }
        );
    }

    #[test]
    fn the_wastebasket_is_the_folder_the_store_entry_id_names() {
        let context = store(&[
            (PID_TAG_RECORD_KEY, UID.to_vec(), "ok"),
            subtree(0x8022),
            (
                PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                entry_id([0; 4], UID, 0x8062),
                "ok",
            ),
        ]);
        let found = wastebasket_from_store(&context);
        assert_eq!(
            found,
            Wastebasket::Folder {
                node: NodeId(0x8062),
                ipm_subtree: NodeId(0x8022)
            }
        );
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
            wastebasket_from_store(&store(&[
                key.clone(),
                (0x35e3_0003, vec![0x62, 0x80, 0, 0], "ok"),
            ])),
            Wastebasket::Rejected("entry_id_type")
        );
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
            wastebasket_from_store(&store(&[
                key.clone(),
                (
                    PID_TAG_IPM_SUBTREE_ENTRY_ID,
                    entry_id([0; 4], UID, 0x8022),
                    "ok"
                ),
                (
                    PID_TAG_IPM_WASTEBASKET_ENTRY_ID,
                    entry_id([0; 4], UID, 0x8022),
                    "ok"
                ),
            ])),
            Wastebasket::Rejected("entry_id_ipm_subtree")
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
