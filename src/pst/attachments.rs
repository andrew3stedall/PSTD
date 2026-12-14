use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use crate::output::ids;
use crate::output::metadata::AttachmentRecord;
use crate::pst::mapi::decode_string8_with_status;
use crate::pst::mapi::{
    MapiValue, PR_ATTACHMENT_HIDDEN, PR_ATTACH_CONTENT_ID, PR_ATTACH_CONTENT_ID_A,
    PR_ATTACH_DATA_BIN, PR_ATTACH_DATA_OBJ, PR_ATTACH_FILENAME, PR_ATTACH_FILENAME_A,
    PR_ATTACH_LONG_FILENAME, PR_ATTACH_LONG_FILENAME_A, PR_ATTACH_METHOD, PR_ATTACH_MIME_SEQUENCE,
    PR_ATTACH_MIME_TAG, PR_ATTACH_MIME_TAG_A, PR_ATTACH_SIZE, PR_RENDERING_POSITION,
};
use crate::pst::primitives::BlockId;
use crate::pst::property_context::PropertyContext;
use crate::pst::property_source::find_subnode_entry;
use crate::pst::tc_reader::{read_table, TcSource};

pub const ATTACH_METHOD_EMBEDDED_MESSAGE: i32 = 5;

#[derive(Debug, Clone)]
pub struct AttachmentPayload {
    pub record: AttachmentRecord,
    pub bytes: Vec<u8>,
}

/// Attachment payload whose validated bytes may be shared across occurrences
/// within a single direct-export run.
#[derive(Debug, Clone)]
pub(crate) struct SharedAttachmentPayload {
    pub record: AttachmentRecord,
    pub bytes: Arc<Vec<u8>>,
}

struct CachedBlob {
    bytes: Arc<Vec<u8>>,
    sha256: Arc<str>,
}

const DEDUP_SHARDS: usize = 64;
const MAX_BUCKET_ENTRIES: usize = 8;

/// Sharded exact-match SHA-256 and byte-storage cache for a single extraction run.
///
/// Duplicate payloads match by an O(1) length+sample fingerprint followed by
/// exact byte equality, avoiding both redundant SHA-256 hashing and duplicate
/// heap retention during parallel decoding.
pub(crate) struct AttachmentBlobPool {
    shards: [Mutex<HashMap<u64, Vec<CachedBlob>>>; DEDUP_SHARDS],
}

