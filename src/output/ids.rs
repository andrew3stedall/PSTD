use sha2::{Digest, Sha256};

pub fn stable_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0x1f]);
    }
    let digest = hasher.finalize();
    crate::hexenc::prefixed_id(prefix, &digest)
}

pub fn run_id(input: &str) -> String {
    let timestamp = chrono::Utc::now().timestamp_millis().to_string();
    stable_id("run", &[input, &timestamp])
}

pub fn pst_id(source: &str) -> String {
    stable_id("pst", &[source])
}

pub fn folder_key(pst_id: &str, folder_identity: &str) -> String {
    stable_id("folder", &[pst_id, folder_identity])
}

pub fn message_key(pst_id: &str, message_identity: &str) -> String {
    stable_id("msg", &[pst_id, message_identity])
}

pub fn embedded_message_key(
    parent_message_key: &str,
    attachment_key: &str,
    data_nid: u32,
) -> String {
    let data_nid = format!("{data_nid:08x}");
    stable_id("msg", &[parent_message_key, attachment_key, &data_nid])
}

pub fn body_key(message_key: &str, body_type: &str) -> String {
    stable_id("body", &[message_key, body_type])
}

pub fn attachment_key(message_key: &str, ordinal: usize) -> String {
    let ordinal = ordinal.to_string();
    stable_id("att", &[message_key, &ordinal])
}

pub fn recipient_key(message_key: &str, recipient_type: &str, ordinal: usize) -> String {
    let ordinal = ordinal.to_string();
    stable_id("rcpt", &[message_key, recipient_type, &ordinal])
}

#[cfg(test)]
mod tests {
    #[test]
    fn stable_ids_keep_the_first_eight_digest_bytes_and_part_terminators() {
        use sha2::{Digest, Sha256};
        for (prefix, parts) in [
            ("msg", &["pst", "node_3f"][..]),
            ("", &[]),
            ("证据", &["", "\u{1f}", "é"]),
        ] {
            let mut input = Vec::new();
            for part in parts {
                input.extend_from_slice(part.as_bytes());
                input.push(0x1f);
            }
            let digest: String = Sha256::digest(input)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(
                super::stable_id(prefix, parts),
                format!("{prefix}_{}", &digest[..16])
            );
        }
    }
}
