use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::eml::materialize_embedded_message_payloads;
use crate::engine::message_folder_ownership::resolve_folder_ownership;
use crate::error::{PstdError, PstdResult, StatusRecord, StatusSeverity};
use crate::output::calendar::build_calendar_records;
use crate::output::cid::build_cid_references;
use crate::output::contact::build_contact_records;
use crate::output::ids;
use crate::output::metadata::{
    AttachmentRecord, BodyRecord, CalendarRecord, CidReferenceRecord, ContactRecord,
    EmbeddedGraphRecord, EvidenceRecord, FolderRecord, HeaderProjectionRecord, ItemEnvelope,
    ItemRoutingCountRecord, ManifestRecord, MessageRecord, MessageReferenceRecord, MimePartRecord,
    NonMailRecord, RecipientRecord, SpecialItemRecord,
};
use crate::output::mime::build_mime_parts;
use crate::output::non_mail::build_non_mail_records;
use crate::output::special::build_special_items;
use crate::pst::attachment_property_context::{
    attachment_payloads_from_property_context_subnodes_with_pool,
    attachment_records_from_property_context_subnodes_with_fallback_charset,
    EmbeddedMessageCandidate,
};
use crate::pst::attachment_table::message_attachment_tables;
use crate::pst::attachments::{
    attachment_table_rows, records_for_uncovered_table_rows, unavailable_attachment_record,
    AttachmentPayload,
};
use crate::pst::bbt::BbtIndex;
use crate::pst::compatibility::{
    attachment_triage_status, decoder_backlog_from_triage_records, decoder_backlog_review_summary,
    decoder_issue_candidates_from_backlog, select_decoder_candidates_for_implementation,
    triage_observed_attachment_layouts, CompatibilityTriageRecord, DecoderBacklogItem,
    DecoderBacklogReviewSummary, DecoderCandidateSelection, DecoderIssueCandidate,
};
use crate::pst::embedded_graph::build_embedded_graph;
use crate::pst::folder_tree::{
    apply_folder_nesting, folder_from_nbt_candidate, is_folder_candidate, root_folder_from_header,
    FolderInventoryRecord,
};
use crate::pst::header::PstHeader;
use crate::pst::header_projection;
use crate::pst::item_envelope::{
    build_item_envelopes, build_item_routing_counts, has_status, mark_embedded_deleted,
    FOLDER_NODE_DUPLICATED, FOLDER_ROLE_DELETED_ITEMS, MESSAGE_PARENT_CONFLICT,
};
use crate::pst::limits::{InputLimits, ParserLimits};
use crate::pst::message_metadata::{message_from_properties, status_row};
use crate::pst::message_ownership::MessageOwnershipResolution;
use crate::pst::message_table::{classify_message_candidate, discover_message_tables};
use crate::pst::messages::{
    body_coverage_report, body_payloads_without_digests, unavailable_body_record,
    unresolved_body_records, BodyPayload,
};
use crate::pst::named_properties::NameToIdMap;
use crate::pst::nbt::{NbtEntry, NbtIndex};
use crate::pst::node_payload::load_node_property_context_with_fallback_charset;
use crate::pst::payload_bytes::{PayloadBytes, PayloadPool};
use crate::pst::primitives::NodeId;
use crate::pst::reader::PstByteReader;
use crate::pst::recipients::message_recipients;
use crate::pst::store::{load_wastebasket, Wastebasket, NID_ROOT_FOLDER};
use crate::pst::subnodes::{subnode_decode_plans, subnode_references_from_index, SubnodeReference};
use crate::pst::tc_extraction_reporting::finalize_table_probe_collection;
use crate::pst::tc_probe_collection::record_subnode_payload_probe;
use crate::pst::tc_reader::TcSource;
use crate::pst::tc_run_reporting::TcRunProbeCollector;

#[derive(Debug, Clone, Default)]
pub struct MetadataExtractionOutput {
    pub folders: Vec<FolderRecord>,
    pub folder_inventory: Vec<FolderInventoryRecord>,
    pub items: Vec<ItemEnvelope>,
    pub item_routing_counts: Vec<ItemRoutingCountRecord>,
    pub evidence: Vec<EvidenceRecord>,
    pub headers: Vec<HeaderProjectionRecord>,
    pub messages: Vec<MessageRecord>,
    pub recipients: Vec<RecipientRecord>,
    pub message_references: Vec<MessageReferenceRecord>,
    pub bodies: Vec<BodyRecord>,
    pub body_payloads: Vec<BodyPayload>,
    pub embedded_graph: Vec<EmbeddedGraphRecord>,
    pub mime_parts: Vec<MimePartRecord>,
    pub cid_references: Vec<CidReferenceRecord>,
    pub special_items: Vec<SpecialItemRecord>,
    pub contacts: Vec<ContactRecord>,
    pub calendars: Vec<CalendarRecord>,
    pub non_mail: Vec<NonMailRecord>,
    pub attachments: Vec<AttachmentRecord>,
    pub attachment_payloads: Vec<AttachmentPayload>,
    pub compatibility_triage: Vec<CompatibilityTriageRecord>,
    pub decoder_backlog: Vec<DecoderBacklogItem>,
    pub decoder_backlog_review: Vec<DecoderBacklogReviewSummary>,
    pub decoder_issue_candidates: Vec<DecoderIssueCandidate>,
    pub decoder_candidate_selection: Vec<DecoderCandidateSelection>,
    pub manifest: Vec<ManifestRecord>,
    pub issues: Vec<StatusRecord>,
    pub folders_discovered: u64,
    pub messages_discovered: u64,
    pub messages_extracted: u64,
    pub status: String,
}

/// Messages and everything that belongs to them.
#[derive(Debug, Clone, Default)]
pub(super) struct DecodedMessages {
    pub messages: Vec<MessageRecord>,
    pub headers: Vec<HeaderProjectionRecord>,
    pub recipients: Vec<RecipientRecord>,
    pub bodies: Vec<BodyRecord>,
    pub body_payloads: Vec<BodyPayload>,
    pub attachments: Vec<AttachmentRecord>,
    pub attachment_payloads: Vec<AttachmentPayload>,
}

#[derive(Debug, Clone)]
struct FolderDiscoveryOutput {
    folders: Vec<FolderRecord>,
    inventory: Vec<FolderInventoryRecord>,
    folder_key_by_node_identity: HashMap<String, String>,
    issues: Vec<StatusRecord>,
    candidate_count: usize,
    property_loaded_count: usize,
    property_unavailable_count: usize,
    omitted_candidate_count: usize,
    duplicated_folder_nodes: HashSet<String>,
    status: String,
}

impl DecodedMessages {
    /// Hash all payloads decoded without a digest together, then copy each digest to
    /// the payload's own record and to the message's list of records.
    fn fill_digests(&mut self) {
        let mut unhashed: Vec<&PayloadBytes> = self
            .attachment_payloads
            .iter()
            .filter(|payload| payload.record.sha256.is_empty() && !payload.bytes.is_hashed())
            .map(|payload| &payload.bytes)
            .collect();
        unhashed.sort_by_key(|bytes| bytes.allocation());
        unhashed.dedup_by_key(|bytes| bytes.allocation());
        let bodies = || {
            self.body_payloads
                .iter()
                .filter(|body| body.record.sha256.is_empty())
        };
        let inputs: Vec<&[u8]> = unhashed
            .iter()
            .map(|bytes| bytes.as_slice())
            .chain(bodies().map(|body| body.bytes.as_slice()))
            .collect();
        let mut digests = crate::sha256::hex_all(&inputs).into_iter();
        for (bytes, digest) in unhashed.iter().zip(digests.by_ref()) {
            bytes.remember_sha256(digest);
        }

        // Lists hold copies of the payload records in payload order, between records
        // that already have a digest. A list may have dropped some copies.
        let mut copies = self
            .attachments
            .iter_mut()
            .filter(|record| record.sha256.is_empty())
            .peekable();
        for payload in &mut self.attachment_payloads {
            if payload.record.sha256.is_empty() {
                payload.record.sha256 = payload.bytes.sha256().to_string();
                let key = &payload.record.attachment_key;
                if let Some(copy) = copies.next_if(|copy| copy.attachment_key == *key) {
                    copy.sha256.clone_from(&payload.record.sha256);
                }
            }
        }
        assert!(copies.next().is_none(), "attachment record without payload");
        let mut copies = self
            .bodies
            .iter_mut()
            .filter(|record| record.sha256.is_empty())
            .peekable();
        for body in &mut self.body_payloads {
            if body.record.sha256.is_empty() {
                body.record.sha256 = digests.next().expect("one digest per body");
                let key = &body.record.body_key;
                if let Some(copy) = copies.next_if(|copy| copy.body_key == *key) {
                    copy.sha256.clone_from(&body.record.sha256);
                }
            }
        }
        assert!(copies.next().is_none(), "body record without payload");
    }
}

/// Directly decoded messages, with the children embedded in them kept apart.
#[derive(Default)]
struct MessageChunk {
    parents: DecodedMessages,
    children: Vec<DecodedMessages>,
}

struct CompleteMessages {
    rows: DecodedMessages,
    child_count: usize,
    child_payload_count: usize,
}

impl MessageChunk {
    /// Append children after all parents and render the children that parents hold
    /// as attachments. A parent and its children are always in the same chunk.
    fn complete(self) -> CompleteMessages {
        let Self {
            parents: mut rows,
            children,
        } = self;
        let child_count = children.iter().map(|child| child.messages.len()).sum();
        for mut child in children {
            rows.headers.append(&mut child.headers);
            rows.messages.append(&mut child.messages);
            rows.recipients.append(&mut child.recipients);
            rows.bodies.append(&mut child.bodies);
            rows.body_payloads.append(&mut child.body_payloads);
            rows.attachments.append(&mut child.attachments);
            rows.attachment_payloads
                .append(&mut child.attachment_payloads);
        }
        rows.fill_digests();
        let child_payload_count = materialize_embedded_message_payloads(
            &mut rows.attachments,
            &mut rows.attachment_payloads,
            &rows.messages,
            &rows.recipients,
            &rows.body_payloads,
        );
        CompleteMessages {
            rows,
            child_count,
            child_payload_count,
        }
    }
}

/// Messages decoded before they are handed on. Small batches also balance workers
/// when message sizes differ.
const DECODE_BATCH: usize = 32;