impl AttachmentBlobPool {
    pub(crate) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(HashMap::new())),
        }
    }

    /// Return `(sha256_hex, shared_bytes)` for `bytes`.
    ///
    /// On an exact byte match with a previously hashed blob, SHA-256 is skipped
    /// and `bytes` is dropped in favour of the existing `Arc<Vec<u8>>`.
    pub(crate) fn intern_bytes(&self, bytes: Vec<u8>) -> (String, Arc<Vec<u8>>) {
        let fp = sample_fingerprint(&bytes);
        let shard = &self.shards[(fp as usize) & (DEDUP_SHARDS - 1)];
        let candidates: Vec<CachedBlob> = {
            let guard = shard.lock().expect("attachment blob pool poisoned");
            guard
                .get(&fp)
                .map(|bucket| {
                    bucket
                        .iter()
                        .filter(|entry| entry.bytes.len() == bytes.len())
                        .map(|entry| CachedBlob {
                            bytes: Arc::clone(&entry.bytes),
                            sha256: Arc::clone(&entry.sha256),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        for entry in candidates {
            if entry.bytes.as_slice() == bytes.as_slice() {
                return (entry.sha256.to_string(), entry.bytes);
            }
        }
        let sha256: Arc<str> = Arc::from(sha256_hex(&bytes));
        let arc = Arc::new(bytes);
        let mut guard = shard.lock().expect("attachment blob pool poisoned");
        let bucket = guard.entry(fp).or_default();
        for entry in bucket.iter() {
            if entry.bytes.as_slice() == arc.as_slice() {
                return (entry.sha256.to_string(), Arc::clone(&entry.bytes));
            }
        }
        if bucket.len() < MAX_BUCKET_ENTRIES {
            bucket.push(CachedBlob {
                bytes: Arc::clone(&arc),
                sha256: Arc::clone(&sha256),
            });
        }
        (sha256.to_string(), arc)
    }

    /// Reuse an existing canonical `Arc<Vec<u8>>` for bytes whose SHA-256 was
    /// already computed, or insert them into the pool without re-hashing.
    pub(crate) fn intern_prehashed(&self, bytes: Vec<u8>, sha256: &str) -> Arc<Vec<u8>> {
        let fp = sample_fingerprint(&bytes);
        let shard = &self.shards[(fp as usize) & (DEDUP_SHARDS - 1)];
        let candidates: Vec<Arc<Vec<u8>>> = {
            let guard = shard.lock().expect("attachment blob pool poisoned");
            guard
                .get(&fp)
                .map(|bucket| {
                    bucket
                        .iter()
                        .filter(|entry| {
                            entry.bytes.len() == bytes.len() && entry.sha256.as_ref() == sha256
                        })
                        .map(|entry| Arc::clone(&entry.bytes))
                        .collect()
                })
                .unwrap_or_default()
        };
        for existing in candidates {
            if existing.as_slice() == bytes.as_slice() {
                return existing;
            }
        }
        let arc = Arc::new(bytes);
        let mut guard = shard.lock().expect("attachment blob pool poisoned");
        let bucket = guard.entry(fp).or_default();
        for entry in bucket.iter() {
            if entry.bytes.as_slice() == arc.as_slice() {
                return Arc::clone(&entry.bytes);
            }
        }
        if bucket.len() < MAX_BUCKET_ENTRIES {
            bucket.push(CachedBlob {
                bytes: Arc::clone(&arc),
                sha256: Arc::from(sha256),
            });
        }
        arc
    }
}

fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn read_u64_prefix(slice: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = slice.len().min(8);
    buf[..n].copy_from_slice(&slice[..n]);
    u64::from_le_bytes(buf)
}

fn sample_fingerprint(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    let mut h = mix64(len as u64);
    if len == 0 {
        return h;
    }
    let first = read_u64_prefix(bytes);
    let mid = read_u64_prefix(&bytes[len / 2..]);
    let last = read_u64_prefix(&bytes[len.saturating_sub(8)..]);
    h = mix64(h ^ first);
    h = mix64(h ^ mid);
    mix64(h ^ last)
}

pub(crate) enum PayloadSink<'a> {
    Owned(Vec<AttachmentPayload>),
    Shared {
        pool: &'a AttachmentBlobPool,
        payloads: Vec<SharedAttachmentPayload>,
    },
}

impl<'a> PayloadSink<'a> {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Owned(v) => v.len(),
            Self::Shared { payloads, .. } => payloads.len(),
        }
    }

    pub(crate) fn push(
        &mut self,
        message_key: &str,
        ordinal: usize,
        metadata: AttachmentMetadata,
        bytes: Vec<u8>,
        status: &str,
    ) {
        match self {
            Self::Owned(v) => {
                let mut payload = attachment_payload(message_key, ordinal, metadata, bytes);
                payload.record.extraction_status = status.to_string();
                v.push(payload);
            }
            Self::Shared { pool, payloads } => {
                let mut payload =
                    shared_attachment_payload(message_key, ordinal, metadata, bytes, pool);
                payload.record.extraction_status = status.to_string();
                payloads.push(payload);
            }
        }
    }

    pub(crate) fn filename_record_count(&self) -> usize {
        match self {
            Self::Owned(v) => v
                .iter()
                .filter(|p| p.record.filename_original.is_some())
                .count(),
            Self::Shared { payloads, .. } => payloads
                .iter()
                .filter(|p| p.record.filename_original.is_some())
                .count(),
        }
    }

    pub(crate) fn total_size_bytes(&self) -> u64 {
        match self {
            Self::Owned(v) => v.iter().map(|p| p.record.size_bytes).sum(),
            Self::Shared { payloads, .. } => payloads.iter().map(|p| p.record.size_bytes).sum(),
        }
    }
}

pub(crate) fn shared_attachment_payload(
    message_key: &str,
    ordinal: usize,
    metadata: AttachmentMetadata,
    bytes: Vec<u8>,
    pool: &AttachmentBlobPool,
) -> SharedAttachmentPayload {
    let len = bytes.len() as u64;
    let (sha256, bytes) = pool.intern_bytes(bytes);
    let record = attachment_record_with_sha256(
        message_key,
        ordinal,
        metadata,
        Some(len),
        sha256,
        "extracted",
    );
    SharedAttachmentPayload { record, bytes }
}

#[derive(Debug, Clone, Default)]
pub struct AttachmentMetadata {
    pub filename_original: Option<String>,
    pub content_type: Option<String>,
    pub is_inline: bool,
    pub is_hidden: bool,
    pub content_id: Option<String>,
    pub attachment_method: Option<i32>,
    pub declared_size_bytes: Option<u64>,
    pub rendering_position: Option<u64>,
    pub mime_sequence: Option<u64>,
}

pub fn attachment_payload_from_properties(
    message_key: &str,
    ordinal: usize,
    properties: &PropertyContext,
) -> Option<AttachmentPayload> {
    let bytes = attachment_property_bytes(properties)?;
    let metadata = attachment_metadata_from_properties(properties);

    Some(attachment_payload(message_key, ordinal, metadata, bytes))
}

pub fn unavailable_attachment_record_from_properties(
    message_key: &str,
    ordinal: usize,
    properties: &PropertyContext,
    status: &str,
) -> AttachmentRecord {
    let metadata = attachment_metadata_from_properties(properties);
    unavailable_attachment_record_from_metadata(message_key, ordinal, metadata, status)
}

pub fn attachment_metadata_from_properties(properties: &PropertyContext) -> AttachmentMetadata {
    let content_id = properties.first_string_value(&[PR_ATTACH_CONTENT_ID, PR_ATTACH_CONTENT_ID_A]);
    let is_hidden = bool_property(properties, PR_ATTACHMENT_HIDDEN).unwrap_or(false);
    AttachmentMetadata {
        filename_original: properties.first_string_value(&[
            PR_ATTACH_LONG_FILENAME,
            PR_ATTACH_LONG_FILENAME_A,
            PR_ATTACH_FILENAME,
            PR_ATTACH_FILENAME_A,
        ]),
        content_type: properties.first_string_value(&[PR_ATTACH_MIME_TAG, PR_ATTACH_MIME_TAG_A]),
        is_inline: is_hidden || content_id.is_some(),
        is_hidden,
        content_id,
        attachment_method: i32_property(properties, PR_ATTACH_METHOD),
        declared_size_bytes: i32_property(properties, PR_ATTACH_SIZE)
            .and_then(|value| u64::try_from(value).ok()),
        rendering_position: i32_property(properties, PR_RENDERING_POSITION)
            .and_then(|value| u64::try_from(value).ok()),
        mime_sequence: i32_property(properties, PR_ATTACH_MIME_SEQUENCE)
            .and_then(|value| u64::try_from(value).ok()),
    }
}

pub fn attachment_payload(
    message_key: &str,
    ordinal: usize,
    metadata: AttachmentMetadata,
    bytes: Vec<u8>,
) -> AttachmentPayload {
    let record = attachment_record(message_key, ordinal, metadata, Some(&bytes), "extracted");

    AttachmentPayload { record, bytes }
}

pub fn unavailable_attachment_record_from_metadata(
    message_key: &str,
    ordinal: usize,
    metadata: AttachmentMetadata,
    status: &str,
) -> AttachmentRecord {
    let status = if metadata.attachment_method == Some(ATTACH_METHOD_EMBEDDED_MESSAGE) {
        "embedded_message_payload_deferred"
    } else {
        status
    };
    attachment_record(message_key, ordinal, metadata, None, status)
}

pub fn unavailable_attachment_record(
    message_key: &str,
    ordinal: usize,
    filename_original: Option<String>,
    status: &str,
) -> AttachmentRecord {
    unavailable_attachment_record_from_metadata(
        message_key,
        ordinal,
        AttachmentMetadata {
            filename_original,
            ..AttachmentMetadata::default()
        },
        status,
    )
}

fn attachment_record(
    message_key: &str,
    ordinal: usize,
    metadata: AttachmentMetadata,
    bytes: Option<&[u8]>,
    status: &str,
) -> AttachmentRecord {
    let payload_bytes = bytes.unwrap_or(&[]);
    let sha256 = sha256_hex(payload_bytes);
    attachment_record_with_sha256(
        message_key,
        ordinal,
        metadata,
        bytes.map(|value| value.len() as u64),
        sha256,
        status,
    )
}

fn attachment_record_with_sha256(
    message_key: &str,
    ordinal: usize,
    metadata: AttachmentMetadata,
    present_len: Option<u64>,
    sha256: String,
    status: &str,
) -> AttachmentRecord {
    let attachment_key = ids::attachment_key(message_key, ordinal);
    let filename_safe = safe_filename(metadata.filename_original.as_deref(), ordinal);
    let extension = file_extension(&filename_safe);
    let archive_path = format!("attachments/{message_key}/{attachment_key}_{filename_safe}");
    let size_bytes = present_len.unwrap_or(0);
    let size_status = size_status(metadata.declared_size_bytes, present_len);

    AttachmentRecord {
        message_key: message_key.to_string(),
        attachment_key,
        filename_original: metadata.filename_original,
        filename_safe,
        content_type: metadata.content_type,
        extension,
        size_bytes,
        declared_size_bytes: metadata.declared_size_bytes,
        size_status,
        sha256,
        is_inline: metadata.is_inline,
        is_hidden: metadata.is_hidden,
        content_id: metadata.content_id,
        attachment_method: metadata.attachment_method,
        source_ref: attachment_source_ref(metadata.attachment_method),
        rendering_position: metadata.rendering_position.or(Some(ordinal as u64)),
        mime_sequence: metadata.mime_sequence,
        embedded_message_key: None,
        source_body_key: None,
        synthetic: false,
        authoritative: None,
        ordinal: ordinal as u64,
        archive_path,
        extraction_status: status.to_string(),
    }
}

fn attachment_source_ref(attachment_method: Option<i32>) -> String {
    match attachment_method {
        Some(1) => "mapi:PR_ATTACH_DATA_BIN/by_value".to_string(),
        Some(5) => "mapi:PR_ATTACH_DATA_OBJ/embedded_message".to_string(),
        Some(6) => "mapi:PR_ATTACH_DATA_OBJ/ole".to_string(),
        Some(method) => format!("mapi:PR_ATTACH_METHOD={method}"),
        None => "attachment_table_or_property_context:method_absent".to_string(),
    }
}

pub fn safe_filename(filename: Option<&str>, ordinal: usize) -> String {
    let fallback = format!("attachment_{ordinal}");
    let candidate = filename.unwrap_or(&fallback).trim();
    let mut safe = String::new();

    for ch in candidate.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            safe.push('_');
        } else {
            safe.push(ch);
        }
    }

    let safe = safe
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .trim_matches('.')
        .trim_matches('_')
        .to_string();

    if safe.is_empty() {
        fallback
    } else {
        safe
    }
}

