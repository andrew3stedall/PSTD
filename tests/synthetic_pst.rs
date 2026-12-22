//! Extracts a generated mailbox and checks the result against the generator's manifest.
//!
//! The emitter in `tools/synthetic_pst.rs` is written from the MS-PST layouts and
//! shares no code with the reader, so these tests compare two independent
//! implementations. Reader gaps that are known and tracked are listed in the
//! `*_GAPS` constants with their issue; everything else must match exactly.

#[path = "../tools/synthetic_pst.rs"]
mod synthetic_pst;

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::Path;

use serde_json::Value;
use synthetic_pst::{fnv1a64, Config, Fault, Manifest, ManifestMessage, Scenario};

// Known reader gaps. Each constant names the only assertions it switches off and the
// issue that tracks it; remove the entry when the issue is fixed.

const MESSAGES: usize = 72;
const LARGE_MESSAGES: usize = 1_200;
const SEED: u64 = 7;

struct Extraction {
    members: HashMap<String, Vec<u8>>,
}

impl Extraction {
    fn rows(&self, name: &str) -> Vec<Value> {
        let Some(bytes) = self.members.get(&format!("data/{name}.jsonl")) else {
            return Vec::new();
        };
        std::str::from_utf8(bytes)
            .expect("jsonl is utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("jsonl row parses"))
            .collect()
    }

    fn payload(&self, archive_path: Option<&str>) -> Option<&[u8]> {
        self.members.get(archive_path?).map(Vec::as_slice)
    }
}

fn generate(dir: &Path, name: &str) -> (std::path::PathBuf, Manifest) {
    generate_sized(dir, name, MESSAGES)
}

fn generate_sized(dir: &Path, name: &str, messages: usize) -> (std::path::PathBuf, Manifest) {
    let path = dir.join(name);
    let mut bytes = Cursor::new(Vec::new());
    let manifest = synthetic_pst::generate(
        &mut bytes,
        Config {
            seed: SEED,
            messages,
        },
    )
    .expect("generation succeeds");
    std::fs::write(&path, bytes.into_inner()).expect("fixture is written");
    (path, manifest)
}

fn extract(input: &Path, output: &Path) -> Extraction {
    extract_with(input, output, Default::default())
}

fn extract_with(input: &Path, output: &Path, readpst: pstd::config::ReadpstPolicy) -> Extraction {
    let config = pstd::config::ExtractConfig {
        input: input.to_path_buf(),
        output: output.to_path_buf(),
        overwrite: true,
        manifest_only: false,
        archive_format: "tar".to_string(),
        data_format: "jsonl".to_string(),
        tar_shard_size_mb: 1024,
        progress: "none".to_string(),
        log_level: "info".to_string(),
        profile: "balanced".to_string(),
        readpst,
    };
    pstd::engine::runner::run_extract(config).expect("extraction of a damaged mailbox succeeds");

    let mut members = HashMap::new();
    let mut shards: Vec<_> = std::fs::read_dir(output.join("archives"))
        .expect("archives directory exists")
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    shards.sort();
    for shard in shards {
        let mut archive = tar::Archive::new(std::fs::File::open(shard).expect("shard opens"));
        for entry in archive.entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            let path = entry
                .path()
                .expect("entry path")
                .to_string_lossy()
                .into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).expect("entry bytes");
            members.insert(path, bytes);
        }
    }
    Extraction { members }
}

fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap_or("").to_string()
}

/// The folder path compared between manifest and extraction. The manifest writes
/// paths without the leading separator.
fn leaf(folder: &str) -> &str {
    folder.trim_start_matches('/')
}

/// Message records keyed by node id. Embedded messages surface as extra records with
/// an `embedded_nid_` identity and are not part of the manifest's top-level list.
fn top_level_messages(extraction: &Extraction) -> HashMap<String, Value> {
    let mut messages = HashMap::new();
    for row in extraction.rows("messages") {
        let node = text(&row, "message_node_id");
        if node.starts_with("node_") {
            assert!(
                messages.insert(node.clone(), row).is_none(),
                "duplicate message record for {node}"
            );
        }
    }
    messages
}