/// Decode batches on up to `jobs` threads. Each worker passes its batch to `sink`
/// before taking another, so only unfinished batches are held in memory.
fn decode_batches(
    entries: &[NbtEntry],
    jobs: usize,
    sink: &dyn MessageSink,
    decode: impl Fn(&[NbtEntry]) -> MessageChunk + Sync,
) -> PstdResult<()> {
    let next = AtomicUsize::new(0);
    let run = || -> PstdResult<()> {
        let stop = StopOnDrop(sink);
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(batch) = entries.chunks(DECODE_BATCH).nth(index) else {
                std::mem::forget(stop);
                return Ok(());
            };
            if let Err(error) = sink.add(index, decode(batch).complete().rows) {
                // Nothing will be published, so stop the other workers early.
                next.store(entries.len(), Ordering::Relaxed);
                return Err(error);
            }
        }
    };
    let workers = jobs.min(entries.len().div_ceil(DECODE_BATCH));
    std::thread::scope(|scope| {
        let others = (1..workers).map(|_| scope.spawn(run)).collect::<Vec<_>>();
        run()?;
        for other in others {
            other.join().expect("message decoder panicked")?;
        }
        Ok(())
    })
}

#[derive(Default)]
struct DecodeStats {
    issues: Vec<StatusRecord>,
    evidence: Vec<EvidenceRecord>,
    /// Appointment fields by message key, from archive-path named properties.
    appointments: Vec<(String, crate::pst::appointment::AppointmentFields)>,
    contacts: Vec<(String, crate::pst::contact::ContactFields)>,
    table_probe_collector: TcRunProbeCollector,
    compatibility_triage: Vec<CompatibilityTriageRecord>,
    subnode_decode_attempts: usize,
    subnode_decoded_blocks: usize,
    subnode_child_references: usize,
    subnode_recursive_child_decodes: usize,
    subnode_unsupported_layouts: usize,
    attachment_table_parse_errors: usize,
    fixture_backed_decoder_hits: usize,
    compatibility_follow_up_count: usize,
    pq6_property_loaded_messages: usize,
    pq6_property_unavailable_messages: usize,
    pq6_selected_property_count: usize,
    pq6_unknown_property_count: usize,
    pq6_decode_error_count: usize,
    pq6_body_supported_property_messages: usize,
    pq6_body_payload_messages: usize,
    pq6_body_payload_records: usize,
    pq6_body_fallback_records: usize,
    pq6_text_body_property_messages: usize,
    pq6_html_body_property_messages: usize,
    pq6_rtf_body_property_messages: usize,
    pq14_message_subnode_probe_attempts: usize,
    pq14_message_subnode_blocks: usize,
    pq14_message_subnode_failures: usize,
    pq14_message_subnode_unsupported_layouts: usize,
}

pub fn extract_metadata(
    input_path: &str,
    run_id: &str,
    pst_id: &str,
) -> PstdResult<MetadataExtractionOutput> {
    extract_metadata_with_fallback_charset(input_path, run_id, pst_id, None)
}

pub fn extract_metadata_with_fallback_charset(
    input_path: &str,
    run_id: &str,
    pst_id: &str,
    fallback_charset: Option<&str>,
) -> PstdResult<MetadataExtractionOutput> {
    extract_metadata_with_limits(
        input_path,
        run_id,
        pst_id,
        fallback_charset,
        ParserLimits::default(),
        InputLimits::default().max_candidate_items,
        None,
    )
}

/// Receives complete messages from any worker.
pub(super) trait MessageSink: Sync {
    /// Batches are numbered from 0 in message order without gaps. They are taken by
    /// workers in that order but may arrive in any order.
    fn add(&self, batch: usize, rows: DecodedMessages) -> PstdResult<()>;

    /// A worker failed or panicked, so its batch may never arrive.
    fn stop(&self) {}
}

impl<F: Fn(usize, DecodedMessages) -> PstdResult<()> + Sync> MessageSink for F {
    fn add(&self, batch: usize, rows: DecodedMessages) -> PstdResult<()> {
        self(batch, rows)
    }
}

struct StopOnDrop<'a>(&'a dyn MessageSink);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Decode a mailbox for direct output. Every message goes to `sink` exactly once and
/// is not kept. Returns the issues found.
pub(super) fn stream_messages(
    input_path: &str,
    run_id: &str,
    pst_id: &str,
    jobs: usize,
    sink: &dyn MessageSink,
) -> PstdResult<Vec<StatusRecord>> {
    let output = extract_metadata_with_limits(
        input_path,
        run_id,
        pst_id,
        None,
        ParserLimits::default(),
        InputLimits::default().max_candidate_items,
        Some((jobs, sink)),
    )?;
    Ok(output.issues)
}

