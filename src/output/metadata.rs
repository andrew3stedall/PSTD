// These flat records are also written inside email-content NDJSON. Generate
// that writer from the same ordered fields as the canonical Serde record.
// Only unconditional fields with their original names are supported here.
macro_rules! content_record {
    (
        #[derive($($derive:path),*)]
        pub struct $name:ident {
            pub $first:ident: $first_ty:ty,
            $(pub $field:ident: $ty:ty,)*
        }
    ) => {
        #[derive($($derive),*)]
        pub struct $name {
            pub $first: $first_ty,
            $(pub $field: $ty,)*
        }

        impl $name {
            pub(super) fn append_fields(&self, out: &mut Vec<u8>) -> crate::error::PstdResult<()> {
                use super::content_json::Field;
                out.extend_from_slice(concat!("\"", stringify!($first), "\":").as_bytes());
                self.$first.append(out)?;
                $(
                    out.extend_from_slice(concat!(",\"", stringify!($field), "\":").as_bytes());
                    self.$field.append(out)?;
                )*
                Ok(())
            }
        }
    };
}

content_record! {
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MessageRecord {
    pub run_id: String,
    pub pst_id: String,
    pub folder_key: String,
    pub message_key: String,
    pub message_node_id: Option<String>,
    pub folder_path: String,
    pub item_type: String,
    pub message_class: Option<String>,
    pub subject: Option<String>,
    pub sender_name: Option<String>,
    pub sender_email: Option<String>,
    pub sender_raw_address: Option<String>,
    pub sender_address_type: Option<String>,
    pub sent_representing_email: Option<String>,
    pub sent_representing_address_type: Option<String>,
    pub received_by_email: Option<String>,
    pub received_by_address_type: Option<String>,
    pub received_representing_email: Option<String>,
    pub received_representing_address_type: Option<String>,
    pub sender_smtp_address: Option<String>,
    pub sender_address_resolution: Option<String>,
    pub sender_address_evidence: Option<String>,
    pub sent_representing_smtp_address: Option<String>,
    pub sent_representing_address_resolution: Option<String>,
    pub sent_representing_address_evidence: Option<String>,
    pub received_by_smtp_address: Option<String>,
    pub received_by_address_resolution: Option<String>,
    pub received_by_address_evidence: Option<String>,
    pub received_representing_smtp_address: Option<String>,
    pub received_representing_address_resolution: Option<String>,
    pub received_representing_address_evidence: Option<String>,
    pub sent_at: Option<String>,
    pub received_at: Option<String>,
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
    pub importance: Option<String>,
    pub message_flags: Option<String>,
    pub priority: Option<String>,
    pub sensitivity: Option<String>,
    pub read_receipt_requested: Option<String>,
    pub reply_requested: Option<String>,
    pub delivery_report_requested: Option<String>,
    pub delete_after_submit: Option<String>,
    pub transport_message_headers: Option<String>,
    pub internet_message_id: Option<String>,
    pub in_reply_to_id: Option<String>,
    pub conversation_index: Option<String>,
    pub conversation_topic: Option<String>,
    pub normalized_subject: Option<String>,
    pub has_text_body: bool,
    pub has_html_body: bool,
    pub has_attachments: bool,
    pub attachment_count: u64,
    pub metadata_status: String,
    pub threading_status: String,
    pub body_status: String,
    pub attachment_status: String,
    pub extraction_status: String,
}
}

content_record! {
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HeaderProjectionRecord {
    pub message_key: String,
    pub header_key: String,
    pub source: String,
    pub charset_policy: String,
    pub raw_evidence_key: Option<String>,
    pub raw_header_size_bytes: u64,
    pub raw_header_sha256: Option<String>,
    pub raw_header_bytes_hex: Option<String>,
    pub stored_headers: Option<String>,
    pub normalized_headers: Option<String>,
    pub validation_status: String,
    pub authoritative: bool,
    pub status: String,
}
}

