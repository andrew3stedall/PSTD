use std::collections::{BTreeSet, HashMap, HashSet};

use crate::output::ids;
use crate::output::metadata::{
    EnvelopeRecordKind, FolderRecord, ItemEnvelope, ItemEnvelopeSource, ItemKind,
    ItemRoutingCountRecord, ItemVisibility, MessageRecord,
};
use crate::pst::item_routing::{classify_message_class, route_item, ItemRoutingPolicy};
use crate::pst::message_ownership::MessageOwnershipResolution;
use crate::pst::message_table::{
    message_node_type, message_table_node_type, node_identity, MessageNodeType,
};
use crate::pst::nbt::NbtEntry;
use crate::pst::primitives::NodeId;

/// Whether a `; `-joined status names `marker`.
pub fn has_status(status: &str, marker: &str) -> bool {
    status.split("; ").any(|part| part == marker)
}

/// `nbt_entries` is the node index up to the inventory cap, for the inventory
/// of other nodes; `node_index` is the whole loaded node index, past the cap:
/// every parent it gives a message node is weighed before the message is
/// marked deleted.
pub fn build_item_envelopes(
    pst_id: &str,
    folders: &[FolderRecord],
    nbt_entries: &[NbtEntry],
    message_candidates: &[NbtEntry],
    ownership: &HashMap<NodeId, MessageOwnershipResolution>,
    messages: &[MessageRecord],
    node_index: &[NbtEntry],
) -> Vec<ItemEnvelope> {
    let policy = ItemRoutingPolicy::default();
    let mut envelopes = Vec::new();
    let mut seen_keys = HashSet::new();
    let messages_by_node: HashMap<_, _> = messages
        .iter()
        .filter_map(|message| {
            message
                .message_node_id
                .as_ref()
                .map(|node_id| (node_id.as_str(), message))
        })
        .collect();

    let deleted_folders = deleted_folder_keys(folders);
    let deleted_nodes: HashSet<&str> = folders
        .iter()
        .filter(|folder| deleted_folders.contains(folder.folder_key.as_str()))
        .filter_map(|folder| folder.folder_node_id.as_deref())
        .collect();
    // A message node the node index repeats keeps every parent it names, so
    // the result does not depend on which entry comes first.
    let candidate_nodes: HashSet<NodeId> = message_candidates
        .iter()
        .map(|entry| entry.node_id)
        .collect();
    let mut parents_by_node: HashMap<NodeId, Vec<Option<NodeId>>> = HashMap::new();
    for entry in node_index
        .iter()
        .filter(|entry| candidate_nodes.contains(&entry.node_id))
    {
        parents_by_node
            .entry(entry.node_id)
            .or_default()
            .push(entry.parent_node_id);
    }
    for (ordinal, folder) in folders.iter().enumerate() {
        let node_identity = folder.folder_node_id.clone();
        let envelope = ItemEnvelope {
            envelope_key: folder.folder_key.clone(),
            record_kind: EnvelopeRecordKind::Folder,
            source: ItemEnvelopeSource {
                pst_id: pst_id.to_string(),
                descriptor_id: node_identity.clone(),
                node_id: node_identity,
                folder_id: Some(folder.folder_key.clone()),
                ordinal: ordinal as u64,
            },
            parent_envelope_key: folder.parent_folder_key.clone(),
            child_envelope_keys: Vec::new(),
            folder_path: folder.folder_path.clone(),
            visibility: if deleted_folders.contains(folder.folder_key.as_str()) {
                ItemVisibility::Deleted
            } else {
                ItemVisibility::Visible
            },
            item_kind: None,
            message_class: None,
            classification_confidence: "folder_source_record".to_string(),
            provenance_status: folder.status.clone(),
            extraction_status: "folder_discovered".to_string(),
            routing_status: "not_applicable_folder".to_string(),
            raw_evidence_refs: vec![format!("folder_record:{}", folder.folder_key)],
        };
        insert_envelope(&mut envelopes, &mut seen_keys, envelope);
    }

    for (ordinal, entry) in message_candidates.iter().enumerate() {
        let source_node_id = node_identity(entry.node_id);
        let envelope_key = ids::message_key(pst_id, &source_node_id);
        let (folder_key, folder_path, provenance_status, extraction_status) =
            match ownership.get(&entry.node_id) {
                Some(MessageOwnershipResolution::Resolved(owner)) => {
                    let extraction_status = messages_by_node
                        .get(source_node_id.as_str())
                        .map(|message| message.extraction_status.clone())
                        .unwrap_or_else(|| "item_metadata_unavailable".to_string());
                    (
                        Some(owner.folder_key.clone()),
                        owner.folder_path.clone(),
                        owner.status.clone(),
                        extraction_status,
                    )
                }
                Some(MessageOwnershipResolution::Unresolved { status }) => (
                    None,
                    String::new(),
                    status.clone(),
                    "unavailable_unresolved_owner".to_string(),
                ),
                Some(MessageOwnershipResolution::Ambiguous { status }) => (
                    None,
                    String::new(),
                    status.clone(),
                    "unavailable_ambiguous_owner".to_string(),
                ),
                None => (
                    None,
                    String::new(),
                    "message_table_membership_absent".to_string(),
                    "unavailable_unresolved_owner".to_string(),
                ),
            };
        // Associated items in Deleted Items are folder data, such as views
        // and rules, so they stay associated rather than deleted.
        let in_deleted_folder = folder_key
            .as_deref()
            .is_some_and(|key| deleted_folders.contains(key));
        // The node index also names the message's folder. Unless every entry
        // for the node names a deleted folder, one contents row does not hide
        // the message: a folder's message always has a parent folder.
        let node_type = message_node_type(entry.node_id);
        let parent_conflict = in_deleted_folder
            && node_type == Some(MessageNodeType::NormalMessage)
            && std::iter::once(&entry.parent_node_id)
                .chain(parents_by_node.get(&entry.node_id).into_iter().flatten())
                .any(|parent| {
                    parent.is_none_or(|parent| {
                        parent.0 == 0 || !deleted_nodes.contains(node_identity(parent).as_str())
                    })
                });
        let provenance_status = if parent_conflict {
            format!("{provenance_status}; {MESSAGE_PARENT_CONFLICT}")
        } else {
            provenance_status
        };
        let visibility = match node_type {
            Some(MessageNodeType::AssociatedMessage) => ItemVisibility::Associated,
            Some(MessageNodeType::NormalMessage) if in_deleted_folder && !parent_conflict => {
                ItemVisibility::Deleted
            }
            Some(MessageNodeType::NormalMessage) => ItemVisibility::Visible,
            None => ItemVisibility::Unknown,
        };
        let message_class = messages_by_node
            .get(source_node_id.as_str())
            .and_then(|message| {
                message
                    .message_class
                    .clone()
                    .or_else(|| message_class_from_item_type(&message.item_type))
            });
        let classification = classify_message_class(message_class.as_deref());
        let item_kind = classification.kind.unwrap_or(ItemKind::Other);
        let routing = route_item(visibility, &classification, policy);
        let extraction_status =
            if classification.kind.is_none() && extraction_status == "item_metadata_unavailable" {
                "unavailable_missing_item_class".to_string()
            } else {
                extraction_status
            };
        let envelope = ItemEnvelope {
            envelope_key,
            record_kind: EnvelopeRecordKind::Item,
            source: ItemEnvelopeSource {
                pst_id: pst_id.to_string(),
                descriptor_id: Some(source_node_id.clone()),
                node_id: Some(source_node_id.clone()),
                folder_id: folder_key.clone(),
                ordinal: ordinal as u64,
            },
            parent_envelope_key: folder_key,
            child_envelope_keys: Vec::new(),
            folder_path,
            visibility,
            item_kind: Some(item_kind),
            message_class,
            classification_confidence: classification.confidence.to_string(),
            provenance_status,
            extraction_status,
            routing_status: routing.status.to_string(),
            raw_evidence_refs: vec![
                format!("nbt:{}", source_node_id),
                format!("message_candidate:{}", source_node_id),
            ],
        };
        insert_envelope(&mut envelopes, &mut seen_keys, envelope);
    }

    for (ordinal, entry) in nbt_entries.iter().enumerate() {
        if candidate_nodes.contains(&entry.node_id)
            || crate::pst::folder_tree::is_folder_candidate(entry)
            || message_table_node_type(entry.node_id).is_some()
        {
            continue;
        }
        let source_node_id = node_identity(entry.node_id);
        let envelope = ItemEnvelope {
            envelope_key: ids::stable_id("item", &[pst_id, &source_node_id]),
            record_kind: EnvelopeRecordKind::Item,
            source: ItemEnvelopeSource {
                pst_id: pst_id.to_string(),
                descriptor_id: Some(source_node_id.clone()),
                node_id: Some(source_node_id.clone()),
                folder_id: None,
                ordinal: ordinal as u64,
            },
            parent_envelope_key: None,
            child_envelope_keys: Vec::new(),
            folder_path: String::new(),
            visibility: ItemVisibility::Unknown,
            item_kind: Some(ItemKind::Other),
            message_class: None,
            classification_confidence: "node_type_unclassified".to_string(),
            provenance_status: "source_nbt_entry_not_message_or_folder".to_string(),
            extraction_status: "skipped_unclassified_source_entry".to_string(),
            routing_status: "unavailable_unclassified_source_entry".to_string(),
            raw_evidence_refs: vec![format!("nbt:{}", source_node_id)],
        };
        insert_envelope(&mut envelopes, &mut seen_keys, envelope);
    }

    for message in messages {
        let Some(source_node_id) = message.message_node_id.as_deref() else {
            continue;
        };
        let envelope_key = message.message_key.clone();
        if seen_keys.contains(&envelope_key) {
            continue;
        }
        let class = message
            .message_class
            .clone()
            .or_else(|| message_class_from_item_type(&message.item_type));
        let classification = classify_message_class(class.as_deref());
        let item_kind = classification.kind.unwrap_or(ItemKind::Other);
        let visibility = if deleted_folders.contains(message.folder_key.as_str()) {
            ItemVisibility::Deleted
        } else {
            ItemVisibility::Visible
        };
        let routing = route_item(visibility, &classification, policy);
        let envelope = ItemEnvelope {
            envelope_key,
            record_kind: EnvelopeRecordKind::Item,
            source: ItemEnvelopeSource {
                pst_id: pst_id.to_string(),
                descriptor_id: Some(source_node_id.to_string()),
                node_id: Some(source_node_id.to_string()),
                folder_id: (!message.folder_key.is_empty()).then(|| message.folder_key.clone()),
                ordinal: messages.len() as u64,
            },
            parent_envelope_key: (!message.folder_key.is_empty())
                .then(|| message.folder_key.clone()),
            child_envelope_keys: Vec::new(),
            folder_path: message.folder_path.clone(),
            visibility,
            item_kind: Some(item_kind),
            message_class: class,
            classification_confidence: classification.confidence.to_string(),
            provenance_status: "message_record_source".to_string(),
            extraction_status: if classification.kind.is_none() {
                "unavailable_missing_item_class".to_string()
            } else {
                message.extraction_status.clone()
            },
            routing_status: routing.status.to_string(),
            raw_evidence_refs: vec![format!("message_record:{}", message.message_key)],
        };
        insert_envelope(&mut envelopes, &mut seen_keys, envelope);
    }

    reconcile_folder_relationships(&mut envelopes);
    envelopes.sort_by(|left, right| left.envelope_key.cmp(&right.envelope_key));
    envelopes
}

