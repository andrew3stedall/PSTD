//! Canonical email-content rows for downstream EML reconstruction.
//!
//! The rows deliberately keep attachment bytes out of the email record. Each
//! attachment is represented by its stable key and full metadata, while body
//! bytes are embedded as base64 so the email record is self-contained and
//! lossless for the non-attachment portion of a message.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::thread;

use crate::error::PstdResult;

use crate::output::metadata::{
    AttachmentRecord, BodyRecord, HeaderProjectionRecord, MessageRecord, RecipientRecord,
};
use crate::pst::attachments::AttachmentPayload;
use crate::pst::messages::BodyPayload;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EmailContentRecord {
    pub record_type: String,
    pub schema_version: u32,
    #[serde(flatten)]
    pub message: MessageRecord,
    pub header_projection: Option<HeaderProjectionRecord>,
    pub recipients: Vec<RecipientRecord>,
    pub bodies: Vec<EmailBodyContent>,
    pub attachment_ids: Vec<String>,
    pub attachments: Vec<EmailAttachmentReference>,
    pub reconstruction_status: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EmailBodyContent {
    #[serde(flatten)]
    pub record: BodyRecord,
    pub payload_present: bool,
    pub raw_bytes_base64: Option<String>,
    pub decoded_bytes_base64: Option<String>,
    pub text: Option<String>,
    pub rendered_html: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EmailAttachmentReference {
    #[serde(flatten)]
    pub record: AttachmentRecord,
}

pub fn build_email_content_records(
    messages: &[MessageRecord],
    headers: &[HeaderProjectionRecord],
    recipients: &[RecipientRecord],
    bodies: &[BodyRecord],
    body_payloads: &[BodyPayload],
    attachments: &[AttachmentRecord],
) -> Vec<EmailContentRecord> {
    iter_email_content_records(
        messages,
        headers,
        recipients,
        bodies,
        body_payloads,
        attachments,
    )
    .collect()
}

/// Build one owned record at a time using borrowed, per-message indexes.
/// Consumers can serialize and release each expanded body before building the next.
pub fn iter_email_content_records<'a>(
    messages: &'a [MessageRecord],
    headers: &'a [HeaderProjectionRecord],
    recipients: &'a [RecipientRecord],
    bodies: &'a [BodyRecord],
    body_payloads: &'a [BodyPayload],
    attachments: &'a [AttachmentRecord],
) -> impl Iterator<Item = EmailContentRecord> + 'a {
    let body_payloads = body_payloads
        .iter()
        .map(|payload| (payload.record.body_key.as_str(), payload))
        .collect::<BTreeMap<_, _>>();
    let mut payloads_by_message = BTreeMap::<&str, Vec<&BodyPayload>>::new();
    for payload in body_payloads.values() {
        payloads_by_message
            .entry(payload.record.message_key.as_str())
            .or_default()
            .push(*payload);
    }
    let bodies_by_message = group_by(bodies, |body| body.message_key.as_str());
    let recipients_by_message = group_by(recipients, |recipient| recipient.message_key.as_str());
    let attachments_by_message =
        group_by(attachments, |attachment| attachment.message_key.as_str());
    let mut headers_by_message = BTreeMap::new();
    for header in headers {
        // Preserve the existing first-header selection and stable input ordering.
        headers_by_message
            .entry(header.message_key.as_str())
            .or_insert(header);
    }
    let mut output_messages = messages.iter().collect::<Vec<_>>();
    output_messages.sort_by(|left, right| left.message_key.cmp(&right.message_key));

    output_messages.into_iter().map(move |message| {
        let key = message.message_key.as_str();
        let mut message_bodies = bodies_by_message.get(key).cloned().unwrap_or_default();
        let mut body_keys = message_bodies
            .iter()
            .map(|body| body.body_key.as_str())
            .collect::<BTreeSet<_>>();
        for payload in payloads_by_message.get(key).into_iter().flatten() {
            if body_keys.insert(payload.record.body_key.as_str()) {
                message_bodies.push(&payload.record);
            }
        }
        message_bodies.sort_by(|left, right| {
            (body_order(&left.body_type), &left.body_key)
                .cmp(&(body_order(&right.body_type), &right.body_key))
        });
        let body_content = message_bodies
            .iter()
            .map(|body| {
                let payload = body_payloads
                    .get(body.body_key.as_str())
                    .copied()
                    .filter(|payload| payload.record.message_key == body.message_key);
                body_content(body, payload)
            })
            .collect::<Vec<_>>();

        let mut message_recipients = recipients_by_message.get(key).cloned().unwrap_or_default();
        message_recipients.sort_by(|left, right| {
            (left.ordinal, &left.recipient_type, &left.recipient_key).cmp(&(
                right.ordinal,
                &right.recipient_type,
                &right.recipient_key,
            ))
        });
        let mut message_attachments = attachments_by_message.get(key).cloned().unwrap_or_default();
        message_attachments.sort_by(|left, right| {
            (left.ordinal, &left.attachment_key).cmp(&(right.ordinal, &right.attachment_key))
        });
        let reconstructible = body_content.iter().any(|body| {
            body.payload_present
                && matches!(body.record.body_type.as_str(), "text" | "html" | "rtf")
        });
        EmailContentRecord {
            record_type: "email_content".to_string(),
            schema_version: 1,
            message: message.clone(),
            header_projection: headers_by_message.get(key).map(|header| (*header).clone()),
            recipients: message_recipients.into_iter().cloned().collect(),
            bodies: body_content,
            attachment_ids: message_attachments
                .iter()
                .map(|record| record.attachment_key.clone())
                .collect(),
            attachments: message_attachments
                .into_iter()
                .map(|record| EmailAttachmentReference {
                    record: record.clone(),
                })
                .collect(),
            reconstruction_status: if reconstructible {
                "reconstructible_body_available".to_string()
            } else {
                "body_payload_unavailable".to_string()
            },
        }
    })
}