#[test]
fn generation_is_deterministic_and_covers_every_scenario() {
    let dir = tempfile::tempdir().unwrap();
    let (first, manifest) = generate(dir.path(), "first.pst");
    let (second, _) = generate(dir.path(), "second.pst");
    let first = std::fs::read(first).unwrap();
    assert_eq!(first, std::fs::read(second).unwrap());
    assert_eq!(first.len() as u64, manifest.file_bytes);
    assert_eq!(&first[..4], b"!BDN");

    for scenario in synthetic_pst::SPECIAL_SCENARIOS {
        assert!(
            manifest
                .messages
                .iter()
                .any(|message| message.scenario == *scenario),
            "scenario {} is not generated",
            scenario.label()
        );
    }
    assert!(manifest.messages.iter().any(|message| message.draft));
    assert!(manifest.messages.iter().any(|message| message.deleted));
    let json = manifest.to_json();
    let parsed: Value = serde_json::from_str(&json).expect("manifest is valid JSON");
    assert_eq!(parsed["messages"].as_array().unwrap().len(), MESSAGES);
}

/// Every recovered message has one row per body representation; an HTML-only
/// message's text is derived from its HTML, never stored as a source body (#607).
#[test]
fn html_only_messages_get_a_derived_text_representation() {
    let dir = tempfile::tempdir().unwrap();
    let (input, manifest) = generate(dir.path(), "mailbox.pst");
    let extraction = extract(&input, &dir.path().join("out"));
    let messages = top_level_messages(&extraction);
    let mut representations: HashMap<String, Vec<Value>> = HashMap::new();
    for row in extraction.rows("body_representations") {
        representations
            .entry(text(&row, "message_key"))
            .or_default()
            .push(row);
    }
    let mut html_only = 0;
    for expected in manifest.messages.iter().filter(|m| m.recoverable()) {
        let Some(row) = messages.get(&format!("node_{:x}", expected.node_id)) else {
            continue;
        };
        let rows = &representations[&text(row, "message_key")];
        let kinds: Vec<String> = rows.iter().map(|row| text(row, "representation")).collect();
        assert_eq!(kinds, ["text", "html", "rtf"], "message {}", expected.index);
        if expected.scenario != Scenario::HtmlOnly {
            continue;
        }
        html_only += 1;
        let (derived, html) = (&rows[0], &rows[1]);
        assert_eq!(text(html, "origin"), "source");
        assert_eq!(text(derived, "origin"), "derived");
        assert_eq!(
            text(derived, "coverage"),
            "DERIVED_REPRESENTATION_AVAILABLE"
        );
        assert_eq!(text(derived, "transformation"), "html_to_text_v1");
        assert_eq!(derived["source_body_key"], html["body_key"]);
        assert_eq!(derived["source_sha256"], html["sha256"]);
        assert_eq!(
            extraction.payload(derived["archive_path"].as_str()),
            Some(format!("html body {}", expected.index).as_bytes())
        );
        assert_eq!(text(&rows[2], "coverage"), "SOURCE_BODY_MISS");
    }
    assert!(html_only > 0, "the mailbox has HTML-only messages");
    // Derived text never becomes a source body.
    assert!(extraction
        .rows("bodies")
        .iter()
        .all(|row| !text(row, "archive_path").starts_with("bodies/derived/")));
}

