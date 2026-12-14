//! Retrieval of disk-materialized attachment bytes by stable attachment ID.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::error::{PstdError, PstdResult};
use crate::output::attachment_index::AttachmentIndex;
use crate::output::metadata::AttachmentRecord;
use crate::output::sorted_rows::{write_slices, RowBatch, SortedRows};
use crate::pst::attachments::AttachmentPayload;
use crate::pst::payload_bytes::PayloadBytes;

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
    let store = AttachmentStore::new(false);
    store.add(records, payloads, |path, bytes| {
        write_attachment_file(root, &path, bytes)
    })?;
    let count = store.finish(&mut manifest)?;
    fs::write(root.join("attachments.jsonl"), &manifest)?;
    Ok((manifest, count.files))
}

#[derive(Default)]
pub(crate) struct StorageCounts {
    pub records: usize,
    pub files: usize,
    pub reused: usize,
    pub bytes_saved: u64,
}

const SHARED_DIR: &str = "attachments/sha256/";

fn shared_path(hash: &str) -> String {
    format!("{SHARED_DIR}{hash}")
}

/// Attachments sort by message, ordinal and ID in the manifest.
type RowKey = (String, u64, String);

/// A manifest row whose shared file may turn out to belong to an earlier row.
struct SharedRow {
    key: RowKey,
    /// Where the status value belongs in the formatted row.
    status_at: usize,
    json: Vec<u8>,
    sha256: String,
    size_bytes: u64,
}

/// Writes attachment files from any thread and in any order. The manifest is
/// written at the end, in key order.
pub(crate) struct AttachmentStore {
    deduplicate: bool,
    rows: SortedRows<RowKey>,
    shared_rows: Mutex<Vec<SharedRow>>,
    /// Bytes behind each shared file. Only bytes whose digest was verified are added.
    stored: Mutex<HashMap<String, PayloadBytes>>,
    files: AtomicUsize,
    /// The first record of each batch that cannot be mapped. Reporting the smallest key
    /// at the end keeps the error independent of the order batches arrive in.
    rejected: Mutex<Vec<(RowKey, PstdError)>>,
}

impl AttachmentStore {
    pub fn new(deduplicate: bool) -> Self {
        Self {
            deduplicate,
            rows: SortedRows::default(),
            shared_rows: Mutex::default(),
            stored: Mutex::default(),
            files: AtomicUsize::new(0),
            rejected: Mutex::default(),
        }
    }

