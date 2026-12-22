//! Appointment named properties ([MS-OXOCAL]) read through a PST's own
//! Name-to-ID map, and the calendar fields derived from them.
//!
//! Every field is either a source value, read from one named property, or a
//! derived value computed from named source properties. `field_sources` says
//! which, so a consumer never mistakes a derivation for a stored value.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDateTime};

use crate::pst::mapi_types::{decode_typed, TypedValue};
use crate::pst::named_properties::{
    NameToIdMap, NamedPropertyKey, PSETID_APPOINTMENT, PSETID_COMMON, PSETID_MEETING,
};
use crate::pst::property_context::{PropertyContext, UNRESOLVED_REFERENCE_STATUS};
use crate::pst::recurrence::{
    cancelled_instance_dates, deleted_dates_on_pattern, local_from_minutes,
    parse_appointment_recurrence, parse_time_zone_struct, rrule, AppointmentRecurrence,
    TimeZoneRule, TIME_ZONE_END_OF_DAY,
};

const PTYP_INTEGER32: u16 = 0x0003;
const PTYP_BOOLEAN: u16 = 0x000b;
const PTYP_STRING: u16 = 0x001f;
const PTYP_STRING8: u16 = 0x001e;
const PTYP_TIME: u16 = 0x0040;
const PTYP_BINARY: u16 = 0x0102;

/// One named property PSTD reads, by property set and LID.
#[derive(Clone, Copy)]
pub(crate) struct Named {
    pub(crate) set: &'static str,
    pub(crate) lid: u32,
    pub(crate) name: &'static str,
}

const START_WHOLE: Named = named(PSETID_APPOINTMENT, 0x820d, "PidLidAppointmentStartWhole");
const END_WHOLE: Named = named(PSETID_APPOINTMENT, 0x820e, "PidLidAppointmentEndWhole");
const SUB_TYPE: Named = named(PSETID_APPOINTMENT, 0x8215, "PidLidAppointmentSubType");
const LOCATION: Named = named(PSETID_APPOINTMENT, 0x8208, "PidLidLocation");
const BUSY_STATUS: Named = named(PSETID_APPOINTMENT, 0x8205, "PidLidBusyStatus");
const RECURRING: Named = named(PSETID_APPOINTMENT, 0x8223, "PidLidRecurring");
const RECUR: Named = named(PSETID_APPOINTMENT, 0x8216, "PidLidAppointmentRecur");
const ZONE: Named = named(PSETID_APPOINTMENT, 0x8233, "PidLidTimeZoneStruct");
const ZONE_NAME: Named = named(PSETID_APPOINTMENT, 0x8234, "PidLidTimeZoneDescription");
const REMINDER_SET: Named = named(PSETID_COMMON, 0x8503, "PidLidReminderSet");
const REMINDER_DELTA: Named = named(PSETID_COMMON, 0x8501, "PidLidReminderDelta");
const GLOBAL_OBJECT_ID: Named = named(PSETID_MEETING, 0x0003, "PidLidGlobalObjectId");
const CLEAN_GLOBAL_OBJECT_ID: Named = named(PSETID_MEETING, 0x0023, "PidLidCleanGlobalObjectId");

pub(crate) const fn named(set: &'static str, lid: u32, name: &'static str) -> Named {
    Named { set, lid, name }
}

/// A moved or changed occurrence of a series. Its busy status, all-day flag
/// and reminder are the series' own unless the exception overrides them; its
/// subject and location are only the exception's own, and absent otherwise.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CalendarOccurrence {
    /// The occurrence's original start, in UTC: the iCalendar RECURRENCE-ID.
    pub original_start: String,
    /// The same start as the series' local wall time, which a time in a
    /// daylight-saving gap cannot be recovered from in UTC.
    #[serde(skip)]
    pub original_start_local: Option<String>,
    pub start: String,
    pub end: String,
    pub summary: Option<String>,
    pub location: Option<String>,
    #[serde(default)]
    pub busy_status: Option<String>,
    #[serde(default)]
    pub all_day: Option<bool>,
    /// Minutes before the start, or none when the occurrence has no reminder.
    #[serde(default)]
    pub alarm_minutes_before: Option<u32>,
}

/// Calendar fields read or derived from one appointment's properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppointmentFields {
    pub dtstart: Option<String>,
    pub dtend: Option<String>,
    /// A derived series' start and end as its local wall times, which a
    /// time in a daylight-saving gap cannot be recovered from in UTC.
    pub dtstart_local: Option<String>,
    pub dtend_local: Option<String>,
    pub all_day: Option<bool>,
    pub location: Option<String>,
    pub timezone: Option<String>,
    pub busy_status: Option<String>,
    pub global_object_id: Option<String>,
    pub clean_global_object_id: Option<String>,
    /// `clean_global_object_id` when it is a well-formed series identity
    /// ([MS-OXOCAL] 2.2.1.27), which may then be the iCalendar UID.
    pub series_uid: Option<String>,
    pub recurrence_rule: Option<String>,
    /// The zone `recurrence_rule` is evaluated in: set exactly when it is.
    pub recurrence_time_zone: Option<TimeZoneRule>,
    pub recurrence_raw: Option<String>,
    pub recurrence_status: String,
    pub exception_dates: Vec<String>,
    /// `exception_dates` as the series' local wall times.
    pub exception_dates_local: Vec<String>,
    pub occurrences: Vec<CalendarOccurrence>,
    pub exception_status: String,
    pub alarm_minutes_before: Option<u32>,
    pub alarm_status: String,
    /// Field name to `source:<property>` or `derived:<properties>`.
    pub field_sources: BTreeMap<String, String>,
}

/// Raw bytes of one named property, if the map knows it and the context
/// holds a resolved value with that type.
pub(crate) fn raw<'a>(
    context: &'a PropertyContext,
    names: &NameToIdMap,
    property: Named,
    type_code: u16,
) -> Option<&'a [u8]> {
    let key = NamedPropertyKey::lid(property.set, property.lid);
    let tag = names.local_tag(&key, type_code)?;
    let value = context.value(tag)?;
    (value.status != UNRESOLVED_REFERENCE_STATUS).then_some(value.raw.as_slice())
}

