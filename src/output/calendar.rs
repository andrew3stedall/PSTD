use std::collections::HashMap;

use crate::output::ids;
use crate::output::metadata::{CalendarRecord, MessageRecord};
use crate::pst::appointment::AppointmentFields;

/// Calendar records for appointment-class messages. `appointments` holds the
/// fields read from each message's named properties, by message key; a
/// message without them keeps only its message-level fields.
pub fn build_calendar_records(
    messages: &[MessageRecord],
    appointments: &HashMap<String, AppointmentFields>,
) -> Vec<CalendarRecord> {
    let mut records = messages
        .iter()
        .filter(|message| is_appointment(message.message_class.as_deref()))
        .map(|message| {
            let fields = appointments.get(&message.message_key);
            let source_backed_count = message.subject.is_some()
                || message.sender_name.is_some()
                || message.sender_email.is_some();
            let status = if fields.is_some_and(|fields| fields.dtstart.is_some()) {
                "calendar_source_fields_decoded"
            } else if source_backed_count {
                "calendar_partial_source_fields"
            } else {
                "calendar_fields_unavailable"
            };
            let mut field_sources = fields
                .map(|fields| fields.field_sources.clone())
                .unwrap_or_default();
            // The series identity, when the store has one, is the UID.
            let uid = match fields.and_then(|fields| fields.clean_global_object_id.clone()) {
                Some(goid) => {
                    field_sources.insert(
                        "uid".to_string(),
                        "source:PidLidCleanGlobalObjectId".to_string(),
                    );
                    goid
                }
                None => ids::stable_id("calendar-uid", &[&message.message_key]),
            };
            let not_decoded = |status: &str| status.to_string();
            CalendarRecord {
                calendar_key: ids::stable_id("calendar", &[&message.message_key]),
                message_key: message.message_key.clone(),
                folder_path: message.folder_path.clone(),
                source_node_id: message.message_node_id.clone(),
                message_class: message.message_class.clone(),
                uid,
                summary: message.subject.clone(),
                description: None,
                location: fields.and_then(|fields| fields.location.clone()),
                organizer_name: message.sender_name.clone(),
                organizer_email: message.sender_email.clone(),
                dtstart: fields.and_then(|fields| fields.dtstart.clone()),
                dtend: fields.and_then(|fields| fields.dtend.clone()),
                timezone: fields.and_then(|fields| fields.timezone.clone()),
                all_day: fields.and_then(|fields| fields.all_day),
                recurrence_rule: fields.and_then(|fields| fields.recurrence_rule.clone()),
                recurrence_raw: fields.and_then(|fields| fields.recurrence_raw.clone()),
                recurrence_status: fields.map_or_else(
                    || not_decoded("recurrence_unavailable_source_properties_not_decoded"),
                    |fields| fields.recurrence_status.clone(),
                ),
                exception_status: fields.map_or_else(
                    || not_decoded("exceptions_unavailable_source_properties_not_decoded"),
                    |fields| fields.exception_status.clone(),
                ),
                alarm_status: fields.map_or_else(
                    || not_decoded("alarm_unavailable_source_properties_not_decoded"),
                    |fields| fields.alarm_status.clone(),
                ),
                categories: Vec::new(),
                status: status.to_string(),
                authoritative: false,
                synthetic: false,
                raw_evidence_refs: vec![
                    format!("message_record:{}", message.message_key),
                    format!(
                        "message_class:{}",
                        message.message_class.as_deref().unwrap_or("<missing>")
                    ),
                ],
                busy_status: fields.and_then(|fields| fields.busy_status.clone()),
                global_object_id: fields.and_then(|fields| fields.global_object_id.clone()),
                clean_global_object_id: fields
                    .and_then(|fields| fields.clean_global_object_id.clone()),
                exception_dates: fields
                    .map(|fields| fields.exception_dates.clone())
                    .unwrap_or_default(),
                occurrences: fields
                    .map(|fields| fields.occurrences.clone())
                    .unwrap_or_default(),
                alarm_minutes_before: fields.and_then(|fields| fields.alarm_minutes_before),
                field_sources,
            }
        })
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.calendar_key.clone());
    records
}

