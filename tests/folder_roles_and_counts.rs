//! Deleted Items is identified from the store's wastebasket EntryID, never a
//! folder name, and decoded item counts are reconciled against each folder's
//! own count properties (#604).

use std::io::Read;
use std::path::Path;

use serde_json::Value;

/// The rows of one `data/<name>.jsonl` file from a canonical extraction.
fn rows(input: &Path, name: &str) -> Vec<Value> {
    let output = tempfile::tempdir().expect("output directory");
    let config = pstd::config::ExtractConfig {
        input: input.to_path_buf(),
        output: output.path().to_path_buf(),
        overwrite: true,
        manifest_only: false,
        archive_format: "tar".to_string(),
        data_format: "jsonl".to_string(),
        tar_shard_size_mb: 1024,
        progress: "none".to_string(),
        log_level: "info".to_string(),
        profile: "balanced".to_string(),
        readpst: Default::default(),
    };
    pstd::engine::runner::run_extract(config).expect("extraction succeeds");
    let wanted = format!("data/{name}.jsonl");
    let mut rows = Vec::new();
    for shard in std::fs::read_dir(output.path().join("archives")).expect("archives") {
        let shard = shard.expect("entry").path();
        let mut archive = tar::Archive::new(std::fs::File::open(shard).expect("shard opens"));
        for entry in archive.entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            if entry.path().expect("path").to_string_lossy() != wanted {
                continue;
            }
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("utf-8 jsonl");
            rows.extend(text.lines().map(|line| serde_json::from_str(line).unwrap()));
        }
    }
    rows
}

const FIXTURES: [(&str, &str); 4] = [
    ("tests/fixtures/pst/sample.pst", "Deleted Items"),
    (
        "tests/fixtures/upstream/java-libpst-dist-list.pst",
        "Deleted Items",
    ),
    (
        "tests/fixtures/upstream/tika-testPST.pst",
        "Éléments supprimés",
    ),
    (
        "tests/fixtures/upstream/tika-various-body-types.pst",
        "Deleted Items",
    ),
];

#[test]
fn the_store_wastebasket_is_deleted_items_in_any_language() {
    for (fixture, name) in FIXTURES {
        let folders = rows(Path::new(fixture), "folders");
        let deleted: Vec<&Value> = folders
            .iter()
            .filter(|folder| folder["folder_role"] == "deleted_items")
            .collect();
        assert_eq!(deleted.len(), 1, "{fixture}");
        assert_eq!(deleted[0]["folder_name"], name, "{fixture}");
        assert_eq!(deleted[0]["folder_node_id"], "node_8062", "{fixture}");
        assert!(deleted[0]["status"]
            .as_str()
            .unwrap()
            .contains("wastebasket_from_store_entry_id; node=node_8062"));
        let items = rows(Path::new(fixture), "items");
        let envelope = items
            .iter()
            .find(|item| item["envelope_key"] == deleted[0]["folder_key"])
            .expect("folder envelope");
        assert_eq!(envelope["visibility"], "deleted", "{fixture}");
        // No upstream fixture holds items in Deleted Items, so nothing else
        // is deleted; tests/synthetic_pst.rs covers a populated one.
        assert_eq!(
            items
                .iter()
                .filter(|item| item["visibility"] == "deleted")
                .count(),
            1,
            "{fixture}"
        );
    }
}

#[test]
fn folder_counts_reconcile_with_decoded_items() {
    for (fixture, _) in FIXTURES {
        let folders = rows(Path::new(fixture), "folders");
        let counts = rows(Path::new(fixture), "item_routing_counts");
        for folder in &folders {
            let key = &folder["folder_key"];
            let children = folders
                .iter()
                .filter(|child| &child["parent_folder_key"] == key)
                .count() as u64;
            // The synthetic root counts every discovered folder.
            if !folder["folder_node_id"].is_null() {
                assert_eq!(
                    folder["child_folder_count"], children,
                    "{fixture}: {folder}"
                );
            }
            let count = counts
                .iter()
                .find(|count| &count["folder_key"] == key)
                .expect("count row per folder");
            let status = count["count_status"].as_str().unwrap();
            if fixture.ends_with("tika-various-body-types.pst")
                && folder["folder_path"] == "/Top of Outlook data file/Inbox"
            {
                continue; // see a_source_count_that_decoding_cannot_explain_is_reported
            }
            assert!(
                status.starts_with("counts_reconciled")
                    || status.starts_with("counts_partially_reconciled; content=matched")
                    || status.starts_with("not_applicable_"),
                "{fixture}: {count}"
            );
        }
    }
}

#[test]
fn a_source_count_that_decoding_cannot_explain_is_reported() {
    // The Inbox says it holds 228 associated items, but the PST has no
    // associated message nodes; the difference is reported, not hidden.
    let counts = rows(
        Path::new("tests/fixtures/upstream/tika-various-body-types.pst"),
        "item_routing_counts",
    );
    let inbox = counts
        .iter()
        .find(|count| count["folder_path"] == "/Top of Outlook data file/Inbox")
        .expect("inbox counts");
    assert_eq!(
        inbox["count_status"],
        "counts_differ; content=matched; associated=source_228_decoded_0; subfolders=matched"
    );
}