pub(crate) fn typed(
    context: &PropertyContext,
    names: &NameToIdMap,
    property: Named,
    type_code: u16,
    charset: Option<&str>,
) -> Option<TypedValue> {
    let raw = raw(context, names, property, type_code)?;
    decode_typed(u32::from(type_code), raw, charset).0
}

fn boolean(context: &PropertyContext, names: &NameToIdMap, property: Named) -> Option<bool> {
    match typed(context, names, property, PTYP_BOOLEAN, None)? {
        TypedValue::Boolean(value) => Some(value),
        _ => None,
    }
}

pub(crate) fn integer(
    context: &PropertyContext,
    names: &NameToIdMap,
    property: Named,
) -> Option<i32> {
    match typed(context, names, property, PTYP_INTEGER32, None)? {
        TypedValue::Integer32(value) => Some(value),
        _ => None,
    }
}

pub(crate) fn text(
    context: &PropertyContext,
    names: &NameToIdMap,
    property: Named,
    charset: Option<&str>,
) -> Option<String> {
    [PTYP_STRING, PTYP_STRING8]
        .into_iter()
        .find_map(
            |type_code| match typed(context, names, property, type_code, charset)? {
                TypedValue::String(value) => Some(value),
                _ => None,
            },
        )
}

/// A PtypTime value as UTC.
pub(crate) fn time(
    context: &PropertyContext,
    names: &NameToIdMap,
    property: Named,
) -> Option<NaiveDateTime> {
    match typed(context, names, property, PTYP_TIME, None)? {
        TypedValue::Time(value) => DateTime::parse_from_rfc3339(value.utc.as_deref()?)
            .ok()
            .map(|time| time.naive_utc()),
        _ => None,
    }
}

fn ical_utc(time: NaiveDateTime) -> String {
    time.format("%Y%m%dT%H%M%SZ").to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// `PidLidReminderDelta`'s "use the default" value, 15 minutes
/// ([MS-OXORMDR] 2.2.1.3).
const REMINDER_DELTA_DEFAULT: u32 = 0x5ae9_80e1;
/// The largest explicit delta [MS-OXORMDR] 2.2.1.3 allows.
const REMINDER_DELTA_MAX: u32 = 0x5ae9_80df;

/// A reminder delta in minutes, or none when it cannot be one.
fn reminder_minutes(delta: u32) -> Option<(u32, bool)> {
    if delta == REMINDER_DELTA_DEFAULT {
        Some((15, true))
    } else {
        (delta <= REMINDER_DELTA_MAX).then_some((delta, false))
    }
}

const RULE_EXCEPTIONS_MALFORMED: &str = "recurrence_rule_not_derived; reason=exceptions_malformed";
/// Noted on a series without a derived rule whose first occurrence was
/// deleted or moved: its start is then no occurrence, so no event is written
/// for it.
pub const FIRST_OCCURRENCE_DELETED: &str = "first_occurrence_deleted";
const EXCEPTIONS_NOT_CONVERTED: &str =
    "exceptions_not_converted; reason=recurrence_rule_not_derived";

/// The `PidLidGlobalObjectId` byte array id ([MS-OXOCAL] 2.2.1.27).
const GOID_ARRAY_ID: [u8; 16] = [
    0x04, 0x00, 0x00, 0x00, 0x82, 0x00, 0xe0, 0x00, 0x74, 0xc5, 0xb7, 0x10, 0x1a, 0x82, 0xe0, 0x08,
];

/// A clean global object id: the array id, no instance date, and a size
/// that accounts for every byte after the 40-byte header.
fn clean_goid_valid(bytes: &[u8]) -> bool {
    bytes.len() > 40
        && bytes[..16] == GOID_ARRAY_ID
        && bytes[16..20] == [0; 4]
        && bytes[28..36] == [0; 8]
        && u32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]) as usize
            == bytes.len() - 40
}

fn busy_status_name(value: i32) -> Option<&'static str> {
    Some(match value {
        0 => "free",
        1 => "tentative",
        2 => "busy",
        3 => "out_of_office",
        4 => "working_elsewhere",
        _ => return None,
    })
}

/// Whether a series' UTC end follows its start as its local offsets do: a
/// local end after the start can fall at or before it in UTC across a
/// daylight-saving change, and a rule would give every occurrence that
/// length.
fn series_end_after_start(
    start: NaiveDateTime,
    end: NaiveDateTime,
    start_offset: u32,
    end_offset: u32,
) -> bool {
    end > start || (end == start && end_offset <= start_offset)
}