/// iCalendar names for derived fields, so a reader can tell them from
/// stored values.
fn derived_properties(record: &CalendarRecord) -> Vec<&'static str> {
    [
        ("recurrence_rule", "RRULE"),
        ("exception_dates", "EXDATE"),
        ("occurrences", "RECURRENCE-ID"),
    ]
    .into_iter()
    .filter(|(field, _)| {
        record
            .field_sources
            .get(*field)
            .is_some_and(|origin| origin.starts_with("derived:"))
    })
    .map(|(_, property)| property)
    .collect()
}

pub fn serialize_icalendar(records: &[CalendarRecord]) -> String {
    let mut output = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//PSTD//readpst parity//EN\r\nCALSCALE:GREGORIAN\r\n",
    );
    for record in records {
        output.push_str("BEGIN:VEVENT\r\n");
        output.push_str(&format!("UID:{}\r\n", escape_ical(&record.uid)));
        output.push_str("DTSTAMP:19700101T000000Z\r\n");
        output.push_str("X-PSTD-DTSTAMP-SYNTHETIC:TRUE\r\n");
        if let Some(summary) = record.summary.as_deref() {
            output.push_str(&format!("SUMMARY:{}\r\n", escape_ical(summary)));
        }
        if let Some(name) = record.organizer_name.as_deref() {
            if let Some(email) = record.organizer_email.as_deref() {
                output.push_str(&format!(
                    "ORGANIZER;CN={}:mailto:{}\r\n",
                    escape_ical_parameter(name),
                    escape_ical(email)
                ));
            }
        }
        if let Some(start) = record.dtstart.as_deref() {
            output.push_str(&format!("DTSTART:{}\r\n", escape_ical(start)));
        }
        if let Some(end) = record.dtend.as_deref() {
            output.push_str(&format!("DTEND:{}\r\n", escape_ical(end)));
        }
        if record.all_day == Some(true) {
            output.push_str("X-MICROSOFT-CDO-ALLDAYEVENT:TRUE\r\n");
        }
        if let Some(location) = record.location.as_deref().filter(|value| !value.is_empty()) {
            output.push_str(&format!("LOCATION:{}\r\n", escape_ical(location)));
        }
        if let Some(timezone) = record.timezone.as_deref() {
            output.push_str(&format!("X-WR-TIMEZONE:{}\r\n", escape_ical(timezone)));
        }
        if let Some(busy) = record.busy_status.as_deref() {
            output.push_str(&format!(
                "X-MICROSOFT-CDO-BUSYSTATUS:{}\r\n",
                escape_ical(&busy.to_ascii_uppercase())
            ));
        }
        // A RECUR value is not TEXT: its `;` and `,` must not be escaped.
        // PSTD derives it from fixed tokens and numbers only.
        if let Some(rule) = record.recurrence_rule.as_deref() {
            output.push_str(&format!("RRULE:{}\r\n", rule.replace(['\r', '\n'], "")));
        }
        for date in &record.exception_dates {
            output.push_str(&format!("EXDATE:{}\r\n", escape_ical(date)));
        }
        for category in &record.categories {
            output.push_str(&format!("CATEGORIES:{}\r\n", escape_ical(category)));
        }
        let derived = derived_properties(record);
        if !derived.is_empty() {
            output.push_str(&format!("X-PSTD-DERIVED:{}\r\n", derived.join("\\,")));
        }
        output.push_str(&format!(
            "X-PSTD-MESSAGE-CLASS:{}\r\nX-PSTD-STATUS:{}\r\nX-PSTD-AUTHORITATIVE:{}\r\nX-PSTD-SYNTHETIC:{}\r\nX-PSTD-RECURRENCE-STATUS:{}\r\nX-PSTD-EXCEPTION-STATUS:{}\r\nX-PSTD-ALARM-STATUS:{}\r\n",
            escape_ical(record.message_class.as_deref().unwrap_or("<missing>")),
            escape_ical(&record.status),
            record.authoritative,
            record.synthetic,
            escape_ical(&record.recurrence_status),
            escape_ical(&record.exception_status),
            escape_ical(&record.alarm_status),
        ));
        if let Some(minutes) = record.alarm_minutes_before {
            output.push_str(&format!(
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\nTRIGGER:-PT{minutes}M\r\nEND:VALARM\r\n"
            ));
        }
        output.push_str("END:VEVENT\r\n");
        // A moved or changed occurrence overrides one instance of the series.
        for occurrence in &record.occurrences {
            output.push_str("BEGIN:VEVENT\r\n");
            output.push_str(&format!("UID:{}\r\n", escape_ical(&record.uid)));
            output.push_str("DTSTAMP:19700101T000000Z\r\n");
            output.push_str(&format!(
                "RECURRENCE-ID:{}\r\n",
                escape_ical(&occurrence.original_start)
            ));
            if let Some(summary) = occurrence.summary.as_deref().or(record.summary.as_deref()) {
                output.push_str(&format!("SUMMARY:{}\r\n", escape_ical(summary)));
            }
            output.push_str(&format!("DTSTART:{}\r\n", escape_ical(&occurrence.start)));
            output.push_str(&format!("DTEND:{}\r\n", escape_ical(&occurrence.end)));
            if let Some(location) = occurrence
                .location
                .as_deref()
                .or(record.location.as_deref())
                .filter(|value| !value.is_empty())
            {
                output.push_str(&format!("LOCATION:{}\r\n", escape_ical(location)));
            }
            output.push_str("X-PSTD-DERIVED:RECURRENCE-ID\\,DTSTART\\,DTEND\r\n");
            output.push_str("END:VEVENT\r\n");
        }
    }
    output.push_str("END:VCALENDAR\r\n");
    output
}