#[test]
fn extraction_matches_the_manifest_and_contains_every_fault() {
    let dir = tempfile::tempdir().unwrap();
    let (input, manifest) = generate(dir.path(), "mailbox.pst");
    let extraction = extract(&input, &dir.path().join("out"));

    let messages = top_level_messages(&extraction);
    assert_eq!(
        messages.len(),
        manifest.messages.len(),
        "one record per message"
    );
    let mut bodies: HashMap<String, Vec<Value>> = HashMap::new();
    for row in extraction.rows("bodies") {
        bodies
            .entry(text(&row, "message_key"))
            .or_default()
            .push(row);
    }
    let mut recipients: HashMap<String, usize> = HashMap::new();
    for row in extraction.rows("recipients") {
        *recipients.entry(text(&row, "message_key")).or_default() += 1;
    }
    let mut attachments: HashMap<String, Vec<Value>> = HashMap::new();
    for row in extraction.rows("attachments") {
        attachments
            .entry(text(&row, "message_key"))
            .or_default()
            .push(row);
    }

    // Every folder is discovered.
    let folder_names: Vec<String> = extraction
        .rows("folders")
        .iter()
        .map(|row| leaf(&text(row, "folder_path")).to_string())
        .collect();
    for folder in &manifest.folders {
        assert!(
            folder_names.iter().any(|name| name == leaf(folder)),
            "folder {folder} was not discovered"
        );
    }

    // A contents-table row without a node must not invent a message.
    for ghost in &manifest.dangling_contents_rows {
        assert!(!messages.contains_key(&format!("node_{ghost:x}")));
    }

    for expected in &manifest.messages {
        let context = format!("message {} ({})", expected.index, expected.scenario.label());
        let node = format!("node_{:x}", expected.node_id);
        let row = messages
            .get(&node)
            .unwrap_or_else(|| panic!("{context}: no message record"));
        let key = text(row, "message_key");

        if !expected.recoverable() {
            // The node is unreadable: nothing may be presented as decoded content.
            assert!(
                row["subject"].is_null(),
                "{context}: subject from unreadable node"
            );
            assert!(
                row["sender_email"].is_null(),
                "{context}: sender from unreadable node"
            );
            let leaked = bodies.get(&key).is_some_and(|rows| {
                rows.iter()
                    .any(|body| extraction.payload(body["archive_path"].as_str()).is_some())
            });
            assert!(!leaked, "{context}: body payload from unreadable node");
            assert!(
                !recipients.contains_key(&key),
                "{context}: recipients from unreadable node"
            );
            assert!(
                !attachments.contains_key(&key),
                "{context}: attachments from unreadable node"
            );
            continue;
        }

        assert_eq!(text(row, "subject"), expected.subject, "{context}: subject");
        assert_eq!(
            text(row, "message_class"),
            expected.message_class,
            "{context}: class"
        );
        assert_eq!(
            text(row, "internet_message_id"),
            expected.internet_message_id,
            "{context}: message id"
        );
        if expected.in_contents_table {
            assert_eq!(
                leaf(&text(row, "folder_path")),
                leaf(&expected.folder),
                "{context}: folder"
            );
        }
        if expected.draft {
            let flags: u32 = text(row, "message_flags")
                .parse()
                .expect("flags are numeric");
            assert_ne!(flags & 0x08, 0, "{context}: draft keeps the unsent flag");
            assert!(
                row["sender_email"].is_null(),
                "{context}: draft has no sender"
            );
        }

        check_body(&extraction, &bodies, &key, expected, &context);

        assert_eq!(
            recipients.get(&key).copied().unwrap_or(0),
            expected.recipient_count,
            "{context}: recipients"
        );

        check_attachments(&extraction, attachments.get(&key), expected, &context);
    }
}

fn check_body(
    extraction: &Extraction,
    bodies: &HashMap<String, Vec<Value>>,
    key: &str,
    expected: &ManifestMessage,
    context: &str,
) {
    let rows = bodies.get(key).map(Vec::as_slice).unwrap_or(&[]);
    let payload = |kind: &str| {
        rows.iter()
            .filter(|row| row["body_type"] == kind)
            .find_map(|row| extraction.payload(row["archive_path"].as_str()))
    };
    if !expected.body_text.is_empty() {
        let text = payload("text").unwrap_or_else(|| panic!("{context}: no text body payload"));
        assert_eq!(
            fnv1a64(text),
            fnv1a64(expected.body_text.as_bytes()),
            "{context}: text body bytes"
        );
    }
    if expected.body_text.is_empty() {
        assert!(
            payload("text").is_none_or(<[u8]>::is_empty),
            "{context}: text body payload for a message without a text body"
        );
    }
    if expected.has_html {
        assert!(payload("html").is_some(), "{context}: no html body payload");
    }
}

