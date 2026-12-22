//! Offline address resolution from PST-contained evidence (#606): every
//! identity says which properties established its address, and native
//! Exchange addresses are kept beside any SMTP address the PST stores.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde_json::Value;

fn extract(input: &str, profile: &str) -> HashMap<String, Vec<u8>> {
    let output = tempfile::tempdir().expect("output directory");
    let readpst = pstd::config::ReadpstPolicy {
        output_profile: pstd::config::OutputProfile::parse(profile).expect("profile"),
        ..Default::default()
    };
    let config = pstd::config::ExtractConfig {
        input: Path::new("tests/fixtures/upstream").join(input),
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

fn rows(members: &HashMap<String, Vec<u8>>, name: &str) -> Vec<Value> {
    std::str::from_utf8(&members[name])
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn exchange_identities_keep_their_native_address_beside_the_stored_smtp() {
    let members = extract("tika-various-body-types.pst", "canonical");
    let messages = rows(&members, "data/messages.jsonl");
    assert_eq!(messages.len(), 4);
    for message in &messages {
        // The stored native fields are unchanged: an X.500 DN of type EX.
        assert_eq!(message["sender_address_type"], "EX");
        assert!(message["sender_raw_address"]
            .as_str()
            .unwrap()
            .starts_with("/O=EXCHANGELABS/"));
        for role in [
            "sender",
            "sent_representing",
            "received_by",
            "received_representing",
        ] {
            assert_eq!(
                message[format!("{role}_smtp_address")],
                "tallison@mitre.org"
            );
            assert_eq!(
                message[format!("{role}_address_resolution")],
                "smtp_stored_directly"
            );
        }
        assert_eq!(
            message["sender_address_evidence"],
            "PidTagSenderSmtpAddress"
        );
    }
    let recipients = rows(&members, "data/recipients.jsonl");
    assert_eq!(recipients.len(), 4);
    for recipient in &recipients {
        assert_eq!(recipient["address_type"], "EX");
        assert!(recipient["raw_address"]
            .as_str()
            .unwrap()
            .starts_with("/o=ExchangeLabs/"));
        assert_eq!(recipient["smtp_address"], "tallison@mitre.org");
        assert_eq!(recipient["resolution_status"], "smtp_stored_directly");
        assert_eq!(recipient["resolution_evidence"], "PidTagSmtpAddress");
    }
}

#[test]
fn an_exchange_only_identity_is_not_given_an_smtp_address() {
    let members = extract("tika-testPST.pst", "canonical");
    let messages = rows(&members, "data/messages.jsonl");
    let exchange_only: Vec<&Value> = messages
        .iter()
        .filter(|message| message["sender_address_type"] == "EX")
        .collect();
    assert_eq!(exchange_only.len(), 2);
    for message in exchange_only {
        assert_eq!(message["sender_smtp_address"], Value::Null);
        assert_eq!(
            message["sender_address_resolution"],
            "native_exchange_address_only"
        );
        assert_eq!(
            message["sender_address_evidence"],
            "PidTagSenderEmailAddress+PidTagSenderAddressType"
        );
        // Only an Address Book EntryID names the representing identity.
        assert_eq!(
            message["sent_representing_address_evidence"],
            "PidTagSentRepresentingEntryId:address_book"
        );
        assert_eq!(
            message["sent_representing_address_resolution"],
            "native_exchange_address_only"
        );
        // The EntryID's X.500 DN is the only native address stored, so it
        // is kept as the identity's native address.
        assert_eq!(message["sent_representing_address_type"], "EX");
        assert!(message["sent_representing_email"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .starts_with("/o="));
    }
    // A received-by identity whose PST holds only an X.500 address.
    let smtp_senders: Vec<&Value> = messages
        .iter()
        .filter(|message| message["sender_address_type"] == "SMTP")
        .collect();
    assert_eq!(smtp_senders.len(), 6);
    for message in smtp_senders {
        assert_eq!(message["received_by_smtp_address"], Value::Null);
        assert_eq!(
            message["received_by_address_resolution"],
            "native_exchange_address_only"
        );
    }
}

#[test]
fn rfc822_output_uses_the_resolved_smtp_sender() {
    let members = extract("tika-various-body-types.pst", "eml");
    let emls: Vec<&Vec<u8>> = members
        .iter()
        .filter(|(path, _)| path.ends_with(".eml"))
        .map(|(_, bytes)| bytes)
        .collect();
    assert!(!emls.is_empty());
    for eml in emls {
        let text = String::from_utf8_lossy(eml);
        let from = text
            .lines()
            .find(|line| line.starts_with("From:"))
            .expect("a From header");
        assert!(from.contains("tallison@mitre.org"), "{from}");
        assert!(!from.contains("/O=EXCHANGELABS"), "{from}");
    }
}

#[test]
fn mbox_separators_use_the_resolved_smtp_sender() {
    let members = extract("tika-various-body-types.pst", "mbox");
    let mboxes: Vec<&Vec<u8>> = members
        .iter()
        .filter(|(path, _)| path.ends_with(".mbox") || path.contains("mbox"))
        .map(|(_, bytes)| bytes)
        .collect();
    assert!(!mboxes.is_empty());
    let separators: Vec<String> = mboxes
        .iter()
        .flat_map(|mbox| {
            String::from_utf8_lossy(mbox)
                .lines()
                .filter(|line| line.starts_with("From "))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(!separators.is_empty());
    for separator in separators {
        assert!(
            separator.starts_with("From tallison@mitre.org "),
            "{separator}"
        );
    }
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A smoke test on the fixture: the pairing itself is unit-tested in
/// `src/output/msg.rs`, as no compound-file reader is available here.
#[test]
fn msg_recipients_keep_the_native_address_beside_the_smtp_address() {
    let members = extract("tika-various-body-types.pst", "msg");
    let msgs: Vec<&Vec<u8>> = members
        .iter()
        .filter(|(path, _)| path.ends_with(".msg"))
        .map(|(_, bytes)| bytes)
        .collect();
    assert!(!msgs.is_empty());
    let (dn, smtp) = (utf16("/o=ExchangeLabs/"), utf16("tallison@mitre.org"));
    for msg in msgs {
        // PidTagEmailAddress holds the recipient's X.500 DN beside its EX
        // type, and PidTagSmtpAddress holds the SMTP address.
        assert!(msg.windows(dn.len()).any(|window| window == dn));
        assert!(msg.windows(smtp.len()).any(|window| window == smtp));
    }
}
