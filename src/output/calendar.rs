use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDateTime;

use crate::output::ids;
use crate::output::metadata::{CalendarRecord, MessageRecord};
use crate::pst::appointment::{AppointmentFields, FIRST_OCCURRENCE_DELETED};
use crate::pst::recurrence::{transition_in, TimeZoneRule, TransitionRule};

/// Calendar records for appointment-class messages. `appointments` holds the
/// fields read from each message's named properties, by message key; a
/// message without them keeps only its message-level fields.
pub fn build_calendar_records(
    messages: &[MessageRecord],
    appointments: &HashMap<String, AppointmentFields>,
) -> Vec<CalendarRecord> {
    // A series identity is a UID only when one record in the run carries it:
    // two masters with one UID would merge or overwrite in a client.
    let mut goid_counts: HashMap<&str, usize> = HashMap::new();
    for message in messages
        .iter()
        .filter(|message| is_appointment(message.message_class.as_deref()))
    {
        if let Some(goid) = appointments
            .get(&message.message_key)
            .and_then(|fields| fields.series_uid.as_deref())
        {
            *goid_counts.entry(goid).or_default() += 1;
        }
    }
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
            let uid = match fields
                .and_then(|fields| fields.series_uid.clone())
                .filter(|goid| goid_counts.get(goid.as_str()) == Some(&1))
            {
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
                exception_dates_local: fields
                    .map(|fields| fields.exception_dates_local.clone())
                    .unwrap_or_default(),
                dtstart_local: fields.and_then(|fields| fields.dtstart_local.clone()),
                dtend_local: fields.and_then(|fields| fields.dtend_local.clone()),
                occurrences: fields
                    .map(|fields| fields.occurrences.clone())
                    .unwrap_or_default(),
                recurrence_time_zone: fields.and_then(|fields| fields.recurrence_time_zone),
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
        ("alarm_minutes_before", "TRIGGER"),
    ]
    .into_iter()
    .filter(|(field, _)| {
        record
            .field_sources
            .get(*field)
            .is_some_and(|origin| origin.starts_with("derived:"))
    })
    // A reminder is written only for an event with a start.
    .filter(|(field, _)| *field != "alarm_minutes_before" || record.dtstart.is_some())
    .map(|(_, property)| property)
    .collect()
}

/// `PidLidBusyStatus` as [MS-OXCICAL] `X-MICROSOFT-CDO-BUSYSTATUS` values.
fn cdo_busy_status(status: &str) -> Option<&'static str> {
    Some(match status {
        "free" => "FREE",
        "tentative" => "TENTATIVE",
        "busy" => "BUSY",
        "out_of_office" => "OOF",
        "working_elsewhere" => "WORKINGELSEWHERE",
        _ => return None,
    })
}

/// The TZID of a zone rule: a stable name from its fields.
fn tzid(zone: &TimeZoneRule) -> String {
    let fields = serde_json::to_string(zone).unwrap_or_default();
    ids::stable_id("PSTD-TZ", &[&fields])
}

/// A UTC offset for a bias in minutes (UTC = local + bias).
fn utc_offset(bias: i32) -> String {
    let offset = -bias;
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.unsigned_abs();
    format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
}

/// A VTIMEZONE for a `PidLidTimeZoneStruct` rule.
fn vtimezone(zone: &TimeZoneRule) -> String {
    let standard = utc_offset(zone.bias + zone.standard_bias);
    let daylight = utc_offset(zone.bias + zone.daylight_bias);
    let mut output = format!("BEGIN:VTIMEZONE\r\nTZID:{}\r\n", tzid(zone));
    let onset = |name: &str, rule: TransitionRule, from: &str, to: &str| -> Option<String> {
        let first = transition_in(1601, rule)?;
        let week = if rule.week == 5 {
            -1
        } else {
            i32::from(rule.week)
        };
        let day = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"][usize::from(rule.day_of_week)];
        Some(format!(
            "BEGIN:{name}\r\nDTSTART:{}\r\nTZOFFSETFROM:{from}\r\nTZOFFSETTO:{to}\r\nRRULE:FREQ=YEARLY;BYMONTH={};BYDAY={week}{day}\r\nEND:{name}\r\n",
            first.format("%Y%m%dT%H%M%S"),
            rule.month
        ))
    };
    let transitions = zone
        .standard
        .zip(zone.daylight)
        .and_then(|(to_standard, to_daylight)| {
            Some(
                onset("STANDARD", to_standard, &daylight, &standard)?
                    + &onset("DAYLIGHT", to_daylight, &standard, &daylight)?,
            )
        });
    match transitions {
        Some(transitions) => output.push_str(&transitions),
        None => output.push_str(&format!(
            "BEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:{standard}\r\nTZOFFSETTO:{standard}\r\nEND:STANDARD\r\n"
        )),
    }
    output.push_str("END:VTIMEZONE\r\n");
    output
}