fn check_attachments(
    extraction: &Extraction,
    rows: Option<&Vec<Value>>,
    expected: &ManifestMessage,
    context: &str,
) {
    let rows = rows.map(Vec::as_slice).unwrap_or(&[]);
    for attachment in &expected.attachments {
        if attachment.embedded_message {
            let row = rows
                .iter()
                .find(|row| row["filename_original"] == attachment.filename.as_str())
                .unwrap_or_else(|| panic!("{context}: no record for the embedded message"));
            assert_eq!(row["attachment_method"], 5, "{context}: embedded method");
            continue;
        }
        if attachment.fault == Fault::MissingBlock {
            if let Some(row) = rows
                .iter()
                .find(|row| row["filename_original"] == attachment.filename.as_str())
            {
                assert!(
                    extraction.payload(row["archive_path"].as_str()).is_none(),
                    "{context}: unresolved reference emitted as payload"
                );
                assert!(!row["extraction_status"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("attachment_payload_extracted"));
            }
            continue;
        }
        if attachment.fault == Fault::Garbage || attachment.dangling_row {
            let row = rows
                .iter()
                .find(|row| row["filename_original"] == attachment.filename.as_str())
                .unwrap_or_else(|| {
                    panic!("{context}: no record for damaged {}", attachment.filename)
                });
            assert!(
                extraction.payload(row["archive_path"].as_str()).is_none(),
                "{context}: damaged attachment emitted a payload"
            );
            assert_eq!(row["size_bytes"], 0, "{context}: damaged attachment size");
            assert!(
                row["extraction_status"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("attachment_table_row_without_readable_attachment"),
                "{context}: damaged attachment status {}",
                row["extraction_status"]
            );
            continue;
        }
        if matches!(
            attachment.fault,
            Fault::ChecksumMismatch | Fault::TruncatedTree
        ) {
            // The attachment itself is readable but its data is not: a record
            // must exist, without a payload and without an extracted status.
            let row = rows
                .iter()
                .find(|row| row["filename_original"] == attachment.filename.as_str())
                .unwrap_or_else(|| {
                    panic!("{context}: no record for damaged {}", attachment.filename)
                });
            assert!(
                extraction.payload(row["archive_path"].as_str()).is_none(),
                "{context}: damaged attachment data emitted as payload"
            );
            let status = row["extraction_status"].as_str().unwrap_or("");
            assert!(
                !status.starts_with("attachment_payload_extracted"),
                "{context}: damaged attachment status {status}"
            );
            if attachment.fault == Fault::ChecksumMismatch {
                assert!(
                    status.contains("block_checksum_mismatch"),
                    "{context}: checksum mismatch is not named in {status}"
                );
            }
            continue;
        }
        assert!(
            attachment.fault == Fault::None,
            "{context}: damaged attachments need explicit assertions"
        );
        let row = rows
            .iter()
            .find(|row| row["filename_original"] == attachment.filename.as_str())
            .unwrap_or_else(|| panic!("{context}: no record for {}", attachment.filename));
        let bytes = extraction
            .payload(row["archive_path"].as_str())
            .unwrap_or_else(|| panic!("{context}: no payload for {}", attachment.filename));
        assert_eq!(
            bytes.len(),
            attachment.size,
            "{context}: {} size",
            attachment.filename
        );
        assert_eq!(
            fnv1a64(bytes),
            attachment.fnv1a64,
            "{context}: {} bytes",
            attachment.filename
        );
    }
}

#[test]
fn duplicate_message_ids_are_both_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let (input, manifest) = generate(dir.path(), "mailbox.pst");
    let duplicate = manifest
        .messages
        .iter()
        .find(|message| message.scenario == Scenario::DuplicateMessageId)
        .expect("scenario is generated");
    let sharing: Vec<&ManifestMessage> = manifest
        .messages
        .iter()
        .filter(|message| message.internet_message_id == duplicate.internet_message_id)
        .collect();
    assert!(
        sharing.len() >= 2,
        "the mailbox holds a duplicate message id pair"
    );

    let extraction = extract(&input, &dir.path().join("out"));
    let messages = top_level_messages(&extraction);
    for message in sharing {
        let row = &messages[&format!("node_{:x}", message.node_id)];
        assert_eq!(
            text(row, "internet_message_id"),
            duplicate.internet_message_id
        );
        assert_eq!(text(row, "subject"), message.subject);
    }
}

/// A mailbox large enough for multi-level row indexes, table rows stored in subnodes
/// and multi-block heaps.
#[test]
fn large_mailbox_keeps_every_message() {
    let dir = tempfile::tempdir().unwrap();
    let (input, manifest) = generate_sized(dir.path(), "large.pst", LARGE_MESSAGES);
    let extraction = extract(&input, &dir.path().join("out"));
    let messages = top_level_messages(&extraction);
    assert_eq!(
        messages.len(),
        manifest.messages.len(),
        "one record per message"
    );

    for expected in manifest
        .messages
        .iter()
        .filter(|message| message.recoverable())
    {
        let context = format!("message {} ({})", expected.index, expected.scenario.label());
        let row = messages
            .get(&format!("node_{:x}", expected.node_id))
            .unwrap_or_else(|| panic!("{context}: no message record"));
        assert_eq!(text(row, "subject"), expected.subject, "{context}: subject");
        if expected.in_contents_table {
            assert_eq!(
                leaf(&text(row, "folder_path")),
                leaf(&expected.folder),
                "{context}: folder"
            );
        }
    }
}

#[test]
fn direct_export_preserves_canonical_rows_across_worker_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let (input, _) = generate_sized(dir.path(), "parallel.pst", 300);
    let canonical = extract(&input, &dir.path().join("canonical"));
    let normalize = |mut rows: Vec<Value>| {
        for row in &mut rows {
            row.as_object_mut().unwrap().remove("run_id");
        }
        rows
    };
    let expected = normalize(canonical.rows("email_content"));
    assert!(expected.len() > 256);
    let mut reference = None;
    for jobs in ["1", "8"] {
        let dest = dir.path().join(jobs);
        assert!(std::process::Command::new(env!("CARGO_BIN_EXE_pstd"))
            .args(["export-files", "--input"])
            .arg(&input)
            .arg("--output")
            .arg(&dest)
            .args(["--jobs", jobs])
            .status()
            .unwrap()
            .success());
        let rows = std::fs::read_to_string(dest.join("email_content.ndjson"))
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        assert_eq!(normalize(rows), expected);
        let mut files = std::collections::BTreeMap::new();
        for name in ["message_status.ndjson", "attachments.jsonl"] {
            let bytes = std::fs::read(dest.join(name)).unwrap();
            for line in std::str::from_utf8(&bytes).unwrap().lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                let path = if row["status"] == "emitted_message_file" {
                    Some(format!("eml/{}.eml", row["message_key"].as_str().unwrap()))
                } else {
                    row["materialized_path"].as_str().map(str::to_string)
                };
                if let Some(path) = path {
                    files.insert(path.clone(), std::fs::read(dest.join(path)).unwrap());
                }
            }
            files.insert(name.to_string(), bytes);
        }
        if let Some(reference) = &reference {
            assert_eq!(&files, reference);
        } else {
            reference = Some(files);
        }
    }
}

