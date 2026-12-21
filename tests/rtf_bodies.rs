//! Compressed RTF bodies written by Outlook decode under their stored
//! checksum (#607).

use std::io::Read;
use std::path::Path;

use serde_json::Value;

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
    let mut text = String::new();
    for shard in std::fs::read_dir(output.path().join("archives")).expect("archives directory") {
        let shard = std::fs::File::open(shard.expect("entry").path()).expect("shard opens");
        for entry in tar::Archive::new(shard).entries().expect("tar entries") {
            let mut entry = entry.expect("tar entry");
            if entry.path().expect("path").to_string_lossy() == name {
                entry.read_to_string(&mut text).expect("utf-8 jsonl");
            }
        }
    }
    text.lines()
        .map(|line| serde_json::from_str(line).expect("json row"))
        .collect()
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
        let decoded: Vec<Value> = rows(&input, "data/email_content.jsonl")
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
        let special = rows(&input, "data/special_items.jsonl");
        let rtf: Vec<&Value> = special
            .iter()
            .filter(|item| item["kind"] == "rtf_synthetic")
            .collect();
        assert_eq!(rtf.len(), bodies, "{fixture}");
        assert!(rtf
            .iter()
            .all(|item| item["status"] == "synthetic_rtf_attachment_available"));
    }
}