pub fn file_extension(filename: &str) -> Option<String> {
    filename
        .rsplit_once('.')
        .and_then(|(_, extension)| (!extension.is_empty()).then(|| extension.to_ascii_lowercase()))
}

fn binary_property_bytes(properties: &PropertyContext, tag: u32) -> Option<Vec<u8>> {
    let value = properties.value(tag)?;
    if value.status == "property_value_reference_unresolved" {
        return None;
    }
    match value.decoded.as_ref() {
        Some(MapiValue::Binary(bytes)) => Some(bytes.clone()),
        _ if !value.raw.is_empty() => Some(value.raw.clone()),
        _ => None,
    }
}

fn attachment_property_bytes(properties: &PropertyContext) -> Option<Vec<u8>> {
    for tag in [PR_ATTACH_DATA_BIN, PR_ATTACH_DATA_OBJ] {
        let Some(bytes) = binary_property_bytes(properties, tag) else {
            continue;
        };
        if bytes.len() == 4 && indirect_attachment_method(properties) {
            continue;
        }
        return Some(bytes);
    }
    None
}

fn indirect_attachment_method(properties: &PropertyContext) -> bool {
    matches!(i32_property(properties, PR_ATTACH_METHOD), Some(2..=6))
}

fn bool_property(properties: &PropertyContext, tag: u32) -> Option<bool> {
    let value = properties.value(tag)?;
    if value.status == "property_value_reference_unresolved" {
        return None;
    }
    match value.decoded.as_ref() {
        Some(MapiValue::Boolean(value)) => Some(*value),
        _ => None,
    }
}