/// Stream canonical `email_content.ndjson` rows directly in sorted `message_key`
/// order without cloning records or paying `#[serde(flatten)]` intermediate map
/// allocation overhead. When `jobs > 1`, message chunks are formatted in parallel
/// and written sequentially in deterministic order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_email_content_ndjson(
    mut out: impl Write,
    messages: &[MessageRecord],
    headers: &[HeaderProjectionRecord],
    recipients: &[RecipientRecord],
    bodies: &[BodyRecord],
    body_payloads: &[BodyPayload],
    attachments: &[AttachmentRecord],
    jobs: usize,
) -> PstdResult<()> {
    let mut body_payload_map: HashMap<&str, &BodyPayload> =
        HashMap::with_capacity(body_payloads.len());
    for payload in body_payloads {
        body_payload_map.insert(payload.record.body_key.as_str(), payload);
    }
    let mut payloads_by_message: HashMap<&str, Vec<&BodyPayload>> =
        HashMap::with_capacity(messages.len());
    for payload in body_payload_map.values() {
        payloads_by_message
            .entry(payload.record.message_key.as_str())
            .or_default()
            .push(*payload);
    }
    let bodies_by_message = group_by_hash(bodies, |body| body.message_key.as_str());
    let recipients_by_message =
        group_by_hash(recipients, |recipient| recipient.message_key.as_str());
    let attachments_by_message =
        group_by_hash(attachments, |attachment| attachment.message_key.as_str());
    let mut headers_by_message: HashMap<&str, &HeaderProjectionRecord> =
        HashMap::with_capacity(headers.len());
    for header in headers {
        headers_by_message
            .entry(header.message_key.as_str())
            .or_insert(header);
    }
    let mut output_messages: Vec<&MessageRecord> = messages.iter().collect();
    output_messages.sort_by(|left, right| left.message_key.cmp(&right.message_key));

    let format_chunk = |chunk: &[&MessageRecord]| -> PstdResult<Vec<u8>> {
        let mut buf = Vec::with_capacity(chunk.len() * 1024);
        let mut scratch = Vec::with_capacity(1024);
        let mut message_bodies: Vec<&BodyRecord> = Vec::new();
        let mut message_recipients: Vec<&RecipientRecord> = Vec::new();
        let mut message_attachments: Vec<&AttachmentRecord> = Vec::new();
        for &message in chunk {
            let key = message.message_key.as_str();
            message_bodies.clear();
            if let Some(list) = bodies_by_message.get(key) {
                message_bodies.extend_from_slice(list);
            }
            if let Some(extra) = payloads_by_message.get(key) {
                for &payload in extra {
                    let bkey = payload.record.body_key.as_str();
                    if !message_bodies.iter().any(|b| b.body_key == bkey) {
                        message_bodies.push(&payload.record);
                    }
                }
            }
            message_bodies.sort_by(|left, right| {
                (body_order(&left.body_type), &left.body_key)
                    .cmp(&(body_order(&right.body_type), &right.body_key))
            });

            message_recipients.clear();
            if let Some(list) = recipients_by_message.get(key) {
                message_recipients.extend_from_slice(list);
                message_recipients.sort_by(|left, right| {
                    (left.ordinal, &left.recipient_type, &left.recipient_key).cmp(&(
                        right.ordinal,
                        &right.recipient_type,
                        &right.recipient_key,
                    ))
                });
            }

            message_attachments.clear();
            if let Some(list) = attachments_by_message.get(key) {
                message_attachments.extend_from_slice(list);
                message_attachments.sort_by(|left, right| {
                    (left.ordinal, &left.attachment_key)
                        .cmp(&(right.ordinal, &right.attachment_key))
                });
            }

            buf.extend_from_slice(br#"{"record_type":"email_content","schema_version":1,"#);
            scratch.clear();
            serde_json::to_writer(&mut scratch, message)?;
            buf.extend_from_slice(&scratch[1..scratch.len() - 1]);

            buf.extend_from_slice(br#","header_projection":"#);
            match headers_by_message.get(key) {
                Some(header) => serde_json::to_writer(&mut buf, header)?,
                None => buf.extend_from_slice(b"null"),
            }

            buf.extend_from_slice(br#","recipients":["#);
            for (idx, recipient) in message_recipients.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                serde_json::to_writer(&mut buf, recipient)?;
            }

            buf.extend_from_slice(br#"],"bodies":["#);
            let mut reconstructible = false;
            for (idx, body) in message_bodies.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                let payload = body_payload_map
                    .get(body.body_key.as_str())
                    .copied()
                    .filter(|payload| payload.record.message_key == body.message_key);
                if payload.is_some() && matches!(body.body_type.as_str(), "text" | "html" | "rtf") {
                    reconstructible = true;
                }
                serde_json::to_writer(&mut buf, body)?;
                debug_assert_eq!(buf.last(), Some(&b'}'));
                buf.pop();
                match payload {
                    Some(payload) => {
                        let (decoded_b64, rendered_html) = if payload.record.body_type == "rtf" {
                            let validation = crate::pst::rtf::validate(&payload.bytes);
                            (
                                validation.decoded.as_deref().map(base64_encode),
                                validation.recovered_html,
                            )
                        } else {
                            (None, None)
                        };
                        buf.extend_from_slice(br#","payload_present":true,"raw_bytes_base64":""#);
                        push_base64(&mut buf, &payload.bytes);
                        buf.extend_from_slice(br#"","decoded_bytes_base64":"#);
                        match &decoded_b64 {
                            Some(encoded) => {
                                buf.push(b'"');
                                buf.extend_from_slice(encoded.as_bytes());
                                buf.push(b'"');
                            }
                            None => buf.extend_from_slice(b"null"),
                        }
                        buf.extend_from_slice(br#","text":"#);
                        let text = std::str::from_utf8(&payload.bytes).ok();
                        serde_json::to_writer(&mut buf, &text)?;
                        buf.extend_from_slice(br#","rendered_html":"#);
                        serde_json::to_writer(&mut buf, &rendered_html)?;
                        buf.push(b'}');
                    }
                    None => {
                        buf.extend_from_slice(
                            br#","payload_present":false,"raw_bytes_base64":null,"decoded_bytes_base64":null,"text":null,"rendered_html":null}"#,
                        );
                    }
                }
            }

            buf.extend_from_slice(br#"],"attachment_ids":["#);
            for (idx, attachment) in message_attachments.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                serde_json::to_writer(&mut buf, &attachment.attachment_key)?;
            }

            buf.extend_from_slice(br#"],"attachments":["#);
            for (idx, attachment) in message_attachments.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                serde_json::to_writer(&mut buf, attachment)?;
            }

            buf.extend_from_slice(br#"],"reconstruction_status":""#);
            buf.extend_from_slice(if reconstructible {
                b"reconstructible_body_available"
            } else {
                b"body_payload_unavailable"
            });
            buf.extend_from_slice(b"\"}\n");
        }
        Ok(buf)
    };

    let workers = jobs.clamp(1, 8).min(output_messages.len().div_ceil(256));
    if workers <= 1 {
        let bytes = format_chunk(&output_messages)?;
        out.write_all(&bytes)?;
    } else {
        let chunks = thread::scope(|scope| -> PstdResult<Vec<Vec<u8>>> {
            let mut parts = output_messages.chunks(output_messages.len().div_ceil(workers));
            let first = parts.next().unwrap();
            let handles: Vec<_> = parts
                .map(|part| scope.spawn(move || format_chunk(part)))
                .collect();
            let mut ordered = Vec::with_capacity(handles.len() + 1);
            ordered.push(format_chunk(first)?);
            for handle in handles {
                ordered.push(handle.join().expect("content formatter panicked")?);
            }
            Ok(ordered)
        })?;
        for chunk in chunks {
            out.write_all(&chunk)?;
        }
    }
    out.flush()?;
    Ok(())
}

fn push_base64(out: &mut Vec<u8>, bytes: &[u8]) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.reserve(bytes.len().div_ceil(3) * 4);
    let (chunks, remainder) = bytes.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize]);
        out.push(TABLE[((n >> 12) & 0x3f) as usize]);
        out.push(TABLE[((n >> 6) & 0x3f) as usize]);
        out.push(TABLE[(n & 0x3f) as usize]);
    }
    match remainder {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize]);
            out.push(TABLE[((n >> 12) & 0x3f) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize]);
            out.push(TABLE[((n >> 12) & 0x3f) as usize]);
            out.push(TABLE[((n >> 6) & 0x3f) as usize]);
            out.push(b'=');
        }
        _ => {}
    }
}