/// A UTC `DATE-TIME` as a property in `zone`'s local time, when the series
/// has a zone; otherwise unchanged.
fn zoned(property: &str, utc: &str, zone: Option<&TimeZoneRule>) -> String {
    let local = zone.and_then(|zone| {
        let instant = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%SZ").ok()?;
        Some((tzid(zone), zone.to_local(instant)?))
    });
    match local {
        Some((tzid, local)) => format!(
            "{property};TZID={tzid}:{}\r\n",
            local.format("%Y%m%dT%H%M%S")
        ),
        None => format!("{property}:{}\r\n", escape_ical(utc)),
    }
}

/// An instance's identity (EXDATE, RECURRENCE-ID): the series' own local
/// wall time when known, so it matches the instance the rule generates even
/// in a daylight-saving gap.
fn instance(property: &str, utc: &str, local: Option<&str>, zone: Option<&TimeZoneRule>) -> String {
    match (zone, local) {
        (Some(zone), Some(local)) => {
            format!("{property};TZID={}:{}\r\n", tzid(zone), escape_ical(local))
        }
        _ => zoned(property, utc, zone),
    }
}

/// The VALARM for a reminder this many minutes before the start.
fn valarm(minutes: u32) -> String {
    format!(
        "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\nTRIGGER:-PT{minutes}M\r\nEND:VALARM\r\n"
    )
}

/// RFC 5545 3.1: lines longer than 75 octets continue after CRLF and a space.
pub(crate) fn fold(content: &str) -> String {
    let mut output = String::with_capacity(content.len());
    for line in content.split_terminator("\r\n") {
        let mut width = 0;
        for character in line.chars() {
            if width + character.len_utf8() > 75 {
                output.push_str("\r\n ");
                width = 1;
            }
            output.push(character);
            width += character.len_utf8();
        }
        output.push_str("\r\n");
    }
    output
}

