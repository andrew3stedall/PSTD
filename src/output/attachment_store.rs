//! Retrieval of disk-materialized attachment bytes by stable attachment ID.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::thread;

use sha2::{Digest, Sha256};

use crate::error::{PstdError, PstdResult};
use crate::output::metadata::AttachmentRecord;
use crate::pst::attachments::{AttachmentPayload, SharedAttachmentPayload};

#[derive(Debug, Clone)]
pub struct RetrievedAttachment {
    pub record: AttachmentRecord,
    pub bytes: Vec<u8>,
}

/// Materialize validated attachment payloads beneath an extraction root and
/// return the sidecar manifest bytes. Metadata-only and integrity-failed
/// records remain in the manifest without a file path.
pub fn write_disk_attachments(
    extraction_root: impl AsRef<Path>,
    records: &[AttachmentRecord],
    payloads: &[AttachmentPayload],
) -> PstdResult<(Vec<u8>, usize)> {
    let root = extraction_root.as_ref();
    let mut manifest = Vec::new();
    let count = write_disk_rows(root, records, payloads, &mut manifest, false)?;
    fs::write(root.join("attachments.jsonl"), &manifest)?;
    Ok((manifest, count.files))
}

#[derive(Default)]
pub(crate) struct StorageCounts {
    pub files: usize,
    pub reused: usize,
    pub bytes_saved: u64,
}

fn shared_path(hash: &str) -> String {
    format!("attachments/sha256/{hash}")
}

#[derive(Default)]
struct FastKeyHasher(u64);

impl Hasher for FastKeyHasher {
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^ (h >> 31)
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ (bytes.len() as u64);
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_le_bytes(*chunk);
            h = h.rotate_left(5).wrapping_mul(0x517c_c1b7_2722_0a95) ^ word;
        }
        for &byte in remainder {
            h = h.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte);
        }
        self.0 = h;
    }
}

type FastHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FastKeyHasher>>;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Zero-allocation disk attachment manifest row with fields in strict ASCII
/// alphabetical order, matching `serde_json::to_value(AttachmentRecord)` +
/// `materialized_path` + `materialization_status` byte-for-byte.
#[derive(serde::Serialize)]
struct DiskAttachmentManifestRow<'a> {
    archive_path: &'a str,
    attachment_key: &'a str,
    attachment_method: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authoritative: Option<bool>,
    content_id: Option<&'a str>,
    content_type: Option<&'a str>,
    declared_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    embedded_message_key: Option<&'a str>,
    extension: Option<&'a str>,
    extraction_status: &'a str,
    filename_original: Option<&'a str>,
    filename_safe: &'a str,
    is_hidden: bool,
    is_inline: bool,
    materialization_status: &'static str,
    materialized_path: Option<&'a str>,
    message_key: &'a str,
    mime_sequence: Option<u64>,
    ordinal: u64,
    rendering_position: Option<u64>,
    sha256: &'a str,
    size_bytes: u64,
    size_status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_body_key: Option<&'a str>,
    source_ref: &'a str,
    #[serde(skip_serializing_if = "is_false")]
    synthetic: bool,
}

impl<'a> DiskAttachmentManifestRow<'a> {
    fn new(
        record: &'a AttachmentRecord,
        materialized_path: Option<&'a str>,
        materialization_status: &'static str,
    ) -> Self {
        Self {
            archive_path: &record.archive_path,
            attachment_key: &record.attachment_key,
            attachment_method: record.attachment_method,
            authoritative: record.authoritative,
            content_id: record.content_id.as_deref(),
            content_type: record.content_type.as_deref(),
            declared_size_bytes: record.declared_size_bytes,
            embedded_message_key: record.embedded_message_key.as_deref(),
            extension: record.extension.as_deref(),
            extraction_status: &record.extraction_status,
            filename_original: record.filename_original.as_deref(),
            filename_safe: &record.filename_safe,
            is_hidden: record.is_hidden,
            is_inline: record.is_inline,
            materialization_status,
            materialized_path,
            message_key: &record.message_key,
            mime_sequence: record.mime_sequence,
            ordinal: record.ordinal,
            rendering_position: record.rendering_position,
            sha256: &record.sha256,
            size_bytes: record.size_bytes,
            size_status: &record.size_status,
            source_body_key: record.source_body_key.as_deref(),
            source_ref: &record.source_ref,
            synthetic: record.synthetic,
        }
    }
}

