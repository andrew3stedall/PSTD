use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};

/// Every exported file by relative path, without the run ID in rows and the summary.
fn export(input: &str, out: &Path, extra: &[&str]) -> BTreeMap<String, Vec<u8>> {
    assert!(Command::new(env!("CARGO_BIN_EXE_pstd"))
        .args(["export-files", "--input", input, "--output"])
        .arg(out)
        .args(extra)
        .status()
        .unwrap()
        .success());
    let mut files = BTreeMap::new();
    let mut dirs = vec![out.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(out).unwrap().to_str().unwrap();
                files.insert(name.to_string(), fs::read(&path).unwrap());
            }
        }
    }
    let summary = json(&files["run_summary.json"]);
    let run_id = summary["run_id"].as_str().unwrap();
    for (name, bytes) in &mut files {
        if name.ends_with("json") {
            let text = std::str::from_utf8(bytes).unwrap();
            *bytes = text.replace(run_id, "RUN").into_bytes();
        }
    }
    files
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

/// The archive and its index hold exactly the emails of a normal export, and nothing
/// else changes.
#[test]
fn packed_emails_match_separate_files() {
    for input in [
        "tests/fixtures/pst/sample.pst",
        "tests/fixtures/upstream/tika-testPST.pst",
        "tests/fixtures/upstream/tika-various-body-types.pst",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut separate = export(input, &tmp.path().join("separate"), &[]);
        let mut packed = export(
            input,
            &tmp.path().join("packed"),
            &["--pack-emails", "--jobs", "1"],
        );
        let parallel = export(
            input,
            &tmp.path().join("parallel"),
            &["--pack-emails", "--jobs", "8"],
        );
        assert_eq!(packed, parallel);

        let emails: BTreeMap<_, _> = separate
            .iter()
            .filter(|(name, _)| name.starts_with("eml/"))
            .map(|(name, bytes)| (name.clone(), bytes.clone()))
            .collect();
        separate.retain(|name, _| !name.starts_with("eml/"));
        assert!(!emails.is_empty());

        let archive = packed.remove("eml.tar").unwrap();
        let unpacked = tmp.path().join("unpacked");
        tar::Archive::new(archive.as_slice())
            .unpack(&unpacked)
            .unwrap();
        for (name, bytes) in &emails {
            assert_eq!(&fs::read(unpacked.join(name)).unwrap(), bytes);
        }
        assert_eq!(
            fs::read_dir(unpacked.join("eml")).unwrap().count(),
            emails.len()
        );

        let index = packed.remove("eml_index.ndjson").unwrap();
        let rows: Vec<Value> = index.split_inclusive(|b| *b == b'\n').map(json).collect();
        let names: Vec<_> = rows
            .iter()
            .map(|row| {
                let start = row["offset"].as_u64().unwrap() as usize;
                let size = row["size"].as_u64().unwrap() as usize;
                let name = format!("eml/{}.eml", row["message_key"].as_str().unwrap());
                assert_eq!(archive[start..start + size], emails[&name]);
                name
            })
            .collect();
        assert!(names.iter().eq(emails.keys()));

        let mut summary = json(&packed.remove("run_summary.json").unwrap());
        assert_eq!(
            summary.as_object_mut().unwrap().remove("eml_archive"),
            Some("eml.tar".into())
        );
        assert_eq!(summary, json(&separate.remove("run_summary.json").unwrap()));
        assert_eq!(packed, separate);
    }
}