/// Folders in the Deleted Items subtree: every folder whose parent chain
/// reaches a folder the store proves is the wastebasket. A cycle in the
/// parent chain stops the walk rather than marking anything.
fn deleted_folder_keys(folders: &[FolderRecord]) -> HashSet<&str> {
    // A folder recorded twice (a duplicated NBT node) has no single parent,
    // so neither it nor anything below it is marked deleted.
    let mut records: HashMap<&str, usize> = HashMap::new();
    for folder in folders {
        *records.entry(folder.folder_key.as_str()).or_default() += 1;
    }
    let parent: HashMap<&str, &str> = folders
        .iter()
        .filter_map(|folder| {
            Some((
                folder.folder_key.as_str(),
                folder.parent_folder_key.as_deref()?,
            ))
        })
        .collect();
    let wastebaskets: HashSet<&str> = folders
        .iter()
        .filter(|folder| folder.folder_role.as_deref() == Some(FOLDER_ROLE_DELETED_ITEMS))
        .map(|folder| folder.folder_key.as_str())
        .collect();
    folders
        .iter()
        .map(|folder| folder.folder_key.as_str())
        .filter(|key| {
            let mut current = Some(*key);
            for _ in 0..=folders.len() {
                match current {
                    Some(key) if records.get(key).copied().unwrap_or(0) != 1 => return false,
                    Some(key) if wastebaskets.contains(key) => return true,
                    Some(key) => current = parent.get(key).copied(),
                    None => return false,
                }
            }
            false
        })
        .collect()
}

