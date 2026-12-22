//! Contact and distribution-list fields come from each item's own
//! properties (#608), on the java-libpst-dist-list fixture's "contact name 1"
//! and "test dist list".

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

fn extract(profile: &str) -> HashMap<String, Vec<u8>> {
    let output = tempfile::tempdir().expect("output directory");
    let readpst = pstd::config::ReadpstPolicy {
        output_profile: pstd::config::OutputProfile::parse(profile).expect("profile"),
        ..Default::default()
    };
    let config = pstd::config::ExtractConfig {
        input: Path::new("tests/fixtures/upstream/java-libpst-dist-list.pst").to_path_buf(),
        output: output.path().to_path_buf(),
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
    pstd::engine::runner::run_extract(config).expect("extraction succeeds");
    let mut members = HashMap::new();
    for shard in std::fs::read_dir(output.path().join("archives")).expect("archives") {
        let file = std::fs::File::open(shard.expect("entry").path()).expect("shard");
        for entry in tar::Archive::new(file).entries().expect("entries") {
            let mut entry = entry.expect("entry");
            let path = entry.path().expect("path").to_string_lossy().into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).expect("bytes");
            members.insert(path, bytes);
        }
    }
    members
}

fn contacts(members: &HashMap<String, Vec<u8>>) -> Vec<Value> {
    std::str::from_utf8(&members["data/contacts.jsonl"])
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_contact_keeps_its_names_and_email_slot_with_their_sources() {
    let records = contacts(&extract("canonical"));
    let contact = records
        .iter()
        .find(|record| record["display_name"] == "contact name 1")
        .expect("the contact");
    assert_eq!(contact["status"], "contact_source_fields");
    assert_eq!(
        (
            &contact["given_name"],
            &contact["middle_name"],
            &contact["surname"],
            &contact["initials"],
            &contact["file_as"]
        ),
        (
            &Value::from("contact"),
            &Value::from("name"),
            &Value::from("1"),
            &Value::from("c.n.1."),
            &Value::from("1, contact name")
        )
    );
    assert_eq!(
        contact["emails"],
        serde_json::json!([{
            "slot": 1,
            "address": "contact1@rjohnson.id.au",
            "address_type": "SMTP",
            "display_name": "contact name 1"
        }])
    );
    let sources = &contact["field_sources"];
    assert_eq!(sources["file_as"], "source:PidLidFileUnder");
    assert_eq!(
        sources["emails.1.address"],
        "source:PidLidEmail1EmailAddress"
    );
    assert_eq!(sources["surname"], "source:PidTagSurname");
    // Nothing the item does not store is filled in.
    assert!(contact["company"].is_null() && contact["business_phone"].is_null());
    assert!(sources.get("company").is_none());
}

#[test]
fn a_distribution_list_keeps_its_name_and_member_count() {
    let records = contacts(&extract("canonical"));
    let list = records
        .iter()
        .find(|record| record["display_name"] == "test dist list")
        .expect("the list");
    assert_eq!(list["distribution_list_name"], "test dist list");
    assert_eq!(list["distribution_list_member_count"], 3);
    assert_eq!(
        list["field_sources"]["distribution_list_member_count"],
        "source:PidLidDistributionListMembers"
    );
    assert_eq!(list["emails"], serde_json::json!([]));
}

#[test]
fn vcard_writes_the_stored_fields() {
    let members = extract("vcard");
    let vcf = std::str::from_utf8(&members["outputs/contacts.vcf"]).unwrap();
    assert_eq!(vcf.matches("BEGIN:VCARD\r\n").count(), 2);
    assert!(vcf.contains("\r\nFN:contact name 1\r\nN:1;contact;name;;\r\n"));
    assert!(vcf.contains("\r\nX-PSTD-FILE-AS:1\\, contact name\r\n"));
    assert!(vcf.contains("\r\nEMAIL;TYPE=SMTP:contact1@rjohnson.id.au\r\n"));
    assert!(vcf.contains("\r\nFN:test dist list\r\n"));
}
