use std::collections::HashMap;

use crate::output::calendar::fold;
use crate::output::ids;
use crate::output::metadata::{ContactRecord, MessageRecord};
use crate::pst::contact::{ContactFields, PostalAddress};

/// Contact and distribution-list records. `fields` holds what each item's
/// own properties give, by message key; an item without an entry was not
/// read and has no fields.
pub fn build_contact_records(
    messages: &[MessageRecord],
    fields: &HashMap<String, ContactFields>,
) -> Vec<ContactRecord> {
    let mut records = messages
        .iter()
        .filter(|message| {
            message
                .message_class
                .as_deref()
                .is_some_and(is_contact_class)
        })
        .map(|message| {
            let read = fields.get(&message.message_key);
            let fields = read.cloned().unwrap_or_default();
            let status = match read {
                None => "contact_fields_not_read",
                Some(_) if fields.field_sources.is_empty() => "contact_fields_unavailable",
                Some(_) => "contact_source_fields",
            };
            let first_email = fields.emails.iter().find(|email| email.address.is_some());
            ContactRecord {
                contact_key: ids::stable_id("contact", &[&message.message_key]),
                message_key: message.message_key.clone(),
                folder_path: message.folder_path.clone(),
                source_node_id: message.message_node_id.clone(),
                full_name: fields.display_name.clone(),
                email: first_email.and_then(|email| email.address.clone()),
                address_type: first_email.and_then(|email| email.address_type.clone()),
                notes: None,
                status: status.to_string(),
                authoritative: !fields.field_sources.is_empty(),
                synthetic: false,
                raw_evidence_refs: vec![format!("message_record:{}", message.message_key)],
                fields,
            }
        })
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.contact_key.clone());
    records
}