fn extract_metadata_with_limits(
    input_path: &str,
    run_id: &str,
    pst_id: &str,
    fallback_charset: Option<&str>,
    limits: ParserLimits,
    max_candidate_items: usize,
    files: Option<(usize, &dyn MessageSink)>,
) -> PstdResult<MetadataExtractionOutput> {
    let reader = PstByteReader::open(input_path)?;
    let header = PstHeader::parse(&reader)?;
    let bbt = BbtIndex::load_root_with_limits_for_variant(
        &reader,
        header.roots.bbt_root,
        limits,
        header.variant,
    )
    .map_err(|error| unreadable_index("block (BBT)", error))?;
    let nbt = NbtIndex::load_root_with_limits_for_variant(
        &reader,
        header.roots.nbt_root,
        limits,
        header.variant,
    )
    .map_err(|error| unreadable_index("node (NBT)", error))?;
    // Every mailbox has nodes and blocks, even one without messages. Extracting nothing
    // from an index without entries must not look like success.
    for (tree, empty) in [
        (
            "block (BBT)",
            bbt.entries.is_empty() && !bbt.page_limit_reached,
        ),
        (
            "node (NBT)",
            nbt.entries.is_empty() && !nbt.page_limit_reached,
        ),
    ] {
        if empty {
            return Err(unreadable_index(tree, "it has no readable entries"));
        }
    }

    let (mut root_folder, mut root_inventory) = root_folder_from_header(pst_id, &header);
    let mut issues = Vec::new();
    // Limit warnings are recorded first so the diagnostic budget cannot drop them.
    for (tree, page_limit_reached) in [
        ("BBT", bbt.page_limit_reached),
        ("NBT", nbt.page_limit_reached),
    ] {
        if page_limit_reached {
            issues.push(warning(
                run_id,
                "btree_page_limit_reached",
                format!(
                    "{tree} traversal stopped at the {}-page limit; blocks or nodes beyond it are not indexed and extraction is incomplete.",
                    limits.max_btree_pages
                ),
            ));
        }
    }
    for (tree, damaged_pages) in [
        ("block (BBT)", bbt.damaged_pages),
        ("node (NBT)", nbt.damaged_pages),
    ] {
        if damaged_pages > 0 {
            issues.push(warning(
                run_id,
                INDEX_DAMAGED,
                format!(
                    "the {tree} index is partly damaged (pages damaged or not reachable: {damaged_pages}), so emails, folders or attachments may be missing"
                ),
            ));
        }
    }
    let message_references: Vec<MessageReferenceRecord> = Vec::new();
    let mut stats = DecodeStats::default();
    let archive = files.is_none();
    // Local named-property IDs differ per PST; translate them through this
    // PST's own Name-to-ID map. Only archive evidence uses it today.
    let named_properties = if archive {
        let map = NameToIdMap::load(&reader, &bbt, &nbt, limits);
        stats
            .evidence
            .push(crate::pst::evidence::name_to_id_map_record(pst_id, &map));
        map
    } else {
        NameToIdMap::absent()
    };
    let subnode_report = subnode_references_from_index(&nbt);
    // First reference per node wins, matching the previous per-message linear search.
    let mut subnode_reference_by_node = HashMap::with_capacity(subnode_report.references.len());
    for reference in &subnode_report.references {
        subnode_reference_by_node
            .entry(reference.node_id)
            .or_insert(reference);
    }
    let metadata_status = if nbt.entries.is_empty() {
        "metadata_root_only".to_string()
    } else {
        "metadata_candidates_from_message_nodes".to_string()
    };

    let folder_discovery = discover_folder_hierarchy(
        &reader,
        &bbt,
        &nbt,
        limits,
        run_id,
        pst_id,
        &root_folder.folder_key,
        fallback_charset,
        max_candidate_items,
    );
    if folder_discovery.omitted_candidate_count > 0 {
        issues.push(warning(
            run_id,
            "folder_candidate_limit_reached",
            format!(
                "Decoded the first {max_candidate_items} folder candidates; {} further candidates were not decoded.",
                folder_discovery.omitted_candidate_count
            ),
        ));
    }
    issues.extend(folder_discovery.issues.clone());
    let discovered_child_folders = folder_discovery.folders.len() as u64;
    root_folder.child_folder_count = Some(discovered_child_folders);
    root_inventory.child_folder_count = Some(discovered_child_folders);
    root_folder.status = format!("{}; {}", root_folder.status, folder_discovery.status);
    root_inventory.inventory_status = format!(
        "{}; {}",
        root_inventory.inventory_status, folder_discovery.status
    );
    let mut folders = Vec::with_capacity(1 + folder_discovery.folders.len());
    folders.push(root_folder.clone());
    folders.extend(folder_discovery.folders.clone());
    // Child counts come from the decoded tree; the root already has its own.
    // Distinct child keys, so a child recorded twice is counted once.
    let mut child_keys: HashMap<String, HashSet<String>> = HashMap::new();
    for folder in &folders {
        if let Some(parent) = &folder.parent_folder_key {
            child_keys
                .entry(parent.clone())
                .or_default()
                .insert(folder.folder_key.clone());
        }
    }
    for folder in folders.iter_mut().skip(1) {
        folder.child_folder_count = Some(
            child_keys
                .get(&folder.folder_key)
                .map_or(0, |children| children.len() as u64),
        );
    }
    let wastebasket = load_wastebasket(&reader, &bbt, &nbt, limits);
    match wastebasket.folder() {
        Some((node, subtree)) => {
            let identity = format!("node_{:x}", node.0);
            let subtree_identity = format!("node_{:x}", subtree.0);
            let inside = subtree_below_root(&nbt.entries, subtree)
                && within_folder(
                    &folders,
                    &identity,
                    &subtree_identity,
                    &folder_discovery.duplicated_folder_nodes,
                );
            let mut matches = folders
                .iter_mut()
                .filter(|folder| folder.folder_node_id.as_deref() == Some(identity.as_str()));
            let duplicated = folder_discovery.duplicated_folder_nodes.contains(&identity);
            match (matches.next(), matches.next()) {
                // The wastebasket is inside the mailbox, so naming it cannot
                // hide mail outside it.
                (Some(_), None) if !duplicated && !inside => {
                    issues.push(StatusRecord::info(
                        run_id,
                        "wastebasket_outside_ipm_subtree",
                        format!(
                            "The store names {identity} as Deleted Items, but it is not a decoded folder below the mailbox top {subtree_identity}, or the node index does not place that top under the one root folder, so no item is marked deleted."
                        ),
                    ));
                }
                (Some(folder), None) if !duplicated => {
                    folder.folder_role = Some(FOLDER_ROLE_DELETED_ITEMS.to_string());
                    folder.status = format!("{}; {}", folder.status, wastebasket.status());
                }
                // Two folder records for one node cannot say which subtree is
                // Deleted Items, so neither is marked.
                (Some(_), _) => issues.push(StatusRecord::info(
                    run_id,
                    "wastebasket_folder_ambiguous",
                    format!(
                        "The store names {identity} as Deleted Items, but that folder node is recorded more than once, so no item is marked deleted."
                    ),
                )),
                (None, _) => issues.push(StatusRecord::info(
                    run_id,
                    "wastebasket_folder_not_decoded",
                    format!(
                        "The store names {identity} as Deleted Items, but no decoded folder has that node, so no item is marked deleted."
                    ),
                )),
            }
        }
        None => {
            let code = match wastebasket {
                Wastebasket::Rejected(_) => "wastebasket_unverified",
                _ => "wastebasket_absent",
            };
            issues.push(StatusRecord::info(
                run_id,
                code,
                format!(
                    "Deleted Items could not be identified from the store ({}), so no item is marked deleted.",
                    wastebasket.status()
                ),
            ));
        }
    }
    let mut folder_inventory = Vec::with_capacity(1 + folder_discovery.inventory.len());
    folder_inventory.push(root_inventory.clone());
    folder_inventory.extend(folder_discovery.inventory.clone());
    for record in folder_inventory.iter_mut().skip(1) {
        record.child_folder_count = Some(
            child_keys
                .get(&record.folder_key)
                .map_or(0, |children| children.len() as u64),
        );
    }

    let message_table_discovery =
        discover_message_tables(&nbt, &folder_discovery.folder_key_by_node_identity);
    let message_membership_status = message_table_discovery.message_membership_status();
    let folder_path_by_key: HashMap<_, _> = folders
        .iter()
        .map(|folder| (folder.folder_key.clone(), folder.folder_path.clone()))
        .collect();
    let ownership_report = resolve_folder_ownership(
        &reader,
        &bbt,
        &nbt,
        &message_table_discovery,
        &folder_path_by_key,
        limits,
    );
    for diagnostic in &ownership_report.diagnostics {
        issues.push(StatusRecord::info(
            run_id,
            "vertical37_message_folder_ownership",
            diagnostic.clone(),
        ));
    }

    if !nbt.entries.is_empty() {
        let non_message_entries = nbt
            .entries
            .len()
            .saturating_sub(message_table_discovery.message_candidate_count());
        if non_message_entries > 0 {
            issues.push(StatusRecord::info(
                run_id,
                "pq5_non_message_nbt_entries_excluded",
                format!(
                    "Excluded {non_message_entries} decoded NBT entries from message output because they are not normal or associated message nodes."
                ),
            ));
        }
        issues.push(StatusRecord::info(
            run_id,
            "pq5_message_membership_status",
            format!(
                "Message table discovery status: {}; {}",
                message_table_discovery.status, message_membership_status
            ),
        ));
    }

    if nbt.entries.is_empty() {
        issues.push(StatusRecord::info(
            run_id,
            "m3_metadata_root_only",
            "Folder root was emitted, but node index entries were unavailable for message metadata.",
        ));
    } else {
        let omitted_message_candidates = message_table_discovery
            .message_candidates
            .len()
            .saturating_sub(max_candidate_items);
        if omitted_message_candidates > 0 {
            // Inserted first so the diagnostic budget cannot drop it.
            issues.insert(
                0,
                warning(
                run_id,
                "message_candidate_limit_reached",
                format!(
                    "Extracted the first {max_candidate_items} message candidates; {omitted_message_candidates} further candidates were not extracted."
                ),
                ),
            );
        }
    }

    let pool = PayloadPool::default();
    // Each worker owns its rows. Only the canonical path collects archive diagnostics.
    let decode = |entries: &[NbtEntry], stats: &mut DecodeStats| {
        let mut messages = Vec::with_capacity(entries.len());
        let mut headers = header_projection::HeaderBatch::new(entries.len());
        let mut bodies = Vec::new();
        let mut recipients = Vec::new();
        let mut body_payloads = Vec::new();
        let mut attachments = Vec::new();
        let mut attachment_payloads = Vec::new();
        let mut embedded_message_outputs = Vec::new();
        let evidence = &mut stats.evidence;
        let issues = &mut stats.issues;
        for entry in entries {
            let (owner_folder_key, owner_folder_path, ownership_status) =
                match ownership_report.resolutions.get(&entry.node_id) {
                    Some(MessageOwnershipResolution::Resolved(owner)) => (
                        owner.folder_key.as_str(),
                        owner.folder_path.as_str(),
                        owner.status.clone(),
                    ),
                    Some(MessageOwnershipResolution::Unresolved { status })
                    | Some(MessageOwnershipResolution::Ambiguous { status }) => {
                        ("", "", status.clone())
                    }
                    None => ("", "", "message_table_membership_absent".to_string()),
                };
            let candidate_status = classify_message_candidate(entry)
                .map(|candidate| {
                    format!(
                        "{}; {}; {}",
                        candidate.membership_status, message_membership_status, ownership_status
                    )
                })
                .unwrap_or_else(|| format!("{}; {}", message_membership_status, ownership_status));
            let reference = subnode_reference_by_node.get(&entry.node_id).copied();
            match crate::pst::node_payload::load_message_properties(
                &reader,
                &bbt,
                entry,
                limits,
                fallback_charset,
                reference,
                archive,
            ) {
                Ok((properties, is_heap, reader)) => {
                    let subnodes =
                        reference.zip(reader.message_blocks().map(|blocks| blocks.loaded()));
                    stats.pq6_property_loaded_messages += 1;
                    stats.pq6_selected_property_count += properties.selected_property_count;
                    stats.pq6_unknown_property_count += properties.unknown_property_count;
                    stats.pq6_decode_error_count += properties.decode_error_count;
                    let selected_charset = Some(properties.charset_resolution.charset.as_str());

                    let mut message = crate::pst::message_metadata::message_fields(
                        run_id,
                        pst_id,
                        owner_folder_key,
                        owner_folder_path,
                        entry.node_id,
                        &properties.context,
                        selected_charset,
                    );
                    headers.project(&message.message_key, &properties.context);
                    // Appointment fields live in named properties, which only
                    // the archive path keeps and can translate.
                    if archive
                        && message
                            .message_class
                            .as_deref()
                            .is_some_and(crate::output::calendar::is_appointment_class)
                    {
                        stats.appointments.push((
                            message.message_key.clone(),
                            crate::pst::appointment::appointment_fields(
                                &properties.context,
                                &named_properties,
                                selected_charset,
                            ),
                        ));
                    }
                    // So do most contact fields.
                    if archive
                        && message
                            .message_class
                            .as_deref()
                            .is_some_and(crate::output::contact::is_contact_class)
                    {
                        stats.contacts.push((
                            message.message_key.clone(),
                            crate::pst::contact::contact_fields(
                                &properties.context,
                                &named_properties,
                                selected_charset,
                            ),
                        ));
                    }
                    if archive {
                        evidence.extend(crate::pst::evidence::property_records(
                            &message.message_key,
                            entry.node_id,
                            entry.data_block_id,
                            &properties.context,
                            selected_charset,
                            &named_properties,
                        ));
                    }
                    let loaded_body_payloads =
                        body_payloads_without_digests(&message.message_key, &properties.context);
                    let body_report =
                        body_coverage_report(&properties.context, &loaded_body_payloads);
                    let unresolved_body_records =
                        unresolved_body_records(&message.message_key, &body_report);
                    if body_report.supported_body_property_count > 0 {
                        stats.pq6_body_supported_property_messages += 1;
                    }
                    if body_report.text_property_present {
                        stats.pq6_text_body_property_messages += 1;
                    }
                    if body_report.html_property_present {
                        stats.pq6_html_body_property_messages += 1;
                    }
                    if body_report.rtf_property_present {
                        stats.pq6_rtf_body_property_messages += 1;
                    }
                    stats.pq6_body_payload_records += body_report.extracted_payload_count;
                    stats.pq6_body_fallback_records += body_report.fallback_record_count;

                    if loaded_body_payloads.is_empty() {
                        message.extraction_status = properties.metadata_only_status();
                        message.body_status = body_report.status.clone();
                        if unresolved_body_records.is_empty() {
                            bodies.push(unavailable_body_record(
                                &message.message_key,
                                "text",
                                &body_report.status,
                            ));
                        } else {
                            bodies.extend(unresolved_body_records);
                        }
                    } else {
                        stats.pq6_body_payload_messages += 1;
                        message.has_text_body = loaded_body_payloads
                            .iter()
                            .any(|payload| payload.record.body_type == "text");
                        message.has_html_body = loaded_body_payloads
                            .iter()
                            .any(|payload| payload.record.body_type == "html");
                        message.body_status = body_report.status;
                        message.extraction_status = "metadata_and_payload".to_string();
                        for payload in loaded_body_payloads {
                            bodies.push(payload.record.clone());
                            body_payloads.push(payload);
                        }
                        bodies.extend(unresolved_body_records);
                    }

                    // A message whose own property context is not a real heap is
                    // unreadable; its subnodes must not be presented as its content.
                    let tc_source = is_heap.then_some(TcSource {
                        reader: &reader,
                        bbt: &bbt,
                        limits,
                    });
                    if let (true, Some(source), Some(reference)) = (archive, tc_source, reference) {
                        evidence.extend(message_table_evidence(
                            &message.message_key,
                            source,
                            reference,
                            selected_charset,
                            &named_properties,
                        ));
                    }
                    let mut already_probed = false;
                    let mut message_property_has_attachments = message.has_attachments;
                    if !message_property_has_attachments {
                        if let Some((reference, loaded_subnodes)) = subnodes {
                            stats.subnode_decode_attempts += 1;
                            stats.pq14_message_subnode_probe_attempts += 1;
                            if archive {
                                record_subnode_payload_probe(
                                    &mut stats.table_probe_collector,
                                    reference,
                                    &loaded_subnodes.payloads,
                                );
                            }
                            recipients.extend(message_recipient_records(
                                &message.message_key,
                                tc_source,
                                reference.subnode_block_id,
                                selected_charset,
                            ));
                            let (property_context_attachments, _) =
                                attachment_records_from_property_context_subnodes_with_fallback_charset(
                                    &message.message_key,
                                    &loaded_subnodes.payloads,
                                    selected_charset,
                                );
                            message_property_has_attachments =
                                !property_context_attachments.is_empty();
                            message.has_attachments = message_property_has_attachments;
                            stats.subnode_decoded_blocks +=
                                loaded_subnodes.report.decoded_block_count;
                            stats.subnode_child_references +=
                                loaded_subnodes.report.recursive_child_reference_count;
                            stats.subnode_recursive_child_decodes +=
                                loaded_subnodes.report.recursive_child_decode_count;
                            stats.subnode_unsupported_layouts +=
                                loaded_subnodes.layout_report.unsupported_layout_count;
                            stats.pq14_message_subnode_blocks +=
                                loaded_subnodes.report.decoded_block_count;
                            stats.pq14_message_subnode_failures +=
                                loaded_subnodes.report.failed_block_count;
                            stats.pq14_message_subnode_unsupported_layouts +=
                                loaded_subnodes.layout_report.unsupported_layout_count;
                            if archive {
                                issues.push(StatusRecord::info(
                                    run_id,
                                    "pq14_message_subnode_probe",
                                    format!(
                                        "Message-level subnode probe for node_{:x}: pq14_message_subnode_probe; {}; {}",
                                        entry.node_id.0, loaded_subnodes.report.status, loaded_subnodes.layout_report.status
                                    ),
                                ));
                            }
                            already_probed = true;
                        }
                    }

                    if message_property_has_attachments {
                        if let Some((reference, loaded_subnodes)) = subnodes {
                            stats.subnode_decode_attempts += 1;
                            let message_attachment_start = attachments.len();
                            // A filename probe can discover attachments even when
                            // PR_HASATTACH is absent. Reuse its verified tree while
                            // retaining both logical probes in the archive counts.
                            if !already_probed {
                                if archive {
                                    record_subnode_payload_probe(
                                        &mut stats.table_probe_collector,
                                        reference,
                                        &loaded_subnodes.payloads,
                                    );
                                }
                                recipients.extend(message_recipient_records(
                                    &message.message_key,
                                    tc_source,
                                    reference.subnode_block_id,
                                    selected_charset,
                                ));
                            }
                            let (
                                mut property_context_payloads,
                                mut property_context_attachments,
                                mut embedded_message_candidates,
                                attachment_property_report,
                            ) = crate::pst::attachment_property_context::message_attachment_properties(
                                &message.message_key,
                                &loaded_subnodes.payloads,
                                &reader,
                                &bbt,
                                limits,
                                selected_charset,
                                &pool,
                                archive,
                            );
                            for candidate in embedded_message_candidates.drain(..) {
                                embedded_message_outputs.push(recover_embedded_message(
                                    run_id,
                                    pst_id,
                                    &root_folder.folder_key,
                                    &root_folder.folder_path,
                                    candidate,
                                    &mut stats.table_probe_collector,
                                    &reader,
                                    &bbt,
                                    limits,
                                    &pool,
                                    1,
                                ));
                            }
                            stats.subnode_decoded_blocks +=
                                loaded_subnodes.report.decoded_block_count;
                            stats.subnode_child_references +=
                                loaded_subnodes.report.recursive_child_reference_count;
                            stats.subnode_recursive_child_decodes +=
                                loaded_subnodes.report.recursive_child_decode_count;
                            stats.subnode_unsupported_layouts +=
                                loaded_subnodes.layout_report.unsupported_layout_count;
                            let (
                                mut loaded_attachments,
                                mut unavailable_attachment_records,
                                attachment_report,
                            ) = message_attachment_tables(
                                &message.message_key,
                                &loaded_subnodes.payloads,
                                &reader,
                                &bbt,
                                limits,
                                selected_charset,
                                attachment_property_report.filename_record_count > 0,
                            );
                            stats.attachment_table_parse_errors +=
                                attachment_report.parse_error_count;
                            let triage_status = attachment_triage_status(
                                &loaded_subnodes.layout_report,
                                &attachment_report,
                            );
                            if archive {
                                let triage_report = triage_observed_attachment_layouts(
                                    &loaded_subnodes.layout_report,
                                    &attachment_report,
                                );
                                stats.fixture_backed_decoder_hits +=
                                    triage_report.fixture_backed_decoder_count;
                                stats.compatibility_follow_up_count +=
                                    triage_report.follow_up_issue_count;
                                stats.compatibility_triage.push(
                                    CompatibilityTriageRecord::from_report(
                                        run_id,
                                        pst_id,
                                        &message.message_key,
                                        message.message_node_id.clone(),
                                        triage_report,
                                    ),
                                );
                            }

                            let attachment_record_count = loaded_attachments.len()
                                + unavailable_attachment_records.len()
                                + property_context_payloads.len()
                                + property_context_attachments.len();

                            if loaded_attachments.is_empty()
                                && property_context_payloads.is_empty()
                                && property_context_attachments.is_empty()
                            {
                                let status = format!(
                                    "{}; {}; {}; {}",
                                    loaded_subnodes.report.status,
                                    loaded_subnodes.layout_report.status,
                                    attachment_report.status,
                                    triage_status
                                );
                                message.attachment_status = status.clone();
                                message.attachment_count = attachment_record_count as u64;
                                if unavailable_attachment_records.is_empty() {
                                    attachments.push(unavailable_attachment_record(
                                        &message.message_key,
                                        0,
                                        None,
                                        &status,
                                    ));
                                } else {
                                    attachments.append(&mut unavailable_attachment_records);
                                }
                                if archive {
                                    issues.push(StatusRecord::info(
                                        run_id,
                                        "m16_attachment_layout_triage",
                                        format!(
                                        "Attachment compatibility triage for node_{:x}: {status}",
                                        entry.node_id.0
                                    ),
                                    ));
                                }
                            } else {
                                message.attachment_count = attachment_record_count as u64;
                                message.attachment_status = format!(
                                    "{}; {}; {}; {}; property_contexts={}; attachment_records={}; filename_records={}; embedded_messages={}; embedded_message_failures={}; rejected_contexts={}",
                                    loaded_subnodes.report.status,
                                    attachment_report.status,
                                    triage_status,
                                    attachment_property_report.status,
                                    attachment_property_report.property_context_count,
                                    attachment_property_report.attachment_record_count,
                                    attachment_property_report.filename_record_count,
                                    attachment_property_report.embedded_message_count,
                                    attachment_property_report.embedded_message_failure_count,
                                    attachment_property_report.rejected_context_count,
                                );
                                message.extraction_status = if loaded_attachments.is_empty()
                                    && property_context_payloads.is_empty()
                                {
                                    "metadata_body_and_attachment_metadata".to_string()
                                } else {
                                    "metadata_and_payload".to_string()
                                };
                                for payload in property_context_payloads.drain(..) {
                                    attachments.push(payload.record.clone());
                                    attachment_payloads.push(payload);
                                }
                                attachments.append(&mut property_context_attachments);
                                for payload in loaded_attachments.drain(..) {
                                    attachments.push(payload.record.clone());
                                    attachment_payloads.push(payload);
                                }
                                attachments.append(&mut unavailable_attachment_records);
                            }
                            // The attachment table lists every attachment. A row whose
                            // attachment object was unreadable or absent still gets a
                            // record, so the loss is visible downstream.
                            if let Some(rows) = tc_source.and_then(|source| {
                                attachment_table_rows(
                                    source,
                                    reference.subnode_block_id,
                                    selected_charset,
                                )
                            }) {
                                // A lone placeholder stands for "attachments expected,
                                // none read"; the table rows replace it.
                                let placeholder_only = attachments[message_attachment_start..]
                                    .iter()
                                    .all(|record| {
                                        record.filename_original.is_none()
                                            && record.size_bytes == 0
                                            && record.attachment_method.is_none()
                                    });
                                if placeholder_only && !rows.is_empty() {
                                    attachments.truncate(message_attachment_start);
                                }
                                let mut row_only = records_for_uncovered_table_rows(
                                    &message.message_key,
                                    &rows,
                                    &attachments[message_attachment_start..],
                                );
                                if !row_only.is_empty() {
                                    message.attachment_status = format!(
                                        "{}; table_rows_without_attachment={}",
                                        message.attachment_status,
                                        row_only.len()
                                    );
                                    attachments.append(&mut row_only);
                                    message.attachment_count =
                                        (attachments.len() - message_attachment_start) as u64;
                                }
                            }
                        } else {
                            message.attachment_status =
                                "attachment_subnode_reference_absent".to_string();
                            attachments.push(unavailable_attachment_record(
                                &message.message_key,
                                0,
                                None,
                                "attachment_subnode_reference_absent",
                            ));
                        }
                    } else if message.has_attachments {
                        message.extraction_status =
                            "metadata_body_and_attachment_metadata".to_string();
                    } else if let Some((_, loaded)) = subnodes {
                        message.attachment_status = format!(
                            "attachment_payload_property_absent; pq14_message_subnode_probe; {}; {}",
                            loaded.report.status, loaded.layout_report.status
                        );
                    } else {
                        message.attachment_status =
                            "attachment_payload_property_absent".to_string();
                    }

                    message.metadata_status = format!(
                        "property_context_loaded; property_count={}; selected_properties={}; unknown_properties={}; decode_errors={}; pq5_status={}",
                        properties.parsed_property_count,
                        properties.selected_property_count,
                        properties.unknown_property_count,
                        properties.decode_error_count,
                        candidate_status
                    );
                    messages.push(message);
                }
                Err(reason) => {
                    stats.pq6_property_unavailable_messages += 1;
                    stats.pq6_body_fallback_records += 1;
                    let candidate = candidate_message(
                        run_id,
                        pst_id,
                        owner_folder_key,
                        owner_folder_path,
                        entry,
                        &candidate_status,
                    );
                    if archive {
                        evidence.push(crate::pst::evidence::property_failure_record(
                            &candidate.message_key,
                            entry.node_id,
                            entry.data_block_id,
                            &format!("property_context_unavailable; {reason}"),
                        ));
                    }
                    headers
                        .unavailable(&candidate.message_key, "node_property_context_unavailable");
                    bodies.push(unavailable_body_record(
                        &candidate.message_key,
                        "text",
                        "node_property_context_unavailable",
                    ));
                    messages.push(candidate);
                    if archive {
                        issues.push(StatusRecord::info(
                            run_id,
                            "m11_node_payload_unavailable",
                            format!(
                                "Node payload status for node_{:x}: {reason}",
                                entry.node_id.0
                            ),
                        ));
                    }
                }
            }
        }
        MessageChunk {
            parents: DecodedMessages {
                messages,
                headers: headers.finish(),
                recipients,
                bodies,
                body_payloads,
                attachments,
                attachment_payloads,
            },
            children: embedded_message_outputs,
        }
    };
    let entries = &message_table_discovery.message_candidates;
    let entries = &entries[..entries.len().min(max_candidate_items)];
    // A PST without any node entries still reports why it has no messages.
    let status_message = nbt.entries.is_empty().then(|| {
        status_row(
            run_id,
            pst_id,
            &root_folder.folder_key,
            &root_folder.folder_path,
            &metadata_status,
        )
    });
    if let Some((jobs, sink)) = files {
        // The portable seek-based reader shares a cursor across clones.
        let jobs = if cfg!(any(unix, windows)) { jobs } else { 1 };
        decode_batches(entries, jobs, sink, |batch| {
            decode(batch, &mut DecodeStats::default())
        })?;
        if let Some(message) = status_message {
            let rows = DecodedMessages {
                messages: vec![message],
                ..DecodedMessages::default()
            };
            sink.add(entries.len().div_ceil(DECODE_BATCH), rows)?;
        }
        return Ok(MetadataExtractionOutput {
            issues,
            ..Default::default()
        });
    }
    let mut chunk = decode(entries, &mut stats);
    chunk.parents.messages.extend(status_message);
    let CompleteMessages {
        rows:
            DecodedMessages {
                messages,
                headers,
                recipients,
                bodies,
                body_payloads,
                attachments,
                attachment_payloads,
            },
        child_count: embedded_message_count,
        child_payload_count: embedded_message_payload_count,
    } = chunk.complete();
    issues.append(&mut stats.issues);

    let DecodeStats {
        subnode_decode_attempts,
        subnode_decoded_blocks,
        subnode_child_references,
        subnode_recursive_child_decodes,
        subnode_unsupported_layouts,
        attachment_table_parse_errors,
        fixture_backed_decoder_hits,
        compatibility_follow_up_count,
        pq6_property_loaded_messages,
        pq6_property_unavailable_messages,
        pq6_selected_property_count,
        pq6_unknown_property_count,
        pq6_decode_error_count,
        pq6_body_supported_property_messages,
        pq6_body_payload_messages,
        pq6_body_payload_records,
        pq6_body_fallback_records,
        pq6_text_body_property_messages,
        pq6_html_body_property_messages,
        pq6_rtf_body_property_messages,
        pq14_message_subnode_probe_attempts,
        pq14_message_subnode_blocks,
        pq14_message_subnode_failures,
        pq14_message_subnode_unsupported_layouts,
        table_probe_collector,
        compatibility_triage,
        ..
    } = stats;
    let subnode_plans = subnode_decode_plans(&subnode_report.references, limits);
    let mut evidence = subnode_report
        .references
        .iter()
        .map(crate::pst::evidence::subnode_record)
        .collect::<Vec<_>>();

    evidence.append(&mut stats.evidence);
    if embedded_message_payload_count > 0 {
        issues.push(StatusRecord::info(
            run_id,
            "vertical36_embedded_message_payloads",
            format!("Materialised {embedded_message_payload_count} method-5 child EML payload(s)."),
        ));
    }
    let mime_parts = build_mime_parts(
        &messages,
        &bodies,
        &body_payloads,
        &attachments,
        &attachment_payloads,
    );
    let cid_references = build_cid_references(&body_payloads, &attachments);
    let embedded_graph = build_embedded_graph(
        &messages,
        &attachments,
        &body_payloads,
        &attachment_payloads,
    );
    let special_items = build_special_items(&messages, &bodies, &body_payloads);
    let contact_fields: HashMap<String, crate::pst::contact::ContactFields> =
        std::mem::take(&mut stats.contacts).into_iter().collect();
    let contacts = build_contact_records(&messages, &contact_fields);
    let appointments: HashMap<String, crate::pst::appointment::AppointmentFields> =
        std::mem::take(&mut stats.appointments)
            .into_iter()
            .collect();
    let calendars = build_calendar_records(&messages, &appointments);
    let non_mail = build_non_mail_records(&messages, &bodies);

    // The item inventory also covers entries that are never decoded, so it needs its
    // own bound: a crafted index can hold millions of node entries.
    let max_inventory_items = max_candidate_items.saturating_mul(INVENTORY_ITEMS_PER_CANDIDATE);
    let inventory_entries = &nbt.entries[..nbt.entries.len().min(max_inventory_items)];
    let inventory_candidates = &message_table_discovery.message_candidates
        [..message_table_discovery
            .message_candidates
            .len()
            .min(max_inventory_items)];
    let omitted_inventory_entries = nbt.entries.len() - inventory_entries.len();
    let omitted_inventory_candidates =
        message_table_discovery.message_candidates.len() - inventory_candidates.len();
    if omitted_inventory_entries > 0 || omitted_inventory_candidates > 0 {
        issues.insert(
            0,
            warning(
                run_id,
                "item_inventory_limit_reached",
                format!(
                    "Item inventory input is limited to the first {max_inventory_items} node entries and the first {max_inventory_items} message candidates; {omitted_inventory_entries} node entries and {omitted_inventory_candidates} message candidates beyond those limits were not inventoried."
                ),
            ),
        );
    }
    let mut items = build_item_envelopes(
        pst_id,
        &folders,
        inventory_entries,
        inventory_candidates,
        &ownership_report.resolutions,
        &messages,
        &nbt.entries,
    );
    mark_embedded_deleted(
        &mut items,
        // Only edges whose child has one owner: an ambiguous child is never
        // marked deleted on another parent's behalf.
        embedded_graph
            .iter()
            .filter(|edge| {
                matches!(
                    edge.resolution_status.as_str(),
                    "child_message_resolved" | "child_non_email_item"
                )
            })
            .filter_map(|edge| {
                Some((
                    edge.parent_message_key.as_str(),
                    edge.child_message_key.as_deref()?,
                ))
            }),
    );
    let parent_conflicts = items
        .iter()
        .filter(|item| has_status(&item.provenance_status, MESSAGE_PARENT_CONFLICT))
        .count();
    if parent_conflicts > 0 {
        issues.push(StatusRecord::info(
            run_id,
            MESSAGE_PARENT_CONFLICT,
            format!(
                "{parent_conflicts} message(s) are listed in Deleted Items but their node does not name a deleted folder, so they are not marked deleted."
            ),
        ));
    }
    let item_routing_counts = build_item_routing_counts(&folders, &items);
    // First payload per key wins, matching the previous linear searches.
    let mut body_payload_by_key = HashMap::with_capacity(body_payloads.len());
    for payload in &body_payloads {
        body_payload_by_key
            .entry(payload.record.body_key.as_str())
            .or_insert(payload);
    }
    let mut attachment_payload_by_key = HashMap::with_capacity(attachment_payloads.len());
    for payload in &attachment_payloads {
        attachment_payload_by_key
            .entry(payload.record.attachment_key.as_str())
            .or_insert(payload);
    }
    for body in &bodies {
        let payload = body_payload_by_key.get(body.body_key.as_str()).copied();
        evidence.push(crate::pst::evidence::payload_record(
            &body.message_key,
            "body_payload",
            format!("body:{}", body.body_key),
            &body.archive_path,
            payload.map(|value| value.bytes.as_slice()),
            &body.status,
        ));
    }
    for attachment in &attachments {
        let payload = attachment_payload_by_key
            .get(attachment.attachment_key.as_str())
            .copied();
        evidence.push(crate::pst::evidence::payload_record(
            &attachment.message_key,
            "attachment_payload",
            format!("attachment:{}", attachment.attachment_key),
            &attachment.archive_path,
            payload.map(|value| value.bytes.as_slice()),
            &attachment.extraction_status,
        ));
    }
    for contact in &contacts {
        evidence.push(crate::pst::evidence::payload_record(
            &contact.message_key,
            "contact_record",
            format!("contact:{}", contact.contact_key),
            "data/contacts.jsonl",
            None,
            &contact.status,
        ));
    }
    for calendar in &calendars {
        evidence.push(crate::pst::evidence::payload_record(
            &calendar.message_key,
            "calendar_record",
            format!("calendar:{}", calendar.calendar_key),
            "data/calendars.jsonl",
            None,
            &calendar.status,
        ));
    }
    for record in &non_mail {
        evidence.push(crate::pst::evidence::payload_record(
            &record.message_key,
            "non_mail_record",
            format!("non-mail:{}", record.non_mail_key),
            "data/non_mail.jsonl",
            None,
            &record.status,
        ));
    }
    for mime_part in &mime_parts {
        evidence.push(crate::pst::evidence::payload_record(
            &mime_part.message_key,
            "mime_part",
            format!("mime:{}", mime_part.part_key),
            "data/mime_parts.jsonl",
            None,
            &mime_part.status,
        ));
    }
    for cid_reference in &cid_references {
        evidence.push(crate::pst::evidence::payload_record(
            &cid_reference.message_key,
            "cid_reference",
            format!("cid:{}", cid_reference.reference_key),
            "data/cid_references.jsonl",
            None,
            &cid_reference.status,
        ));
    }
    for edge in &embedded_graph {
        evidence.push(crate::pst::evidence::payload_record(
            &edge.parent_message_key,
            "embedded_graph_edge",
            format!("edge:{}", edge.edge_key),
            "data/embedded_graph.jsonl",
            None,
            &edge.status,
        ));
    }
    for special in &special_items {
        evidence.push(crate::pst::evidence::payload_record(
            &special.message_key,
            "special_item",
            format!("special:{}", special.special_key),
            "data/special_items.jsonl",
            None,
            &special.status,
        ));
    }

    let table_probe_summary = finalize_table_probe_collection(run_id, table_probe_collector);
    if let Some(issue) = table_probe_summary.issue.clone() {
        issues.push(issue);
    }
    let table_probe_status = table_probe_summary.progress_status();

    let pq6_status = format!(
        "property_body_coverage; property_loaded_messages={pq6_property_loaded_messages}; property_unavailable_messages={pq6_property_unavailable_messages}; selected_properties={pq6_selected_property_count}; unknown_properties={pq6_unknown_property_count}; decode_errors={pq6_decode_error_count}; body_supported_property_messages={pq6_body_supported_property_messages}; body_payload_messages={pq6_body_payload_messages}; body_payload_records={pq6_body_payload_records}; body_fallback_records={pq6_body_fallback_records}; text_body_property_messages={pq6_text_body_property_messages}; html_body_property_messages={pq6_html_body_property_messages}; rtf_body_property_messages={pq6_rtf_body_property_messages}"
    );
    if message_table_discovery.message_candidate_count() > 0 {
        issues.push(StatusRecord::info(
            run_id,
            "pq6_property_body_coverage",
            format!("PQ6 property/body coverage status: {pq6_status}"),
        ));
    }

    let decoder_backlog = decoder_backlog_from_triage_records(&compatibility_triage);
    let decoder_backlog_review = vec![decoder_backlog_review_summary(
        run_id,
        pst_id,
        &decoder_backlog,
    )];
    let decoder_issue_candidates =
        decoder_issue_candidates_from_backlog(run_id, pst_id, &decoder_backlog);
    let decoder_candidate_selection =
        select_decoder_candidates_for_implementation(run_id, pst_id, &decoder_issue_candidates);

    let mut manifest = base_manifest(
        run_id,
        pst_id,
        &root_folder.folder_key,
        &metadata_status,
        issues.len() as u64,
    );
    for payload in &body_payloads {
        manifest.push(ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: Some(payload.record.message_key.clone()),
            folder_key: None,
            artefact_type: format!("body_{}", payload.record.body_type),
            archive_path: payload.record.archive_path.clone(),
            sha256: Some(payload.record.sha256.clone()),
            size_bytes: Some(payload.record.size_bytes),
            status: payload.record.status.clone(),
            issue_count: 0,
        });
    }
    for payload in &attachment_payloads {
        manifest.push(ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: Some(payload.record.message_key.clone()),
            folder_key: None,
            artefact_type: "attachment".to_string(),
            archive_path: payload.record.archive_path.clone(),
            sha256: Some(payload.record.sha256.clone()),
            size_bytes: Some(payload.record.size_bytes),
            status: payload.record.extraction_status.clone(),
            issue_count: 0,
        });
    }
    if !contacts.is_empty() {
        manifest.push(ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "contacts".to_string(),
            archive_path: "data/contacts.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "contact_projection_available".to_string(),
            issue_count: 0,
        });
    }
    if !calendars.is_empty() {
        manifest.push(ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "calendars".to_string(),
            archive_path: "data/calendars.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "calendar_projection_available".to_string(),
            issue_count: 0,
        });
    }
    if !non_mail.is_empty() {
        manifest.push(ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "non_mail".to_string(),
            archive_path: "data/non_mail.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "non_mail_records_preserved".to_string(),
            issue_count: 0,
        });
    }

    let folders_discovered = folders.len() as u64;
    let messages_discovered = message_table_discovery.message_candidate_count() as u64;
    let messages_extracted = messages.len() as u64;
    let backlog_review_status = decoder_backlog_review[0].review_status.clone();
    let selected_candidate_count = decoder_candidate_selection
        .iter()
        .filter(|selection| selection.selection_status == "selected_for_next_planning")
        .count();
    let pq14_status = format!(
        "message_subnode_probe; attempts={pq14_message_subnode_probe_attempts}; blocks={pq14_message_subnode_blocks}; failures={pq14_message_subnode_failures}; unsupported_layouts={pq14_message_subnode_unsupported_layouts}"
    );
    let status = format!(
        "{}; bbt_status={}; nbt_status={}; pq4_status={}; pq4_folder_candidates={}; pq4_folder_property_loaded={}; pq4_folder_property_unavailable={}; pq5_status={}; pq5_message_candidates={}; pq5_table_candidates={}; pq5_linked_tables={}; pq5_unlinked_tables={}; pq6_status={}; pq14_status={}; pq48_table_probe_status={}; folders_discovered={}; m4_status=recipient_threading_available; m5_status=body_attachment_outputs_available; m10_status=payload_wiring_available; m11_status=extraction_path_integration; m12_status=attachment_subnode_integration; m14_status=recursive_subnode_layout_exploration; m15_status=compatibility_triage_available; m16_status=fixture_backed_decoder_expansion; m17_status=decoder_backlog_reporting; m18_status=decoder_backlog_review_workflow; m19_status=focused_candidate_selection; m23_status=attachment_metadata_fidelity; embedded_messages={embedded_message_count}; body_payloads={}; attachment_payloads={}; attachment_records={}; subnode_references={}; subnode_decode_plans={}; subnode_decode_attempts={}; subnode_decoded_blocks={}; subnode_child_references={}; subnode_recursive_child_decodes={}; subnode_unsupported_layouts={}; attachment_table_parse_errors={}; fixture_backed_decoder_hits={}; compatibility_triage_records={}; compatibility_follow_ups={}; decoder_backlog_items={}; decoder_issue_candidates={}; decoder_candidate_selection={}; selected_decoder_candidates={}; decoder_backlog_review_status={}",
        metadata_status,
        bbt.status,
        nbt.status,
        folder_discovery.status,
        folder_discovery.candidate_count,
        folder_discovery.property_loaded_count,
        folder_discovery.property_unavailable_count,
        message_membership_status,
        message_table_discovery.message_candidate_count(),
        message_table_discovery.table_candidates.len(),
        message_table_discovery.linked_table_count,
        message_table_discovery.unlinked_table_count,
        pq6_status,
        pq14_status,
        table_probe_status,
        folders_discovered,
        body_payloads.len(),
        attachment_payloads.len(),
        attachments.len(),
        subnode_report.subnode_reference_count,
        subnode_plans.len(),
        subnode_decode_attempts,
        subnode_decoded_blocks,
        subnode_child_references,
        subnode_recursive_child_decodes,
        subnode_unsupported_layouts,
        attachment_table_parse_errors,
        fixture_backed_decoder_hits,
        compatibility_triage.len(),
        compatibility_follow_up_count,
        decoder_backlog.len(),
        decoder_issue_candidates.len(),
        decoder_candidate_selection.len(),
        selected_candidate_count,
        backlog_review_status
    );

    Ok(MetadataExtractionOutput {
        folders,
        folder_inventory,
        items,
        item_routing_counts,
        evidence,
        headers,
        messages,
        recipients,
        message_references,
        bodies,
        body_payloads,
        embedded_graph,
        mime_parts,
        cid_references,
        special_items,
        contacts,
        calendars,
        non_mail,
        attachments,
        attachment_payloads,
        compatibility_triage,
        decoder_backlog,
        decoder_backlog_review,
        decoder_issue_candidates,
        decoder_candidate_selection,
        manifest,
        issues,
        folders_discovered,
        messages_discovered,
        messages_extracted,
        status,
    })
}