    /// Add every attachment of some messages. `write` receives a path relative to the
    /// extraction root, at most once per path, and only for verified bytes. Ambiguous
    /// records write nothing for their batch and make [`Self::finish`] fail.
    pub fn add(
        &self,
        records: &[AttachmentRecord],
        payloads: &[AttachmentPayload],
        write: impl Fn(String, &PayloadBytes) -> PstdResult<()>,
    ) -> PstdResult<()> {
        if records.is_empty() && payloads.is_empty() {
            return Ok(());
        }
        let index = AttachmentIndex::new(records, payloads);
        let mut used_paths = BTreeSet::new();
        let mut used_ids = BTreeSet::new();
        // Validate all ambiguous mappings before writing any attachment bytes.
        let mut check = |record: &AttachmentRecord| -> PstdResult<()> {
            let path = safe_relative_path(&record.archive_path)?;
            if !used_paths.insert(path) {
                return Err(PstdError::OutputWrite(format!(
                    "duplicate attachment archive path: {}",
                    record.archive_path
                )));
            }
            if !used_ids.insert(record.attachment_key.clone()) {
                return Err(duplicate_id(&record.attachment_key));
            }
            index.payload(&record.attachment_key).map_err(|reason| {
                PstdError::OutputWrite(format!("{reason}: {}", record.attachment_key))
            })?;
            Ok(())
        };
        for record in &index.records {
            if let Err(error) = check(record) {
                self.rejected
                    .lock()
                    .expect("rejected attachments poisoned")
                    .push((row_key(record), error));
                return Ok(());
            }
        }
        let mut rows = RowBatch::new(index.records.len());
        for record in &index.records {
            let payload = index.payload(&record.attachment_key).map_err(|reason| {
                PstdError::OutputWrite(format!("{reason}: {}", record.attachment_key))
            })?;
            let key = row_key(record);
            let (path, status) = match payload {
                None => (None, "attachment_payload_unavailable"),
                Some(payload)
                    if !payload_identity_matches(payload, record)
                        || payload.bytes.sha256() != record.sha256 =>
                {
                    (None, "attachment_payload_integrity_failed")
                }
                Some(payload) if self.deduplicate => {
                    let path = shared_path(&record.sha256);
                    if self.claim(&record.sha256, &payload.bytes)? {
                        write(path.clone(), &payload.bytes)?;
                    }
                    let mut json = Vec::with_capacity(1024);
                    manifest_row(&mut json, record, Some(&path), "")?;
                    const FIELD: &[u8] = br#""materialization_status":""#;
                    // Quotes inside values are escaped, so this only matches the field.
                    let status_at = json
                        .windows(FIELD.len())
                        .position(|window| window == FIELD)
                        .expect("manifest row has a status")
                        + FIELD.len();
                    self.shared_rows
                        .lock()
                        .expect("shared attachment rows poisoned")
                        .push(SharedRow {
                            key,
                            status_at,
                            json,
                            sha256: record.sha256.clone(),
                            size_bytes: record.size_bytes,
                        });
                    continue;
                }
                Some(payload) => {
                    write(record.archive_path.clone(), &payload.bytes)?;
                    self.files.fetch_add(1, Ordering::Relaxed);
                    (Some(record.archive_path.as_str()), EMITTED)
                }
            };
            rows.push(key, |out| manifest_row(out, record, path, status))?;
        }
        self.rows.add(rows);
        Ok(())
    }

    /// Whether the caller must write the shared file for these verified bytes.
    fn claim(&self, sha256: &str, bytes: &PayloadBytes) -> PstdResult<bool> {
        let prior = {
            let mut stored = self.stored.lock().expect("shared attachments poisoned");
            match stored.get(sha256) {
                Some(prior) => prior.clone(),
                None => {
                    stored.insert(sha256.to_string(), bytes.clone());
                    return Ok(true);
                }
            }
        };
        if prior == *bytes {
            Ok(false)
        } else {
            Err(PstdError::OutputWrite(
                "different attachment bytes share a verified SHA-256".into(),
            ))
        }
    }

    /// Write the manifest. The first row for each shared file, in key order, is
    /// reported as the one that emitted it.
    pub fn finish(self, manifest: impl Write) -> PstdResult<StorageCounts> {
        let rejected = self
            .rejected
            .into_inner()
            .expect("rejected attachments poisoned");
        if let Some((_, error)) = rejected.into_iter().min_by(|a, b| a.0.cmp(&b.0)) {
            return Err(error);
        }
        let mut counts = StorageCounts {
            files: self.files.into_inner(),
            ..StorageCounts::default()
        };
        let mut shared = self
            .shared_rows
            .into_inner()
            .expect("shared attachment rows poisoned");
        shared.sort_by(|left, right| left.key.cmp(&right.key));
        let mut seen = HashSet::new();
        let mut rows = RowBatch::new(shared.len());
        for row in &shared {
            let status = if seen.insert(row.sha256.as_str()) {
                counts.files += 1;
                EMITTED
            } else {
                counts.reused += 1;
                counts.bytes_saved += row.size_bytes;
                "attachment_file_reused"
            };
            rows.push(row.key.clone(), |out| {
                let (before, after) = row.json.split_at(row.status_at);
                for part in [before, status.as_bytes(), after] {
                    out.extend_from_slice(part);
                }
                Ok(())
            })?;
        }
        self.rows.add(rows);
        let batches = self.rows.into_batches();
        let rows = SortedRows::sorted(&batches);
        let mut ids = HashSet::with_capacity(rows.len());
        for ((_, _, id), _) in &rows {
            if !ids.insert(id.as_str()) {
                return Err(duplicate_id(id));
            }
        }
        counts.records = rows.len();
        write_slices(manifest, rows.into_iter().map(|(_, row)| row))?;
        Ok(counts)
    }
}