pub const FOLDER_ROLE_DELETED_ITEMS: &str = "deleted_items";

/// Added to a message's provenance when a Deleted Items contents row lists it
/// but an entry in the node index does not name a deleted folder.
pub const MESSAGE_PARENT_CONFLICT: &str = "message_parent_node_conflict";

/// Added to the status of a folder whose node appears more than once in the
/// node index, even when only one entry was decoded.
pub const FOLDER_NODE_DUPLICATED: &str = "folder_node_duplicated";

fn empty_count(folder_key: Option<String>, folder_path: String) -> ItemRoutingCountRecord {
    ItemRoutingCountRecord {
        folder_key,
        folder_path,
        item_count: 0,
        emitted_count: 0,
        filtered_count: 0,
        skipped_count: 0,
        unavailable_count: 0,
        failed_count: 0,
        associated_item_count: 0,
        deleted_item_count: 0,
        count_status: String::new(),
    }
}

/// Compare one decoded count with the count the folder records itself.
fn compare_count(source: Option<u64>, decoded: usize) -> (Option<bool>, String) {
    match source {
        None => (None, "source_unavailable".to_string()),
        Some(source) if source == decoded as u64 => (Some(true), "matched".to_string()),
        Some(source) => (Some(false), format!("source_{source}_decoded_{decoded}")),
    }
}

fn count_status(folder: Option<&FolderRecord>, normal: usize, associated: usize) -> String {
    let Some(folder) = folder else {
        return "not_applicable_no_folder_record".to_string();
    };
    if folder.folder_node_id.is_none() {
        return "not_applicable_root".to_string();
    }
    // A search folder's contents are results owned by other folders.
    let node_type = folder
        .folder_node_id
        .as_deref()
        .and_then(|identity| identity.strip_prefix("node_"))
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .and_then(|nid| crate::pst::folder_tree::folder_node_type(NodeId(nid)));
    if node_type == Some(crate::pst::folder_tree::FolderNodeType::SearchFolder) {
        return "not_applicable_search_folder".to_string();
    }
    let (content_ok, content) = compare_count(folder.item_count_total, normal);
    let (associated_ok, associated) = compare_count(folder.item_count_associated, associated);
    let (subfolders_ok, subfolders) = match (folder.has_subfolders, folder.child_folder_count) {
        (Some(source), Some(decoded)) if source == (decoded > 0) => {
            (Some(true), "matched".to_string())
        }
        (Some(source), Some(decoded)) => {
            (Some(false), format!("source_{source}_decoded_{decoded}"))
        }
        _ => (None, "source_unavailable".to_string()),
    };
    let checks = [content_ok, associated_ok, subfolders_ok];
    let verdict = if checks.contains(&Some(false)) {
        "counts_differ"
    } else if checks.iter().all(|check| *check == Some(true)) {
        "counts_reconciled"
    } else if checks.iter().all(Option::is_none) {
        "counts_unavailable"
    } else {
        "counts_partially_reconciled"
    };
    format!("{verdict}; content={content}; associated={associated}; subfolders={subfolders}")
}

pub fn build_item_routing_counts(
    folders: &[FolderRecord],
    items: &[ItemEnvelope],
) -> Vec<ItemRoutingCountRecord> {
    let mut counts = Vec::new();
    let mut indexes = HashMap::new();
    // Distinct source nodes per bucket, so a duplicate envelope for one node
    // is not counted twice against the folder's own counts.
    let mut normal_nodes: Vec<HashSet<String>> = Vec::new();
    let mut associated_nodes: Vec<HashSet<String>> = Vec::new();
    // One bucket per folder key. A key recorded by more than one folder has
    // no single set of source counts to reconcile against.
    let mut duplicated_keys = HashSet::new();
    for folder in folders {
        let key = Some(folder.folder_key.clone());
        if has_status(&folder.status, FOLDER_NODE_DUPLICATED) {
            duplicated_keys.insert(folder.folder_key.as_str());
        }
        if indexes.contains_key(&key) {
            duplicated_keys.insert(folder.folder_key.as_str());
            continue;
        }
        indexes.insert(key.clone(), counts.len());
        counts.push(empty_count(key, folder.folder_path.clone()));
    }

    for item in items {
        if item.record_kind != EnvelopeRecordKind::Item {
            continue;
        }
        let key = item.parent_envelope_key.clone();
        let index = match indexes.get(&key).copied() {
            Some(index) => index,
            None => {
                let index = counts.len();
                indexes.insert(key.clone(), index);
                counts.push(empty_count(key, item.folder_path.clone()));
                index
            }
        };
        normal_nodes.resize_with(counts.len(), HashSet::new);
        associated_nodes.resize_with(counts.len(), HashSet::new);
        // Items without a source node cannot be told apart, so they are
        // counted as envelopes but never as distinct decoded nodes.
        let node = item.source.node_id.clone();
        let count = &mut counts[index];
        count.item_count += 1;
        match item.visibility {
            ItemVisibility::Associated => count.associated_item_count += 1,
            ItemVisibility::Deleted => count.deleted_item_count += 1,
            _ => {}
        }
        if let Some(node) = node {
            match item.visibility {
                ItemVisibility::Associated => {
                    associated_nodes[index].insert(node);
                }
                ItemVisibility::Deleted | ItemVisibility::Visible => {
                    normal_nodes[index].insert(node);
                }
                ItemVisibility::Hidden | ItemVisibility::Unknown => {}
            }
        }
        if item.routing_status.starts_with("routed_") {
            count.emitted_count += 1;
        } else if item.routing_status.starts_with("filtered_") {
            count.filtered_count += 1;
        } else if item.routing_status.starts_with("skipped_") {
            count.skipped_count += 1;
        } else if item.routing_status.starts_with("unavailable_") {
            count.unavailable_count += 1;
        } else if item.routing_status.starts_with("failed_") {
            count.failed_count += 1;
        }
    }

    normal_nodes.resize_with(counts.len(), HashSet::new);
    associated_nodes.resize_with(counts.len(), HashSet::new);
    let folder_by_key: HashMap<&str, &FolderRecord> = folders
        .iter()
        .map(|folder| (folder.folder_key.as_str(), folder))
        .collect();
    for (index, count) in counts.iter_mut().enumerate() {
        if count
            .folder_key
            .as_deref()
            .is_some_and(|key| duplicated_keys.contains(key))
        {
            count.count_status = "not_reconciled_duplicate_folder".to_string();
            continue;
        }
        let folder = count
            .folder_key
            .as_deref()
            .and_then(|key| folder_by_key.get(key).copied());
        count.count_status = count_status(
            folder,
            normal_nodes[index].len(),
            associated_nodes[index].len(),
        );
    }

    counts.sort_by(|left, right| {
        left.folder_key
            .as_deref()
            .unwrap_or("")
            .cmp(right.folder_key.as_deref().unwrap_or(""))
            .then_with(|| left.folder_path.cmp(&right.folder_path))
    });
    counts
}

