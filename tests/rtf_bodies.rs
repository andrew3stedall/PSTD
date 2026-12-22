//! Compressed RTF bodies written by Outlook decode under their stored
//! checksum (#607).

use std::io::Read;
use std::path::Path;

use serde_json::Value;

/// The rows of each named JSONL file, from one extraction.
fn rows<const N: usize>(input: &Path, names: [&str; N]) -> [Vec<Value>; N] {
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
    let mut texts: [String; N] = std::array::from_fn(|_| String::new());
    for shard in std::fs::read_dir(output.path().join("archives")).expect("archives directory") {
        let shard = std::fs::File::open(shard.expect("entry").path()).expect("shard opens");
        for entry in tar::Archive::new(shard).entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            let path = entry.path().expect("path").to_string_lossy().into_owned();
            if let Some(index) = names.iter().position(|name| *name == path) {
                entry
                    .read_to_string(&mut texts[index])
                    .expect("utf-8 jsonl");
            }
        }
    }
    texts.map(|text| {
        text.lines()
            .map(|line| serde_json::from_str(line).expect("json row"))
            .collect()
    })
}

#[test]
fn outlook_rtf_bodies_are_decoded() {
    for (fixture, bodies) in [
        ("java-libpst-dist-list.pst", 3),
        ("tika-various-body-types.pst", 1),
    ] {
        let input = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream")
            .join(fixture);
        let [content, special, mime] = rows(
            &input,
            [
                "data/email_content.jsonl",
                "data/special_items.jsonl",
                "data/mime_parts.jsonl",
            ],
        );
        let decoded: Vec<Value> = content
            .iter()
            .flat_map(|message| message["bodies"].as_array().expect("bodies").clone())
            .filter(|body| body["body_type"] == "rtf")
            .collect();
        assert_eq!(decoded.len(), bodies, "{fixture}");
        for body in &decoded {
            // Base64 of `{\rtf1`.
            let bytes = body["decoded_bytes_base64"].as_str();
            assert!(
                bytes.is_some_and(|bytes| bytes.starts_with("e1xydGYx")),
                "{fixture}: RTF body was not decoded"
            );
        }
        let rtf: Vec<&Value> = special
            .iter()
            .filter(|item| item["kind"] == "rtf_synthetic")
            .collect();
        assert_eq!(rtf.len(), bodies, "{fixture}");
        assert!(rtf
            .iter()
            .all(|item| item["status"] == "synthetic_rtf_attachment_available"));
        let parts: Vec<&Value> = mime
            .iter()
            .filter(|part| {
                part["media_type"] == "application/rtf"
                    && part["part_type"] != "synthetic_rtf_attachment"
            })
            .collect();
        assert_eq!(parts.len(), bodies, "{fixture}");
        assert!(
            parts.iter().all(|part| part["authoritative"] == true
                && part["status"]
                    .as_str()
                    .is_some_and(|status| status.starts_with("rtf_valid_lzfu"))),
            "{fixture}: {parts:?}"
        );
    }
}

/// Each body payload in one extraction, by archive path.
fn body_files(input: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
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
    let mut files = std::collections::BTreeMap::new();
    for shard in std::fs::read_dir(output.path().join("archives")).expect("archives directory") {
        let shard = std::fs::File::open(shard.expect("entry").path()).expect("shard opens");
        for entry in tar::Archive::new(shard).entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            let path = entry.path().expect("path").to_string_lossy().into_owned();
            if path.starts_with("bodies/") && !path.starts_with("bodies/derived/") {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).expect("payload");
                files.insert(path, bytes);
            }
        }
    }
    files
}

/// Outlook's RTF bodies give the text Outlook stored beside them (#607):
/// the decoded RTF ends with a NUL after its last brace.
#[test]
fn outlook_rtf_bodies_give_their_stored_text() {
    let mut compared = 0;
    for fixture in ["java-libpst-dist-list.pst", "tika-various-body-types.pst"] {
        let input = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/upstream")
            .join(fixture);
        let files = body_files(&input);
        for (path, bytes) in &files {
            let Some(stem) = path.strip_suffix(".rtf") else {
                continue;
            };
            let decoded = pstd::pst::rtf::validate(bytes)
                .decoded
                .expect("Outlook RTF decodes");
            assert!(decoded.ends_with(b"}\0"), "{fixture} {path}");
            let text = pstd::output::derived_bodies::rtf_to_text(&decoded);
            let stored = String::from_utf8(files[&format!("{stem}.txt")].clone()).expect("utf-8");
            // Derived text trims each line and the end.
            let stored = stored
                .split("\r\n")
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("\r\n");
            assert_eq!(text.as_deref(), Ok(stored.trim_end()), "{fixture} {path}");
            compared += 1;
        }
    }
    assert_eq!(compared, 4);
}