/// Fast path for direct exports whose attachment payloads were hashed and
/// deduplicated in-process by `AttachmentBlobPool`.
///
/// Validates all attachment IDs and paths before any file is written, streams
/// `attachments.jsonl` in deterministic sorted order without intermediate DOM
/// allocations, checks duplicates via O(1) `Arc::ptr_eq`, and writes physical
/// files concurrently across `jobs` worker threads.
pub(crate) fn write_shared_disk_rows(
    root: &Path,
    records: &[AttachmentRecord],
    payloads: &[SharedAttachmentPayload],
    mut manifest: impl Write,
    deduplicate: bool,
    jobs: usize,
) -> PstdResult<StorageCounts> {
    let mut all_records: Vec<&AttachmentRecord> = Vec::with_capacity(records.len());
    all_records.extend(records.iter());
    let mut keys: HashSet<&str> = HashSet::with_capacity(records.len());
    for record in records {
        if !keys.insert(record.attachment_key.as_str()) {
            return Err(PstdError::OutputWrite(format!(
                "duplicate attachment ID in records: {}",
                record.attachment_key
            )));
        }
    }
    let mut payload_map: FastHashMap<&str, Option<&SharedAttachmentPayload>> =
        FastHashMap::with_capacity_and_hasher(payloads.len(), BuildHasherDefault::default());
    for payload in payloads {
        let key = payload.record.attachment_key.as_str();
        if keys.insert(key) {
            all_records.push(&payload.record);
        }
        payload_map
            .entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(payload));
    }
    all_records.sort_by(|left, right| {
        (&left.message_key, left.ordinal, &left.attachment_key).cmp(&(
            &right.message_key,
            right.ordinal,
            &right.attachment_key,
        ))
    });

    // Validate all paths and duplicate payload IDs before writing any file.
    let mut used_paths_fast: HashSet<&str> = HashSet::with_capacity(all_records.len());
    let mut used_paths_norm: Option<HashSet<PathBuf>> = None;
    for record in &all_records {
        validate_relative_path_str(&record.archive_path)?;
        let needs_norm = record.archive_path.contains("//") || record.archive_path.contains('\\');
        if needs_norm || used_paths_norm.is_some() {
            let set = used_paths_norm.get_or_insert_with(|| {
                used_paths_fast
                    .iter()
                    .map(|p| Path::new(p).to_path_buf())
                    .collect()
            });
            if !set.insert(Path::new(&record.archive_path).to_path_buf()) {
                return Err(PstdError::OutputWrite(format!(
                    "duplicate attachment archive path: {}",
                    record.archive_path
                )));
            }
        } else if !used_paths_fast.insert(record.archive_path.as_str()) {
            return Err(PstdError::OutputWrite(format!(
                "duplicate attachment archive path: {}",
                record.archive_path
            )));
        }
        if matches!(payload_map.get(record.attachment_key.as_str()), Some(None)) {
            return Err(PstdError::OutputWrite(format!(
                "duplicate attachment ID in payloads: {}",
                record.attachment_key
            )));
        }
    }

    let mut counts = StorageCounts::default();
    let mut stored: FastHashMap<&str, &Arc<Vec<u8>>> = if deduplicate {
        FastHashMap::with_capacity_and_hasher(payloads.len(), BuildHasherDefault::default())
    } else {
        FastHashMap::default()
    };
    let mut write_jobs: Vec<(String, &Arc<Vec<u8>>)> = Vec::with_capacity(payloads.len());

    for record in &all_records {
        let payload = payload_map
            .get(record.attachment_key.as_str())
            .and_then(|slot| *slot);
        let (materialized_path, status) = match payload {
            Some(payload) if shared_payload_identity_matches(payload, record) => {
                if deduplicate {
                    if let Some(&prior) = stored.get(record.sha256.as_str()) {
                        if !Arc::ptr_eq(prior, &payload.bytes)
                            && prior.as_slice() != payload.bytes.as_slice()
                        {
                            return Err(PstdError::OutputWrite(
                                "different attachment bytes share a verified SHA-256".into(),
                            ));
                        }
                        counts.reused += 1;
                        counts.bytes_saved += record.size_bytes;
                        (Some(shared_path(&record.sha256)), "attachment_file_reused")
                    } else {
                        let path = shared_path(&record.sha256);
                        stored.insert(record.sha256.as_str(), &payload.bytes);
                        write_jobs.push((path.clone(), &payload.bytes));
                        counts.files += 1;
                        (Some(path), "attachment_file_emitted")
                    }
                } else {
                    write_jobs.push((record.archive_path.clone(), &payload.bytes));
                    counts.files += 1;
                    (Some(record.archive_path.clone()), "attachment_file_emitted")
                }
            }
            Some(_) => (None, "attachment_payload_integrity_failed"),
            None => (None, "attachment_payload_unavailable"),
        };

        let row = DiskAttachmentManifestRow::new(record, materialized_path.as_deref(), status);
        serde_json::to_writer(&mut manifest, &row)?;
        manifest.write_all(b"\n")?;
    }
    manifest.flush()?;

    if !write_jobs.is_empty() {
        if deduplicate {
            fs::create_dir_all(root.join("attachments/sha256"))?;
        } else {
            let mut dirs = HashSet::with_capacity(write_jobs.len());
            for (rel, _) in &write_jobs {
                if let Some(parent) = Path::new(rel).parent() {
                    if dirs.insert(parent) {
                        fs::create_dir_all(root.join(parent))?;
                    }
                }
            }
        }
        let workers = jobs.clamp(1, 8).min(write_jobs.len().div_ceil(64));
        let write_chunk = |chunk: &[(String, &Arc<Vec<u8>>)]| -> PstdResult<()> {
            for (rel, bytes) in chunk {
                let path = root.join(rel);
                if deduplicate {
                    fs::File::create_new(path)?.write_all(bytes)?;
                } else {
                    fs::write(path, bytes.as_slice())?;
                }
            }
            Ok(())
        };
        if workers <= 1 {
            write_chunk(&write_jobs)?;
        } else {
            thread::scope(|scope| -> PstdResult<()> {
                let mut chunks = write_jobs.chunks(write_jobs.len().div_ceil(workers));
                let first = chunks.next().unwrap();
                let handles: Vec<_> = chunks
                    .map(|chunk| scope.spawn(move || write_chunk(chunk)))
                    .collect();
                write_chunk(first)?;
                for handle in handles {
                    handle.join().expect("attachment file writer panicked")?;
                }
                Ok(())
            })?;
        }
    }

    Ok(counts)
}