pub fn serialize_vcards(records: &[ContactRecord]) -> String {
    let mut output = String::new();
    for record in records {
        let fields = &record.fields;
        let mut card = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        let mut line = |property: &str, value: &str| {
            card.push_str(&format!("{property}:{value}\r\n"));
        };
        line("UID", &escape_vcard(&record.contact_key));
        // FN is required: the stored display name, else the file-as name,
        // else empty.
        let full_name = record
            .full_name
            .as_deref()
            .or(fields.file_as.as_deref())
            .unwrap_or_default();
        line("FN", &escape_vcard(full_name));
        let name_parts = [
            &fields.surname,
            &fields.given_name,
            &fields.middle_name,
            &fields.name_prefix,
            &fields.generation,
        ];
        if name_parts.iter().any(|part| part.is_some()) {
            let parts: Vec<String> = name_parts
                .iter()
                .map(|part| escape_vcard(part.as_deref().unwrap_or_default()))
                .collect();
            line("N", &parts.join(";"));
        }
        let mut optional = |property: &str, value: &Option<String>| {
            if let Some(value) = value {
                line(property, &escape_vcard(value));
            }
        };
        optional("NICKNAME", &fields.nickname);
        optional("TITLE", &fields.job_title);
        optional("TEL;TYPE=WORK,VOICE", &fields.business_phone);
        optional("TEL;TYPE=HOME,VOICE", &fields.home_phone);
        optional("TEL;TYPE=CELL", &fields.mobile_phone);
        optional("TEL;TYPE=WORK,FAX", &fields.business_fax);
        optional("URL", &fields.web_page);
        optional("X-PSTD-FILE-AS", &fields.file_as);
        optional("X-PSTD-IM", &fields.instant_messaging);
        if fields.company.is_some() || fields.department.is_some() {
            let organisation = [&fields.company, &fields.department]
                .iter()
                .map(|part| escape_vcard(part.as_deref().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(";");
            line("ORG", &organisation);
        }
        for email in &fields.emails {
            if let Some(address) = email.address.as_deref() {
                let kind = email.address_type.as_deref().unwrap_or("unknown");
                line(
                    &format!("EMAIL;TYPE={}", escape_vcard_parameter(kind)),
                    &escape_vcard(address),
                );
            }
        }
        for (kind, address) in [
            ("HOME", &fields.home_address),
            ("WORK", &fields.business_address),
        ] {
            if let Some(address) = address {
                line(&format!("ADR;TYPE={kind}"), &adr(address));
            }
        }
        if let Some(birthday) = fields.birthday_utc.as_deref() {
            line("BDAY;VALUE=date-time", &escape_vcard(birthday));
        }
        if !fields.categories.is_empty() {
            let categories: Vec<String> = fields
                .categories
                .iter()
                .map(|value| escape_vcard(value))
                .collect();
            line("CATEGORIES", &categories.join(","));
        }
        if let Some(notes) = record.notes.as_deref() {
            line("NOTE", &escape_vcard(notes));
        }
        line("X-PSTD-STATUS", &escape_vcard(&record.status));
        line("X-PSTD-AUTHORITATIVE", &record.authoritative.to_string());
        card.push_str("END:VCARD\r\n");
        output.push_str(&fold(&card));
    }
    output
}

/// An ADR value: post office box, extended address, street, locality,
/// region, postal code, country ([RFC 2426] 3.2.1).
fn adr(address: &PostalAddress) -> String {
    [
        &None,
        &None,
        &address.street,
        &address.city,
        &address.state,
        &address.postal_code,
        &address.country,
    ]
    .iter()
    .map(|part| escape_vcard(part.as_deref().unwrap_or_default()))
    .collect::<Vec<_>>()
    .join(";")
}

pub fn serialize_contact_list(records: &[ContactRecord]) -> String {
    records
        .iter()
        .map(|record| {
            let name = record.full_name.as_deref().unwrap_or("<unnamed>");
            let email = record.email.as_deref().unwrap_or("<address-unavailable>");
            format!("{} <{}>\n", name, email)
        })
        .collect()
}

/// `IPM.Contact`, distribution lists and their subclasses, in any case.
pub fn is_contact_class(message_class: &str) -> bool {
    Some(message_class)
        .map(str::trim)
        .map(|value| value.to_ascii_lowercase())
        .is_some_and(|value| {
            value.starts_with("ipm.contact")
                || value.contains("distlist")
                || value.contains("distribution")
        })
}

/// A parameter value: no characters that end or split it.
fn escape_vcard_parameter(value: &str) -> String {
    value
        .chars()
        .filter(|character| !matches!(character, ';' | ':' | ',' | '"' | '\r' | '\n'))
        .collect()
}

fn escape_vcard(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\r', "")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{build_contact_records, serialize_contact_list, serialize_vcards};
    use crate::output::metadata::MessageRecord;
    use crate::pst::contact::{ContactEmail, ContactFields, PostalAddress};

    fn contact() -> MessageRecord {
        MessageRecord {
            run_id: "run".to_string(),
            pst_id: "pst".to_string(),
            folder_key: "folder".to_string(),
            message_key: "msg-contact".to_string(),
            message_node_id: Some("node-1".to_string()),
            folder_path: "/Contacts".to_string(),
            item_type: "message_metadata".to_string(),
            message_class: Some("IPM.Contact".to_string()),
            subject: None,
            sender_name: Some("Doe, Jane".to_string()),
            sender_email: Some("jane@example.test".to_string()),
            sender_raw_address: Some("jane@example.test".to_string()),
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
            transport_message_headers: None,
            internet_message_id: None,
            in_reply_to_id: None,
            conversation_index: None,
            conversation_topic: None,
            normalized_subject: None,
            has_text_body: false,
            has_html_body: false,
            has_attachments: false,
            attachment_count: 0,
            metadata_status: "synthetic_contact_source".to_string(),
            threading_status: "not_applicable".to_string(),
            body_status: "not_applicable".to_string(),
            attachment_status: "not_applicable".to_string(),
            extraction_status: "contact_source".to_string(),
        }
    }

    fn fields() -> ContactFields {
        let mut fields = ContactFields {
            display_name: Some("Doe, Jane".to_string()),
            given_name: Some("Jane".to_string()),
            surname: Some("Doe".to_string()),
            company: Some("Example; Ltd".to_string()),
            mobile_phone: Some("+1 555 0100".to_string()),
            emails: vec![ContactEmail {
                slot: 1,
                address: Some("jane@example.test".to_string()),
                address_type: Some("SMTP".to_string()),
                display_name: Some("Jane Doe".to_string()),
            }],
            home_address: Some(PostalAddress {
                city: Some("Springfield".to_string()),
                ..PostalAddress::default()
            }),
            categories: vec!["Work".to_string(), "VIP".to_string()],
            ..ContactFields::default()
        };
        fields
            .field_sources
            .insert("display_name".into(), "source:PidTagDisplayName".into());
        fields
    }

    #[test]
    fn emits_stable_vcard_and_contact_list_from_source_fields() {
        let read = HashMap::from([("msg-contact".to_string(), fields())]);
        let records = build_contact_records(&[contact()], &read);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, "contact_source_fields");
        assert_eq!(records[0].email.as_deref(), Some("jane@example.test"));
        let vcard = serialize_vcards(&records);
        for line in [
            "VERSION:3.0",
            "FN:Doe\\, Jane",
            "N:Doe;Jane;;;",
            "ORG:Example\\; Ltd;",
            "TEL;TYPE=CELL:+1 555 0100",
            "EMAIL;TYPE=SMTP:jane@example.test",
            "ADR;TYPE=HOME:;;;Springfield;;;",
            "CATEGORIES:Work,VIP",
        ] {
            assert!(
                vcard.contains(&format!("\r\n{line}\r\n")),
                "{line}: {vcard}"
            );
        }
        assert_eq!(
            serialize_contact_list(&records),
            "Doe, Jane <jane@example.test>\n"
        );
    }

    #[test]
    fn a_contact_whose_fields_were_not_read_claims_nothing() {
        let records = build_contact_records(&[contact()], &HashMap::new());
        assert_eq!(
            (
                records[0].status.as_str(),
                records[0].authoritative,
                &records[0].full_name
            ),
            ("contact_fields_not_read", false, &None)
        );
        let read = HashMap::from([("msg-contact".to_string(), ContactFields::default())]);
        assert_eq!(
            build_contact_records(&[contact()], &read)[0].status,
            "contact_fields_unavailable"
        );
        // FN is required even with no name.
        assert!(serialize_vcards(&records).contains("\r\nFN:\r\n"));
    }

    #[test]
    fn does_not_promote_non_contacts() {
        let mut message = contact();
        message.message_class = Some("IPM.Note".to_string());
        assert!(build_contact_records(&[message], &HashMap::new()).is_empty());
    }
}