#[allow(clippy::too_many_arguments)]
fn discover_folder_hierarchy(
    reader: &PstByteReader,
    bbt: &BbtIndex,
    nbt: &NbtIndex,
    limits: ParserLimits,
    run_id: &str,
    pst_id: &str,
    root_folder_key: &str,
    fallback_charset: Option<&str>,
    max_candidates: usize,
) -> FolderDiscoveryOutput {
    let mut folders = Vec::new();
    let mut inventory = Vec::new();
    let mut folder_key_by_node_identity = HashMap::new();
    let mut issues = Vec::new();
    let mut candidate_count = 0usize;
    let mut property_loaded_count = 0usize;
    let mut property_unavailable_count = 0usize;

    let omitted_candidate_count = nbt
        .entries
        .iter()
        .filter(|entry| is_folder_candidate(entry))
        .count()
        .saturating_sub(max_candidates);
    for entry in nbt
        .entries
        .iter()
        .filter(|entry| is_folder_candidate(entry))
        .take(max_candidates)
    {
        candidate_count += 1;
        match load_node_property_context_with_fallback_charset(
            reader,
            bbt,
            entry,
            limits,
            fallback_charset,
        ) {
            Ok(loaded) => {
                property_loaded_count += 1;
                let (folder, record) = folder_from_nbt_candidate(
                    pst_id,
                    entry,
                    Some(root_folder_key.to_string()),
                    Some(&loaded.properties),
                );
                if let Some(node_identity) = &folder.folder_node_id {
                    folder_key_by_node_identity
                        .insert(node_identity.clone(), folder.folder_key.clone());
                }
                folders.push(folder);
                inventory.push(record);
            }
            Err(reason) => {
                property_unavailable_count += 1;
                let (folder, record) = folder_from_nbt_candidate(
                    pst_id,
                    entry,
                    Some(root_folder_key.to_string()),
                    None,
                );
                if let Some(node_identity) = &folder.folder_node_id {
                    folder_key_by_node_identity
                        .insert(node_identity.clone(), folder.folder_key.clone());
                }
                folders.push(folder);
                inventory.push(record);
                issues.push(StatusRecord::info(
                    run_id,
                    "pq4_folder_property_context_unavailable",
                    format!(
                        "Folder candidate property context unavailable for node_{:x}: {reason}",
                        entry.node_id.0
                    ),
                ));
            }
        }
    }

    // A folder node recorded more than once in the whole NBT, including
    // beyond the candidate cap, has no single parent or property context, so
    // it is never nested and can never be Deleted Items.
    let mut seen_identities = HashSet::new();
    let mut duplicated_folder_nodes = HashSet::new();
    for entry in nbt
        .entries
        .iter()
        .filter(|entry| is_folder_candidate(entry))
    {
        let identity = format!("node_{:x}", entry.node_id.0);
        if !seen_identities.insert(identity.clone()) {
            duplicated_folder_nodes.insert(identity);
        }
    }
    if !duplicated_folder_nodes.is_empty() {
        issues.push(StatusRecord::info(
            run_id,
            "folder_node_duplicated",
            format!(
                "{} folder node(s) appear more than once in the node index; they are not nested under a parent.",
                duplicated_folder_nodes.len()
            ),
        ));
    }
    let parent_by_identity: HashMap<String, String> = nbt
        .entries
        .iter()
        .filter(|entry| is_folder_candidate(entry))
        .filter_map(|entry| {
            let parent = entry.parent_node_id?;
            let identity = format!("node_{:x}", entry.node_id.0);
            (!duplicated_folder_nodes.contains(&identity))
                .then(|| (identity, format!("node_{:x}", parent.0)))
        })
        .collect();
    apply_folder_nesting(&mut folders, &mut inventory, &parent_by_identity);
    for folder in &mut folders {
        let node = folder.folder_node_id.as_ref();
        if node.is_some_and(|node| duplicated_folder_nodes.contains(node)) {
            folder.status = format!("{}; {FOLDER_NODE_DUPLICATED}", folder.status);
        }
    }

    let status = if candidate_count == 0 {
        "root_only_no_decoded_folder_candidates".to_string()
    } else {
        format!(
            "decoded_folder_candidates; candidates={candidate_count}; property_loaded={property_loaded_count}; property_unavailable={property_unavailable_count}"
        )
    };

    FolderDiscoveryOutput {
        folders,
        inventory,
        folder_key_by_node_identity,
        issues,
        candidate_count,
        property_loaded_count,
        property_unavailable_count,
        omitted_candidate_count,
        duplicated_folder_nodes,
        status,
    }
}

