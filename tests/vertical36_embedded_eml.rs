use pstd::eml::{
    build_inline_eml_with_attachments, build_plain_text_eml, materialize_embedded_message_payloads,
};
use pstd::output::metadata::{AttachmentRecord, MessageRecord, RecipientRecord};
use pstd::pst::attachments::{
    attachment_payload, AttachmentMetadata, AttachmentPayload, ATTACH_METHOD_EMBEDDED_MESSAGE,
};
use pstd::pst::messages::{text_body_payload, BodyPayload};
use sha2::{Digest, Sha256};

fn message(key: &str) -> MessageRecord {
    MessageRecord {
        run_id: "run".to_string(),
        pst_id: "pst".to_string(),
        folder_key: "folder".to_string(),
        message_key: key.to_string(),
        message_node_id: None,
        folder_path: "/Inbox".to_string(),
        item_type: "message".to_string(),
        message_class: None,
        subject: Some("Fixture subject".to_string()),
        sender_name: Some("Fixture Sender".to_string()),
        sender_email: Some("sender@example.com".to_string()),
        sender_raw_address: None,
        sender_address_type: Some("SMTP".to_string()),
        sent_representing_email: None,
        sent_representing_address_type: None,
        received_by_email: None,
        received_by_address_type: None,
        received_representing_email: None,
        received_representing_address_type: None,
        sender_smtp_address: None,
        sender_address_resolution: None,
        sender_address_evidence: None,
        sent_representing_smtp_address: None,
        sent_representing_address_resolution: None,
        sent_representing_address_evidence: None,
        received_by_smtp_address: None,
        received_by_address_resolution: None,
        received_by_address_evidence: None,
        received_representing_smtp_address: None,
        received_representing_address_resolution: None,
        received_representing_address_evidence: None,
        sent_at: None,
        received_at: None,
        created_at: None,
        modified_at: None,
        importance: None,
        message_flags: None,
        priority: None,
        sensitivity: None,
        read_receipt_requested: None,
        reply_requested: None,
        delivery_report_requested: None,
        delete_after_submit: None,
        transport_message_headers: Some("Date: 19 Aug 2015 11:07:26 +0000\r\n".to_string()),
        internet_message_id: Some("<fixture@example.com>".to_string()),
        in_reply_to_id: None,
        conversation_index: None,
        conversation_topic: None,
        normalized_subject: None,
        has_text_body: true,
        has_html_body: false,
        has_attachments: false,
        attachment_count: 0,
        metadata_status: "ok".to_string(),
        threading_status: "ok".to_string(),
        body_status: "ok".to_string(),
        attachment_status: "none".to_string(),
        extraction_status: "ok".to_string(),
    }
}

fn recipient(message_key: &str) -> RecipientRecord {
    RecipientRecord {
        message_key: message_key.to_string(),
        recipient_key: format!("recipient-{message_key}"),
        recipient_type: "to".to_string(),
        display_name: Some("Recipient".to_string()),
        raw_address: Some("recipient@example.com".to_string()),
        address_type: Some("native_email_address".to_string()),
        smtp_address: None,
        resolution_status: "validated".to_string(),
        resolution_evidence: None,
        ordinal: 0,
    }
}

fn method5_attachment(
    attachment_key: &str,
    owner_key: &str,
    child_key: Option<&str>,
) -> AttachmentRecord {
    AttachmentRecord {
        message_key: owner_key.to_string(),
        attachment_key: attachment_key.to_string(),
        filename_original: None,
        filename_safe: "attachment_1".to_string(),
        content_type: None,
        extension: None,
        size_bytes: 0,
        declared_size_bytes: None,
        size_status: "payload_unavailable".to_string(),
        sha256: String::new(),
        is_inline: false,
        is_hidden: false,
        content_id: None,
        attachment_method: Some(ATTACH_METHOD_EMBEDDED_MESSAGE),
        source_ref: "mapi:PR_ATTACH_DATA_OBJ/embedded_message".to_string(),
        rendering_position: Some(1),
        mime_sequence: None,
        embedded_message_key: child_key.map(str::to_string),
        source_body_key: None,
        synthetic: false,
        authoritative: None,
        ordinal: 1,
        archive_path: format!("attachments/{owner_key}/{attachment_key}_attachment_1"),
        extraction_status: "embedded_message_payload_deferred".to_string(),
    }
}

