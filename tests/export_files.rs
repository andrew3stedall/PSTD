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

fn pstd(command: &str, input: &Path, output: &Path, extra: &[&str]) -> (bool, String) {
    let result = Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args([command, "--input"])
        .arg(input)
        .arg("--output")
        .arg(output)
        .args(extra)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    (result.status.success(), stderr)
}

/// `sample.pst` with `len` bytes of an index's root page cleared. The Unicode header
/// stores the page's file offset at `root`.
fn damaged_sample(root: usize, len: usize) -> Vec<u8> {
    let mut bytes = fs::read("tests/fixtures/pst/sample.pst").unwrap();
    let page = u64::from_le_bytes(bytes[root..root + 8].try_into().unwrap()) as usize;
    bytes[page..page + len].fill(0);
    bytes
}

/// Without an index nothing can be found in the file. That must not look like a
/// finished run.
#[test]
fn unreadable_indexes_stop_the_run() {
    const NBT: usize = 0xe0;
    const BBT: usize = 0xf0;
    let whole = fs::read("tests/fixtures/pst/sample.pst").unwrap();
    let cases = [
        // The entries only, then the whole page.
        (damaged_sample(NBT, 488), "the node (NBT) index"),
        (damaged_sample(NBT, 512), "the node (NBT) index"),
        (damaged_sample(BBT, 488), "the block (BBT) index"),
        (damaged_sample(BBT, 512), "the block (BBT) index"),
        // An incomplete copy that ends before the index.
        (whole[..0x1000].to_vec(), "its indexes"),
    ];
    for (bytes, index) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("damaged.pst");
        fs::write(&input, bytes).unwrap();
        let out = tmp.path().join("out");
        for (command, extra) in [
            ("export-files", ["--jobs", "1"].as_slice()),
            ("export-files", &["--jobs", "4"]),
            ("extract", &[]),
        ] {
            let (success, stderr) = pstd(command, &input, &out, extra);
            assert!(!success, "{command} {index}");
            assert!(
                stderr.contains("damaged or incomplete")
                    && stderr.contains(&format!("{index} cannot be read")),
                "{command}: {stderr}"
            );
            if command == "export-files" {
                // Nothing is published and the staging directory is gone.
                assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
            }
        }
    }
}

/// A damaged file is reported as failed, and the files after it are still extracted.
#[test]
fn batch_continues_after_an_unreadable_index() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("in");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("a.pst"), damaged_sample(0xe0, 488)).unwrap();
    fs::copy("tests/fixtures/pst/sample.pst", input.join("b.pst")).unwrap();
    for jobs in ["1", "2"] {
        let out = tmp.path().join(jobs);
        let (success, _) = pstd("batch", &input, &out, &["--jobs", jobs]);
        assert!(!success);
        let summary: Value =
            serde_json::from_slice(&fs::read(out.join("batch_summary.json")).unwrap()).unwrap();
        assert_eq!(summary["pst_failed"], 1);
        assert_eq!(summary["pst_not_run"], 0);
        let items = summary["items"].as_array().unwrap();
        assert!(items[0]["message"].as_str().unwrap().contains("(NBT)"));
        assert_ne!(items[1]["status"], "failed");
    }
}