/// Item envelopes allowed per decodable candidate; bounds the undecoded inventory.
const INVENTORY_ITEMS_PER_CANDIDATE: usize = 10;

/// Issue code for an index that could only be read in part.
const INDEX_DAMAGED: &str = "index_partly_damaged";

/// What an operator must know about a run that otherwise succeeded.
pub(super) fn warnings(issues: &[StatusRecord]) -> Vec<String> {
    issues
        .iter()
        .filter(|issue| issue.code == INDEX_DAMAGED)
        .map(|issue| issue.message.clone())
        .collect()
}

fn unreadable_index(tree: &str, reason: impl std::fmt::Display) -> PstdError {
    PstdError::UnreadableIndex(format!("the {tree} index cannot be read: {reason}"))
}

fn warning(run_id: &str, code: &str, message: String) -> StatusRecord {
    StatusRecord {
        severity: StatusSeverity::Warning,
        ..StatusRecord::info(run_id, code, message)
    }
}

fn node_identity(entry: &NbtEntry) -> String {
    format!("node_{:x}", entry.node_id.0)
}

#[allow(clippy::too_many_arguments)]
fn recover_embedded_message(
    run_id: &str,
    pst_id: &str,
    folder_key: &str,
    folder_path: &str,
    candidate: EmbeddedMessageCandidate,
    table_probe_collector: &mut TcRunProbeCollector,
    reader: &PstByteReader,
    bbt: &BbtIndex,
    limits: ParserLimits,
    pool: &PayloadPool,
    depth: usize,
) -> DecodedMessages {
    let selected_charset = Some(
        candidate
            .property_report
            .charset_resolution
            .charset
            .as_str(),
    );
    let mut message = message_from_properties(
        run_id,
        pst_id,
        folder_key,
        folder_path,
        crate::pst::primitives::NodeId(candidate.data_nid as u64),
        &candidate.property_report.context,
        selected_charset,
    );
    let header = header_projection::project(
        &candidate.embedded_message_key,
        &candidate.property_report.context,
    );
    message.message_key = candidate.embedded_message_key.clone();
    message.message_node_id = Some(format!("embedded_nid_{:08x}", candidate.data_nid));
    message.item_type = "embedded_message_metadata".to_string();
    message.metadata_status = format!(
        "embedded_property_context_loaded; data_bid=0x{:x}; property_count={}; selected_properties={}; unknown_properties={}; decode_errors={}",
        candidate.data_bid,
        candidate.property_report.parsed_property_count,
        candidate.property_report.selected_property_count,
        candidate.property_report.unknown_property_count,
        candidate.property_report.decode_error_count,
    );

    let loaded_body_payloads =
        body_payloads_without_digests(&message.message_key, &candidate.property_report.context);
    let body_report =
        body_coverage_report(&candidate.property_report.context, &loaded_body_payloads);
    let unresolved_body_records = unresolved_body_records(&message.message_key, &body_report);
    let mut bodies = Vec::new();
    let mut body_payloads = Vec::new();
    if loaded_body_payloads.is_empty() {
        message.body_status = body_report.status.clone();
        if unresolved_body_records.is_empty() {
            bodies.push(unavailable_body_record(
                &message.message_key,
                "text",
                &body_report.status,
            ));
        } else {
            bodies.extend(unresolved_body_records);
        }
    } else {
        message.has_text_body = loaded_body_payloads
            .iter()
            .any(|payload| payload.record.body_type == "text");
        message.has_html_body = loaded_body_payloads
            .iter()
            .any(|payload| payload.record.body_type == "html");
        message.body_status = body_report.status;
        message.extraction_status = "metadata_and_payload".to_string();
        for payload in loaded_body_payloads {
            bodies.push(payload.record.clone());
            body_payloads.push(payload);
        }
        bodies.extend(unresolved_body_records);
    }

    let mut recipients = Vec::new();
    if let Some(subnode_bid) = candidate.subnode_bid {
        let reference = SubnodeReference {
            node_id: crate::pst::primitives::NodeId(candidate.data_nid as u64),
            subnode_block_id: crate::pst::primitives::BlockId(subnode_bid),
            status: "embedded_message_subnode_reference".to_string(),
        };
        record_subnode_payload_probe(
            table_probe_collector,
            &reference,
            &candidate.subnode_payloads,
        );
        recipients = message_recipient_records(
            &message.message_key,
            Some(TcSource {
                reader,
                bbt,
                limits,
            }),
            reference.subnode_block_id,
            selected_charset,
        );
    }

    let mut attachments = Vec::new();
    let mut attachment_payloads = Vec::new();
    let mut nested_candidates = Vec::new();
    let mut attachment_status = None;
    let mut nested_messages = Vec::new();
    let mut nested_headers = Vec::new();
    if !candidate.subnode_payloads.is_empty() {
        let (mut payloads, mut records, candidates, report) =
            attachment_payloads_from_property_context_subnodes_with_pool(
                &message.message_key,
                &candidate.subnode_payloads,
                reader,
                bbt,
                limits,
                selected_charset,
                pool,
            );
        attachment_status = Some(report.status);
        for payload in &payloads {
            records.push(payload.record.clone());
        }
        attachments.append(&mut records);
        attachment_payloads.append(&mut payloads);
        nested_candidates = candidates;
    }

    for nested_candidate in nested_candidates {
        if depth >= crate::pst::embedded_graph::MAX_EMBEDDED_DEPTH as usize {
            if let Some(record) = attachments.iter_mut().find(|record| {
                record.attachment_key == nested_candidate.attachment_record.attachment_key
            }) {
                record.extraction_status =
                    "embedded_message_depth_limit; child_message_not_recovered".to_string();
            }
            continue;
        }
        let nested_output = recover_embedded_message(
            run_id,
            pst_id,
            folder_key,
            folder_path,
            nested_candidate,
            table_probe_collector,
            reader,
            bbt,
            limits,
            pool,
            depth + 1,
        );
        attachments.extend(nested_output.attachments);
        attachment_payloads.extend(nested_output.attachment_payloads);
        nested_messages.extend(nested_output.messages);
        nested_headers.extend(nested_output.headers);
        recipients.extend(nested_output.recipients);
        bodies.extend(nested_output.bodies);
        body_payloads.extend(nested_output.body_payloads);
    }

    message.has_attachments = message.has_attachments || !attachments.is_empty();
    message.attachment_count = attachments.len() as u64;
    message.attachment_status = if attachments.is_empty() {
        if message.has_attachments {
            "embedded_message_nested_attachments_unavailable".to_string()
        } else {
            "attachment_payload_property_absent".to_string()
        }
    } else {
        format!(
            "{}; attachment_records={}; embedded_depth={depth}",
            attachment_status
                .unwrap_or_else(|| "embedded_attachment_records_recovered".to_string()),
            attachments.len()
        )
    };
    let mut messages = vec![message];
    messages.extend(nested_messages);
    let mut headers = vec![header];
    headers.extend(nested_headers);

    DecodedMessages {
        messages,
        headers,
        recipients,
        bodies,
        body_payloads,
        attachments,
        attachment_payloads,
    }
}