fn group_by_hash<'a, T>(
    records: &'a [T],
    key: impl Fn(&'a T) -> &'a str,
) -> HashMap<&'a str, Vec<&'a T>> {
    let mut groups: HashMap<&str, Vec<&T>> = HashMap::with_capacity(records.len());
    for record in records {
        groups.entry(key(record)).or_default().push(record);
    }
    groups
}

fn group_by<'a, T>(
    records: &'a [T],
    key: impl Fn(&'a T) -> &'a str,
) -> BTreeMap<&'a str, Vec<&'a T>> {
    let mut groups = BTreeMap::<&str, Vec<&T>>::new();
    for record in records {
        groups.entry(key(record)).or_default().push(record);
    }
    groups
}

fn body_content(body: &BodyRecord, payload: Option<&BodyPayload>) -> EmailBodyContent {
    let (raw_bytes_base64, decoded_bytes_base64, text, rendered_html) = match payload {
        Some(payload) => {
            let (decoded_bytes_base64, rendered_html) = if payload.record.body_type == "rtf" {
                let validation = crate::pst::rtf::validate(&payload.bytes);
                (
                    validation.decoded.as_deref().map(base64_encode),
                    validation.recovered_html,
                )
            } else {
                (None, None)
            };
            (
                Some(base64_encode(&payload.bytes)),
                decoded_bytes_base64,
                std::str::from_utf8(&payload.bytes).ok().map(str::to_owned),
                rendered_html,
            )
        }
        None => (None, None, None, None),
    };
    EmailBodyContent {
        record: body.clone(),
        payload_present: payload.is_some(),
        raw_bytes_base64,
        decoded_bytes_base64,
        text,
        rendered_html,
    }
}

