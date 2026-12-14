//! Retrieval of disk-materialized attachment bytes by stable attachment ID.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;

use sha2::{Digest, Sha256};

use crate::error::{PstdError, PstdResult};
use crate::output::metadata::AttachmentRecord;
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
    let count = write_disk_rows(root, records, payloads, &mut manifest, false, 1)?;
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

/// Stream the manifest for staged exports without retaining another mailbox-sized buffer.
pub(crate) fn write_disk_rows(
    root: &Path,
    records: &[AttachmentRecord],
    payloads: &[AttachmentPayload],
    mut manifest: impl Write,
    deduplicate: bool,
    jobs: usize,
) -> PstdResult<StorageCounts> {
    let index = crate::output::attachment_index::AttachmentIndex::new(records, payloads);
    let mut used_paths = std::collections::BTreeSet::new();
    let mut used_ids = std::collections::BTreeSet::new();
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
    let mut files = Vec::<(String, &PayloadBytes)>::new();
    // Only index bytes whose digest was verified in this run.
    let mut stored = HashMap::<&str, &PayloadBytes>::new();
    for record in &index.records {
        let payload = index.payload(&record.attachment_key).map_err(|reason| {
            PstdError::OutputWrite(format!("{reason}: {}", record.attachment_key))
        })?;
        let (materialized_path, status) = match payload {
            Some(payload) if payload_identity_matches(payload, record) => {
                let prior = stored.get(record.sha256.as_str()).copied();
                if payload.bytes.sha256() != record.sha256 {
                    (None, "attachment_payload_integrity_failed")
                } else if prior == Some(&payload.bytes) {
                    counts.reused += 1;
                    counts.bytes_saved += record.size_bytes;
                    (Some(shared_path(&record.sha256)), "attachment_file_reused")
                } else if prior.is_some() {
                    return Err(PstdError::OutputWrite(
                        "different attachment bytes share a verified SHA-256".into(),
                    ));
                } else {
                    let relative = if deduplicate {
                        stored.insert(&record.sha256, &payload.bytes);
                        shared_path(&record.sha256)
                    } else {
                        record.archive_path.clone()
                    };
                    files.push((relative.clone(), &payload.bytes));
                    counts.files += 1;
                    (Some(relative), "attachment_file_emitted")
                }
            }
            Some(_) => (None, "attachment_payload_integrity_failed"),
            None => (None, "attachment_payload_unavailable"),
        };

        let mut value = serde_json::to_value(record)?;
        let Some(object) = value.as_object_mut() else {
            return Err(PstdError::OutputWrite(
                "attachment record did not serialize as an object".to_string(),
            ));
        };
        object.insert(
            "materialized_path".to_string(),
            materialized_path
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null),
        );
        object.insert(
            "materialization_status".to_string(),
            serde_json::Value::String(status.to_string()),
        );
        serde_json::to_writer(&mut manifest, &value)?;
        manifest.write_all(b"\n")?;
    }
    manifest.flush()?;
    write_files(root, &files, deduplicate, jobs)?;
    Ok(counts)
}

fn write_files(
    root: &Path,
    files: &[(String, &PayloadBytes)],
    deduplicate: bool,
    jobs: usize,
) -> PstdResult<()> {
    if deduplicate && !files.is_empty() {
        fs::create_dir_all(root.join("attachments/sha256"))?;
    }
    let write_group = |group: &[(String, &PayloadBytes)]| -> PstdResult<()> {
        for (relative, bytes) in group {
            let path = root.join(relative);
            if deduplicate {
                fs::File::create_new(path)?.write_all(bytes)?;
            } else {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, bytes)?;
            }
        }
        Ok(())
    };
    let workers = jobs.min(files.len().div_ceil(64)).max(1);
    thread::scope(|scope| {
        let mut groups = files.chunks(files.len().div_ceil(workers).max(1));
        let first = groups.next().unwrap_or_default();
        let others = groups
            .map(|group| scope.spawn(move || write_group(group)))
            .collect::<Vec<_>>();
        write_group(first)?;
        for other in others {
            other.join().expect("attachment writer panicked")?;
        }
        Ok(())
    })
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
        payloads[5].bytes = b"rame".to_vec().into();
        let mut manifest = Vec::new();
        let counts =
            super::write_disk_rows(root.path(), &records, &payloads, &mut manifest, true, 2)
                .unwrap();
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
}