fn candidate_message(
    run_id: &str,
    pst_id: &str,
    folder_key: &str,
    folder_path: &str,
    entry: &NbtEntry,
    membership_status: &str,
) -> MessageRecord {
    let message_identity = node_identity(entry);
    MessageRecord {
        run_id: run_id.to_string(),
        pst_id: pst_id.to_string(),
        folder_key: folder_key.to_string(),
        message_key: ids::message_key(pst_id, &message_identity),
        message_node_id: Some(message_identity),
        folder_path: folder_path.to_string(),
        item_type: "message_metadata_candidate".to_string(),
        message_class: None,
        subject: None,
        sender_name: None,
        sender_email: None,
        sender_raw_address: None,
        sender_address_type: None,
        sent_representing_email: None,
        sent_representing_address_type: None,
        received_by_email: None,
        received_by_address_type: None,
        received_representing_email: None,
        received_representing_address_type: None,
        sender_smtp_address: None,
        sender_address_resolution: None,
        sender_address_evidence: None,
        sent_representing_smtp_address: None,
        sent_representing_address_resolution: None,
        sent_representing_address_evidence: None,
        received_by_smtp_address: None,
        received_by_address_resolution: None,
        received_by_address_evidence: None,
        received_representing_smtp_address: None,
        received_representing_address_resolution: None,
        received_representing_address_evidence: None,
        sent_at: None,
        received_at: None,
        created_at: None,
        modified_at: None,
        importance: None,
        message_flags: None,
        priority: None,
        sensitivity: None,
        read_receipt_requested: None,
        reply_requested: None,
        delivery_report_requested: None,
        delete_after_submit: None,
        transport_message_headers: None,
        internet_message_id: None,
        in_reply_to_id: None,
        conversation_index: None,
        conversation_topic: None,
        normalized_subject: None,
        has_text_body: false,
        has_html_body: false,
        has_attachments: false,
        attachment_count: 0,
        metadata_status: format!(
            "node_property_context_unavailable; pq5_status={membership_status}"
        ),
        threading_status: "threading_metadata_not_attempted".to_string(),
        body_status: "node_property_context_unavailable".to_string(),
        attachment_status: "node_property_context_unavailable".to_string(),
        extraction_status: "metadata_only_candidate".to_string(),
    }
}