fn row_key(record: &AttachmentRecord) -> RowKey {
    (
        record.message_key.clone(),
        record.ordinal,
        record.attachment_key.clone(),
    )
}

const EMITTED: &str = "attachment_file_emitted";

fn duplicate_id(id: &str) -> PstdError {
    PstdError::OutputWrite(format!("duplicate attachment ID in records: {id}"))
}

/// Create one attachment file beneath `root`, with its directories. A shared file is
/// claimed once, so one that already exists did not come from this store.
pub(crate) fn write_attachment_file(root: &Path, relative: &str, bytes: &[u8]) -> PstdResult<()> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if relative.starts_with(SHARED_DIR) {
        fs::File::create_new(path)?.write_all(bytes)?;
    } else {
        fs::write(path, bytes)?;
    }
    Ok(())
}

/// Format a manifest row: the attachment record plus where its bytes are, with
/// fields in alphabetical order.
fn manifest_row(
    out: &mut Vec<u8>,
    record: &AttachmentRecord,
    materialized_path: Option<&str>,
    materialization_status: &str,
) -> PstdResult<()> {
    #[derive(serde::Serialize)]
    struct Row<'a> {
        archive_path: &'a str,
        attachment_key: &'a str,
        attachment_method: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        authoritative: Option<bool>,
        content_id: &'a Option<String>,
        content_type: &'a Option<String>,
        declared_size_bytes: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        embedded_message_key: &'a Option<String>,
        extension: &'a Option<String>,
        extraction_status: &'a str,
        filename_original: &'a Option<String>,
        filename_safe: &'a str,
        is_hidden: bool,
        is_inline: bool,
        materialization_status: &'a str,
        materialized_path: Option<&'a str>,
        message_key: &'a str,
        mime_sequence: Option<u64>,
        ordinal: u64,
        rendering_position: Option<u64>,
        sha256: &'a str,
        size_bytes: u64,
        size_status: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_body_key: &'a Option<String>,
        source_ref: &'a str,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        synthetic: bool,
    }
    // Naming every field makes a new one a compile error here.
    let AttachmentRecord {
        message_key,
        attachment_key,
        filename_original,
        filename_safe,
        content_type,
        extension,
        size_bytes,
        declared_size_bytes,
        size_status,
        sha256,
        is_inline,
        is_hidden,
        content_id,
        attachment_method,
        source_ref,
        rendering_position,
        mime_sequence,
        embedded_message_key,
        source_body_key,
        synthetic,
        authoritative,
        ordinal,
        archive_path,
        extraction_status,
    } = record;
    let row = Row {
        archive_path,
        attachment_key,
        attachment_method: *attachment_method,
        authoritative: *authoritative,
        content_id,
        content_type,
        declared_size_bytes: *declared_size_bytes,
        embedded_message_key,
        extension,
        extraction_status,
        filename_original,
        filename_safe,
        is_hidden: *is_hidden,
        is_inline: *is_inline,
        materialization_status,
        materialized_path,
        message_key,
        mime_sequence: *mime_sequence,
        ordinal: *ordinal,
        rendering_position: *rendering_position,
        sha256,
        size_bytes: *size_bytes,
        size_status,
        source_body_key,
        source_ref,
        synthetic: *synthetic,
    };
    Ok(serde_json::to_writer(out, &row)?)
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

fn safe_relative_path(path: &str) -> PstdResult<PathBuf> {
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
    Ok(path.to_path_buf())
}