/// Read and derive an appointment's calendar fields. Nothing is guessed: a
/// derived value needs every source it depends on.
pub fn appointment_fields(
    context: &PropertyContext,
    names: &NameToIdMap,
    charset: Option<&str>,
) -> AppointmentFields {
    let mut fields = AppointmentFields::default();
    let mut sources = BTreeMap::new();
    let mut source = |field: &str, origin: String| {
        sources.insert(field.to_string(), origin);
    };
    let from = |property: Named| format!("source:{}", property.name);

    let start = time(context, names, START_WHOLE);
    let end = time(context, names, END_WHOLE);
    if start.is_some() {
        source("dtstart", from(START_WHOLE));
    }
    if end.is_some() {
        source("dtend", from(END_WHOLE));
    }
    let all_day = boolean(context, names, SUB_TYPE);
    if all_day.is_some() {
        source("all_day", from(SUB_TYPE));
    }
    let location = text(context, names, LOCATION, charset);
    if location.is_some() {
        source("location", from(LOCATION));
    }
    let timezone = text(context, names, ZONE_NAME, charset);
    if timezone.is_some() {
        source("timezone", from(ZONE_NAME));
    }
    let busy_status = integer(context, names, BUSY_STATUS).and_then(busy_status_name);
    if busy_status.is_some() {
        source("busy_status", from(BUSY_STATUS));
    }
    let goid = raw(context, names, GLOBAL_OBJECT_ID, PTYP_BINARY)
        .filter(|bytes| !bytes.is_empty())
        .map(hex);
    if goid.is_some() {
        source("global_object_id", from(GLOBAL_OBJECT_ID));
    }
    let clean_goid_bytes =
        raw(context, names, CLEAN_GLOBAL_OBJECT_ID, PTYP_BINARY).filter(|bytes| !bytes.is_empty());
    let clean_goid = clean_goid_bytes.map(hex);
    if clean_goid.is_some() {
        source("clean_global_object_id", from(CLEAN_GLOBAL_OBJECT_ID));
    }
    fields.series_uid = clean_goid_bytes
        .filter(|bytes| clean_goid_valid(bytes))
        .map(hex);

    // The series' delta also applies to an occurrence that sets its own
    // reminder without its own delta.
    let stored_delta = integer(context, names, REMINDER_DELTA);
    let series_delta = stored_delta.and_then(|delta| reminder_minutes(delta as u32));
    let series_reminder_set = boolean(context, names, REMINDER_SET);
    let (alarm_minutes_before, alarm_status) = match series_reminder_set {
        None if !names.is_loaded() => (
            None,
            "alarm_unavailable; reason=name_to_id_map_unavailable".to_string(),
        ),
        None => (None, "alarm_unavailable".to_string()),
        Some(false) => (None, "alarm_not_set".to_string()),
        Some(true) => match series_delta {
            Some((minutes, default)) => {
                source(
                    "alarm_minutes_before",
                    format!(
                        "derived:{}+{}{}",
                        REMINDER_SET.name,
                        REMINDER_DELTA.name,
                        if default { "+default_sentinel" } else { "" }
                    ),
                );
                let status = if default {
                    "alarm_decoded; delta=default"
                } else {
                    "alarm_decoded"
                };
                (Some(minutes), status.to_string())
            }
            None if stored_delta.is_some() => (None, "alarm_set_delta_malformed".to_string()),
            None => (None, "alarm_set_delta_unavailable".to_string()),
        },
    };

    // Occurrences fall back to these, so they are set first.
    fields.all_day = all_day;
    fields.busy_status = busy_status.map(str::to_string);
    fields.alarm_minutes_before = alarm_minutes_before;

    let zone_bytes = raw(context, names, ZONE, PTYP_BINARY);
    let zone_parsed = zone_bytes.map(parse_time_zone_struct);
    let zone: Option<TimeZoneRule> = zone_parsed.and_then(Result::ok);
    let recur_bytes = raw(context, names, RECUR, PTYP_BINARY);
    let recurring = boolean(context, names, RECURRING);
    fields.recurrence_raw = recur_bytes.map(hex);
    if fields.recurrence_raw.is_some() {
        source("recurrence_raw", from(RECUR));
    }
    let (recurrence_status, exception_status) = match (recur_bytes, recurring) {
        // Without the PST's own map no named property is readable, which
        // says nothing about whether the item recurs.
        _ if !names.is_loaded() => (
            "recurrence_unavailable; reason=name_to_id_map_unavailable".to_string(),
            "exceptions_unavailable".to_string(),
        ),
        // The flag and the pattern disagree: keep the raw pattern only.
        (Some(_), Some(false)) => (
            "recurrence_unavailable; reason=pattern_without_recurring_flag".to_string(),
            "exceptions_unavailable".to_string(),
        ),
        (None, Some(true)) => (
            "recurrence_unavailable; reason=recurring_without_pattern".to_string(),
            "exceptions_unavailable".to_string(),
        ),
        (None, _) => ("not_recurring".to_string(), "not_applicable".to_string()),
        (Some(bytes), _) => match parse_appointment_recurrence(bytes) {
            Err(reason) => (
                format!("recurrence_malformed; reason={reason}"),
                "exceptions_unavailable".to_string(),
            ),
            Ok(recurrence) => {
                let zone_note = match zone_parsed {
                    Some(Err(TIME_ZONE_END_OF_DAY)) => "; time_zone=end_of_day_transition",
                    Some(Err(_)) => "; time_zone=malformed",
                    None => "; time_zone=unavailable",
                    Some(Ok(_)) => "",
                };
                // The rule expands from the series start in local time, so
                // that start must be the appointment's own start.
                let derived = rrule(&recurrence, zone.as_ref()).and_then(|rule| {
                    let zone = zone.expect("a rule needs its zone");
                    let series_time = |offset: u32| {
                        recurrence
                            .pattern
                            .start_date
                            .checked_add(offset)
                            .and_then(local_from_minutes)
                            .and_then(|local| zone.to_utc(local))
                    };
                    match (start, series_time(recurrence.start_time_offset)) {
                        (None, _) => Err("series_start_unavailable"),
                        (Some(start), Some(series)) if start == series => Ok(()),
                        _ => Err("series_start_mismatch"),
                    }?;
                    // So must its end be the appointment's own end.
                    let end = match (end, series_time(recurrence.end_time_offset)) {
                        (None, _) => Err("series_end_unavailable"),
                        (Some(end), Some(series)) if end == series => Ok(end),
                        _ => Err("series_end_mismatch"),
                    }?;
                    // A local end after the start can fall at or before it in
                    // UTC across a daylight-saving change, and the rule would
                    // give every occurrence that length.
                    let start = start.expect("matched above");
                    if !series_end_after_start(
                        start,
                        end,
                        recurrence.start_time_offset,
                        recurrence.end_time_offset,
                    ) {
                        return Err("series_end_not_after_start");
                    }
                    Ok((rule, zone))
                });
                // A series without a rule whose first occurrence is gone has
                // no event at its start, unless that start is not the
                // series' own.
                let first_deleted = |reason: &str| {
                    if reason != "series_start_mismatch"
                        && recurrence
                            .pattern
                            .deleted_instance_dates
                            .contains(&recurrence.pattern.start_date)
                    {
                        format!("; {FIRST_OCCURRENCE_DELETED}")
                    } else {
                        String::new()
                    }
                };
                match derived {
                    Ok((rule, zone)) => {
                        let exception_status = instances(
                            &recurrence,
                            &zone,
                            (series_reminder_set, series_delta),
                            &mut fields,
                            &mut source,
                        );
                        // A series whose exceptions cannot be placed is not
                        // written at all, rather than without them.
                        if exception_status.starts_with("exceptions_malformed") {
                            (
                                format!("{RULE_EXCEPTIONS_MALFORMED}{}", first_deleted("")),
                                exception_status,
                            )
                        } else {
                            let local = |offset: u32| {
                                recurrence
                                    .pattern
                                    .start_date
                                    .checked_add(offset)
                                    .and_then(local_from_minutes)
                                    .map(|time| time.format("%Y%m%dT%H%M%S").to_string())
                            };
                            fields.dtstart_local = local(recurrence.start_time_offset);
                            fields.dtend_local = local(recurrence.end_time_offset);
                            fields.recurrence_rule = Some(rule);
                            fields.recurrence_time_zone = Some(zone);
                            let origin = [RECUR.name, ZONE.name, START_WHOLE.name].join("+");
                            source("recurrence_rule", format!("derived:{origin}"));
                            source("recurrence_time_zone", from(ZONE));
                            ("recurrence_decoded".to_string(), exception_status)
                        }
                    }
                    Err(reason) => (
                        format!(
                            "recurrence_rule_not_derived; reason={reason}{zone_note}{}",
                            first_deleted(reason)
                        ),
                        format!(
                            "{EXCEPTIONS_NOT_CONVERTED}; deleted={}; modified={}",
                            recurrence.pattern.deleted_instance_dates.len(),
                            recurrence.exceptions.len()
                        ),
                    ),
                }
            }
        },
    };

    fields.dtstart = start.map(ical_utc);
    fields.dtend = end.map(ical_utc);
    fields.location = location;
    fields.timezone = timezone;
    fields.global_object_id = goid;
    fields.clean_global_object_id = clean_goid;
    fields.recurrence_status = recurrence_status;
    fields.exception_status = exception_status;
    fields.alarm_status = alarm_status;
    fields.field_sources = sources;
    fields
}