#[test]
fn direct_export_reuses_attachment_files_across_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let (input, _) = generate_sized(tmp.path(), "dedup.pst", 1200);
    let dest = tmp.path().join("export");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args(["export-files", "--deduplicate-attachments", "--input"])
        .arg(input)
        .arg("--output")
        .arg(&dest)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    let manifest = std::fs::read_to_string(dest.join("attachments.jsonl")).unwrap();
    let mut paths = HashMap::new();
    let mut reused = 0;
    let mut saved = 0;
    for line in manifest.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let Some(path) = row["materialized_path"].as_str() else {
            continue;
        };
        assert_eq!(
            path,
            format!("attachments/sha256/{}", row["sha256"].as_str().unwrap())
        );
        assert!(dest.join(path).is_file());
        if let Some(owner) = paths.insert(path.to_owned(), row["message_key"].clone()) {
            assert_ne!(owner, row["message_key"]);
            assert_eq!(row["materialization_status"], "attachment_file_reused");
            let got = pstd::output::attachment_store::retrieve_attachment_by_id(
                &dest,
                row["attachment_key"].as_str().unwrap(),
            )
            .unwrap();
            assert_eq!(got.record.message_key, row["message_key"]);
            reused += 1;
            saved += got.bytes.len();
        }
    }
    assert!(reused > 0);
    assert_eq!(summary["attachment_files"], paths.len());
    assert_eq!(summary["attachment_files_reused"], reused);
    assert_eq!(summary["attachment_bytes_saved"], saved);
    assert_eq!(
        std::fs::read_dir(dest.join("attachments/sha256"))
            .unwrap()
            .count(),
        paths.len()
    );
}