fn materialize(
    attachments: &mut [AttachmentRecord],
    messages: &[MessageRecord],
    recipients: &[RecipientRecord],
    bodies: &[BodyPayload],
) -> Vec<AttachmentPayload> {
    let mut payloads = Vec::new();
    materialize_embedded_message_payloads(attachments, &mut payloads, messages, recipients, bodies);
    payloads
}

#[test]
fn materializes_exact_shared_eml_bytes_and_updates_record() {
    let child_key = "child";
    let child = message(child_key);
    let recipients = vec![recipient(child_key)];
    let bodies = vec![text_body_payload(child_key, "plain\nbody")];
    let expected = build_plain_text_eml(&child, &recipients, &bodies[0].bytes).unwrap();
    let mut attachments = vec![method5_attachment("att-1", "parent", Some(child_key))];

    let payloads = materialize(
        &mut attachments,
        std::slice::from_ref(&child),
        &recipients,
        &bodies,
    );

    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].bytes, expected);
    assert_eq!(payloads[0].record.attachment_key, "att-1");
    assert_eq!(payloads[0].record.message_key, "parent");
    assert_eq!(
        payloads[0].record.embedded_message_key.as_deref(),
        Some(child_key)
    );
    assert_eq!(
        payloads[0].record.content_type.as_deref(),
        Some("message/rfc822")
    );
    assert_eq!(payloads[0].record.size_bytes, expected.len() as u64);
    assert_eq!(payloads[0].record.archive_path, attachments[0].archive_path);
    assert_eq!(
        payloads[0].record.extraction_status,
        "extracted_embedded_message_eml"
    );
    assert_eq!(
        payloads[0].record.sha256,
        pstd::hexenc::encode(Sha256::digest(&expected))
    );
    assert_eq!(attachments[0].sha256, payloads[0].record.sha256);
}

#[test]
fn materializes_embedded_message_with_child_attachments() {
    let child_key = "child";
    let child = message(child_key);
    let recipients = vec![recipient(child_key)];
    let bodies = vec![text_body_payload(child_key, "plain body")];
    let child_attachment = attachment_payload(
        child_key,
        0,
        AttachmentMetadata {
            filename_original: Some("child.bin".to_string()),
            attachment_method: Some(1),
            ..AttachmentMetadata::default()
        },
        b"child bytes".to_vec(),
    );
    let mut attachments = vec![method5_attachment("att-1", "parent", Some(child_key))];
    attachments.push(child_attachment.record.clone());
    let mut payloads = vec![child_attachment.clone()];

    assert_eq!(
        materialize_embedded_message_payloads(
            &mut attachments,
            &mut payloads,
            std::slice::from_ref(&child),
            &recipients,
            &bodies,
        ),
        1
    );
    let expected = build_inline_eml_with_attachments(
        &child,
        &recipients,
        &bodies[0].bytes,
        std::slice::from_ref(&child_attachment),
    )
    .unwrap();
    let embedded = payloads
        .iter()
        .find(|payload| payload.record.attachment_key == "att-1")
        .unwrap();
    assert_eq!(embedded.bytes, expected);
    assert_eq!(embedded.record.size_bytes, expected.len() as u64);
    assert_eq!(
        embedded.record.content_type.as_deref(),
        Some("message/rfc822")
    );
    assert_eq!(
        embedded.record.extraction_status,
        "extracted_embedded_message_eml"
    );
}

#[test]
fn emits_canonical_content_ids_for_inline_attachments() {
    let mut raw = attachment_payload(
        "message",
        0,
        AttachmentMetadata {
            filename_original: Some("image.png".to_string()),
            content_type: Some("image/png".to_string()),
            is_inline: true,
            content_id: Some("image-1@example.com".to_string()),
            ..AttachmentMetadata::default()
        },
        b"raw image".to_vec(),
    );
    let bracketed = attachment_payload(
        "message",
        1,
        AttachmentMetadata {
            filename_original: Some("logo.png".to_string()),
            content_type: Some("image/png".to_string()),
            is_inline: true,
            content_id: Some("<logo@example.com>".to_string()),
            ..AttachmentMetadata::default()
        },
        b"logo".to_vec(),
    );
    let eml = build_inline_eml_with_attachments(
        &message("message"),
        &[recipient("message")],
        b"body",
        &[raw.clone(), bracketed],
    )
    .unwrap();
    let eml = String::from_utf8(eml).unwrap();

    assert!(eml.contains("Content-Disposition: inline; filename=\"image.png\"\r\n"));
    assert!(eml.contains("Content-ID: <image-1@example.com>\r\n"));
    assert!(eml.contains("Content-ID: <logo@example.com>\r\n"));
    assert_eq!(eml.matches("Content-ID:").count(), 2);

    raw.record.content_id = Some("bad\r\nX-Injected: yes".to_string());
    let eml = build_inline_eml_with_attachments(
        &message("message"),
        &[recipient("message")],
        b"body",
        &[raw],
    )
    .unwrap();
    let eml = String::from_utf8(eml).unwrap();
    assert!(!eml.contains("Content-ID:"));
    assert!(!eml.contains("X-Injected:"));
}