/// Cancelled dates and moved occurrences of a series whose rule was derived,
/// in UTC. Recurrence dates are local times in `zone`.
fn instances(
    recurrence: &AppointmentRecurrence,
    zone: &TimeZoneRule,
    (series_reminder_set, series_delta): (Option<bool>, Option<(u32, bool)>),
    fields: &mut AppointmentFields,
    source: &mut dyn FnMut(&str, String),
) -> String {
    let modified = recurrence.exceptions.len();
    if recurrence.pattern.deleted_instance_dates.is_empty() && modified == 0 {
        return "no_exceptions".to_string();
    }
    // Every deleted date, moved or not, is an occurrence the rule generates.
    if !deleted_dates_on_pattern(recurrence) {
        return "exceptions_malformed; reason=deleted_date_off_pattern".to_string();
    }
    let instant = |minutes: u32| zone.to_utc(local_from_minutes(minutes)?);
    let utc = |minutes: u32| -> Option<String> { Some(ical_utc(instant(minutes)?)) };
    let local = |minutes: u32| -> Option<String> {
        Some(
            local_from_minutes(minutes)?
                .format("%Y%m%dT%H%M%S")
                .to_string(),
        )
    };
    let mut exception_dates = Vec::new();
    let mut exception_dates_local = Vec::new();
    for date in cancelled_instance_dates(recurrence) {
        let start = date.checked_add(recurrence.start_time_offset);
        let (Some(utc_start), Some(local_start)) = (start.and_then(utc), start.and_then(local))
        else {
            return "exceptions_malformed; reason=instance_date".to_string();
        };
        exception_dates.push(utc_start);
        exception_dates_local.push(local_start);
    }
    let mut occurrences = Vec::new();
    for exception in &recurrence.exceptions {
        // The parser checked that this is the series' start time on a
        // deleted original date.
        let original = utc(exception.original_start);
        let (Some(original_start), Some(start), Some(end)) =
            (original, instant(exception.start), instant(exception.end))
        else {
            return "exceptions_malformed; reason=exception_time".to_string();
        };
        // A local end at or after the start can still fall before it in
        // UTC across a daylight-saving change.
        if end < start {
            return "exceptions_malformed; reason=exception_end_before_start".to_string();
        }
        let (start, end) = (ical_utc(start), ical_utc(end));
        let busy_status = match exception.busy_status {
            Some(value) => match i32::try_from(value).ok().and_then(busy_status_name) {
                Some(name) => Some(name.to_string()),
                None => return "exceptions_malformed; reason=exception_busy_status".to_string(),
            },
            None => fields.busy_status.clone(),
        };
        // An occurrence's reminder is the series' unless it sets its own.
        let delta = match exception.reminder_delta {
            Some(delta) => match reminder_minutes(delta) {
                Some((minutes, _)) => Some(minutes),
                None => return "exceptions_malformed; reason=exception_reminder_delta".to_string(),
            },
            None => series_delta.map(|(minutes, _)| minutes),
        };
        let alarm_minutes_before = match exception.reminder_set {
            Some(false) => None,
            Some(true) => delta,
            // Its own delta under the series' reminder, even when the
            // series' delta could not be read.
            None if exception.reminder_delta.is_some() && series_reminder_set == Some(true) => {
                delta
            }
            None => fields.alarm_minutes_before,
        };
        occurrences.push(CalendarOccurrence {
            original_start,
            original_start_local: local(exception.original_start),
            start,
            end,
            summary: exception.subject.clone(),
            location: exception.location.clone(),
            busy_status,
            all_day: exception.all_day.or(fields.all_day),
            alarm_minutes_before,
        });
    }
    let origin = format!("derived:{}+{}", RECUR.name, ZONE.name);
    if !exception_dates.is_empty() {
        source("exception_dates", origin.clone());
    }
    if !occurrences.is_empty() {
        source("occurrences", origin);
    }
    let cancelled = exception_dates.len();
    fields.exception_dates = exception_dates;
    fields.exception_dates_local = exception_dates_local;
    fields.occurrences = occurrences;
    format!("exceptions_decoded; cancelled={cancelled}; modified={modified}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pst::named_properties::tests::{entry, guid_bytes};
    use crate::pst::property_context::PropertyValue;
    use crate::pst::recurrence::tests::{hex, FIXTURE_RECUR, FIXTURE_ZONE};

    /// A map with the appointment, common and meeting sets as stream GUIDs
    /// 3, 4 and 5, assigning each LID local ID 0x8000 + its position.
    fn map() -> (NameToIdMap, Vec<(Named, u16)>) {
        let named = [
            START_WHOLE,
            END_WHOLE,
            SUB_TYPE,
            LOCATION,
            BUSY_STATUS,
            RECURRING,
            RECUR,
            ZONE,
            ZONE_NAME,
            REMINDER_SET,
            REMINDER_DELTA,
            GLOBAL_OBJECT_ID,
            CLEAN_GLOBAL_OBJECT_ID,
        ];
        let sets = [PSETID_APPOINTMENT, PSETID_COMMON, PSETID_MEETING];
        let guids: Vec<u8> = sets.iter().flat_map(|set| guid_bytes(set)).collect();
        let mut entries = Vec::new();
        let mut ids = Vec::new();
        for (index, property) in named.iter().enumerate() {
            let set = sets.iter().position(|set| *set == property.set).unwrap() as u16;
            entries.extend(entry(property.lid, false, set + 3, index as u16));
            ids.push((*property, 0x8000 + index as u16));
        }
        (NameToIdMap::from_streams(&guids, &entries, &[]), ids)
    }

    fn context(values: &[(Named, u16, Vec<u8>)]) -> (PropertyContext, NameToIdMap) {
        let (names, ids) = map();
        let mut context = PropertyContext::default();
        for (property, type_code, raw) in values {
            let id = ids.iter().find(|(p, _)| p.name == property.name).unwrap().1;
            let tag = (u32::from(id) << 16) | u32::from(*type_code);
            context.values.insert(
                tag,
                PropertyValue {
                    tag,
                    name: String::new(),
                    raw: raw.clone(),
                    decoded: None,
                    status: "selected".to_string(),
                },
            );
        }
        (context, names)
    }

    /// FILETIME for 2016-08-02T15:00:00Z.
    fn filetime(unix: i64) -> Vec<u8> {
        ((unix + 11_644_473_600) as u64 * 10_000_000)
            .to_le_bytes()
            .to_vec()
    }

    fn series(recur: Vec<u8>, zone: Option<Vec<u8>>) -> AppointmentFields {
        series_with(recur, zone, |_| {})
    }

    fn series_with(
        recur: Vec<u8>,
        zone: Option<Vec<u8>>,
        edit: impl FnOnce(&mut Vec<(Named, u16, Vec<u8>)>),
    ) -> AppointmentFields {
        let mut values = vec![
            (START_WHOLE, PTYP_TIME, filetime(1_470_150_000)),
            (END_WHOLE, PTYP_TIME, filetime(1_470_151_800)),
            (SUB_TYPE, PTYP_BOOLEAN, vec![0, 0, 0, 0]),
            (BUSY_STATUS, PTYP_INTEGER32, 2i32.to_le_bytes().to_vec()),
            (RECURRING, PTYP_BOOLEAN, vec![1, 0, 0, 0]),
            (RECUR, PTYP_BINARY, recur),
            (REMINDER_SET, PTYP_BOOLEAN, vec![1, 0, 0, 0]),
            (REMINDER_DELTA, PTYP_INTEGER32, 15i32.to_le_bytes().to_vec()),
            (CLEAN_GLOBAL_OBJECT_ID, PTYP_BINARY, vec![0x04, 0x00, 0xab]),
        ];
        if let Some(zone) = zone {
            values.push((ZONE, PTYP_BINARY, zone));
        }
        edit(&mut values);
        let (context, names) = context(&values);
        appointment_fields(&context, &names, None)
    }

    #[test]
    fn a_recurring_series_is_read_from_source_and_derived_in_utc() {
        let fields = series(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)));
        assert_eq!(fields.dtstart.as_deref(), Some("20160802T150000Z"));
        assert_eq!(fields.dtend.as_deref(), Some("20160802T153000Z"));
        assert_eq!(
            (
                fields.dtstart_local.as_deref(),
                fields.dtend_local.as_deref()
            ),
            (Some("20160802T080000"), Some("20160802T083000"))
        );
        assert_eq!(fields.all_day, Some(false));
        assert_eq!(fields.busy_status.as_deref(), Some("busy"));
        assert_eq!(fields.clean_global_object_id.as_deref(), Some("0400AB"));
        assert_eq!(
            fields.recurrence_rule.as_deref(),
            Some("FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU")
        );
        assert_eq!(fields.recurrence_status, "recurrence_decoded");
        // Three dates were deleted; two of them were moved, not cancelled.
        assert_eq!(fields.exception_dates, ["20160809T150000Z"]);
        assert_eq!(
            fields
                .occurrences
                .iter()
                .map(|o| (o.original_start.as_str(), o.start.as_str()))
                .collect::<Vec<_>>(),
            [
                ("20160823T150000Z", "20160823T160000Z"),
                ("20160830T150000Z", "20160830T170000Z")
            ]
        );
        assert_eq!(
            fields.exception_status,
            "exceptions_decoded; cancelled=1; modified=2"
        );
        assert_eq!(
            (fields.alarm_minutes_before, fields.alarm_status.as_str()),
            (Some(15), "alarm_decoded")
        );
        assert_eq!(
            fields.field_sources["dtstart"],
            "source:PidLidAppointmentStartWhole"
        );
        assert_eq!(
            fields.field_sources["recurrence_rule"],
            "derived:PidLidAppointmentRecur+PidLidTimeZoneStruct+PidLidAppointmentStartWhole"
        );
        assert_eq!(
            fields.field_sources["alarm_minutes_before"],
            "derived:PidLidReminderSet+PidLidReminderDelta"
        );
        assert_eq!(
            fields.recurrence_time_zone,
            Some(parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap())
        );
    }

    #[test]
    fn a_rule_needs_a_series_start_that_is_the_appointments_own_start() {
        let mut values = vec![
            (START_WHOLE, PTYP_TIME, filetime(1_470_150_000 + 3600)),
            (RECUR, PTYP_BINARY, hex(FIXTURE_RECUR)),
            (ZONE, PTYP_BINARY, hex(FIXTURE_ZONE)),
        ];
        let (moved, names) = context(&values);
        let fields = appointment_fields(&moved, &names, None);
        assert_eq!(
            fields.recurrence_status,
            "recurrence_rule_not_derived; reason=series_start_mismatch"
        );
        assert_eq!(
            (fields.recurrence_rule, fields.recurrence_time_zone),
            (None, None)
        );
        // No partial series: exceptions stay counted, not converted.
        assert!(fields.exception_dates.is_empty() && fields.occurrences.is_empty());
        assert_eq!(
            fields.exception_status,
            "exceptions_not_converted; reason=recurrence_rule_not_derived; deleted=3; modified=2"
        );
        values.remove(0);
        let (startless, names) = context(&values);
        assert_eq!(
            appointment_fields(&startless, &names, None).recurrence_status,
            "recurrence_rule_not_derived; reason=series_start_unavailable"
        );
    }

    #[test]
    fn a_local_time_pattern_needs_its_time_zone() {
        let fields = series(hex(FIXTURE_RECUR), None);
        // The pattern is local time: without its zone there is no rule.
        assert_eq!(fields.recurrence_rule, None);
        assert!(!fields.field_sources.contains_key("recurrence_rule"));
        assert_eq!(
            fields.recurrence_status,
            "recurrence_rule_not_derived; reason=rule_needs_time_zone; time_zone=unavailable"
        );
        assert!(fields.exception_dates.is_empty() && fields.occurrences.is_empty());
        assert_eq!(
            fields.exception_status,
            "exceptions_not_converted; reason=recurrence_rule_not_derived; deleted=3; modified=2"
        );
        let malformed_zone = series(hex(FIXTURE_RECUR), Some(vec![0; 47]));
        assert_eq!(
            malformed_zone.recurrence_status,
            "recurrence_rule_not_derived; reason=rule_needs_time_zone; time_zone=malformed"
        );
        let mut end_of_day = hex(FIXTURE_ZONE);
        end_of_day[22..30].copy_from_slice(&[23, 0, 59, 0, 59, 0, 0xe7, 0x03]);
        assert_eq!(
            series(hex(FIXTURE_RECUR), Some(end_of_day)).recurrence_status,
            "recurrence_rule_not_derived; reason=rule_needs_time_zone; time_zone=end_of_day_transition"
        );
    }

    #[test]
    fn a_malformed_pattern_is_kept_raw_and_the_item_keeps_its_times() {
        let mut blob = hex(FIXTURE_RECUR);
        blob.push(0);
        let fields = series(blob.clone(), Some(hex(FIXTURE_ZONE)));
        assert_eq!(
            fields.recurrence_status,
            "recurrence_malformed; reason=trailing_bytes"
        );
        assert_eq!(fields.recurrence_rule, None);
        assert_eq!(fields.recurrence_raw, Some(hex_upper(&blob)));
        assert_eq!(fields.exception_status, "exceptions_unavailable");
        assert_eq!(fields.dtstart.as_deref(), Some("20160802T150000Z"));
    }

    #[test]
    fn a_pattern_without_the_recurring_flag_is_kept_raw_only() {
        let (context, names) = context(&[
            (START_WHOLE, PTYP_TIME, filetime(1_470_150_000)),
            (RECURRING, PTYP_BOOLEAN, vec![0, 0, 0, 0]),
            (RECUR, PTYP_BINARY, hex(FIXTURE_RECUR)),
            (ZONE, PTYP_BINARY, hex(FIXTURE_ZONE)),
            (CLEAN_GLOBAL_OBJECT_ID, PTYP_BINARY, Vec::new()),
        ]);
        let fields = appointment_fields(&context, &names, None);
        assert_eq!(
            fields.recurrence_status,
            "recurrence_unavailable; reason=pattern_without_recurring_flag"
        );
        assert_eq!(fields.recurrence_rule, None);
        assert!(fields.recurrence_raw.is_some());
        // An empty series identity is no identity.
        assert_eq!(fields.clean_global_object_id, None);
    }

    #[test]
    fn nothing_is_read_without_the_psts_own_map() {
        let (context, _) = context(&[(START_WHOLE, PTYP_TIME, filetime(1_470_150_000))]);
        let fields = appointment_fields(&context, &NameToIdMap::absent(), None);
        assert_eq!(fields.dtstart, None);
        assert_eq!(
            fields.recurrence_status,
            "recurrence_unavailable; reason=name_to_id_map_unavailable"
        );
        assert_eq!(fields.exception_status, "exceptions_unavailable");
        assert_eq!(
            fields.alarm_status,
            "alarm_unavailable; reason=name_to_id_map_unavailable"
        );
        assert!(fields.field_sources.is_empty());
    }

    fn set(values: &mut [(Named, u16, Vec<u8>)], property: Named, value: Vec<u8>) {
        values
            .iter_mut()
            .find(|(named, _, _)| named.lid == property.lid && named.set == property.set)
            .unwrap()
            .2 = value;
    }

    #[test]
    fn the_default_reminder_delta_is_fifteen_minutes() {
        let fields = series_with(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)), |values| {
            set(
                values,
                REMINDER_DELTA,
                0x5ae9_80e1u32.to_le_bytes().to_vec(),
            )
        });
        assert_eq!(
            (fields.alarm_minutes_before, fields.alarm_status.as_str()),
            (Some(15), "alarm_decoded; delta=default")
        );
        assert_eq!(
            fields.field_sources["alarm_minutes_before"],
            "derived:PidLidReminderSet+PidLidReminderDelta+default_sentinel"
        );
    }

    #[test]
    fn a_series_delta_out_of_range_is_malformed() {
        let fields = series_with(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)), |values| {
            set(
                values,
                REMINDER_DELTA,
                0x8000_0000u32.to_le_bytes().to_vec(),
            )
        });
        assert_eq!(
            (fields.alarm_minutes_before, fields.alarm_status.as_str()),
            (None, "alarm_set_delta_malformed")
        );
    }

    #[test]
    fn a_rule_needs_a_series_end_that_is_the_appointments_own_end() {
        let fields = series_with(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)), |values| {
            set(values, END_WHOLE, filetime(1_470_153_600))
        });
        assert_eq!(
            fields.recurrence_status,
            "recurrence_rule_not_derived; reason=series_end_mismatch"
        );
        assert_eq!(fields.recurrence_rule, None);
    }

    #[test]
    fn only_a_well_formed_clean_global_object_id_is_a_series_uid() {
        // The fixture's three bytes are not one.
        let fields = series(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)));
        assert_eq!(fields.series_uid, None);
        let mut goid = GOID_ARRAY_ID.to_vec();
        goid.extend([0; 20]);
        goid.extend(3u32.to_le_bytes());
        goid.extend([1, 2, 3]);
        assert!(clean_goid_valid(&goid));
        let fields = series_with(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)), |values| {
            set(values, CLEAN_GLOBAL_OBJECT_ID, goid.clone())
        });
        assert_eq!(fields.series_uid, Some(hex_upper(&goid)));
        // An instance date, a wrong size, another array id or a set reserved
        // byte is not.
        for (at, value) in [(16, 0x07), (36, 4), (0, 0x05), (30, 1)] {
            let mut bad = goid.clone();
            bad[at] = value;
            assert!(!clean_goid_valid(&bad), "byte {at}");
        }
    }

    #[test]
    fn occurrences_take_the_series_values_they_do_not_override() {
        let fields = series(hex(FIXTURE_RECUR), Some(hex(FIXTURE_ZONE)));
        let moved = &fields.occurrences[0];
        assert_eq!(
            (
                moved.busy_status.as_deref(),
                moved.all_day,
                moved.alarm_minutes_before,
                moved.original_start_local.as_deref()
            ),
            (Some("busy"), Some(false), Some(15), Some("20160823T080000"))
        );
        assert_eq!(fields.exception_dates_local, ["20160809T080000"]);

        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        let place_with = |edit: &dyn Fn(&mut AppointmentRecurrence),
                          series_alarm: Option<u32>,
                          series_set: Option<bool>,
                          series_delta: Option<(u32, bool)>| {
            let mut recurrence = parse_appointment_recurrence(&hex(FIXTURE_RECUR)).unwrap();
            edit(&mut recurrence);
            let mut fields = AppointmentFields {
                busy_status: Some("busy".to_string()),
                all_day: Some(false),
                alarm_minutes_before: series_alarm,
                ..AppointmentFields::default()
            };
            let status = instances(
                &recurrence,
                &zone,
                (series_set, series_delta),
                &mut fields,
                &mut |_, _| {},
            );
            (status, fields.occurrences)
        };
        let place = |edit: &dyn Fn(&mut AppointmentRecurrence), series_alarm: Option<u32>| {
            place_with(
                edit,
                series_alarm,
                Some(series_alarm.is_some()),
                Some((20, false)),
            )
        };
        let (_, occurrences) = place(
            &|recurrence| {
                let first = &mut recurrence.exceptions[0];
                first.busy_status = Some(3);
                first.all_day = Some(true);
                first.reminder_set = Some(false);
                recurrence.exceptions[1].reminder_delta = Some(30);
            },
            Some(20),
        );
        assert_eq!(
            occurrences
                .iter()
                .map(|o| (o.busy_status.as_deref(), o.all_day, o.alarm_minutes_before))
                .collect::<Vec<_>>(),
            [
                (Some("out_of_office"), Some(true), None),
                (Some("busy"), Some(false), Some(30))
            ]
        );
        // An occurrence may set a reminder the series does not have, with
        // the series' delta or the default one.
        let (_, occurrences) = place(
            &|recurrence| {
                recurrence.exceptions[0].reminder_set = Some(true);
                recurrence.exceptions[1].reminder_set = Some(true);
                recurrence.exceptions[1].reminder_delta = Some(0x5ae9_80e1);
            },
            None,
        );
        assert_eq!(
            occurrences
                .iter()
                .map(|o| o.alarm_minutes_before)
                .collect::<Vec<_>>(),
            [Some(20), Some(15)]
        );
        let (status, _) = place(
            &|recurrence| recurrence.exceptions[0].busy_status = Some(9),
            None,
        );
        assert_eq!(status, "exceptions_malformed; reason=exception_busy_status");
        // A delta past [MS-OXORMDR]'s range is not a reminder.
        for delta in [0x8000_0000, 0x5ae9_80e0] {
            let (status, _) = place(
                &|recurrence| recurrence.exceptions[0].reminder_delta = Some(delta),
                None,
            );
            assert_eq!(
                status,
                "exceptions_malformed; reason=exception_reminder_delta"
            );
        }
        // An occurrence's own delta applies under a series reminder whose
        // delta could not be read.
        let (_, occurrences) = place_with(
            &|recurrence| recurrence.exceptions[0].reminder_delta = Some(30),
            None,
            Some(true),
            None,
        );
        assert_eq!(
            occurrences
                .iter()
                .map(|o| o.alarm_minutes_before)
                .collect::<Vec<_>>(),
            [Some(30), None]
        );
    }

    /// The fixture's recurrence with one hex run replaced.
    fn recur_with(from: &str, to: &str) -> Vec<u8> {
        assert_eq!(FIXTURE_RECUR.matches(from).count(), 1, "{from}");
        hex(&FIXTURE_RECUR.replacen(from, to, 1))
    }

    #[test]
    fn a_deleted_date_the_rule_does_not_generate_is_malformed() {
        // The cancelled Tuesday becomes a Wednesday.
        let fields = series(recur_with("805c070d", "2062070d"), Some(hex(FIXTURE_ZONE)));
        assert_eq!(
            fields.exception_status,
            "exceptions_malformed; reason=deleted_date_off_pattern"
        );
        assert_eq!(fields.recurrence_status, RULE_EXCEPTIONS_MALFORMED);
        assert!(fields.recurrence_rule.is_none() && fields.occurrences.is_empty());
    }

    #[test]
    fn a_deleted_date_after_the_last_occurrence_is_malformed() {
        // Two occurrences end the series on 9 August; 23 and 30 August were
        // moved from dates it never reaches.
        let fields = series(
            recur_with("232000000a000000", "2220000002000000"),
            Some(hex(FIXTURE_ZONE)),
        );
        assert!(
            fields.recurrence_rule.is_none(),
            "{}",
            fields.recurrence_status
        );
        assert!(fields.occurrences.is_empty());
    }

    #[test]
    fn a_series_without_a_rule_notes_a_deleted_first_occurrence() {
        let fields = series(recur_with("805c070d", "2035070d"), None);
        assert!(
            fields
                .recurrence_status
                .starts_with("recurrence_rule_not_derived;"),
            "{}",
            fields.recurrence_status
        );
        assert!(fields
            .recurrence_status
            .ends_with(&format!("; {FIRST_OCCURRENCE_DELETED}")));
        // With the first occurrence kept, nothing is noted.
        let kept = series(hex(FIXTURE_RECUR), None);
        assert!(!kept.recurrence_status.contains(FIRST_OCCURRENCE_DELETED));
        // Nor does a rule lost to malformed exceptions hide it: here the
        // first occurrence is deleted and the series ends after two, before
        // its moved occurrences.
        let recur = FIXTURE_RECUR.replacen("805c070d", "2035070d", 1).replacen(
            "232000000a000000",
            "2220000002000000",
            1,
        );
        let malformed = series(hex(&recur), Some(hex(FIXTURE_ZONE)));
        assert_eq!(
            malformed.recurrence_status,
            format!("{RULE_EXCEPTIONS_MALFORMED}; {FIRST_OCCURRENCE_DELETED}")
        );
        // An appointment that does not start at the series' start keeps its
        // event.
        let elsewhere = series_with(
            recur_with("805c070d", "2035070d"),
            Some(hex(FIXTURE_ZONE)),
            |values| set(values, START_WHOLE, filetime(1_470_150_000 + 86_400)),
        );
        assert_eq!(
            elsewhere.recurrence_status,
            "recurrence_rule_not_derived; reason=series_start_mismatch"
        );
    }

    #[test]
    fn a_series_ending_at_its_start_in_utc_gets_no_rule() {
        // The fixture's 08:00 to 08:30 series in a zone whose clocks skip
        // 30 minutes at 07:45 on the first Tuesday of August: 08:00 is in
        // the gap, so standard time, and 08:30 daylight time, both 16:00 UTC.
        let zone = "e001000000000000e2ffffff000000000b000000010002000000000000000000\
                    000008000200010007002d0000000000";
        let utc = filetime(1_470_153_600);
        let fields = series_with(hex(FIXTURE_RECUR), Some(hex(zone)), |values| {
            set(values, START_WHOLE, utc.clone());
            set(values, END_WHOLE, utc.clone());
        });
        assert_eq!(
            fields.recurrence_status,
            "recurrence_rule_not_derived; reason=series_end_not_after_start"
        );
        assert!(fields.recurrence_rule.is_none());
    }

    #[test]
    fn a_series_must_end_after_it_starts_in_utc() {
        let at = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        let ordered = |start: &str, end: &str, offsets: (u32, u32)| {
            series_end_after_start(at(start), at(end), offsets.0, offsets.1)
        };
        assert!(ordered("2017-03-12 10:00", "2017-03-12 10:30", (0, 30)));
        // An instant event is fine.
        assert!(ordered("2017-03-12 10:00", "2017-03-12 10:00", (60, 60)));
        // 02:30 to 03:00 Pacific on the day clocks skip from 02:00 to 03:00
        // is 10:30 to 10:00 UTC; 02:00 to 03:00 is no time at all.
        assert!(!ordered("2017-03-12 10:30", "2017-03-12 10:00", (150, 180)));
        assert!(!ordered("2017-03-12 10:00", "2017-03-12 10:00", (120, 180)));
    }

    #[test]
    fn an_exception_ending_before_it_starts_in_utc_is_malformed() {
        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        let minutes = |text: &str| {
            let at = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
            let epoch =
                NaiveDateTime::parse_from_str("1601-01-01 00:00", "%Y-%m-%d %H:%M").unwrap();
            u32::try_from((at - epoch).num_minutes()).unwrap()
        };
        let mut recurrence = parse_appointment_recurrence(&hex(FIXTURE_RECUR)).unwrap();
        // 02:30 is in the gap clocks skip on 12 March 2017, so it reads as
        // standard time, 10:30 UTC; 03:00 is daylight time, 10:00 UTC.
        recurrence.exceptions[0].start = minutes("2017-03-12 02:30");
        recurrence.exceptions[0].end = minutes("2017-03-12 03:00");
        let mut fields = AppointmentFields::default();
        let status = instances(
            &recurrence,
            &zone,
            (Some(true), Some((15, false))),
            &mut fields,
            &mut |_, _| {},
        );
        assert_eq!(
            status,
            "exceptions_malformed; reason=exception_end_before_start"
        );
    }

    fn hex_upper(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }
}