#[test]
fn deleted_items_come_from_the_store_wastebasket_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let (input, manifest) = generate(dir.path(), "mailbox.pst");
    let extraction = extract(&input, &dir.path().join("out"));
    let items: HashMap<String, Value> = extraction
        .rows("items")
        .into_iter()
        .filter(|row| row["record_kind"] == "item")
        .map(|row| (text(&row["source"], "node_id"), row))
        .collect();
    for expected in &manifest.messages {
        let node = format!("node_{:x}", expected.node_id);
        let item = items
            .get(&node)
            .unwrap_or_else(|| panic!("{node}: no item envelope"));
        assert_eq!(
            item["visibility"] == "deleted",
            expected.deleted,
            "{node}: {item}"
        );
        if expected.deleted {
            assert_eq!(item["routing_status"], "filtered_deleted", "{node}");
        }
    }
    let deleted = manifest.messages.iter().filter(|m| m.deleted).count() as u64;
    assert!(deleted > 0);
    let counts = extraction.rows("item_routing_counts");
    let deleted_rows: Vec<&Value> = counts
        .iter()
        .filter(|row| row["deleted_item_count"].as_u64() != Some(0))
        .collect();
    assert_eq!(deleted_rows.len(), 1, "one Deleted Items folder");
    assert_eq!(deleted_rows[0]["deleted_item_count"], deleted);
    let folders = extraction.rows("folders");
    let wastebasket: Vec<&Value> = folders
        .iter()
        .filter(|row| row["folder_role"] == "deleted_items")
        .collect();
    assert_eq!(wastebasket.len(), 1);
    assert_eq!(deleted_rows[0]["folder_key"], wastebasket[0]["folder_key"]);

    // Named profiles leave deleted mail out unless --include-deleted; the
    // canonical records are kept either way.
    let messages = top_level_messages(&extraction);
    let keys = |deleted: bool| -> HashSet<String> {
        manifest
            .messages
            .iter()
            .filter(|expected: &&ManifestMessage| expected.deleted == deleted)
            .map(|expected| {
                text(
                    &messages[&format!("node_{:x}", expected.node_id)],
                    "message_key",
                )
            })
            .collect()
    };
    let (deleted_keys, kept_keys) = (keys(true), keys(false));
    for include_deleted in [false, true] {
        let readpst = pstd::config::ReadpstPolicy {
            output_profile: pstd::config::OutputProfile::Eml,
            include_deleted,
            ..Default::default()
        };
        let out = dir.path().join(format!("eml_{include_deleted}"));
        let named = extract_with(&input, &out, readpst);
        let written: HashSet<String> = named
            .rows("mailbox_adapter_manifest")
            .iter()
            .filter_map(|row| row["message_key"].as_str().map(str::to_string))
            .collect();
        assert!(
            kept_keys.iter().any(|key| written.contains(key)),
            "{include_deleted}"
        );
        for key in &deleted_keys {
            assert_eq!(written.contains(key), include_deleted, "{key}");
        }
        assert_eq!(top_level_messages(&named).len(), messages.len());
    }
}
