//! Appointment named properties become calendar fields with their sources
//! (#605), on the java-libpst-dist-list "Test appointment": weekly on
//! Tuesday, Pacific time, one cancelled and two moved occurrences.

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

#[test]
fn a_recurring_appointment_keeps_source_and_derived_fields_apart() {
    let members = extract("canonical");
    let calendars: Vec<Value> = std::str::from_utf8(&members["data/calendars.jsonl"])
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calendars.len(), 1);
    let event = &calendars[0];
    assert_eq!(event["status"], "calendar_source_fields_decoded");
    assert_eq!(event["dtstart"], "20160802T150000Z");
    assert_eq!(event["dtend"], "20160802T153000Z");
    assert_eq!(event["timezone"], "(UTC-08:00) Pacific Time (US & Canada)");
    assert_eq!(event["busy_status"], "busy");
    assert_eq!(
        event["recurrence_rule"],
        "FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU"
    );
    assert_eq!(
        event["exception_dates"],
        serde_json::json!(["20160809T150000Z"])
    );
    assert_eq!(event["occurrences"][1]["start"], "20160830T170000Z");
    assert_eq!(event["alarm_minutes_before"], 15);
    assert!(event["uid"]
        .as_str()
        .unwrap()
        .starts_with("040000008200E00074C5B7101A82E008"));
    assert_eq!(event["uid"], event["clean_global_object_id"]);
    assert_eq!(
        event["field_sources"]["exception_dates"],
        "derived:PidLidAppointmentRecur+PidLidTimeZoneStruct"
    );
    assert_eq!(event["recurrence_time_zone"]["bias"], 480);
    assert_eq!(
        event["field_sources"]["dtstart"],
        "source:PidLidAppointmentStartWhole"
    );
}

#[test]
fn icalendar_carries_the_rule_exceptions_and_alarm() {
    let members = extract("icalendar");
    let ics = std::str::from_utf8(&members["outputs/appointments.ics"]).unwrap();
    // The series is written in its own local time, Pacific, so the weekly
    // rule expands on local Tuesdays at 08:00 in both daylight and standard time.
    let tzid = ics
        .split("\r\nTZID:")
        .nth(1)
        .and_then(|rest| rest.split("\r\n").next())
        .expect("a VTIMEZONE");
    assert!(ics.contains(
        "\r\nBEGIN:STANDARD\r\nDTSTART:16011104T020000\r\nTZOFFSETFROM:-0700\r\nTZOFFSETTO:-0800\r\nRRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n"
    ));
    assert!(ics.contains(
        "\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010311T020000\r\nTZOFFSETFROM:-0800\r\nTZOFFSETTO:-0700\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\n"
    ));
    assert!(ics.contains(&format!("\r\nDTSTART;TZID={tzid}:20160802T080000\r\n")));
    assert!(ics.contains("\r\nRRULE:FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU\r\n"));
    assert!(ics.contains(&format!("\r\nEXDATE;TZID={tzid}:20160809T080000\r\n")));
    assert!(ics.contains(&format!("\r\nRECURRENCE-ID;TZID={tzid}:20160823T080000\r\nSUMMARY:Test appointment\r\nDTSTART:20160823T160000Z\r\n")));
    assert!(ics.contains("\r\nX-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n"));
    assert!(ics.split("\r\n").all(|line| line.len() <= 75));
    assert!(ics.contains("\r\nTRIGGER:-PT15M\r\n"));
    assert_eq!(ics.matches("BEGIN:VEVENT").count(), 3);
    // The series and both moved occurrences carry the reminder.
    assert_eq!(ics.matches("BEGIN:VALARM").count(), 3);
    assert!(!ics
        .chars()
        .any(|c| c.is_control() && c != '\r' && c != '\n'));
    // The profile status counts what the records say, not a fixed status.
    let status: serde_json::Value =
        serde_json::from_slice(&members["outputs/calendar-profile-status.json"]).unwrap();
    assert_eq!(status["event_count"], 3);
    assert_eq!(status["recurrence_status"], "recurrence_status_per_record");
    assert_eq!(status["recurrence_status_counts"]["recurrence_decoded"], 1);
}