fn payload_identity_matches(payload: &AttachmentPayload, record: &AttachmentRecord) -> bool {
    payload.record.message_key == record.message_key
        && payload.record.attachment_key == record.attachment_key
        && payload.record.archive_path == record.archive_path
        && payload.bytes.len() as u64 == record.size_bytes
        && payload.record.sha256 == record.sha256
        && payload.record.size_bytes == record.size_bytes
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
        let mut payloads = [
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
        payloads[5].bytes = b"rame".to_vec().into();
        let mut manifest = Vec::new();
        let store = super::AttachmentStore::new(true);
        // Later messages can arrive first. The manifest still credits the first in order.
        for i in (0..records.len()).rev() {
            store
                .add(
                    &records[i..=i],
                    payloads.get(i..=i).unwrap_or_default(),
                    |path, bytes| super::write_attachment_file(root.path(), &path, bytes),
                )
                .unwrap();
        }
        let counts = store.finish(&mut manifest).unwrap();
        assert_eq!((counts.files, counts.reused, counts.bytes_saved), (3, 2, 4));
        assert_eq!(counts.records, 7);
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
            assert_eq!(got.bytes, payload.bytes.as_slice());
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
    fn manifest_rows_match_the_record_serializer_with_sorted_fields() {
        let mut record = attachment_payload(
            "msg_1",
            3,
            AttachmentMetadata {
                filename_original: Some("a \"materialization_status\":\" b.txt".to_string()),
                declared_size_bytes: Some(9),
                ..Default::default()
            },
            b"bytes".to_vec(),
        )
        .record;
        for full in [false, true] {
            if full {
                record.embedded_message_key = Some("msg_2".into());
                record.source_body_key = Some("body_1".into());
                record.synthetic = true;
                record.authoritative = Some(false);
            }
            for path in [None, Some("attachments/x")] {
                let mut expected = serde_json::to_value(&record).unwrap();
                expected["materialized_path"] = path.into();
                expected["materialization_status"] = "status".into();
                let mut actual = Vec::new();
                super::manifest_row(&mut actual, &record, path, "status").unwrap();
                assert_eq!(actual, serde_json::to_vec(&expected).unwrap());
            }
        }
    }

    #[test]
    fn duplicate_ids_in_separate_batches_are_rejected() {
        let payload = attachment_payload("a", 0, AttachmentMetadata::default(), b"x".to_vec());
        let store = super::AttachmentStore::new(false);
        for _ in 0..2 {
            let records = [payload.record.clone()];
            store.add(&records, &[], |_, _| Ok(())).unwrap();
        }
        assert!(store.finish(Vec::new()).is_err());
    }

    #[test]
    fn the_first_ambiguous_record_is_reported_in_any_arrival_order() {
        let records = |message: &str| {
            let payload =
                attachment_payload(message, 0, AttachmentMetadata::default(), b"x".to_vec());
            let mut again = payload.record.clone();
            again.archive_path.push_str(".copy");
            [payload.record, again]
        };
        let batches = [records("a"), records("b"), records("c")];
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let store = super::AttachmentStore::new(true);
            for i in order {
                store.add(&batches[i], &[], |_, _| unreachable!()).unwrap();
            }
            let mut manifest = Vec::new();
            let error = store.finish(&mut manifest).map(drop).unwrap_err();
            assert!(error.to_string().contains("duplicate attachment ID"));
            assert!(error.to_string().contains(&batches[0][0].attachment_key));
            assert!(manifest.is_empty());
        }
    }

    #[test]
    fn shared_files_never_replace_an_existing_file() {
        let root = tempdir().unwrap();
        let path = super::shared_path("digest");
        super::write_attachment_file(root.path(), &path, b"first").unwrap();
        assert!(super::write_attachment_file(root.path(), &path, b"second").is_err());
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"first");
    }
}