fn base_manifest(
    run_id: &str,
    pst_id: &str,
    root_folder_key: &str,
    metadata_status: &str,
    issue_count: u64,
) -> Vec<ManifestRecord> {
    vec![
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: Some(root_folder_key.to_string()),
            artefact_type: "folders".to_string(),
            archive_path: "data/folders.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: metadata_status.to_string(),
            issue_count,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: Some(root_folder_key.to_string()),
            artefact_type: "messages".to_string(),
            archive_path: "data/messages.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: metadata_status.to_string(),
            issue_count,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "recipients".to_string(),
            archive_path: "data/recipients.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m4_recipient_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "message_references".to_string(),
            archive_path: "data/message_references.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m4_reference_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "bodies".to_string(),
            archive_path: "data/bodies.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m11_body_output_integrated".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "mime_parts".to_string(),
            archive_path: "data/mime_parts.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "rp_m2_04_canonical_mime_projection".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "embedded_graph".to_string(),
            archive_path: "data/embedded_graph.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "rp_m3_01_bounded_embedded_graph".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "special_items".to_string(),
            archive_path: "data/special_items.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "rp_m3_02_typed_special_items".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "attachments".to_string(),
            archive_path: "data/attachments.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m23_attachment_metadata_fidelity_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "compatibility_triage".to_string(),
            archive_path: "data/compatibility_triage.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m16_compatibility_triage_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "decoder_backlog".to_string(),
            archive_path: "data/decoder_backlog.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m17_decoder_backlog_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "decoder_backlog_review".to_string(),
            archive_path: "data/decoder_backlog_review.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m18_decoder_backlog_review_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "decoder_issue_candidates".to_string(),
            archive_path: "data/decoder_issue_candidates.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m18_decoder_issue_candidates_output_available".to_string(),
            issue_count: 0,
        },
        ManifestRecord {
            run_id: run_id.to_string(),
            pst_id: pst_id.to_string(),
            message_key: None,
            folder_key: None,
            artefact_type: "decoder_candidate_selection".to_string(),
            archive_path: "data/decoder_candidate_selection.jsonl".to_string(),
            sha256: None,
            size_bytes: None,
            status: "m19_decoder_candidate_selection_output_available".to_string(),
            issue_count: 0,
        },
    ]
}