fn is_appointment(message_class: Option<&str>) -> bool {
    message_class.is_some_and(is_appointment_class)
}

/// `IPM.Appointment` and its subclasses, case-insensitively.
pub fn is_appointment_class(message_class: &str) -> bool {
    message_class
        .trim()
        .to_ascii_lowercase()
        .starts_with("ipm.appointment")
}

fn escape_ical(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\r', "")
        .replace('\n', "\\n")
        // RFC 5545 TEXT allows no other control characters.
        .replace(|c: char| c.is_control() && c != '\t', "")
}

fn escape_ical_parameter(value: &str) -> String {
    escape_ical(value).replace(':', "\\:")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{build_calendar_records, serialize_icalendar};
    use crate::output::metadata::MessageRecord;

    fn appointment() -> MessageRecord {
        MessageRecord {
            run_id: "run".to_string(),
            pst_id: "pst".to_string(),
            folder_key: "folder".to_string(),
            message_key: "msg-appointment".to_string(),
            message_node_id: Some("node-appointment".to_string()),
            folder_path: "/Calendar".to_string(),
            item_type: "message_metadata".to_string(),
            message_class: Some("IPM.Appointment".to_string()),
            subject: Some("Planning, sync".to_string()),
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
            metadata_status: "appointment_source".to_string(),
            threading_status: "not_applicable".to_string(),
            body_status: "not_applicable".to_string(),
            attachment_status: "not_applicable".to_string(),
            extraction_status: "appointment_source".to_string(),
        }
    }

    #[test]
    fn emits_deterministic_partial_icalendar_without_guessing_dates() {
        let records = build_calendar_records(&[appointment()], &HashMap::new());
        assert_eq!(records.len(), 1);
        let ics = serialize_icalendar(&records);
        assert_eq!(ics.matches("BEGIN:VEVENT").count(), 1);
        assert!(ics.contains("SUMMARY:Planning\\, sync\r\n"));
        assert!(ics.contains("X-PSTD-RECURRENCE-STATUS:recurrence_unavailable"));
        assert!(ics.contains("DTSTAMP:19700101T000000Z\r\n"));
        assert!(!ics.contains("DTSTART:"));
        assert_eq!(ics, serialize_icalendar(&records));
    }

    #[test]
    fn rejects_non_appointment_classes() {
        let mut message = appointment();
        message.message_class = Some("IPM.Note".to_string());
        assert!(build_calendar_records(&[message], &HashMap::new()).is_empty());
    }
}