pub fn serialize_icalendar(records: &[CalendarRecord]) -> String {
    let mut output = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//PSTD//readpst parity//EN\r\nCALSCALE:GREGORIAN\r\n",
    );
    // A series is written in its own local time, so its zone comes first.
    let zones: BTreeMap<String, &TimeZoneRule> = records
        .iter()
        .filter(|record| record.recurrence_rule.is_some())
        .filter_map(|record| record.recurrence_time_zone.as_ref())
        .map(|zone| (tzid(zone), zone))
        .collect();
    for zone in zones.values() {
        output.push_str(&vtimezone(zone));
    }
    for record in records {
        // A series whose first occurrence is gone, with no rule to give the
        // rest, has no event to write; its record keeps what is known.
        if record
            .recurrence_status
            .split("; ")
            .any(|part| part == FIRST_OCCURRENCE_DELETED)
        {
            continue;
        }
        // The rule expands in local time; a record without one keeps UTC.
        let zone = record
            .recurrence_rule
            .as_ref()
            .and(record.recurrence_time_zone.as_ref());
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
        // The series' own wall times, so the rule expands from the start
        // it was written with.
        if let Some(start) = record.dtstart.as_deref() {
            output.push_str(&instance(
                "DTSTART",
                start,
                record.dtstart_local.as_deref(),
                zone,
            ));
        }
        // RFC 5545 3.6.1: DTEND is after DTSTART; an instant event has none.
        // Both are UTC basic date-times, which order as strings.
        if let Some(end) = record
            .dtend
            .as_deref()
            .filter(|end| record.dtstart.as_deref().is_some_and(|start| *end > start))
        {
            output.push_str(&instance("DTEND", end, record.dtend_local.as_deref(), zone));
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
        if let Some(busy) = record.busy_status.as_deref().and_then(cdo_busy_status) {
            output.push_str(&format!("X-MICROSOFT-CDO-BUSYSTATUS:{busy}\r\n"));
        }
        // A RECUR value is not TEXT: its `;` and `,` must not be escaped.
        // PSTD derives it from fixed tokens and numbers only.
        if let Some(rule) = record.recurrence_rule.as_deref() {
            output.push_str(&format!("RRULE:{}\r\n", rule.replace(['\r', '\n'], "")));
        }
        for (index, date) in record.exception_dates.iter().enumerate() {
            let local = record.exception_dates_local.get(index).map(String::as_str);
            output.push_str(&instance("EXDATE", date, local, zone));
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
        if let (Some(minutes), Some(_)) = (record.alarm_minutes_before, &record.dtstart) {
            output.push_str(&valarm(minutes));
        }
        output.push_str("END:VEVENT\r\n");
        // A moved or changed occurrence overrides one instance of the series.
        for occurrence in &record.occurrences {
            output.push_str("BEGIN:VEVENT\r\n");
            output.push_str(&format!("UID:{}\r\n", escape_ical(&record.uid)));
            output.push_str("DTSTAMP:19700101T000000Z\r\n");
            output.push_str("X-PSTD-DTSTAMP-SYNTHETIC:TRUE\r\n");
            output.push_str(&instance(
                "RECURRENCE-ID",
                &occurrence.original_start,
                occurrence.original_start_local.as_deref(),
                zone,
            ));
            if let Some(summary) = occurrence.summary.as_deref().or(record.summary.as_deref()) {
                output.push_str(&format!("SUMMARY:{}\r\n", escape_ical(summary)));
            }
            output.push_str(&format!("DTSTART:{}\r\n", escape_ical(&occurrence.start)));
            let has_end = occurrence.end > occurrence.start;
            if has_end {
                output.push_str(&format!("DTEND:{}\r\n", escape_ical(&occurrence.end)));
            }
            if let Some(location) = occurrence
                .location
                .as_deref()
                .or(record.location.as_deref())
                .filter(|value| !value.is_empty())
            {
                output.push_str(&format!("LOCATION:{}\r\n", escape_ical(location)));
            }
            // An override replaces the instance, so it repeats what the
            // series gives it.
            if occurrence.all_day == Some(true) {
                output.push_str("X-MICROSOFT-CDO-ALLDAYEVENT:TRUE\r\n");
            }
            if let Some(busy) = occurrence.busy_status.as_deref().and_then(cdo_busy_status) {
                output.push_str(&format!("X-MICROSOFT-CDO-BUSYSTATUS:{busy}\r\n"));
            }
            let mut derived = vec!["RECURRENCE-ID", "DTSTART"];
            if has_end {
                derived.push("DTEND");
            }
            if occurrence.alarm_minutes_before.is_some() {
                derived.push("TRIGGER");
            }
            output.push_str(&format!("X-PSTD-DERIVED:{}\r\n", derived.join("\\,")));
            if let Some(minutes) = occurrence.alarm_minutes_before {
                output.push_str(&valarm(minutes));
            }
            output.push_str("END:VEVENT\r\n");
        }
    }
    output.push_str("END:VCALENDAR\r\n");
    fold(&output)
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
    use crate::pst::appointment::{AppointmentFields, CalendarOccurrence};
    use crate::pst::recurrence::{TimeZoneRule, TransitionRule};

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

    fn pacific() -> TimeZoneRule {
        let rule = |month, week| TransitionRule {
            month,
            day_of_week: 0,
            week,
            hour: 2,
            minute: 0,
        };
        TimeZoneRule {
            bias: 480,
            standard_bias: 0,
            daylight_bias: -60,
            standard: Some(rule(11, 1)),
            daylight: Some(rule(3, 2)),
        }
    }

    /// A Tuesday 17:30 Pacific series: Wednesday in UTC, so a UTC rule would
    /// expand on the wrong local day, and its winter dates an hour off.
    fn evening_series() -> AppointmentFields {
        AppointmentFields {
            dtstart: Some("20160706T003000Z".to_string()),
            dtend: Some("20160706T010000Z".to_string()),
            recurrence_rule: Some("FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU".to_string()),
            recurrence_time_zone: Some(pacific()),
            exception_dates: vec![
                "20161214T013000Z".to_string(),
                "20170312T103000Z".to_string(),
            ],
            // The second is 02:30 on the day clocks skip from 02:00 to 03:00.
            exception_dates_local: vec![
                "20161213T173000".to_string(),
                "20170312T023000".to_string(),
            ],
            occurrences: vec![CalendarOccurrence {
                original_start: "20161108T013000Z".to_string(),
                original_start_local: None,
                start: "20161108T023000Z".to_string(),
                end: "20161108T030000Z".to_string(),
                summary: None,
                location: None,
                busy_status: Some("busy".to_string()),
                all_day: Some(true),
                alarm_minutes_before: Some(10),
            }],
            clean_global_object_id: Some("0400AB".to_string()),
            series_uid: Some("0400AB".to_string()),
            alarm_minutes_before: Some(15),
            busy_status: Some("out_of_office".to_string()),
            location: Some("x".repeat(100)),
            ..AppointmentFields::default()
        }
    }

    #[test]
    fn a_series_starting_in_a_daylight_saving_gap_keeps_its_wall_time() {
        let mut series = evening_series();
        // 02:30 on the day clocks skip from 02:00 to 03:00 is 10:30 UTC,
        // which reads back as 03:30.
        series.dtstart = Some("20170312T103000Z".to_string());
        series.dtend = Some("20170312T110000Z".to_string());
        series.dtstart_local = Some("20170312T023000".to_string());
        series.dtend_local = Some("20170312T040000".to_string());
        let fields = HashMap::from([("msg-appointment".to_string(), series)]);
        let ics = serialize_icalendar(&build_calendar_records(&[appointment()], &fields));
        assert!(ics.contains(":20170312T023000\r\nDTEND;TZID="));
        assert!(!ics.contains("20170312T033000"), "{ics}");
    }

    #[test]
    fn a_series_is_written_in_its_own_local_time() {
        let fields = HashMap::from([("msg-appointment".to_string(), evening_series())]);
        let records = build_calendar_records(&[appointment()], &fields);
        let ics = serialize_icalendar(&records);
        let tzid = ics
            .split("\r\nTZID:")
            .nth(1)
            .and_then(|rest| rest.split("\r\n").next())
            .unwrap();
        assert!(ics.contains(
            "TZOFFSETFROM:-0700\r\nTZOFFSETTO:-0800\r\nRRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n"
        ));
        assert!(ics.contains(&format!("\r\nDTSTART;TZID={tzid}:20160705T173000\r\n")));
        assert!(ics.contains(&format!("\r\nDTEND;TZID={tzid}:20160705T180000\r\n")));
        // A winter date keeps the series' local time, not the summer UTC time.
        assert!(ics.contains(&format!("\r\nEXDATE;TZID={tzid}:20161213T173000\r\n")));
        // An instance in the daylight-saving gap keeps its own wall time.
        assert!(ics.contains(&format!("\r\nEXDATE;TZID={tzid}:20170312T023000\r\n")));
        assert!(ics.contains(&format!(
            "\r\nRECURRENCE-ID;TZID={tzid}:20161107T173000\r\n"
        )));
        assert!(ics.contains("\r\nX-MICROSOFT-CDO-BUSYSTATUS:OOF\r\n"));
        // The override carries its own busy status, all-day flag and alarm.
        let (master, overrides) = ics.split_once("END:VEVENT").unwrap();
        assert!(master.contains("TRIGGER:-PT15M"));
        assert!(overrides.contains("\r\nX-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n"));
        assert!(overrides.contains("\r\nX-MICROSOFT-CDO-ALLDAYEVENT:TRUE\r\n"));
        assert!(overrides.contains("TRIGGER:-PT10M"));
        assert!(overrides.contains("X-PSTD-DERIVED:RECURRENCE-ID\\,DTSTART\\,DTEND\\,TRIGGER\r\n"));
        assert!(ics.split("\r\n").all(|line| line.len() <= 75));
        assert!(ics.contains("\r\n x"));
        assert_eq!(records[0].uid, "0400AB");
    }

    #[test]
    fn a_shared_series_identity_is_not_a_uid() {
        let mut copy = appointment();
        copy.message_key = "msg-copy".to_string();
        let fields = HashMap::from([
            ("msg-appointment".to_string(), evening_series()),
            ("msg-copy".to_string(), evening_series()),
        ]);
        let records = build_calendar_records(&[appointment(), copy], &fields);
        assert_ne!(records[0].uid, records[1].uid);
        assert!(records.iter().all(|record| record.uid != "0400AB"
            && record.clean_global_object_id.as_deref() == Some("0400AB")
            && !record.field_sources.contains_key("uid")));
    }

    #[test]
    fn a_malformed_series_identity_is_not_a_uid() {
        let mut fields = evening_series();
        fields.series_uid = None;
        let records = build_calendar_records(
            &[appointment()],
            &HashMap::from([("msg-appointment".to_string(), fields)]),
        );
        assert_ne!(records[0].uid, "0400AB");
        assert_eq!(records[0].clean_global_object_id.as_deref(), Some("0400AB"));
        assert!(!records[0].field_sources.contains_key("uid"));
    }

    #[test]
    fn an_instant_event_has_no_end_and_an_alarm_needs_a_start() {
        let mut series = evening_series();
        series.dtend = series.dtstart.clone();
        series.occurrences[0].end = series.occurrences[0].start.clone();
        let ics = serialize_icalendar(&build_calendar_records(
            &[appointment()],
            &HashMap::from([("msg-appointment".to_string(), series)]),
        ));
        assert!(!ics.contains("DTEND"), "{ics}");

        // Nor has an event whose end is before its start, or that has no
        // start.
        for (start, end) in [
            (Some("20160706T003000Z"), "20160706T000000Z"),
            (None, "20160706T010000Z"),
        ] {
            let mut series = evening_series();
            series.recurrence_rule = None;
            series.dtstart = start.map(str::to_string);
            series.dtend = Some(end.to_string());
            series.occurrences[0].end = "20161108T020000Z".to_string();
            let ics = serialize_icalendar(&build_calendar_records(
                &[appointment()],
                &HashMap::from([("msg-appointment".to_string(), series)]),
            ));
            assert!(!ics.contains("DTEND"), "{ics}");
        }

        let mut series = evening_series();
        series.dtstart = None;
        series.recurrence_rule = None;
        series.occurrences.clear();
        series.field_sources.insert(
            "alarm_minutes_before".to_string(),
            "derived:PidLidReminderSet+PidLidReminderDelta".to_string(),
        );
        let ics = serialize_icalendar(&build_calendar_records(
            &[appointment()],
            &HashMap::from([("msg-appointment".to_string(), series)]),
        ));
        assert!(!ics.contains("VALARM") && !ics.contains("TRIGGER"), "{ics}");
    }

    #[test]
    fn a_series_without_its_first_occurrence_or_a_rule_writes_no_event() {
        let mut series = evening_series();
        series.recurrence_rule = None;
        series.recurrence_status = format!(
            "recurrence_rule_not_derived; reason=time_zone_unavailable; {}",
            crate::pst::appointment::FIRST_OCCURRENCE_DELETED
        );
        let records = build_calendar_records(
            &[appointment()],
            &HashMap::from([("msg-appointment".to_string(), series)]),
        );
        assert_eq!(records.len(), 1);
        assert!(!serialize_icalendar(&records).contains("BEGIN:VEVENT"));
    }

    #[test]
    fn rejects_non_appointment_classes() {
        let mut message = appointment();
        message.message_class = Some("IPM.Note".to_string());
        assert!(build_calendar_records(&[message], &HashMap::new()).is_empty());
    }
}