/// Return the source message identities selected by the applied readpst-style
/// item filter. The canonical item stream remains complete; this set is only
/// for output adapters that must project the selected `-t` family.
pub fn routed_message_keys(items: &[ItemEnvelope]) -> BTreeSet<String> {
    items
        .iter()
        .filter(|item| {
            item.record_kind == EnvelopeRecordKind::Item
                && item.routing_status.starts_with("routed_")
        })
        .map(|item| item.envelope_key.clone())
        .collect()
}

/// Items the routing policy filtered because they are in Deleted Items.
pub fn filtered_deleted_keys(items: &[ItemEnvelope]) -> BTreeSet<String> {
    items
        .iter()
        .filter(|item| {
            item.record_kind == EnvelopeRecordKind::Item
                && item.routing_status == "filtered_deleted"
        })
        .map(|item| item.envelope_key.clone())
        .collect()
}

/// An embedded message is carried by its parent, so a message embedded in a
/// deleted message is deleted too, at any depth. `edges` are
/// (parent message key, child message key) pairs; a cycle cannot loop.
pub fn mark_embedded_deleted<'a>(
    items: &mut [ItemEnvelope],
    edges: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    let edges: Vec<_> = edges.into_iter().collect();
    let mut deleted: HashSet<String> = items
        .iter()
        .filter(|item| item.visibility == ItemVisibility::Deleted)
        .map(|item| item.envelope_key.clone())
        .collect();
    loop {
        let reached: Vec<&str> = edges
            .iter()
            .filter(|(parent, child)| deleted.contains(*parent) && !deleted.contains(*child))
            .map(|(_, child)| *child)
            .collect();
        if reached.is_empty() {
            break;
        }
        deleted.extend(reached.into_iter().map(str::to_string));
    }
    for item in items {
        if item.record_kind == EnvelopeRecordKind::Item
            && item.visibility == ItemVisibility::Visible
            && deleted.contains(&item.envelope_key)
        {
            item.visibility = ItemVisibility::Deleted;
            let classification = classify_message_class(item.message_class.as_deref());
            item.routing_status = route_item(
                item.visibility,
                &classification,
                ItemRoutingPolicy::default(),
            )
            .status
            .to_string();
        }
    }
}

pub fn apply_item_routing_policy(items: &mut [ItemEnvelope], policy: ItemRoutingPolicy) {
    for item in items {
        if item.record_kind != EnvelopeRecordKind::Item
            || item.routing_status.starts_with("failed_")
        {
            continue;
        }
        let classification = classify_message_class(item.message_class.as_deref());
        item.routing_status = route_item(item.visibility, &classification, policy)
            .status
            .to_string();
    }
}

fn insert_envelope(
    envelopes: &mut Vec<ItemEnvelope>,
    seen_keys: &mut HashSet<String>,
    envelope: ItemEnvelope,
) {
    if seen_keys.insert(envelope.envelope_key.clone()) {
        envelopes.push(envelope);
        return;
    }

    let duplicate_key = ids::stable_id(
        "item_duplicate",
        &[
            &envelope.envelope_key,
            &envelope.source.ordinal.to_string(),
            envelope.source.node_id.as_deref().unwrap_or("none"),
        ],
    );
    let mut duplicate = envelope;
    duplicate.envelope_key = duplicate_key;
    duplicate.provenance_status = "duplicate_source_identity".to_string();
    duplicate.extraction_status = "failed_duplicate_source_identity".to_string();
    duplicate.routing_status = "failed_duplicate_source_identity".to_string();
    envelopes.push(duplicate);
}

fn message_class_from_item_type(item_type: &str) -> Option<String> {
    let value = item_type.trim();
    if value.starts_with("IPM.") || value.starts_with("ipm.") || value.starts_with("REPORT.") {
        Some(value.to_string())
    } else {
        None
    }
}