fn i32_property(properties: &PropertyContext, tag: u32) -> Option<i32> {
    let value = properties.value(tag)?;
    if value.status == "property_value_reference_unresolved" {
        return None;
    }
    match value.decoded.as_ref() {
        Some(MapiValue::Integer32(value)) => Some(*value),
        _ => None,
    }
}

fn size_status(declared_size_bytes: Option<u64>, actual_size_bytes: Option<u64>) -> String {
    match (declared_size_bytes, actual_size_bytes) {
        (Some(declared), Some(actual)) if declared == actual => "size_matched".to_string(),
        (Some(_), Some(_)) => "size_mismatch".to_string(),
        (Some(_), None) => "payload_unavailable_declared_size_present".to_string(),
        (None, Some(_)) => "declared_size_absent".to_string(),
        (None, None) => "payload_unavailable_size_unknown".to_string(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::hexenc::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        attachment_metadata_from_properties, attachment_payload,
        attachment_payload_from_properties, file_extension, safe_filename,
        unavailable_attachment_record, unavailable_attachment_record_from_properties,
        AttachmentMetadata, ATTACH_METHOD_EMBEDDED_MESSAGE,
    };
    use crate::pst::mapi::{
        MapiValue, PR_ATTACH_CONTENT_ID, PR_ATTACH_DATA_BIN, PR_ATTACH_DATA_OBJ,
        PR_ATTACH_FILENAME, PR_ATTACH_LONG_FILENAME, PR_ATTACH_METHOD, PR_ATTACH_MIME_TAG,
        PR_ATTACH_SIZE,
    };
    use crate::pst::property_context::{PropertyContext, PropertyValue};

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(
            safe_filename(Some("report:final?.pdf"), 0),
            "report_final_.pdf"
        );
        assert_eq!(safe_filename(Some("../secret.txt"), 1), "secret.txt");
        assert_eq!(safe_filename(Some("   "), 2), "attachment_2");
        assert_eq!(safe_filename(None, 3), "attachment_3");
    }

    #[test]
    fn extracts_extensions() {
        assert_eq!(file_extension("file.PDF"), Some("pdf".to_string()));
        assert_eq!(file_extension("file"), None);
    }

    #[test]
    fn prefers_long_filename_and_falls_back_to_short_filename() {
        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_LONG_FILENAME,
            PropertyValue {
                tag: PR_ATTACH_LONG_FILENAME,
                name: "attachment_long_filename".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("long report.pdf".to_string())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_FILENAME,
            PropertyValue {
                tag: PR_ATTACH_FILENAME,
                name: "attachment_filename".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("short.pdf".to_string())),
                status: "selected".to_string(),
            },
        );
        let properties = PropertyContext { values };
        let metadata = attachment_metadata_from_properties(&properties);
        assert_eq!(
            metadata.filename_original.as_deref(),
            Some("long report.pdf")
        );

        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_FILENAME,
            PropertyValue {
                tag: PR_ATTACH_FILENAME,
                name: "attachment_filename".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("short report.pdf".to_string())),
                status: "selected".to_string(),
            },
        );
        let metadata = attachment_metadata_from_properties(&PropertyContext { values });
        assert_eq!(
            metadata.filename_original.as_deref(),
            Some("short report.pdf")
        );
    }

    #[test]
    fn builds_attachment_payload() {
        let payload = attachment_payload(
            "msg_123",
            0,
            AttachmentMetadata {
                filename_original: Some("report.pdf".to_string()),
                content_type: Some("application/pdf".to_string()),
                is_inline: false,
                content_id: None,
                attachment_method: Some(1),
                declared_size_bytes: Some(9),
                ..AttachmentMetadata::default()
            },
            b"pdf bytes".to_vec(),
        );

        assert_eq!(payload.record.message_key, "msg_123");
        assert_eq!(payload.record.filename_safe, "report.pdf");
        assert_eq!(payload.record.extension.as_deref(), Some("pdf"));
        assert_eq!(
            payload.record.content_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(payload.record.size_bytes, 9);
        assert_eq!(payload.record.declared_size_bytes, Some(9));
        assert_eq!(payload.record.size_status, "size_matched");
        assert_eq!(payload.record.attachment_method, Some(1));
        assert_eq!(
            payload.record.source_ref,
            "mapi:PR_ATTACH_DATA_BIN/by_value"
        );
        assert_eq!(payload.record.rendering_position, Some(0));
        assert_eq!(payload.record.extraction_status, "extracted");
        assert_eq!(payload.bytes, b"pdf bytes");
    }

    #[test]
    fn builds_attachment_payload_from_properties() {
        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_DATA_BIN,
            PropertyValue {
                tag: PR_ATTACH_DATA_BIN,
                name: "attachment_data".to_string(),
                raw: b"image-bytes".to_vec(),
                decoded: Some(MapiValue::Binary(b"image-bytes".to_vec())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_LONG_FILENAME,
            PropertyValue {
                tag: PR_ATTACH_LONG_FILENAME,
                name: "attachment_long_filename".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("image.png".to_string())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_MIME_TAG,
            PropertyValue {
                tag: PR_ATTACH_MIME_TAG,
                name: "attachment_mime_tag".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("image/png".to_string())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_CONTENT_ID,
            PropertyValue {
                tag: PR_ATTACH_CONTENT_ID,
                name: "attachment_content_id".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("cid-1".to_string())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_SIZE,
            PropertyValue {
                tag: PR_ATTACH_SIZE,
                name: "attachment_size".to_string(),
                raw: 11i32.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(11)),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_METHOD,
            PropertyValue {
                tag: PR_ATTACH_METHOD,
                name: "attachment_method".to_string(),
                raw: 1i32.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(1)),
                status: "selected".to_string(),
            },
        );
        let properties = PropertyContext { values };

        let payload = attachment_payload_from_properties("msg_123", 0, &properties).unwrap();
        assert_eq!(payload.record.filename_safe, "image.png");
        assert_eq!(payload.record.content_type.as_deref(), Some("image/png"));
        assert!(payload.record.is_inline);
        assert_eq!(payload.record.content_id.as_deref(), Some("cid-1"));
        assert_eq!(payload.record.declared_size_bytes, Some(11));
        assert_eq!(payload.record.size_status, "size_matched");
        assert_eq!(payload.record.attachment_method, Some(1));
        assert_eq!(
            payload.record.source_ref,
            "mapi:PR_ATTACH_DATA_BIN/by_value"
        );
        assert_eq!(payload.record.rendering_position, Some(0));
        assert_eq!(payload.bytes, b"image-bytes");
    }

    #[test]
    fn extracts_direct_object_payloads_and_four_byte_by_value_payloads() {
        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_DATA_OBJ,
            PropertyValue {
                tag: PR_ATTACH_DATA_OBJ,
                name: "attachment_data_object".to_string(),
                raw: b"ole-object".to_vec(),
                decoded: Some(MapiValue::Unknown(b"ole-object".to_vec())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_METHOD,
            PropertyValue {
                tag: PR_ATTACH_METHOD,
                name: "attachment_method".to_string(),
                raw: 6i32.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(6)),
                status: "selected".to_string(),
            },
        );
        let payload =
            attachment_payload_from_properties("msg_123", 0, &PropertyContext { values }).unwrap();
        assert_eq!(payload.bytes, b"ole-object");

        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_DATA_BIN,
            PropertyValue {
                tag: PR_ATTACH_DATA_BIN,
                name: "attachment_data".to_string(),
                raw: [1, 2, 3, 4].to_vec(),
                decoded: Some(MapiValue::Binary(vec![1, 2, 3, 4])),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_METHOD,
            PropertyValue {
                tag: PR_ATTACH_METHOD,
                name: "attachment_method".to_string(),
                raw: 1i32.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(1)),
                status: "selected".to_string(),
            },
        );
        let payload =
            attachment_payload_from_properties("msg_123", 1, &PropertyContext { values }).unwrap();
        assert_eq!(payload.bytes, [1, 2, 3, 4]);
    }

    #[test]
    fn builds_unavailable_attachment_record() {
        let record = unavailable_attachment_record(
            "msg_123",
            1,
            Some("missing.docx".to_string()),
            "payload_not_available",
        );

        assert_eq!(record.message_key, "msg_123");
        assert_eq!(record.filename_safe, "missing.docx");
        assert_eq!(record.extension.as_deref(), Some("docx"));
        assert_eq!(record.size_bytes, 0);
        assert_eq!(record.declared_size_bytes, None);
        assert_eq!(record.size_status, "payload_unavailable_size_unknown");
        assert_eq!(record.extraction_status, "payload_not_available");
    }

    #[test]
    fn builds_unavailable_attachment_record_from_properties() {
        let mut values = HashMap::new();
        values.insert(
            PR_ATTACH_LONG_FILENAME,
            PropertyValue {
                tag: PR_ATTACH_LONG_FILENAME,
                name: "attachment_long_filename".to_string(),
                raw: Vec::new(),
                decoded: Some(MapiValue::String("missing.pdf".to_string())),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_SIZE,
            PropertyValue {
                tag: PR_ATTACH_SIZE,
                name: "attachment_size".to_string(),
                raw: 42i32.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(42)),
                status: "selected".to_string(),
            },
        );
        values.insert(
            PR_ATTACH_METHOD,
            PropertyValue {
                tag: PR_ATTACH_METHOD,
                name: "attachment_method".to_string(),
                raw: ATTACH_METHOD_EMBEDDED_MESSAGE.to_le_bytes().to_vec(),
                decoded: Some(MapiValue::Integer32(ATTACH_METHOD_EMBEDDED_MESSAGE)),
                status: "selected".to_string(),
            },
        );
        let properties = PropertyContext { values };

        let record = unavailable_attachment_record_from_properties(
            "msg_123",
            1,
            &properties,
            "attachment_payload_property_absent",
        );

        assert_eq!(record.filename_safe, "missing.pdf");
        assert_eq!(record.declared_size_bytes, Some(42));
        assert_eq!(
            record.size_status,
            "payload_unavailable_declared_size_present"
        );
        assert_eq!(
            record.attachment_method,
            Some(ATTACH_METHOD_EMBEDDED_MESSAGE)
        );
        assert_eq!(
            record.extraction_status,
            "embedded_message_payload_deferred"
        );
    }

    #[test]
    fn marks_size_mismatches() {
        let payload = attachment_payload(
            "msg_123",
            3,
            AttachmentMetadata {
                filename_original: Some("bad-size.bin".to_string()),
                content_type: None,
                is_inline: false,
                content_id: None,
                attachment_method: Some(1),
                declared_size_bytes: Some(100),
                ..AttachmentMetadata::default()
            },
            vec![1, 2, 3],
        );

        assert_eq!(payload.record.size_bytes, 3);
        assert_eq!(payload.record.declared_size_bytes, Some(100));
        assert_eq!(payload.record.size_status, "size_mismatch");
    }

    #[test]
    fn preserves_inline_metadata() {
        let payload = attachment_payload(
            "msg_123",
            2,
            AttachmentMetadata {
                filename_original: Some("image.png".to_string()),
                content_type: Some("image/png".to_string()),
                is_inline: true,
                content_id: Some("cid-1".to_string()),
                attachment_method: None,
                declared_size_bytes: None,
                ..AttachmentMetadata::default()
            },
            vec![1, 2, 3],
        );

        assert!(payload.record.is_inline);
        assert_eq!(payload.record.content_id.as_deref(), Some("cid-1"));
    }
}

/// Subnode id of a message's attachment table.
const NID_ATTACHMENT_TABLE: u32 = 0x671;

/// Status of a record built from an attachment-table row whose attachment
/// object could not be read. Such a record never carries a payload.
pub const ATTACHMENT_TABLE_ROW_ONLY_STATUS: &str =
    "attachment_table_row_without_readable_attachment";

/// One row of a message's attachment table: the attachment subnode it names and
/// the metadata the row itself carries.
#[derive(Debug, Clone)]
pub struct AttachmentTableRow {
    pub node_id: u32,
    pub metadata: AttachmentMetadata,
}

/// Read a message's attachment table by column tag.
///
/// `None` means the message has no readable attachment table: the subnode is
/// absent, or the table is inconsistent and exposes no partial rows.
pub fn attachment_table_rows(
    source: TcSource<'_>,
    subnode_root: BlockId,
    fallback_charset: Option<&str>,
) -> Option<Vec<AttachmentTableRow>> {
    let (data_bid, table_subnodes) = find_subnode_entry(
        subnode_root,
        NID_ATTACHMENT_TABLE,
        source.reader,
        source.bbt,
        source.limits,
    )?;
    let table = read_table(source, data_bid, table_subnodes).ok()?;
    let decode = |raw: &[u8]| decode_string8_with_status(raw, fallback_charset).0;
    let mut rows = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let string = |tag: u32| {
            table
                .string(source, row, (tag >> 16) as u16, decode)
                .map(|value| value.filter(|value| !value.is_empty()))
        };
        let filename_original = match string(PR_ATTACH_LONG_FILENAME).ok()? {
            Some(name) => Some(name),
            None => string(PR_ATTACH_FILENAME).ok()?,
        };
        rows.push(AttachmentTableRow {
            node_id: row.row_id,
            metadata: AttachmentMetadata {
                filename_original,
                attachment_method: table
                    .u32(row, PR_ATTACH_METHOD)
                    .and_then(|value| i32::try_from(value).ok()),
                declared_size_bytes: table.u32(row, PR_ATTACH_SIZE).map(u64::from),
                ..AttachmentMetadata::default()
            },
        });
    }
    Some(rows)
}

/// Records for attachment-table rows that no emitted attachment record covers.
///
/// `records` are the records already emitted for the message. Nothing is added
/// unless the table lists more attachments than were emitted. Each emitted record
/// consumes one row with the same filename; when the rows left over are exactly
/// the missing ones they are reported with their own filename, declared size and
/// method. When the pairing is ambiguous the missing attachments are still
/// reported, but without row metadata, so no row is attributed by guesswork.
pub fn records_for_uncovered_table_rows(
    message_key: &str,
    rows: &[AttachmentTableRow],
    records: &[AttachmentRecord],
) -> Vec<AttachmentRecord> {
    let missing = rows.len().saturating_sub(records.len());
    if missing == 0 {
        return Vec::new();
    }
    let mut uncovered: Vec<&AttachmentTableRow> = rows.iter().collect();
    for record in records {
        if let Some(position) = uncovered
            .iter()
            .position(|row| row.metadata.filename_original == record.filename_original)
        {
            uncovered.remove(position);
        }
    }
    let first_ordinal = records
        .iter()
        .map(|record| record.ordinal as usize + 1)
        .max()
        .unwrap_or(0);
    let attributable = uncovered.len() == missing;
    (0..missing)
        .map(|index| {
            let (metadata, status) = if attributable {
                (
                    uncovered[index].metadata.clone(),
                    format!(
                        "{ATTACHMENT_TABLE_ROW_ONLY_STATUS}; attachment_nid=0x{:x}",
                        uncovered[index].node_id
                    ),
                )
            } else {
                (
                    AttachmentMetadata::default(),
                    format!("{ATTACHMENT_TABLE_ROW_ONLY_STATUS}; row_unattributed"),
                )
            };
            attachment_record(message_key, first_ordinal + index, metadata, None, &status)
        })
        .collect()
}

#[cfg(test)]
mod table_row_tests {
    use super::{
        records_for_uncovered_table_rows, unavailable_attachment_record, AttachmentMetadata,
        AttachmentTableRow, ATTACHMENT_TABLE_ROW_ONLY_STATUS,
    };

    fn row(node_id: u32, name: &str, size: u64) -> AttachmentTableRow {
        AttachmentTableRow {
            node_id,
            metadata: AttachmentMetadata {
                filename_original: Some(name.to_string()),
                attachment_method: Some(1),
                declared_size_bytes: Some(size),
                ..AttachmentMetadata::default()
            },
        }
    }

    #[test]
    fn reports_the_table_row_that_has_no_attachment_record() {
        let rows = [row(0x8025, "kept.bin", 10), row(0x8045, "lost.bin", 20)];
        let emitted = [unavailable_attachment_record(
            "m",
            0,
            Some("kept.bin".to_string()),
            "extracted",
        )];
        let added = records_for_uncovered_table_rows("m", &rows, &emitted);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].filename_original.as_deref(), Some("lost.bin"));
        assert_eq!(added[0].declared_size_bytes, Some(20));
        assert_eq!(added[0].size_bytes, 0);
        assert_eq!(added[0].ordinal, 1);
        assert_ne!(added[0].attachment_key, emitted[0].attachment_key);
        assert_eq!(
            added[0].extraction_status,
            format!("{ATTACHMENT_TABLE_ROW_ONLY_STATUS}; attachment_nid=0x8045")
        );
    }

    #[test]
    fn adds_nothing_when_every_row_has_a_record_and_withholds_ambiguous_metadata() {
        let rows = [row(0x8025, "a.bin", 1), row(0x8045, "b.bin", 2)];
        let both = [
            unavailable_attachment_record("m", 0, Some("a.bin".to_string()), "extracted"),
            unavailable_attachment_record("m", 1, Some("renamed.bin".to_string()), "extracted"),
        ];
        assert!(records_for_uncovered_table_rows("m", &rows, &both).is_empty());

        let renamed = [unavailable_attachment_record(
            "m",
            0,
            Some("renamed.bin".to_string()),
            "extracted",
        )];
        let added = records_for_uncovered_table_rows("m", &rows, &renamed);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].filename_original, None);
        assert_eq!(added[0].declared_size_bytes, None);
        assert!(added[0].extraction_status.ends_with("row_unattributed"));
    }

    #[test]
    fn blob_pool_shares_identical_bytes_and_separates_same_prefix_collisions() {
        use std::sync::Arc;

        let pool = super::AttachmentBlobPool::new();
        let a = vec![0x42u8; 64];
        let mut b = vec![0x42u8; 64];
        b[12] = 0x99; // Same length, first 8, mid 8, and last 8 bytes as `a`.

        let (sha_a1, arc_a1) = pool.intern_bytes(a.clone());
        let (sha_a2, arc_a2) = pool.intern_bytes(a.clone());
        let (sha_b, arc_b) = pool.intern_bytes(b.clone());
        let (sha_empty1, arc_empty1) = pool.intern_bytes(Vec::new());
        let (sha_empty2, arc_empty2) = pool.intern_bytes(Vec::new());

        assert_eq!(sha_a1, sha_a2);
        assert!(Arc::ptr_eq(&arc_a1, &arc_a2));
        assert_ne!(sha_a1, sha_b);
        assert!(!Arc::ptr_eq(&arc_a1, &arc_b));
        assert_eq!(arc_b.as_slice(), b.as_slice());
        assert_eq!(sha_empty1, sha_empty2);
        assert!(Arc::ptr_eq(&arc_empty1, &arc_empty2));

        let prehashed = pool.intern_prehashed(a, &sha_a1);
        assert!(Arc::ptr_eq(&arc_a1, &prehashed));
    }
}
