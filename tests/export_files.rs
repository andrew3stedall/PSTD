use serde_json::Value;
use std::{fs, io::Read, path::Path, process::Command};

const INPUT: &str = "tests/fixtures/upstream/tika-testPST.pst";

fn export(input: &str, out: &Path, jobs: &str) -> bool {
    Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args(["export-files", "--input", input, "--jobs", jobs, "--output"])
        .arg(out)
        .output()
        .unwrap()
        .status
        .success()
}

fn rows(bytes: &[u8]) -> Vec<Value> {
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            row.as_object_mut().unwrap().remove("run_id");
            row
        })
        .collect()
}

#[test]
fn direct_files_match_separate_profile_and_canonical_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let reference = tmp.path().join("reference");
    assert!(Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args([
            "extract",
            "--input",
            INPUT,
            "--output-profile",
            "separate",
            "--attachment-storage",
            "disk",
            "--output"
        ])
        .arg(&reference)
        .output()
        .unwrap()
        .status
        .success());
    let shard = fs::read_dir(reference.join("archives"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut tar = tar::Archive::new(fs::File::open(shard).unwrap());
    let mut members = std::collections::HashMap::new();
    for item in tar.entries().unwrap() {
        let mut item = item.unwrap();
        let mut bytes = vec![];
        item.read_to_end(&mut bytes).unwrap();
        members.insert(item.path().unwrap().into_owned(), bytes);
    }
    let status: Value =
        serde_json::from_slice(&members[Path::new("outputs/separate-profile-status.json")])
            .unwrap();
    for jobs in ["1", "4"] {
        let out = tmp.path().join(jobs);
        assert!(export(INPUT, &out, jobs));
        assert!(!out.join("archives").exists());
        assert_eq!(
            rows(&fs::read(out.join("email_content.ndjson")).unwrap()),
            rows(&members[Path::new("data/email_content.jsonl")])
        );
        assert_eq!(
            rows(&fs::read(out.join("message_status.ndjson")).unwrap()),
            *status["decisions"].as_array().unwrap()
        );
        for file in status["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["status"] == "message_file_emitted")
        {
            let key = file["message_key"].as_str().unwrap();
            assert_eq!(
                fs::read(out.join(format!("eml/{key}.eml"))).unwrap(),
                members[Path::new(file["path"].as_str().unwrap())]
            );
        }
        let manifest = fs::read(out.join("attachments.jsonl")).unwrap();
        assert_eq!(
            manifest,
            fs::read(reference.join("attachments.jsonl")).unwrap()
        );
        for row in rows(&manifest) {
            let path = row["materialized_path"].as_str().unwrap();
            assert_eq!(
                fs::read(out.join(path)).unwrap(),
                fs::read(reference.join(path)).unwrap()
            );
        }
    }
}

#[test]
fn never_overwrites_or_publishes_failed_exports() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("new");
    assert!(!export("Cargo.toml", &out, "1"));
    assert!(!export(INPUT, &out, "0"));
    assert!(!out.exists());
    fs::create_dir(&out).unwrap();
    assert!(!export(INPUT, &out, "1"));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
}

#[test]
fn duplicate_attachment_ids_discard_staged_output() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("new");
    let result = Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args([
            "export-files",
            "--input",
            "tests/fixtures/upstream/java-libpst-dist-list.pst",
            "--jobs",
            "4",
            "--output",
        ])
        .arg(&dest)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("duplicate attachment ID"));
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

/// A mailbox whose node index is empty still exports one placeholder content row.
#[test]
fn empty_node_index_exports_a_status_row_without_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("empty.pst");
    let mut bytes = fs::read("tests/fixtures/pst/sample.pst").unwrap();
    // The Unicode header stores the NBT root's file offset here. Clear that page's entries.
    let page = u64::from_le_bytes(bytes[0xe0..0xe8].try_into().unwrap()) as usize;
    bytes[page..page + 488].fill(0);
    fs::write(&input, bytes).unwrap();
    for jobs in ["1", "4"] {
        let out = tmp.path().join(jobs);
        assert!(export(input.to_str().unwrap(), &out, jobs));
        let content = rows(&fs::read(out.join("email_content.ndjson")).unwrap());
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["item_type"], "metadata_status");
        assert_eq!(fs::read(out.join("message_status.ndjson")).unwrap(), b"");
        assert_eq!(fs::read_dir(out.join("eml")).unwrap().count(), 0);
        let summary: Value =
            serde_json::from_slice(&fs::read(out.join("run_summary.json")).unwrap()).unwrap();
        assert_eq!(summary["messages"], 1);
        assert_eq!(summary["unavailable_messages"], 0);
    }
}