/// Stream the manifest for staged exports without retaining another mailbox-sized buffer.
pub(crate) fn write_disk_rows(
    root: &Path,
    records: &[AttachmentRecord],
    payloads: &[AttachmentPayload],
    mut manifest: impl Write,
    deduplicate: bool,
) -> PstdResult<StorageCounts> {
    let index = crate::output::attachment_index::AttachmentIndex::new(records, payloads);
    let mut used_paths = std::collections::BTreeSet::new();
    let mut used_ids = HashSet::with_capacity(index.records.len());
    // Validate all ambiguous mappings before writing any attachment bytes.
    for record in &index.records {
        let path = safe_relative_path(&record.archive_path)?;
        if !used_paths.insert(path) {
            return Err(PstdError::OutputWrite(format!(
                "duplicate attachment archive path: {}",
                record.archive_path
            )));
        }
        if !used_ids.insert(record.attachment_key.as_str()) {
            return Err(PstdError::OutputWrite(format!(
                "duplicate attachment ID in records: {}",
                record.attachment_key
            )));
        }
        index.payload(&record.attachment_key).map_err(|reason| {
            PstdError::OutputWrite(format!("{reason}: {}", record.attachment_key))
        })?;
    }
    let mut counts = StorageCounts::default();
    // Only index bytes after validation and a successful write in this run.
    let mut stored: FastHashMap<&str, &[u8]> = FastHashMap::default();
    for record in &index.records {
        let payload = index.payload(&record.attachment_key).map_err(|reason| {
            PstdError::OutputWrite(format!("{reason}: {}", record.attachment_key))
        })?;
        let (materialized_path, status) = match payload {
            Some(payload) if payload_identity_matches(payload, record) => {
                let prior = stored.get(record.sha256.as_str()).copied();
                if prior == Some(payload.bytes.as_slice()) {
                    // Exact equality with a verified payload also validates this hash.
                    counts.reused += 1;
                    counts.bytes_saved += record.size_bytes;
                    (Some(shared_path(&record.sha256)), "attachment_file_reused")
                } else if sha256_hex(&payload.bytes) != record.sha256 {
                    (None, "attachment_payload_integrity_failed")
                } else if prior.is_some() {
                    return Err(PstdError::OutputWrite(
                        "different attachment bytes share a verified SHA-256".into(),
                    ));
                } else {
                    let relative = if deduplicate {
                        if stored.is_empty() {
                            fs::create_dir_all(root.join("attachments/sha256"))?;
                        }
                        let path = shared_path(&record.sha256);
                        fs::File::create_new(root.join(&path))?.write_all(&payload.bytes)?;
                        stored.insert(&record.sha256, &payload.bytes);
                        path
                    } else {
                        let path = root.join(&record.archive_path);
                        if let Some(parent) = path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::write(path, &payload.bytes)?;
                        record.archive_path.clone()
                    };
                    counts.files += 1;
                    (Some(relative), "attachment_file_emitted")
                }
            }
            Some(_) => (None, "attachment_payload_integrity_failed"),
            None => (None, "attachment_payload_unavailable"),
        };

        let row = DiskAttachmentManifestRow::new(record, materialized_path.as_deref(), status);
        serde_json::to_writer(&mut manifest, &row)?;
        manifest.write_all(b"\n")?;
    }
    manifest.flush()?;
    Ok(counts)
}