content_record! {
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RecipientRecord {
    pub message_key: String,
    pub recipient_key: String,
    pub recipient_type: String,
    pub display_name: Option<String>,
    pub raw_address: Option<String>,
    pub address_type: Option<String>,
    pub smtp_address: Option<String>,
    pub resolution_status: String,
    pub resolution_evidence: Option<String>,
    pub ordinal: u64,
}
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MessageReferenceRecord {
    pub message_key: String,
    pub reference_key: String,
    pub reference_type: String,
    pub referenced_internet_message_id: String,
    pub ordinal: u64,
    pub source: String,
}

content_record! {
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BodyRecord {
    pub message_key: String,
    pub body_key: String,
    pub body_type: String,
    pub archive_path: String,
    pub encoding: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
    pub status: String,
}
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CidReferenceRecord {
    pub message_key: String,
    pub reference_key: String,
    pub reference_kind: String,
    pub body_key: Option<String>,
    pub cid: Option<String>,
    pub normalized_cid: Option<String>,
    pub attachment_key: Option<String>,
    pub attachment_keys: Vec<String>,
    pub byte_offset: u64,
    pub status: String,
    pub source: String,
    pub authoritative: bool,
    pub synthetic: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MimePartRecord {
    pub message_key: String,
    pub part_key: String,
    pub parent_part_key: Option<String>,
    pub ordinal: u64,
    pub part_type: String,
    pub media_type: Option<String>,
    pub parameters: Option<String>,
    pub transfer_encoding: Option<String>,
    pub disposition: Option<String>,
    pub content_id: Option<String>,
    pub source_body_key: Option<String>,
    pub source_attachment_key: Option<String>,
    pub child_message_key: Option<String>,
    pub raw_size_bytes: u64,
    pub raw_sha256: Option<String>,
    pub decoded_size_bytes: Option<u64>,
    pub decoded_sha256: Option<String>,
    pub status: String,
    pub authoritative: bool,
    pub synthetic: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EmbeddedGraphRecord {
    pub edge_key: String,
    pub parent_message_key: String,
    pub attachment_key: String,
    pub child_message_key: Option<String>,
    pub relation: String,
    pub ordinal: u64,
    pub depth: u64,
    pub source_ref: String,
    pub child_evidence_key: Option<String>,
    pub raw_bytes_observed: u64,
    pub budget_status: String,
    pub cycle_status: String,
    pub resolution_status: String,
    pub status: String,
    pub authoritative: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecialItemRecord {
    pub message_key: String,
    pub special_key: String,
    pub kind: String,
    pub message_class: Option<String>,
    pub media_type: String,
    pub parameters: Option<String>,
    pub method: Option<String>,
    pub report_type: Option<String>,
    pub source_body_key: Option<String>,
    pub raw_size_bytes: u64,
    pub raw_sha256: Option<String>,
    pub decoded_size_bytes: Option<u64>,
    pub decoded_sha256: Option<String>,
    pub status: String,
    pub authoritative: bool,
    pub synthetic: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ContactRecord {
    pub contact_key: String,
    pub message_key: String,
    pub folder_path: String,
    pub source_node_id: Option<String>,
    /// `display_name`, as stored.
    pub full_name: Option<String>,
    /// The first stored e-mail slot's address and type.
    pub email: Option<String>,
    pub address_type: Option<String>,
    pub notes: Option<String>,
    pub status: String,
    pub authoritative: bool,
    pub synthetic: bool,
    pub raw_evidence_refs: Vec<String>,
    /// Every field read from the item's own properties, `categories` and
    /// `field_sources` included.
    #[serde(flatten)]
    pub fields: crate::pst::contact::ContactFields,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CalendarRecord {
    pub calendar_key: String,
    pub message_key: String,
    pub folder_path: String,
    pub source_node_id: Option<String>,
    pub message_class: Option<String>,
    pub uid: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub organizer_name: Option<String>,
    pub organizer_email: Option<String>,
    pub dtstart: Option<String>,
    pub dtend: Option<String>,
    pub timezone: Option<String>,
    pub all_day: Option<bool>,
    pub recurrence_rule: Option<String>,
    pub recurrence_raw: Option<String>,
    pub recurrence_status: String,
    pub exception_status: String,
    pub alarm_status: String,
    pub categories: Vec<String>,
    pub status: String,
    pub authoritative: bool,
    pub synthetic: bool,
    pub raw_evidence_refs: Vec<String>,
    /// `PidLidBusyStatus`: free, tentative, busy, out_of_office or
    /// working_elsewhere.
    #[serde(default)]
    pub busy_status: Option<String>,
    /// `PidLidGlobalObjectId` as uppercase hex.
    #[serde(default)]
    pub global_object_id: Option<String>,
    /// `PidLidCleanGlobalObjectId` as uppercase hex; the series identity, and
    /// the UID when it is well formed and unique in the run.
    #[serde(default)]
    pub clean_global_object_id: Option<String>,
    /// Cancelled occurrence starts, UTC (iCalendar EXDATE).
    #[serde(default)]
    pub exception_dates: Vec<String>,
    /// `exception_dates` as the series' local wall times, which a time in a
    /// daylight-saving gap cannot be recovered from in UTC.
    #[serde(skip)]
    pub exception_dates_local: Vec<String>,
    /// A derived series' `dtstart` and `dtend` as its local wall times.
    #[serde(skip)]
    pub dtstart_local: Option<String>,
    #[serde(skip)]
    pub dtend_local: Option<String>,
    /// Moved or changed occurrences, UTC.
    #[serde(default)]
    pub occurrences: Vec<crate::pst::appointment::CalendarOccurrence>,
    /// `PidLidTimeZoneStruct`, present exactly when `recurrence_rule` is:
    /// the rule is evaluated in this zone's local time from `dtstart`.
    #[serde(default)]
    pub recurrence_time_zone: Option<crate::pst::recurrence::TimeZoneRule>,
    #[serde(default)]
    pub alarm_minutes_before: Option<u32>,
    /// Field name to `source:<property>` or `derived:<properties>`.
    #[serde(default)]
    pub field_sources: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NonMailRecord {
    pub non_mail_key: String,
    pub message_key: String,
    pub folder_path: String,
    pub source_node_id: Option<String>,
    pub message_class: Option<String>,
    pub item_kind: String,
    pub summary: Option<String>,
    pub sender_name: Option<String>,
    pub sender_email: Option<String>,
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
    pub readpst_status: String,
    pub pstd_status: String,
    pub status: String,
    pub authoritative: bool,
    pub synthetic: bool,
    pub raw_evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttachmentRecord {
    pub message_key: String,
    pub attachment_key: String,
    pub filename_original: Option<String>,
    pub filename_safe: String,
    pub content_type: Option<String>,
    pub extension: Option<String>,
    pub size_bytes: u64,
    pub declared_size_bytes: Option<u64>,
    pub size_status: String,
    pub sha256: String,
    pub is_inline: bool,
    #[serde(default)]
    pub is_hidden: bool,
    pub content_id: Option<String>,
    pub attachment_method: Option<i32>,
    pub source_ref: String,
    pub rendering_position: Option<u64>,
    #[serde(default)]
    pub mime_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedded_message_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_body_key: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub synthetic: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authoritative: Option<bool>,
    pub ordinal: u64,
    pub archive_path: String,
    pub extraction_status: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FolderRecord {
    pub pst_id: String,
    pub folder_key: String,
    pub parent_folder_key: Option<String>,
    pub folder_path: String,
    pub folder_name: String,
    pub folder_node_id: Option<String>,
    pub item_count_total: Option<u64>,
    pub child_folder_count: Option<u64>,
    pub status: String,
    /// `PidTagContentUnreadCount` from the folder's own properties.
    #[serde(default)]
    pub item_count_unread: Option<u64>,
    /// `PidTagAssociatedContentCount` from the folder's own properties.
    #[serde(default)]
    pub item_count_associated: Option<u64>,
    /// `PidTagSubfolders` from the folder's own properties.
    #[serde(default)]
    pub has_subfolders: Option<bool>,
    /// A special-folder role proven by store evidence, such as
    /// `deleted_items` for the store's wastebasket. Never inferred from a name.
    #[serde(default)]
    pub folder_role: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeRecordKind {
    Folder,
    Item,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemVisibility {
    Visible,
    Deleted,
    Associated,
    Hidden,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Note,
    Schedule,
    Appointment,
    Contact,
    Journal,
    StickyNote,
    Task,
    Report,
    Other,
    Store,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ItemEnvelopeSource {
    pub pst_id: String,
    pub descriptor_id: Option<String>,
    pub node_id: Option<String>,
    pub folder_id: Option<String>,
    pub ordinal: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ItemEnvelope {
    pub envelope_key: String,
    pub record_kind: EnvelopeRecordKind,
    pub source: ItemEnvelopeSource,
    pub parent_envelope_key: Option<String>,
    pub child_envelope_keys: Vec<String>,
    pub folder_path: String,
    pub visibility: ItemVisibility,
    pub item_kind: Option<ItemKind>,
    pub message_class: Option<String>,
    pub classification_confidence: String,
    pub provenance_status: String,
    pub extraction_status: String,
    pub routing_status: String,
    pub raw_evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ItemRoutingCountRecord {
    pub folder_key: Option<String>,
    pub folder_path: String,
    pub item_count: u64,
    pub emitted_count: u64,
    pub filtered_count: u64,
    pub skipped_count: u64,
    pub unavailable_count: u64,
    pub failed_count: u64,
    /// Items from associated (FAI) message nodes, included in `item_count`.
    #[serde(default)]
    pub associated_item_count: u64,
    /// Items in the Deleted Items subtree, included in `item_count`.
    #[serde(default)]
    pub deleted_item_count: u64,
    /// How the decoded counts compare with the folder's own count properties.
    #[serde(default)]
    pub count_status: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EvidenceRecord {
    pub evidence_key: String,
    pub owner_key: String,
    pub evidence_kind: String,
    pub source_ref: String,
    pub property_tag: Option<u32>,
    pub raw_size_bytes: u64,
    pub raw_sha256: Option<String>,
    pub raw_bytes_hex: Option<String>,
    pub status: String,
    /// Property evidence only: the property ID, e.g. `0x8005`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_id: Option<String>,
    /// Property evidence only: the [MS-OXCDATA] type named by the tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_type: Option<String>,
    /// Property evidence only: the semantic name, when PSTD knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_name: Option<String>,
    /// Property evidence only: the typed value decoded from the tag's type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded_value: Option<crate::pst::mapi_types::TypedValue>,
    /// Property evidence only: why `decoded_value` is present or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_status: Option<String>,
    /// Property evidence in the named range (`0x8000` up) only: the stable
    /// identity from this PST's Name-to-ID map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_property: Option<NamedPropertyEvidence>,
}

/// A named property's identity. `lid` or `name` is set only when resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NamedPropertyEvidence {
    /// resolved | unresolved_local_id | ambiguous_local_id | mapping_absent |
    /// mapping_malformed
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ManifestRecord {
    pub run_id: String,
    pub pst_id: String,
    pub message_key: Option<String>,
    pub folder_key: Option<String>,
    pub artefact_type: String,
    pub archive_path: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub status: String,
    pub issue_count: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SelectedMapiPropertyRecord {
    pub message_key: String,
    pub property_id: String,
    pub property_name: String,
    pub property_type: String,
    pub value_summary: Option<String>,
    pub source: String,
    pub status: String,
}