#[test]
fn rejects_missing_and_mismatched_child_links() {
    let child = message("child");
    let recipients = vec![recipient("child")];
    let bodies = vec![text_body_payload("child", "plain")];

    for child_key in [None, Some("missing")] {
        let mut attachments = vec![method5_attachment("att-1", "parent", child_key)];
        let payloads = materialize(
            &mut attachments,
            std::slice::from_ref(&child),
            &recipients,
            &bodies,
        );
        assert!(payloads.is_empty());
        assert_eq!(
            attachments[0].extraction_status,
            "embedded_message_payload_deferred"
        );
    }
}

#[test]
fn rejects_duplicate_child_links_and_nested_children() {
    let child = message("child");
    let recipients = vec![recipient("child")];
    let bodies = vec![text_body_payload("child", "plain")];

    let mut duplicate_links = vec![
        method5_attachment("att-1", "parent", Some("child")),
        method5_attachment("att-2", "parent", Some("child")),
    ];
    assert!(materialize(
        &mut duplicate_links,
        std::slice::from_ref(&child),
        &recipients,
        &bodies,
    )
    .is_empty());

    let mut nested = vec![
        method5_attachment("att-1", "parent", Some("child")),
        method5_attachment("nested", "child", None),
    ];
    assert!(materialize(
        &mut nested,
        std::slice::from_ref(&child),
        &recipients,
        &bodies,
    )
    .is_empty());
}

#[test]
fn rejects_ambiguous_body_and_header_injection() {
    let child_key = "child";
    let recipients = vec![recipient(child_key)];
    let mut attachments = vec![method5_attachment("att-1", "parent", Some(child_key))];
    let duplicate_bodies = vec![
        text_body_payload(child_key, "one"),
        text_body_payload(child_key, "two"),
    ];
    assert!(materialize(
        &mut attachments,
        &[message(child_key)],
        &recipients,
        &duplicate_bodies,
    )
    .is_empty());

    let mut unsafe_message = message(child_key);
    unsafe_message.subject = Some("unsafe\r\nBcc: injected@example.com".to_string());
    let bodies = vec![text_body_payload(child_key, "plain")];
    assert!(materialize(&mut attachments, &[unsafe_message], &recipients, &bodies,).is_empty());
}

#[test]
fn embedded_node_budget_counts_embedded_children_not_mailbox_messages() {
    use pstd::pst::embedded_graph::{build_embedded_graph, MAX_EMBEDDED_NODES};

    // More top-level messages than the embedded node budget, one embedded child.
    let mut messages = (0..MAX_EMBEDDED_NODES + 10)
        .map(|index| message(&format!("m{index:05}")))
        .collect::<Vec<_>>();
    let mut child = message("child");
    child.item_type = "embedded_message_metadata".to_string();
    messages.push(child);
    let attachments = vec![method5_attachment("a1", "m00000", Some("child"))];

    let graph = build_embedded_graph(&messages, &attachments, &[], &[]);

    assert_eq!(graph.len(), 1);
    assert_eq!(graph[0].budget_status, "within_limits");
    assert_eq!(graph[0].resolution_status, "child_message_resolved");
}

#[test]
fn materialization_keeps_parent_order_and_isolates_ambiguous_children() {
    let mut attachments = vec![
        method5_attachment("z", "parent", Some("third")),
        method5_attachment("x", "parent", Some("second")),
        method5_attachment("a", "parent", Some("first")),
    ];
    let messages = ["first", "second", "third", "second"].map(message);
    let recipients = ["first", "second", "third"].map(recipient);
    let bodies = ["first", "second", "third"].map(|key| text_body_payload(key, key));
    let payloads = materialize(&mut attachments, &messages, &recipients, &bodies);
    assert_eq!(
        payloads
            .iter()
            .map(|p| p.record.attachment_key.as_str())
            .collect::<Vec<_>>(),
        ["z", "a"]
    );
    assert_eq!(
        payloads[0].bytes,
        build_plain_text_eml(&messages[2], &recipients[2..], b"third").unwrap()
    );
}