/// Retrieve an attachment from a disk-materialized extraction by its stable
/// `attachment_key`. The method accepts either an extraction root containing
/// `attachments.jsonl` or an unpacked canonical archive containing
/// `data/attachments.jsonl`.
pub fn retrieve_attachment_by_id(
    extraction_root: impl AsRef<Path>,
    attachment_id: &str,
) -> PstdResult<RetrievedAttachment> {
    if attachment_id.is_empty()
        || attachment_id.len() > 128
        || attachment_id.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
        })
    {
        return Err(PstdError::InvalidConfig(
            "attachment ID contains unsupported characters".to_string(),
        ));
    }

    let root = extraction_root.as_ref();
    let manifest_path = [
        root.join("attachments.jsonl"),
        root.join("data/attachments.jsonl"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or_else(|| {
        PstdError::SourceOpen(format!(
            "attachment manifest not found beneath {}",
            root.display()
        ))
    })?;
    let mut manifest = BufReader::new(fs::File::open(&manifest_path)?);
    let mut found = None;
    let mut line = String::new();
    loop {
        line.clear();
        if manifest.read_line(&mut line)? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let record = serde_json::from_str::<AttachmentRecord>(&line).map_err(PstdError::Json)?;
        if record.attachment_key == attachment_id {
            if found.is_some() {
                return Err(PstdError::OutputWrite(format!(
                    "attachment manifest contains duplicate attachment ID: {attachment_id}"
                )));
            }
            // Canonical archives omit materialized_path. An explicit null in a
            // disk manifest means no payload, even if a stale logical path exists.
            let row: serde_json::Value = serde_json::from_str(&line)?;
            let location = match row.get("materialized_path") {
                None => Some(record.archive_path.clone()),
                Some(value) => value.as_str().map(str::to_owned),
            };
            found = Some((record, location));
        }
    }
    let (record, location) = found.ok_or_else(|| {
        PstdError::SourceOpen(format!(
            "attachment ID not found in manifest: {attachment_id}"
        ))
    })?;
    let location =
        location.ok_or_else(|| PstdError::SourceOpen("attachment is not materialized".into()))?;
    if location != record.archive_path && location != shared_path(&record.sha256) {
        return Err(PstdError::OutputWrite(
            "unexpected attachment location".into(),
        ));
    }
    let relative_path = safe_relative_path(&location)?;
    let path = root.join(relative_path);
    let bytes = fs::read(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PstdError::SourceOpen(format!(
                "attachment {} is not disk-materialized at {}",
                attachment_id,
                path.display()
            ))
        } else {
            PstdError::Io(error)
        }
    })?;
    if bytes.len() as u64 != record.size_bytes || sha256_hex(&bytes) != record.sha256 {
        return Err(PstdError::OutputWrite(format!(
            "attachment {} failed size/hash validation",
            attachment_id
        )));
    }
    Ok(RetrievedAttachment { record, bytes })
}