fn reconcile_folder_relationships(envelopes: &mut [ItemEnvelope]) {
    let mut children_by_parent: HashMap<String, Vec<String>> = HashMap::new();
    for envelope in envelopes.iter() {
        if envelope.record_kind == EnvelopeRecordKind::Folder {
            if let Some(parent) = &envelope.parent_envelope_key {
                children_by_parent
                    .entry(parent.clone())
                    .or_default()
                    .push(envelope.envelope_key.clone());
            }
        }
    }
    for children in children_by_parent.values_mut() {
        children.sort();
    }

    let mut paths: HashMap<(Option<String>, String), Vec<usize>> = HashMap::new();
    for (index, envelope) in envelopes.iter().enumerate() {
        if envelope.record_kind == EnvelopeRecordKind::Folder {
            paths
                .entry((
                    envelope.parent_envelope_key.clone(),
                    envelope.folder_path.clone(),
                ))
                .or_default()
                .push(index);
        }
    }

    let colliding_indices: HashSet<usize> = paths
        .values()
        .filter(|indices| indices.len() > 1)
        .flatten()
        .copied()
        .collect();

    for (index, envelope) in envelopes.iter_mut().enumerate() {
        if envelope.record_kind == EnvelopeRecordKind::Folder {
            envelope.child_envelope_keys = children_by_parent
                .get(&envelope.envelope_key)
                .cloned()
                .unwrap_or_default();
            if colliding_indices.contains(&index) {
                envelope
                    .provenance_status
                    .push_str("; folder_path_collision");
                envelope.extraction_status = "failed_folder_path_collision".to_string();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        apply_item_routing_policy, build_item_envelopes, build_item_routing_counts,
        filtered_deleted_keys, mark_embedded_deleted, routed_message_keys,
    };
    use crate::output::metadata::{
        EnvelopeRecordKind, FolderRecord, ItemEnvelope, ItemEnvelopeSource, ItemKind,
        ItemRoutingCountRecord, ItemVisibility,
    };
    use crate::pst::item_routing::{ItemRoutingPolicy, ItemTypeFilter};
    use crate::pst::message_ownership::MessageOwnershipResolution;
    use crate::pst::nbt::NbtEntry;
    use crate::pst::primitives::{BlockId, NodeId};

    fn folder(name: &str, key: &str, node: Option<&str>) -> FolderRecord {
        FolderRecord {
            pst_id: "pst-test".to_string(),
            folder_key: key.to_string(),
            parent_folder_key: None,
            folder_path: format!("/{name}"),
            folder_name: name.to_string(),
            folder_node_id: node.map(str::to_string),
            item_count_total: None,
            child_folder_count: None,
            status: "folder_test".to_string(),
            item_count_unread: None,
            item_count_associated: None,
            has_subfolders: None,
            folder_role: None,
        }
    }

    fn entry(node_id: u64) -> NbtEntry {
        NbtEntry {
            node_id: NodeId(node_id),
            data_block_id: BlockId(0),
            subnode_block_id: None,
            parent_node_id: None,
        }
    }

    #[test]
    fn preserves_source_identity_for_duplicate_display_names() {
        let folders = vec![
            folder("same", "folder-a", Some("node_22")),
            folder("same", "folder-b", Some("node_42")),
        ];
        let candidates = vec![entry(0x24), entry(0x44)];
        let mut ownership = HashMap::new();
        for node_id in [0x24, 0x44] {
            ownership.insert(
                NodeId(node_id),
                MessageOwnershipResolution::Unresolved {
                    status: "message_table_membership_absent".to_string(),
                },
            );
        }
        let envelopes = build_item_envelopes(
            "pst-test",
            &folders,
            &candidates,
            &candidates,
            &ownership,
            &[],
            &[],
        );
        let keys: Vec<_> = envelopes
            .iter()
            .filter(|envelope| envelope.record_kind == EnvelopeRecordKind::Item)
            .map(|envelope| envelope.envelope_key.clone())
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert!(envelopes
            .iter()
            .filter(|envelope| envelope.record_kind == EnvelopeRecordKind::Item)
            .all(|envelope| {
                envelope.item_kind == Some(ItemKind::Other)
                    && envelope.visibility == ItemVisibility::Visible
                    && envelope.routing_status == "unavailable_missing_item_class"
            }));
    }

    #[test]
    fn preserves_ambiguous_ownership_as_unavailable() {
        let candidates = vec![entry(0x24)];
        let mut ownership = HashMap::new();
        ownership.insert(
            NodeId(0x24),
            MessageOwnershipResolution::Ambiguous {
                status: "message_table_membership_ambiguous".to_string(),
            },
        );
        let envelopes = build_item_envelopes(
            "pst-test",
            &[],
            &candidates,
            &candidates,
            &ownership,
            &[],
            &[],
        );
        let envelope = envelopes
            .iter()
            .find(|envelope| envelope.source.node_id.as_deref() == Some("node_24"))
            .unwrap();
        assert_eq!(envelope.extraction_status, "unavailable_ambiguous_owner");
        assert_eq!(envelope.parent_envelope_key, None);
    }

    #[test]
    fn classifies_unmapped_source_entries_as_explicit_other() {
        let entries = vec![entry(0x21)];
        let envelopes =
            build_item_envelopes("pst-test", &[], &entries, &[], &HashMap::new(), &[], &[]);
        let envelope = &envelopes[0];
        assert_eq!(envelope.item_kind, Some(ItemKind::Other));
        assert_eq!(envelope.visibility, ItemVisibility::Unknown);
        assert_eq!(
            envelope.extraction_status,
            "skipped_unclassified_source_entry"
        );
        assert_eq!(
            envelope.routing_status,
            "unavailable_unclassified_source_entry"
        );
    }

    #[test]
    fn reconciles_routing_statuses_into_deterministic_folder_counts() {
        let folders = vec![folder("inbox", "folder-a", None)];
        let mut items = Vec::new();
        for (status, ordinal) in [
            ("routed_email", 0),
            ("filtered_associated", 1),
            ("skipped_unknown_item_class", 2),
            ("unavailable_missing_item_class", 3),
            ("failed_duplicate_source_identity", 4),
        ] {
            items.push(ItemEnvelope {
                envelope_key: format!("item-{ordinal}"),
                record_kind: EnvelopeRecordKind::Item,
                source: ItemEnvelopeSource {
                    pst_id: "pst-test".to_string(),
                    descriptor_id: Some(format!("node-{ordinal}")),
                    node_id: Some(format!("node-{ordinal}")),
                    folder_id: Some("folder-a".to_string()),
                    ordinal,
                },
                parent_envelope_key: Some("folder-a".to_string()),
                child_envelope_keys: Vec::new(),
                folder_path: "/inbox".to_string(),
                visibility: ItemVisibility::Visible,
                item_kind: Some(ItemKind::Other),
                message_class: None,
                classification_confidence: "test".to_string(),
                provenance_status: "test".to_string(),
                extraction_status: "test".to_string(),
                routing_status: status.to_string(),
                raw_evidence_refs: Vec::new(),
            });
        }
        assert_eq!(
            build_item_routing_counts(&folders, &items),
            vec![ItemRoutingCountRecord {
                folder_key: Some("folder-a".to_string()),
                folder_path: "/inbox".to_string(),
                item_count: 5,
                emitted_count: 1,
                filtered_count: 1,
                skipped_count: 1,
                unavailable_count: 1,
                failed_count: 1,
                associated_item_count: 0,
                deleted_item_count: 0,
                // A root-like folder without a node has nothing to reconcile.
                count_status: "not_applicable_root".to_string(),
            }]
        );
    }

    fn owned(folder_key: &str) -> MessageOwnershipResolution {
        MessageOwnershipResolution::Resolved(crate::pst::message_ownership::ResolvedMessageOwner {
            folder_key: folder_key.to_string(),
            folder_path: format!("/{folder_key}"),
            status: "message_table_membership_exact".to_string(),
        })
    }

    #[test]
    fn items_under_the_store_wastebasket_are_deleted_and_filtered_by_default() {
        let mut wastebasket = folder("Éléments supprimés", "trash", Some("node_8062"));
        wastebasket.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        wastebasket.item_count_total = Some(1);
        wastebasket.item_count_associated = Some(1);
        wastebasket.has_subfolders = Some(true);
        wastebasket.child_folder_count = Some(1);
        let mut nested = folder("old", "trash-old", Some("node_8102"));
        nested.parent_folder_key = Some("trash".to_string());
        nested.item_count_total = Some(1);
        let mut inbox = folder("Inbox", "inbox", Some("node_8082"));
        inbox.item_count_total = Some(2);
        inbox.has_subfolders = Some(true);
        inbox.child_folder_count = Some(0);
        // A parent cycle that never reaches the wastebasket marks nothing.
        let mut loop_a = folder("a", "loop-a", Some("node_8122"));
        loop_a.parent_folder_key = Some("loop-b".to_string());
        let mut loop_b = folder("b", "loop-b", Some("node_8142"));
        loop_b.parent_folder_key = Some("loop-a".to_string());
        let folders = vec![wastebasket, nested, inbox, loop_a, loop_b];
        // 0x..04 is a normal message node, 0x..08 an associated one.
        // Each names its folder in the node index, as a folder's message does.
        let child = |node, parent| NbtEntry {
            parent_node_id: Some(NodeId(parent)),
            ..entry(node)
        };
        let candidates = vec![
            child(0x200004, 0x8062),
            child(0x200008, 0x8062),
            child(0x200024, 0x8102),
            child(0x200044, 0x8082),
        ];
        let mut ownership = HashMap::new();
        ownership.insert(NodeId(0x200004), owned("trash"));
        ownership.insert(NodeId(0x200008), owned("trash"));
        ownership.insert(NodeId(0x200024), owned("trash-old"));
        ownership.insert(NodeId(0x200044), owned("inbox"));
        let mut items =
            build_item_envelopes("pst-test", &folders, &[], &candidates, &ownership, &[], &[]);
        let visibility = |items: &[ItemEnvelope], key: &str| {
            items
                .iter()
                .find(|item| {
                    item.source.node_id.as_deref() == Some(key) || item.envelope_key == key
                })
                .unwrap()
                .visibility
        };
        assert_eq!(visibility(&items, "trash"), ItemVisibility::Deleted);
        assert_eq!(visibility(&items, "trash-old"), ItemVisibility::Deleted);
        assert_eq!(visibility(&items, "inbox"), ItemVisibility::Visible);
        assert_eq!(visibility(&items, "loop-a"), ItemVisibility::Visible);
        assert_eq!(visibility(&items, "node_200004"), ItemVisibility::Deleted);
        assert_eq!(visibility(&items, "node_200024"), ItemVisibility::Deleted);
        assert_eq!(
            visibility(&items, "node_200008"),
            ItemVisibility::Associated
        );
        assert_eq!(visibility(&items, "node_200044"), ItemVisibility::Visible);

        let status = |items: &[ItemEnvelope], node: &str| {
            items
                .iter()
                .find(|item| item.source.node_id.as_deref() == Some(node))
                .unwrap()
                .routing_status
                .clone()
        };
        let email = ItemRoutingPolicy {
            item_type_filter: ItemTypeFilter::Email,
            ..ItemRoutingPolicy::default()
        };
        apply_item_routing_policy(&mut items, email);
        assert_eq!(status(&items, "node_200004"), "filtered_deleted");
        assert_eq!(
            routed_message_keys(&items).len(),
            0,
            "unclassified items are not routed either"
        );
        apply_item_routing_policy(
            &mut items,
            ItemRoutingPolicy {
                include_deleted: true,
                ..email
            },
        );
        assert_ne!(status(&items, "node_200004"), "filtered_deleted");

        let counts = build_item_routing_counts(&folders, &items);
        let count = |key: &str| {
            counts
                .iter()
                .find(|count| count.folder_key.as_deref() == Some(key))
                .unwrap()
                .clone()
        };
        let trash = count("trash");
        assert_eq!(trash.item_count, 2);
        assert_eq!(trash.deleted_item_count, 1);
        assert_eq!(trash.associated_item_count, 1);
        assert_eq!(
            trash.count_status,
            "counts_reconciled; content=matched; associated=matched; subfolders=matched"
        );
        assert_eq!(
            count("trash-old").count_status,
            "counts_partially_reconciled; content=matched; associated=source_unavailable; subfolders=source_unavailable"
        );
        assert_eq!(
            count("inbox").count_status,
            "counts_differ; content=source_2_decoded_1; associated=source_unavailable; subfolders=source_true_decoded_0"
        );
    }

    #[test]
    fn messages_embedded_in_deleted_mail_are_deleted_at_any_depth() {
        let mut trash = folder("Deleted Items", "trash", Some("node_8062"));
        trash.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        let inbox = folder("Inbox", "inbox", Some("node_8082"));
        let child = |node, parent| NbtEntry {
            parent_node_id: Some(NodeId(parent)),
            ..entry(node)
        };
        let candidates = vec![child(0x200004, 0x8062), child(0x200024, 0x8082)];
        let mut ownership = HashMap::new();
        ownership.insert(NodeId(0x200004), owned("trash"));
        ownership.insert(NodeId(0x200024), owned("inbox"));
        let mut items = build_item_envelopes(
            "pst-test",
            &[trash, inbox],
            &[],
            &candidates,
            &ownership,
            &[],
            &[],
        );
        let key = |node: &str| {
            items
                .iter()
                .find(|item| item.source.node_id.as_deref() == Some(node))
                .unwrap()
                .envelope_key
                .clone()
        };
        let (deleted, kept) = (key("node_200004"), key("node_200024"));
        // Embedded children sit on the root, so they are found by key.
        let template = items
            .iter()
            .find(|item| item.envelope_key == kept)
            .unwrap()
            .clone();
        for child in ["child", "grandchild", "other"] {
            let mut item = template.clone();
            item.envelope_key = child.to_string();
            item.source.node_id = Some(child.to_string());
            item.parent_envelope_key = None;
            item.visibility = ItemVisibility::Visible;
            items.push(item);
        }
        let edges = [
            (deleted.as_str(), "child"),
            ("child", "grandchild"),
            ("grandchild", "child"),
            (kept.as_str(), "other"),
        ];
        mark_embedded_deleted(&mut items, edges);
        let visibility = |key: &str| {
            items
                .iter()
                .find(|item| item.envelope_key == key)
                .unwrap()
                .visibility
        };
        assert_eq!(visibility("child"), ItemVisibility::Deleted);
        assert_eq!(visibility("grandchild"), ItemVisibility::Deleted);
        assert_eq!(visibility("other"), ItemVisibility::Visible);
        assert!(filtered_deleted_keys(&items).contains("grandchild"));
    }

    #[test]
    fn search_folders_are_not_reconciled_against_owned_items() {
        let mut search = folder("All Mail", "search", Some("node_8063"));
        search.item_count_total = Some(3);
        let unknown = folder("Lost", "lost", Some("node_8102"));
        // One folder key recorded twice gets one bucket that is not reconciled.
        let twice = folder("Twice", "twice", Some("node_8122"));
        let counts = build_item_routing_counts(&[search, unknown, twice.clone(), twice], &[]);
        assert_eq!(counts.len(), 3);
        let status = |key: &str| {
            counts
                .iter()
                .find(|count| count.folder_key.as_deref() == Some(key))
                .unwrap()
                .count_status
                .clone()
        };
        assert_eq!(status("search"), "not_applicable_search_folder");
        assert_eq!(
            status("lost"),
            "counts_unavailable; content=source_unavailable; associated=source_unavailable; subfolders=source_unavailable"
        );
        assert_eq!(status("twice"), "not_reconciled_duplicate_folder");
    }

    #[test]
    fn a_message_whose_node_names_a_live_folder_is_not_deleted() {
        let mut trash = folder("Deleted Items", "trash", Some("node_8062"));
        trash.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        let mut nested = folder("old", "trash-old", Some("node_8102"));
        nested.parent_folder_key = Some("trash".to_string());
        let inbox = folder("Inbox", "inbox", Some("node_8082"));
        let candidates: Vec<NbtEntry> = [
            (0x200004, Some(0x8082)), // the Inbox
            (0x200024, Some(0x8062)), // the wastebasket itself
            (0x200044, Some(0x8102)), // another deleted folder
            (0x200064, Some(0)),
            (0x200084, None),
            (0x2000a4, Some(0x9992)), // no such folder
        ]
        .into_iter()
        .map(|(node, parent)| NbtEntry {
            parent_node_id: parent.map(NodeId),
            ..entry(node)
        })
        .collect();
        let ownership = candidates
            .iter()
            .map(|candidate| (candidate.node_id, owned("trash")))
            .collect();
        let items = build_item_envelopes(
            "pst-test",
            &[trash, nested, inbox],
            &[],
            &candidates,
            &ownership,
            &[],
            &[],
        );
        let kept: Vec<&str> = items
            .iter()
            .filter(|item| item.visibility == ItemVisibility::Visible)
            .filter_map(|item| {
                let conflict =
                    super::has_status(&item.provenance_status, super::MESSAGE_PARENT_CONFLICT);
                let node = item.source.node_id.as_deref()?;
                (item.record_kind == EnvelopeRecordKind::Item && conflict).then_some(node)
            })
            .collect();
        // A missing or zero parent is no evidence of a deleted folder either.
        assert_eq!(kept.len(), 4, "{kept:?}");
        for node in ["node_200004", "node_200064", "node_200084", "node_2000a4"] {
            assert!(kept.contains(&node), "{node}");
        }
        let deleted = items
            .iter()
            .filter(|item| item.record_kind == EnvelopeRecordKind::Item)
            .filter(|item| item.visibility == ItemVisibility::Deleted)
            .count();
        assert_eq!(deleted, 2);
    }

    #[test]
    fn every_entry_for_a_repeated_message_node_counts_in_either_order() {
        let mut trash = folder("Deleted Items", "trash", Some("node_8062"));
        trash.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        let inbox = folder("Inbox", "inbox", Some("node_8082"));
        let with_parent = |node, parent| NbtEntry {
            parent_node_id: Some(NodeId(parent)),
            ..entry(node)
        };
        let message = with_parent(0x200024, 0x8062);
        // An associated item is folder data either way.
        let associated = with_parent(0x200028, 0x8082);
        let candidates = [message.clone(), associated.clone()];
        let ownership: HashMap<_, _> = candidates
            .iter()
            .map(|candidate| (candidate.node_id, owned("trash")))
            .collect();
        // A repeat naming a live folder, the zero node, or no parent.
        let repeats = [Some(NodeId(0x8082)), Some(NodeId(0)), None].map(|parent| NbtEntry {
            parent_node_id: parent,
            ..entry(0x200024)
        });
        for index in repeats.iter().flat_map(|repeated| {
            [
                vec![message.clone(), repeated.clone(), associated.clone()],
                vec![repeated.clone(), message.clone(), associated.clone()],
            ]
        }) {
            let items = build_item_envelopes(
                "pst-test",
                &[trash.clone(), inbox.clone()],
                // The repeat may lie past the inventory cap.
                &[],
                &candidates,
                &ownership,
                &[],
                &index,
            );
            let item = |node: &str| {
                items
                    .iter()
                    .find(|item| {
                        item.record_kind == EnvelopeRecordKind::Item
                            && item.source.node_id.as_deref() == Some(node)
                    })
                    .unwrap()
            };
            let message = item("node_200024");
            assert_eq!(message.visibility, ItemVisibility::Visible);
            assert!(super::has_status(
                &message.provenance_status,
                super::MESSAGE_PARENT_CONFLICT
            ));
            let associated = item("node_200028");
            assert_eq!(associated.visibility, ItemVisibility::Associated);
            assert!(!super::has_status(
                &associated.provenance_status,
                super::MESSAGE_PARENT_CONFLICT
            ));
        }
    }

    #[test]
    fn a_folder_repeated_only_in_the_node_index_is_not_reconciled() {
        let mut inbox = folder("Inbox", "inbox", Some("node_8082"));
        inbox.item_count_total = Some(0);
        inbox.status = format!("{}; {}", inbox.status, super::FOLDER_NODE_DUPLICATED);
        let counts = build_item_routing_counts(&[inbox], &[]);
        assert_eq!(counts[0].count_status, "not_reconciled_duplicate_folder");
    }

    #[test]
    fn a_duplicated_folder_is_never_marked_deleted() {
        let mut wastebasket = folder("Deleted Items", "trash", Some("node_8062"));
        wastebasket.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        let mut twice = folder("moved", "twice", Some("node_8102"));
        twice.parent_folder_key = Some("trash".to_string());
        let mut child = folder("child", "child", Some("node_8122"));
        child.parent_folder_key = Some("twice".to_string());
        let folders = vec![wastebasket, twice.clone(), twice, child];
        let deleted = super::deleted_folder_keys(&folders);
        assert!(deleted.contains("trash"));
        assert!(!deleted.contains("twice"));
        assert!(!deleted.contains("child"));
    }

    #[test]
    fn included_deleted_mail_routes_like_any_other_mail() {
        let mut wastebasket = folder("Deleted Items", "trash", Some("node_8062"));
        wastebasket.folder_role = Some(super::FOLDER_ROLE_DELETED_ITEMS.to_string());
        let candidates = vec![NbtEntry {
            parent_node_id: Some(NodeId(0x8062)),
            ..entry(0x200004)
        }];
        let mut ownership = HashMap::new();
        ownership.insert(NodeId(0x200004), owned("trash"));
        let message: crate::output::metadata::MessageRecord =
            serde_json::from_value(serde_json::json!({
                "run_id": "run", "pst_id": "pst-test", "folder_key": "trash",
                "message_key": crate::output::ids::message_key("pst-test", "node_200004"),
                "folder_path": "/trash", "message_node_id": "node_200004",
                "message_class": "IPM.Note", "item_type": "IPM.Note",
                "has_text_body": false, "has_html_body": false,
                "has_attachments": false, "attachment_count": 0,
                "metadata_status": "ok", "threading_status": "ok",
                "body_status": "ok", "attachment_status": "ok",
                "extraction_status": "decoded"
            }))
            .expect("minimal message record");
        let mut items = build_item_envelopes(
            "pst-test",
            &[wastebasket],
            &[],
            &candidates,
            &ownership,
            &[message],
            &[],
        );
        let email = ItemRoutingPolicy {
            item_type_filter: ItemTypeFilter::Email,
            ..ItemRoutingPolicy::default()
        };
        apply_item_routing_policy(&mut items, email);
        assert_eq!(super::filtered_deleted_keys(&items).len(), 1);
        assert!(routed_message_keys(&items).is_empty());
        apply_item_routing_policy(
            &mut items,
            ItemRoutingPolicy {
                include_deleted: true,
                ..email
            },
        );
        assert!(super::filtered_deleted_keys(&items).is_empty());
        assert_eq!(routed_message_keys(&items).len(), 1);
    }

    #[test]
    fn applies_typed_filter_without_erasing_item_provenance() {
        let mut items = vec![ItemEnvelope {
            envelope_key: "item-contact".to_string(),
            record_kind: EnvelopeRecordKind::Item,
            source: ItemEnvelopeSource {
                pst_id: "pst-test".to_string(),
                descriptor_id: Some("node-1".to_string()),
                node_id: Some("node-1".to_string()),
                folder_id: Some("folder-a".to_string()),
                ordinal: 0,
            },
            parent_envelope_key: Some("folder-a".to_string()),
            child_envelope_keys: Vec::new(),
            folder_path: "/inbox".to_string(),
            visibility: ItemVisibility::Visible,
            item_kind: Some(ItemKind::Contact),
            message_class: Some("IPM.Contact".to_string()),
            classification_confidence: "test".to_string(),
            provenance_status: "source_verified".to_string(),
            extraction_status: "extracted".to_string(),
            routing_status: "routed_contact".to_string(),
            raw_evidence_refs: vec!["nbt:node-1".to_string()],
        }];
        apply_item_routing_policy(
            &mut items,
            ItemRoutingPolicy {
                item_type_filter: ItemTypeFilter::Email,
                ..ItemRoutingPolicy::default()
            },
        );
        assert_eq!(items[0].routing_status, "filtered_item_type");
        assert_eq!(items[0].provenance_status, "source_verified");
        assert_eq!(items[0].raw_evidence_refs, ["nbt:node-1"]);
    }

    #[test]
    fn projects_only_routed_message_identities_for_typed_outputs() {
        let mut items = Vec::new();
        for (key, status, kind) in [
            ("msg-email", "routed_email", ItemKind::Note),
            ("msg-contact", "filtered_item_type", ItemKind::Contact),
            ("msg-task", "skipped_unsupported_by_readpst", ItemKind::Task),
        ] {
            items.push(ItemEnvelope {
                envelope_key: key.to_string(),
                record_kind: EnvelopeRecordKind::Item,
                source: ItemEnvelopeSource {
                    pst_id: "pst-test".to_string(),
                    descriptor_id: Some(key.to_string()),
                    node_id: Some(key.to_string()),
                    folder_id: Some("folder-a".to_string()),
                    ordinal: items.len() as u64,
                },
                parent_envelope_key: Some("folder-a".to_string()),
                child_envelope_keys: Vec::new(),
                folder_path: "/inbox".to_string(),
                visibility: ItemVisibility::Visible,
                item_kind: Some(kind),
                message_class: None,
                classification_confidence: "test".to_string(),
                provenance_status: "test".to_string(),
                extraction_status: "test".to_string(),
                routing_status: status.to_string(),
                raw_evidence_refs: Vec::new(),
            });
        }

        assert_eq!(
            routed_message_keys(&items).into_iter().collect::<Vec<_>>(),
            vec!["msg-email".to_string()]
        );
    }
}