/// Archive evidence for a message's recipient and attachment tables. An
/// absent table has no rows; a present one gets a status row and its cells.
fn message_table_evidence(
    message_key: &str,
    source: TcSource<'_>,
    reference: &SubnodeReference,
    charset: Option<&str>,
    names: &NameToIdMap,
) -> Vec<EvidenceRecord> {
    let mut records = Vec::new();
    for (table_nid, table_name) in [(0x692, "recipient_table"), (0x671, "attachment_table")] {
        // An unreadable subnode tree does not prove the table is absent.
        let table = match crate::pst::property_source::lookup_subnode_entry(
            reference.subnode_block_id,
            table_nid,
            source.reader,
            source.bbt,
            source.limits,
        ) {
            Ok(None) => continue,
            Ok(Some((data_bid, table_subnodes))) => {
                crate::pst::tc_reader::read_table(source, data_bid, table_subnodes)
                    .map_err(|error| error.to_string())
            }
            Err(reason) => Err(format!("subnode lookup failed: {reason}")),
        };
        records.extend(crate::pst::evidence::table_records(
            message_key,
            reference.node_id,
            table_nid,
            table_name,
            table.as_ref().map_err(Clone::clone),
            source,
            charset,
            names,
        ));
    }
    records
}

/// Recipients for one message: its recipient table read by column tag. A
/// message whose own Property Context is unreadable, or whose recipient table
/// cannot be read by structure, gets no recipients rather than a projection
/// selected from candidate payloads.
fn message_recipient_records(
    message_key: &str,
    source: Option<TcSource<'_>>,
    subnode_root: crate::pst::primitives::BlockId,
    fallback_charset: Option<&str>,
) -> Vec<RecipientRecord> {
    source
        .and_then(|source| message_recipients(message_key, source, subnode_root, fallback_charset))
        .unwrap_or_default()
}

/// Whether the node index has one root folder and one entry for `subtree`,
/// whose parent is that root folder ([MS-PST] 2.4.3.1). A decoded folder's
/// parent link alone can be one discovery supplied for a missing parent.
fn subtree_below_root(entries: &[NbtEntry], subtree: NodeId) -> bool {
    let only = |node: u64| {
        let mut found = entries.iter().filter(|entry| entry.node_id.0 == node);
        match (found.next(), found.next()) {
            (Some(entry), None) => Some(entry),
            _ => None,
        }
    };
    only(NID_ROOT_FOLDER).is_some()
        && only(subtree.0)
            .is_some_and(|entry| entry.parent_node_id == Some(NodeId(NID_ROOT_FOLDER)))
}

/// Whether the folder on node `inner` lies strictly below the folder on node
/// `outer`, by the decoded folders' parent links. Each must be decoded once and
/// not repeated in the node index.
fn within_folder(
    folders: &[FolderRecord],
    inner: &str,
    outer: &str,
    duplicated: &HashSet<String>,
) -> bool {
    let only = |node: &str| {
        let mut found = folders
            .iter()
            .filter(|folder| folder.folder_node_id.as_deref() == Some(node));
        match (found.next(), found.next()) {
            (Some(folder), None) if !duplicated.contains(node) => Some(folder),
            _ => None,
        }
    };
    let (Some(inner), Some(outer)) = (only(inner), only(outer)) else {
        return false;
    };
    let parents: HashMap<&str, Option<&str>> = folders
        .iter()
        .map(|folder| {
            (
                folder.folder_key.as_str(),
                folder.parent_folder_key.as_deref(),
            )
        })
        .collect();
    let mut key = inner.parent_folder_key.as_deref();
    // The parent links are a tree, but a bound keeps a damaged one finite.
    for _ in 0..folders.len() {
        match key {
            Some(current) if current == outer.folder_key => return true,
            Some(current) => key = parents.get(current).copied().flatten(),
            None => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/upstream/tika-testPST.pst"
    );

    #[test]
    fn the_wastebasket_must_be_a_folder_below_the_ipm_subtree() {
        let folder = |key: &str, node: &str, parent: Option<&str>| FolderRecord {
            pst_id: "pst-test".to_string(),
            folder_key: key.to_string(),
            parent_folder_key: parent.map(str::to_string),
            folder_path: format!("/{key}"),
            folder_name: key.to_string(),
            folder_node_id: Some(node.to_string()),
            item_count_total: None,
            child_folder_count: None,
            status: "folder_test".to_string(),
            item_count_unread: None,
            item_count_associated: None,
            has_subfolders: None,
            folder_role: None,
        };
        let folders = vec![
            folder("root", "node_122", None),
            folder("top", "node_8022", Some("root")),
            folder("trash", "node_8062", Some("top")),
            folder("old", "node_8102", Some("trash")),
        ];
        let none = HashSet::new();
        let within = |inner, outer| within_folder(&folders, inner, outer, &none);
        assert!(within("node_8062", "node_8022"));
        assert!(within("node_8102", "node_8022"));
        // Not the subtree itself, not above it, and never a folder that was
        // not decoded.
        assert!(!within("node_8022", "node_8022"));
        assert!(!within("node_8022", "node_8062"));
        assert!(!within("node_8062", "node_9992"));
        let repeated = HashSet::from(["node_8022".to_string()]);
        assert!(!within_folder(
            &folders,
            "node_8062",
            "node_8022",
            &repeated
        ));

        // The node index must give the subtree the one root folder as parent.
        let entry = |node: u64, parent: u64| NbtEntry {
            node_id: NodeId(node),
            data_block_id: crate::pst::primitives::BlockId(0),
            subnode_block_id: None,
            parent_node_id: Some(NodeId(parent)),
        };
        let subtree = NodeId(0x8022);
        let root = entry(0x122, 0x122);
        assert!(subtree_below_root(
            &[root.clone(), entry(0x8022, 0x122)],
            subtree
        ));
        for entries in [
            vec![root.clone(), entry(0x8022, 0x9992)],
            vec![entry(0x8022, 0x122)],
            vec![root.clone(), root.clone(), entry(0x8022, 0x122)],
            vec![root.clone(), entry(0x8022, 0x122), entry(0x8022, 0x122)],
        ] {
            assert!(!subtree_below_root(&entries, subtree), "{entries:?}");
        }
    }

    fn warning_codes(output: &MetadataExtractionOutput) -> Vec<&str> {
        output
            .issues
            .iter()
            .filter(|issue| matches!(issue.severity, StatusSeverity::Warning))
            .map(|issue| issue.code.as_str())
            .collect()
    }

    fn batch_entries(count: usize) -> Vec<NbtEntry> {
        (0..count)
            .map(|id| NbtEntry {
                node_id: crate::pst::primitives::NodeId(id as u64),
                data_block_id: crate::pst::primitives::BlockId(0),
                subnode_block_id: None,
                parent_node_id: None,
            })
            .collect()
    }

    fn batch_chunk(batch: &[NbtEntry]) -> MessageChunk {
        let messages = |suffix: &str| DecodedMessages {
            messages: batch
                .iter()
                .map(|entry| {
                    let mut message = candidate_message("run", "pst", "", "", entry, "");
                    message.message_key = format!("{}{suffix}", entry.node_id.0);
                    message
                })
                .collect(),
            ..DecodedMessages::default()
        };
        MessageChunk {
            parents: messages(""),
            children: vec![messages("-child")],
        }
    }

    #[test]
    fn decode_batches_send_each_message_once_with_its_children() {
        for count in [0, 1, DECODE_BATCH, DECODE_BATCH * 9 + 5] {
            let mut expected: Vec<_> = (0..count)
                .flat_map(|id| [format!("{id}"), format!("{id}-child")])
                .collect();
            expected.sort();
            for jobs in [1, 8] {
                let sent = std::sync::Mutex::new(Vec::new());
                decode_batches(
                    &batch_entries(count),
                    jobs,
                    &|_: usize, rows: DecodedMessages| {
                        let keys = rows.messages.into_iter().map(|m| m.message_key);
                        let keys: Vec<_> = keys.collect();
                        for pair in keys.chunks(keys.len() / 2).collect::<Vec<_>>()[..].windows(2) {
                            for (parent, child) in pair[0].iter().zip(pair[1]) {
                                assert_eq!(&format!("{parent}-child"), child);
                            }
                        }
                        sent.lock().unwrap().extend(keys);
                        Ok(())
                    },
                    batch_chunk,
                )
                .unwrap();
                let mut sent = sent.into_inner().unwrap();
                sent.sort();
                assert_eq!(sent, expected);
            }
        }
    }

    #[test]
    fn decode_batches_return_sink_errors() {
        for jobs in [1, 8] {
            let result = decode_batches(
                &batch_entries(DECODE_BATCH * 9),
                jobs,
                &|_: usize, _: DecodedMessages| Err(PstdError::OutputWrite("full".into())),
                batch_chunk,
            );
            assert!(result.is_err());
        }
    }

    #[test]
    fn default_limits_extract_every_candidate_without_limit_warnings() {
        let output = extract_metadata(FIXTURE, "run", "pst").unwrap();
        assert!(output.messages.len() > 1);
        assert!(output.folders.len() > 2);
        assert!(warning_codes(&output).is_empty());
    }

    #[test]
    fn reached_candidate_limits_are_reported_before_other_diagnostics() {
        let full = extract_metadata(FIXTURE, "run", "pst").unwrap();
        let limited = extract_metadata_with_limits(
            FIXTURE,
            "run",
            "pst",
            None,
            ParserLimits::default(),
            1,
            None,
        )
        .unwrap();

        assert_eq!(limited.messages.len(), 1);
        // Root folder plus the single decoded candidate.
        assert_eq!(limited.folders.len(), 2);
        assert_eq!(limited.issues[0].code, "item_inventory_limit_reached");
        assert!(limited.items.len() < full.items.len());
        let limited = MetadataExtractionOutput {
            issues: limited.issues[1..].to_vec(),
            ..limited
        };
        assert_eq!(limited.issues[0].code, "message_candidate_limit_reached");
        assert!(limited.issues[0]
            .message
            .starts_with("Extracted the first 1 message candidates; "));
        assert!(limited.messages.len() < full.messages.len());
        assert!(limited.folders.len() < full.folders.len());
        assert_eq!(limited.issues[1].code, "folder_candidate_limit_reached");
        assert_eq!(
            warning_codes(&limited),
            [
                "message_candidate_limit_reached",
                "folder_candidate_limit_reached"
            ]
        );
    }

    #[test]
    fn reached_btree_page_limit_is_reported() {
        let limits = ParserLimits {
            max_btree_pages: 2,
            ..ParserLimits::default()
        };
        let output =
            extract_metadata_with_limits(FIXTURE, "run", "pst", None, limits, usize::MAX, None)
                .unwrap();
        let codes = warning_codes(&output);
        assert_eq!(
            codes,
            ["btree_page_limit_reached", "btree_page_limit_reached"]
        );
        assert!(output.issues[0]
            .message
            .starts_with("BBT traversal stopped"));
        assert!(output.issues[1]
            .message
            .starts_with("NBT traversal stopped"));
    }
}