fn body_order(body_type: &str) -> u8 {
    match body_type {
        "text" => 0,
        "html" => 1,
        "rtf" => 2,
        "encrypted_html" => 3,
        "encrypted" => 4,
        _ => 10,
    }
}

/// Reconstruct an EML from one `email_content.jsonl` row and separately
/// retrieved attachment payloads. Attachment payloads are checked against the
/// row's stable IDs and metadata before they are admitted to the MIME output.
pub fn reconstruct_email(
    content: &EmailContentRecord,
    attachment_payloads: &[AttachmentPayload],
) -> Result<Vec<u8>, String> {
    let mut body_records = Vec::new();
    let mut body_payloads = Vec::new();
    for body in &content.bodies {
        body_records.push(body.record.clone());
        let Some(encoded) = body.raw_bytes_base64.as_deref() else {
            continue;
        };
        let bytes = base64_decode(encoded)?;
        if bytes.len() as u64 != body.record.size_bytes || sha256_hex(&bytes) != body.record.sha256
        {
            return Err(format!(
                "body payload integrity failed: {}",
                body.record.body_key
            ));
        }
        body_payloads.push(BodyPayload {
            record: body.record.clone(),
            bytes,
        });
    }

    let attachments = content
        .attachments
        .iter()
        .map(|attachment| attachment.record.clone())
        .collect::<Vec<_>>();
    let allowed_ids = content
        .attachment_ids
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    for payload in attachment_payloads {
        if !allowed_ids.contains(&payload.record.attachment_key) {
            return Err(format!(
                "attachment payload is not declared by email content: {}",
                payload.record.attachment_key
            ));
        }
        let Some(record) = attachments
            .iter()
            .find(|record| record.attachment_key == payload.record.attachment_key)
        else {
            return Err(format!(
                "attachment payload is not declared by email content: {}",
                payload.record.attachment_key
            ));
        };
        if payload.record.message_key != content.message.message_key
            || payload.bytes.len() as u64 != record.size_bytes
            || sha256_hex(&payload.bytes) != record.sha256
        {
            return Err(format!(
                "attachment payload integrity failed: {}",
                payload.record.attachment_key
            ));
        }
    }

    let filtered_payloads = attachment_payloads
        .iter()
        .filter(|payload| allowed_ids.contains(&payload.record.attachment_key))
        .cloned()
        .collect::<Vec<_>>();
    let headers = content
        .header_projection
        .clone()
        .into_iter()
        .collect::<Vec<_>>();

    crate::output::mailbox::serialize_message_eml(
        &content.message,
        &headers,
        &content.recipients,
        &body_records,
        &body_payloads,
        &attachments,
        &filtered_payloads,
        &[],
        false,
    )
    .map_err(|error| format!("email reconstruction failed: {}", error.status))
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(TABLE[(first >> 2) as usize] as char);
        output.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        output.push(if chunk.len() > 1 {
            TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            TABLE[(third & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

fn base64_decode(value: &str) -> Result<Vec<u8>, String> {
    let bytes = value.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".to_string());
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let first = base64_value(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let second =
            base64_value(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        let third = if chunk[2] == b'=' {
            0
        } else {
            base64_value(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        let fourth = if chunk[3] == b'=' {
            0
        } else {
            base64_value(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        output.push((first << 2) | (second >> 4));
        if chunk[2] != b'=' {
            output.push((second << 4) | (third >> 2));
        }
        if chunk[3] != b'=' {
            output.push((third << 6) | fourth);
        }
    }
    Ok(output)
}

fn base64_value(value: u8) -> Option<u8> {
    match value {
        b'A'..=b'Z' => Some(value - b'A'),
        b'a'..=b'z' => Some(value - b'a' + 26),
        b'0'..=b'9' => Some(value - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::hexenc::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::{base64_decode, base64_encode};

    #[test]
    fn base64_round_trips_empty_and_binary_content() {
        for bytes in [b"".as_slice(), b"hello", &[0, 1, 2, 253, 254, 255]] {
            assert_eq!(base64_decode(&base64_encode(bytes)).unwrap(), bytes);
            let mut buf = Vec::new();
            super::push_base64(&mut buf, bytes);
            assert_eq!(std::str::from_utf8(&buf).unwrap(), base64_encode(bytes));
        }
    }

    #[test]
    fn fast_ndjson_writer_matches_canonical_record_bytes() {
        let extracted = crate::engine::metadata::extract_metadata(
            "tests/fixtures/upstream/tika-testPST.pst",
            "run_test",
            "pst_test",
        )
        .unwrap();
        let mut expected = Vec::new();
        for row in super::iter_email_content_records(
            &extracted.messages,
            &extracted.headers,
            &extracted.recipients,
            &extracted.bodies,
            &extracted.body_payloads,
            &extracted.attachments,
        ) {
            serde_json::to_writer(&mut expected, &row).unwrap();
            expected.push(b'\n');
        }
        for jobs in [1, 4] {
            let mut actual = Vec::new();
            super::write_email_content_ndjson(
                &mut actual,
                &extracted.messages,
                &extracted.headers,
                &extracted.recipients,
                &extracted.bodies,
                &extracted.body_payloads,
                &extracted.attachments,
                jobs,
            )
            .unwrap();
            assert_eq!(actual, expected, "mismatch with jobs={jobs}");
        }
    }
}