fn validate_relative_path_str(path: &str) -> PstdResult<()> {
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
            )
        })
    {
        return Err(PstdError::OutputWrite(format!(
            "attachment archive path is not confined to extraction root: {}",
            path.display()
        )));
    }
    Ok(())
}

fn safe_relative_path(path: &str) -> PstdResult<PathBuf> {
    validate_relative_path_str(path)?;
    Ok(Path::new(path).to_path_buf())
}

fn payload_identity_matches(payload: &AttachmentPayload, record: &AttachmentRecord) -> bool {
    payload.record.message_key == record.message_key
        && payload.record.attachment_key == record.attachment_key
        && payload.record.archive_path == record.archive_path
        && payload.bytes.len() as u64 == record.size_bytes
        && payload.record.sha256 == record.sha256
        && payload.record.size_bytes == record.size_bytes
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn shared_payload_identity_matches(
    payload: &SharedAttachmentPayload,
    record: &AttachmentRecord,
) -> bool {
    payload.record.message_key == record.message_key
        && payload.record.attachment_key == record.attachment_key
        && payload.record.archive_path == record.archive_path
        && payload.bytes.len() as u64 == record.size_bytes
        && payload.record.sha256 == record.sha256
        && payload.record.size_bytes == record.size_bytes
        && is_sha256_hex(&record.sha256)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::hexenc::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{retrieve_attachment_by_id, write_disk_attachments};
    use crate::pst::attachments::{attachment_payload, AttachmentMetadata};

    #[test]
    fn retrieves_disk_materialized_attachment_by_stable_id() {
        let directory = tempdir().unwrap();
        let payload = attachment_payload(
            "msg_1",
            0,
            AttachmentMetadata {
                filename_original: Some("report.pdf".to_string()),
                ..Default::default()
            },
            b"pdf bytes".to_vec(),
        );
        let path = directory.path().join(&payload.record.archive_path);
        let (_, materialized_count) = write_disk_attachments(
            directory.path(),
            std::slice::from_ref(&payload.record),
            std::slice::from_ref(&payload),
        )
        .unwrap();
        assert_eq!(materialized_count, 1);
        assert!(path.is_file());

        let retrieved =
            retrieve_attachment_by_id(directory.path(), &payload.record.attachment_key).unwrap();
        assert_eq!(retrieved.record.message_key, "msg_1");
        assert_eq!(retrieved.bytes, b"pdf bytes");
    }

    #[test]
    fn shared_bytes_keep_distinct_ids_names_and_owners() {
        let root = tempdir().unwrap();
        let make = |message: &str, filename: &str, bytes: &[u8]| {
            attachment_payload(
                message,
                0,
                AttachmentMetadata {
                    filename_original: Some(filename.to_string()),
                    ..Default::default()
                },
                bytes.to_vec(),
            )
        };
        let mut payloads = vec![
            make("a", "first.txt", b"same"),
            make("b", "second.bin", b"same"),
            make("c", "first.txt", b"diff"),
            make("d", "empty", b""),
            make("e", "empty", b""),
            make("f", "bad", b"same"),
        ];
        let mut records: Vec<_> = payloads.iter().map(|p| p.record.clone()).collect();
        records.push(make("g", "missing", b"same").record);
        // Keep the declared digest and size of the verified file but corrupt its bytes.
        payloads[5].bytes[0] ^= 1;
        let mut manifest = Vec::new();
        let counts =
            super::write_disk_rows(root.path(), &records, &payloads, &mut manifest, true).unwrap();
        assert_eq!((counts.files, counts.reused, counts.bytes_saved), (3, 2, 4));
        let rows: Vec<serde_json::Value> = std::str::from_utf8(&manifest)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows[0]["materialized_path"], rows[1]["materialized_path"]);
        assert_ne!(rows[0]["materialized_path"], rows[2]["materialized_path"]);
        assert_eq!(rows[1]["materialization_status"], "attachment_file_reused");
        assert_eq!(
            rows[5]["materialization_status"],
            "attachment_payload_integrity_failed"
        );
        assert_eq!(
            rows[6]["materialization_status"],
            "attachment_payload_unavailable"
        );
        let path = root.path().join("attachments.jsonl");
        std::fs::write(&path, &manifest).unwrap();
        for payload in &payloads[..5] {
            let got =
                retrieve_attachment_by_id(root.path(), &payload.record.attachment_key).unwrap();
            assert_eq!(got.bytes, payload.bytes);
            assert_eq!(got.record.message_key, payload.record.message_key);
            assert_eq!(
                got.record.filename_original,
                payload.record.filename_original
            );
        }
        for i in [5, 6] {
            assert!(rows[i]["materialized_path"].is_null());
            let stale = root.path().join(&records[i].archive_path);
            std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
            std::fs::write(stale, b"same").unwrap();
            assert!(retrieve_attachment_by_id(root.path(), &records[i].attachment_key).is_err());
        }
        let shared = root
            .path()
            .join(rows[0]["materialized_path"].as_str().unwrap());
        std::fs::write(shared, b"oops").unwrap();
        for record in &records[..2] {
            assert!(retrieve_attachment_by_id(root.path(), &record.attachment_key).is_err());
        }
    }

    #[test]
    fn disk_manifest_row_matches_value_serialization_byte_for_byte() {
        let mut record = attachment_payload(
            "msg_1",
            0,
            AttachmentMetadata {
                filename_original: Some("quote\"test.pdf".to_string()),
                content_type: Some("application/pdf".to_string()),
                is_inline: true,
                is_hidden: true,
                content_id: Some("<cid@example>".to_string()),
                attachment_method: Some(1),
                declared_size_bytes: Some(4),
                rendering_position: Some(0),
                mime_sequence: Some(2),
            },
            b"data".to_vec(),
        )
        .record;

        for populated in [false, true] {
            if populated {
                record.embedded_message_key = Some("msg_child".to_string());
                record.source_body_key = Some("body_1".to_string());
                record.synthetic = true;
                record.authoritative = Some(true);
            }
            let expected = {
                let mut value = serde_json::to_value(&record).unwrap();
                let obj = value.as_object_mut().unwrap();
                obj.insert(
                    "materialized_path".to_string(),
                    serde_json::Value::String("attachments/sha256/abc".to_string()),
                );
                obj.insert(
                    "materialization_status".to_string(),
                    serde_json::Value::String("attachment_file_reused".to_string()),
                );
                serde_json::to_string(&value).unwrap()
            };
            let actual = serde_json::to_string(&super::DiskAttachmentManifestRow::new(
                &record,
                Some("attachments/sha256/abc"),
                "attachment_file_reused",
            ))
            .unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn write_shared_disk_rows_reuses_arc_and_rejects_hash_collision() {
        use crate::pst::attachments::{shared_attachment_payload, AttachmentBlobPool};
        use std::sync::Arc;

        let root = tempdir().unwrap();
        let pool = AttachmentBlobPool::new();
        let p1 = shared_attachment_payload(
            "m1",
            0,
            AttachmentMetadata {
                filename_original: Some("a.bin".to_string()),
                ..Default::default()
            },
            b"shared-content".to_vec(),
            &pool,
        );
        let p2 = shared_attachment_payload(
            "m2",
            0,
            AttachmentMetadata {
                filename_original: Some("b.bin".to_string()),
                ..Default::default()
            },
            b"shared-content".to_vec(),
            &pool,
        );
        assert!(Arc::ptr_eq(&p1.bytes, &p2.bytes));

        let records = vec![p1.record.clone(), p2.record.clone()];
        let mut manifest = Vec::new();
        let counts = super::write_shared_disk_rows(
            root.path(),
            &records,
            &[p1.clone(), p2.clone()],
            &mut manifest,
            true,
            2,
        )
        .unwrap();
        assert_eq!(
            (counts.files, counts.reused, counts.bytes_saved),
            (1, 1, 14)
        );
        std::fs::write(root.path().join("attachments.jsonl"), &manifest).unwrap();
        for p in [&p1, &p2] {
            let got = retrieve_attachment_by_id(root.path(), &p.record.attachment_key).unwrap();
            assert_eq!(got.bytes, b"shared-content");
            assert_eq!(got.record.filename_original, p.record.filename_original);
        }

        // Different bytes claiming the exact same SHA-256 must fail closed.
        let mut forged = p2;
        forged.bytes = Arc::new(b"DIFFERENT-BYTE".to_vec());
        let root2 = tempdir().unwrap();
        let err = super::write_shared_disk_rows(
            root2.path(),
            &records,
            &[p1, forged],
            Vec::new(),
            true,
            2,
        );
        assert!(err.is_err());
    }
}
