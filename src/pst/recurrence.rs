//! Appointment recurrence blobs ([MS-OXOCAL] 2.2.1.44) and the time-zone
//! rule in `PidLidTimeZoneStruct` ([MS-OXOCAL] 2.2.1.39).
//!
//! Recurrence dates are minutes since 1601-01-01 in the appointment's local
//! time. They are kept as source values; UTC instants and an RFC 5545 RRULE
//! are derived from them and the time-zone rule, never from guesses.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Weekday};

const RECUR_READER_VERSION: u16 = 0x3004;
const RECUR_WRITER_VERSION: u16 = 0x3004;
const APPT_READER_VERSION: u32 = 0x3006;
/// Writer versions from this one on store a ChangeHighlight per exception.
const APPT_WRITER_CHANGE_HIGHLIGHT: u32 = 0x3009;
/// Bounds that no Outlook-written blob reaches; larger counts are malformed.
const MAX_INSTANCES: usize = 0x10000;
const MAX_TEXT_BYTES: usize = 0x10000;

const ARO_SUBJECT: u16 = 0x0001;
const ARO_MEETINGTYPE: u16 = 0x0002;
const ARO_REMINDERDELTA: u16 = 0x0004;
const ARO_REMINDER: u16 = 0x0008;
const ARO_LOCATION: u16 = 0x0010;
const ARO_BUSYSTATUS: u16 = 0x0020;
const ARO_ATTACHMENT: u16 = 0x0040;
const ARO_SUBTYPE: u16 = 0x0080;
const ARO_APPTCOLOR: u16 = 0x0100;
/// `ARO_EXCEPTIONAL_BODY`, the highest flag [MS-OXOCAL] 2.2.1.44.2 defines.
const ARO_KNOWN: u16 = 0x03ff;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Frequency {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// `PatternType` and its type-specific fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pattern {
    Day,
    Week {
        days: u32,
    },
    Month {
        day: u32,
    },
    MonthEnd {
        day: u32,
    },
    MonthNth {
        days: u32,
        nth: u32,
    },
    /// A Hijri pattern (0x000A to 0x000C); kept, never turned into a rule.
    Hijri {
        pattern_type: u16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RecurrenceEnd {
    /// Ends on the local date in `end_date`.
    AfterDate,
    AfterOccurrences(u32),
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RecurrencePattern {
    pub frequency: Frequency,
    pub pattern: Pattern,
    pub calendar_type: u16,
    pub first_date_time: u32,
    pub period: u32,
    pub sliding: bool,
    pub end: RecurrenceEnd,
    pub occurrence_count: u32,
    pub first_day_of_week: u32,
    /// Original local dates of every removed or modified occurrence.
    pub deleted_instance_dates: Vec<u32>,
    /// Local dates of every modified occurrence, as moved.
    pub modified_instance_dates: Vec<u32>,
    pub start_date: u32,
    pub end_date: u32,
}

/// One modified occurrence ([MS-OXOCAL] 2.2.1.44.2 and 2.2.1.44.3). Only
/// fields whose override flag is set are present.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ExceptionInfo {
    pub start: u32,
    pub end: u32,
    pub original_start: u32,
    pub override_flags: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_type: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminder_delta: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminder_set: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy_status: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_attachment: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_day: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AppointmentRecurrence {
    pub pattern: RecurrencePattern,
    pub writer_version: u32,
    /// Minutes after local midnight.
    pub start_time_offset: u32,
    pub end_time_offset: u32,
    pub exceptions: Vec<ExceptionInfo>,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.at.checked_add(n).ok_or("length_overflow")?;
        let slice = self.bytes.get(self.at..end).ok_or("truncated")?;
        self.at = end;
        Ok(slice)
    }
    fn u16(&mut self) -> Result<u16, &'static str> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect("2")))
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4")))
    }
    fn dates(&mut self) -> Result<Vec<u32>, &'static str> {
        let count = self.u32()? as usize;
        if count > MAX_INSTANCES {
            return Err("instance_count_too_large");
        }
        (0..count).map(|_| self.u32()).collect()
    }
    /// A reserved block: a 4-byte size, then that many bytes.
    fn skip_block(&mut self) -> Result<(), &'static str> {
        let size = self.u32()? as usize;
        self.take(size).map(|_| ())
    }
}

fn parse_pattern(cursor: &mut Cursor<'_>) -> Result<RecurrencePattern, &'static str> {
    if cursor.u16()? != RECUR_READER_VERSION || cursor.u16()? != RECUR_WRITER_VERSION {
        return Err("pattern_version");
    }
    let frequency = match cursor.u16()? {
        0x200a => Frequency::Daily,
        0x200b => Frequency::Weekly,
        0x200c => Frequency::Monthly,
        0x200d => Frequency::Yearly,
        _ => return Err("recur_frequency"),
    };
    let pattern_type = cursor.u16()?;
    let calendar_type = cursor.u16()?;
    let first_date_time = cursor.u32()?;
    let period = cursor.u32()?;
    let sliding = cursor.u32()? != 0;
    // SlidingFlag is for regenerating tasks; an appointment's is 0.
    if sliding {
        return Err("sliding_pattern");
    }
    let pattern = match pattern_type {
        0x0000 => Pattern::Day,
        0x0001 => Pattern::Week {
            days: cursor.u32()?,
        },
        0x0002 => Pattern::Month { day: cursor.u32()? },
        0x0004 => Pattern::MonthEnd { day: cursor.u32()? },
        0x0003 => Pattern::MonthNth {
            days: cursor.u32()?,
            nth: cursor.u32()?,
        },
        0x000a | 0x000c => {
            cursor.u32()?;
            Pattern::Hijri { pattern_type }
        }
        0x000b => {
            cursor.u32()?;
            cursor.u32()?;
            Pattern::Hijri { pattern_type }
        }
        _ => return Err("pattern_type"),
    };
    let end = match cursor.u32()? {
        0x2021 => RecurrenceEnd::AfterDate,
        0x2022 => RecurrenceEnd::AfterOccurrences(0),
        0x2023 | 0xffff_ffff => RecurrenceEnd::Never,
        _ => return Err("end_type"),
    };
    let occurrence_count = cursor.u32()?;
    let end = match end {
        RecurrenceEnd::AfterOccurrences(_) if occurrence_count == 0 => {
            return Err("occurrence_count")
        }
        RecurrenceEnd::AfterOccurrences(_) => RecurrenceEnd::AfterOccurrences(occurrence_count),
        other => other,
    };
    let first_day_of_week = cursor.u32()?;
    if first_day_of_week > 6 {
        return Err("first_day_of_week");
    }
    let deleted_instance_dates = cursor.dates()?;
    let modified_instance_dates = cursor.dates()?;
    // Each deleted instance is one original date.
    let mut seen = std::collections::HashSet::with_capacity(deleted_instance_dates.len());
    if !deleted_instance_dates.iter().all(|date| seen.insert(*date)) {
        return Err("deleted_instance_repeated");
    }
    // Instance dates are midnights ([MS-OXOCAL] 2.2.1.44.1).
    if deleted_instance_dates
        .iter()
        .chain(&modified_instance_dates)
        .any(|date| !date.is_multiple_of(1440))
    {
        return Err("instance_date_not_midnight");
    }
    let start_date = cursor.u32()?;
    let end_date = cursor.u32()?;
    // So are the series' dates; without an end date, EndDate is a sentinel
    // or a computed value that no rule uses.
    if !start_date.is_multiple_of(1440) {
        return Err("start_date");
    }
    if end == RecurrenceEnd::AfterDate && (!end_date.is_multiple_of(1440) || end_date < start_date)
    {
        return Err("end_date");
    }
    Ok(RecurrencePattern {
        frequency,
        pattern,
        calendar_type,
        first_date_time,
        period,
        sliding,
        end,
        occurrence_count,
        first_day_of_week,
        deleted_instance_dates,
        modified_instance_dates,
        start_date,
        end_date,
    })
}

/// An 8-bit string with a repeated 16-bit length ([MS-OXOCAL] 2.2.1.44.2).
fn ansi_text(cursor: &mut Cursor<'_>) -> Result<(), &'static str> {
    let length = cursor.u16()?;
    let length2 = cursor.u16()?;
    if length2.checked_add(1) != Some(length) {
        return Err("exception_text_length");
    }
    cursor.take(usize::from(length2)).map(|_| ())
}

fn wide_text(cursor: &mut Cursor<'_>) -> Result<String, &'static str> {
    let chars = usize::from(cursor.u16()?);
    if chars * 2 > MAX_TEXT_BYTES {
        return Err("exception_text_too_large");
    }
    let units: Vec<u16> = cursor
        .take(chars * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    String::from_utf16(&units).map_err(|_| "exception_text_utf16")
}

/// Parse `PidLidAppointmentRecur`. The whole blob must be consumed; any
/// disagreement is an error so no partial recurrence is reported.
pub fn parse_appointment_recurrence(bytes: &[u8]) -> Result<AppointmentRecurrence, &'static str> {
    let mut cursor = Cursor { bytes, at: 0 };
    let pattern = parse_pattern(&mut cursor)?;
    if cursor.u32()? != APPT_READER_VERSION {
        return Err("appointment_reader_version");
    }
    let writer_version = cursor.u32()?;
    let start_time_offset = cursor.u32()?;
    let end_time_offset = cursor.u32()?;
    // StartTimeOffset is minutes after midnight; the end is not before it.
    if start_time_offset >= 1440 || end_time_offset < start_time_offset {
        return Err("time_offset");
    }
    let exception_count = usize::from(cursor.u16()?);
    if exception_count != pattern.modified_instance_dates.len() {
        return Err("exception_count_mismatch");
    }
    let mut exceptions = Vec::with_capacity(exception_count);
    for _ in 0..exception_count {
        let mut exception = ExceptionInfo {
            start: cursor.u32()?,
            end: cursor.u32()?,
            original_start: cursor.u32()?,
            override_flags: cursor.u16()?,
            ..ExceptionInfo::default()
        };
        if exception.end < exception.start {
            return Err("exception_end_before_start");
        }
        let flags = exception.override_flags;
        if flags & !ARO_KNOWN != 0 {
            return Err("exception_override_flags");
        }
        // The 8-bit subject and location repeat the wide ones read below.
        if flags & ARO_SUBJECT != 0 {
            ansi_text(&mut cursor)?;
        }
        if flags & ARO_MEETINGTYPE != 0 {
            exception.meeting_type = Some(cursor.u32()?);
        }
        if flags & ARO_REMINDERDELTA != 0 {
            exception.reminder_delta = Some(cursor.u32()?);
        }
        if flags & ARO_REMINDER != 0 {
            exception.reminder_set = Some(cursor.u32()? != 0);
        }
        if flags & ARO_LOCATION != 0 {
            ansi_text(&mut cursor)?;
        }
        if flags & ARO_BUSYSTATUS != 0 {
            exception.busy_status = Some(cursor.u32()?);
        }
        if flags & ARO_ATTACHMENT != 0 {
            exception.has_attachment = Some(cursor.u32()? != 0);
        }
        if flags & ARO_SUBTYPE != 0 {
            exception.all_day = Some(cursor.u32()? != 0);
        }
        if flags & ARO_APPTCOLOR != 0 {
            exception.color = Some(cursor.u32()?);
        }
        exceptions.push(exception);
    }
    cursor.skip_block()?; // ReservedBlock1
    for exception in &mut exceptions {
        if writer_version >= APPT_WRITER_CHANGE_HIGHLIGHT {
            cursor.skip_block()?; // ChangeHighlight
        }
        cursor.skip_block()?; // ReservedBlockEE1
        let flags = exception.override_flags;
        if flags & (ARO_SUBJECT | ARO_LOCATION) != 0 {
            let start = cursor.u32()?;
            let end = cursor.u32()?;
            let original_start = cursor.u32()?;
            if (start, end, original_start)
                != (exception.start, exception.end, exception.original_start)
            {
                return Err("extended_exception_mismatch");
            }
            if flags & ARO_SUBJECT != 0 {
                exception.subject = Some(wide_text(&mut cursor)?);
            }
            if flags & ARO_LOCATION != 0 {
                exception.location = Some(wide_text(&mut cursor)?);
            }
            cursor.skip_block()?; // ReservedBlockEE2
        }
    }
    cursor.skip_block()?; // ReservedBlock2
    if cursor.at != bytes.len() {
        return Err("trailing_bytes");
    }
    // Each moved occurrence names one deleted original instance, at the
    // series' start time, and the occurrences start on exactly the modified
    // dates, one each.
    let deleted: std::collections::HashSet<u32> =
        pattern.deleted_instance_dates.iter().copied().collect();
    let mut originals = std::collections::HashSet::new();
    for exception in &exceptions {
        let original_date = exception.original_start / 1440 * 1440;
        if exception.original_start % 1440 != start_time_offset
            || !deleted.contains(&original_date)
            || !originals.insert(original_date)
        {
            return Err("exception_reference_mismatch");
        }
    }
    let mut starts: Vec<u32> = exceptions
        .iter()
        .map(|exception| exception.start / 1440 * 1440)
        .collect();
    let mut modified = pattern.modified_instance_dates.clone();
    starts.sort_unstable();
    modified.sort_unstable();
    if starts != modified {
        return Err("exception_reference_mismatch");
    }
    Ok(AppointmentRecurrence {
        pattern,
        writer_version,
        start_time_offset,
        end_time_offset,
        exceptions,
    })
}

/// A local wall time from minutes since 1601-01-01.
pub fn local_from_minutes(minutes: u32) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(1601, 1, 1)?
        .and_hms_opt(0, 0, 0)?
        .checked_add_signed(Duration::minutes(i64::from(minutes)))
}

/// A `SYSTEMTIME`-style transition rule: month, weekday, week of month (5 is
/// the last), and the local time it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransitionRule {
    pub month: u16,
    pub day_of_week: u16,
    pub week: u16,
    pub hour: u16,
    pub minute: u16,
}

/// `PidLidTimeZoneStruct` ([MS-OXOCAL] 2.2.1.39). Biases are minutes to add
/// to local time to get UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TimeZoneRule {
    pub bias: i32,
    pub standard_bias: i32,
    pub daylight_bias: i32,
    pub standard: Option<TransitionRule>,
    pub daylight: Option<TransitionRule>,
}

fn transition(bytes: &[u8]) -> Result<Option<TransitionRule>, &'static str> {
    let word = |i: usize| u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
    // wYear, wMonth, wDayOfWeek, wDay (week), wHour, wMinute, wSecond,
    // wMilliseconds.
    let (year, month, day_of_week, week, hour, minute) =
        (word(0), word(1), word(2), word(3), word(4), word(5));
    // A transition is kept to the minute, so seconds must be zero. Some
    // Windows zones change at 23:59:59.999, which is valid but cannot be
    // written as a whole-minute rule, so it gets a reason of its own.
    let end_of_day = (hour, minute, word(6), word(7)) == (23, 59, 59, 999);
    if month == 0 && (word(6) != 0 || word(7) != 0) {
        return Err("time_zone_transition");
    }
    if month == 0 {
        return Ok(None);
    }
    if (word(6) != 0 || word(7) != 0) && !end_of_day {
        return Err("time_zone_transition");
    }
    if year != 0 {
        return Err("time_zone_absolute_transition");
    }
    if month > 12 || day_of_week > 6 || !(1..=5).contains(&week) || hour > 23 || minute > 59 {
        return Err("time_zone_transition");
    }
    if end_of_day {
        return Err(TIME_ZONE_END_OF_DAY);
    }
    Ok(Some(TransitionRule {
        month,
        day_of_week,
        week,
        hour,
        minute,
    }))
}

/// The reason for a valid zone that changes at 23:59:59.999.
pub const TIME_ZONE_END_OF_DAY: &str = "time_zone_transition_end_of_day";

/// The largest UTC offset accepted, in minutes: an RFC 5545 UTC-OFFSET has
/// hours 00-23.
const MAX_OFFSET_MINUTES: u32 = 24 * 60 - 1;

pub fn parse_time_zone_struct(bytes: &[u8]) -> Result<TimeZoneRule, &'static str> {
    if bytes.len() != 48 {
        return Err("time_zone_length");
    }
    let i32_at = |i: usize| i32::from_le_bytes(bytes[i..i + 4].try_into().expect("4"));
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    // wStandardYear and wDaylightYear repeat their SYSTEMTIME's wYear.
    if u16_at(12) != u16_at(14) || u16_at(30) != u16_at(32) {
        return Err("time_zone_year_mismatch");
    }
    let (bias, standard_bias, daylight_bias) = (i32_at(0), i32_at(4), i32_at(8));
    let in_range = |extra: i32| {
        bias.checked_add(extra)
            .is_some_and(|total| total.unsigned_abs() <= MAX_OFFSET_MINUTES)
    };
    if !(in_range(standard_bias) && in_range(daylight_bias)) {
        return Err("time_zone_bias");
    }
    // lBias, lStandardBias, lDaylightBias, wStandardYear, stStandardDate,
    // wDaylightYear, stDaylightDate.
    // A malformed transition, or a missing one, outranks an end-of-day one in
    // the other.
    let (standard, daylight) = match (transition(&bytes[14..30]), transition(&bytes[32..48])) {
        (Ok(standard), Ok(daylight)) => (standard, daylight),
        (Err(reason), _) | (_, Err(reason)) if reason != TIME_ZONE_END_OF_DAY => {
            return Err(reason)
        }
        (Ok(None), _) | (_, Ok(None)) => return Err("time_zone_half_rule"),
        _ => return Err(TIME_ZONE_END_OF_DAY),
    };
    if standard.is_some() != daylight.is_some() {
        return Err("time_zone_half_rule");
    }
    Ok(TimeZoneRule {
        bias,
        standard_bias,
        daylight_bias,
        standard,
        daylight,
    })
}

/// The local time a transition rule happens in `year`.
pub fn transition_in(year: i32, rule: TransitionRule) -> Option<NaiveDateTime> {
    let weekday = Weekday::try_from(((rule.day_of_week + 6) % 7) as u8).ok()?;
    let first = NaiveDate::from_ymd_opt(year, u32::from(rule.month), 1)?;
    let offset = (7 + weekday.num_days_from_monday() as i64
        - first.weekday().num_days_from_monday() as i64)
        % 7;
    let mut day = first + Duration::days(offset + 7 * (i64::from(rule.week) - 1));
    while day.month() != u32::from(rule.month) {
        day -= Duration::days(7); // week 5 means the last one
    }
    day.and_hms_opt(u32::from(rule.hour), u32::from(rule.minute), 0)
}

impl TimeZoneRule {
    /// The yearly transitions around `year`: the local time each happens, in
    /// the offset it leaves, with the bias before and after it.
    fn transitions(&self, year: i32) -> Option<Vec<(NaiveDateTime, i32, i32)>> {
        let (Some(standard), Some(daylight)) = (self.standard, self.daylight) else {
            return Some(Vec::new());
        };
        let standard_bias = self.bias + self.standard_bias;
        let daylight_bias = self.bias + self.daylight_bias;
        let mut transitions = Vec::with_capacity(6);
        for year in year - 1..=year + 1 {
            transitions.push((transition_in(year, daylight)?, standard_bias, daylight_bias));
            transitions.push((transition_in(year, standard)?, daylight_bias, standard_bias));
        }
        transitions.sort_unstable();
        Some(transitions)
    }

    /// The bias in force once every transition that `happened` accepts has.
    fn bias_after(
        &self,
        year: i32,
        happened: impl Fn(NaiveDateTime, i32, i32) -> bool,
    ) -> Option<Duration> {
        let bias = self
            .transitions(year)?
            .into_iter()
            .rev()
            .find(|(at, before, after)| happened(*at, *before, *after))
            .map_or(self.bias + self.standard_bias, |(_, _, after)| after);
        Some(Duration::minutes(i64::from(bias)))
    }

    /// UTC for a local wall time. As RFC 5545 3.3.5 reads one, a repeated time
    /// is its first occurrence, and a skipped time keeps the offset before the
    /// gap.
    pub fn to_utc(&self, local: NaiveDateTime) -> Option<NaiveDateTime> {
        let bias = self.bias_after(local.year(), |at, before, after| {
            local >= at + Duration::minutes(i64::from((before - after).max(0)))
        })?;
        local.checked_add_signed(bias)
    }

    /// The local wall time of a UTC instant.
    pub fn to_local(&self, utc: NaiveDateTime) -> Option<NaiveDateTime> {
        let bias = self.bias_after(utc.year(), |at, before, _| {
            utc >= at + Duration::minutes(i64::from(before))
        })?;
        utc.checked_sub_signed(bias)
    }
}

const BYDAY: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

fn by_day(mask: u32) -> Option<String> {
    if mask == 0 || mask > 0x7f {
        return None;
    }
    Some(
        BYDAY
            .iter()
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, day)| *day)
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// An RFC 5545 RRULE for a Gregorian pattern, or why none is derived. The
/// pattern is in the appointment's local time, so the rule is too: it needs
/// the time-zone rule, and expands from a `DTSTART` in that zone. An end date
/// becomes `UNTIL` at the last occurrence's start in UTC.
pub fn rrule(
    recurrence: &AppointmentRecurrence,
    zone: Option<&TimeZoneRule>,
) -> Result<String, &'static str> {
    let zone = zone.ok_or("rule_needs_time_zone")?;
    let pattern = &recurrence.pattern;
    if pattern.calendar_type != 0 && pattern.calendar_type != 1 {
        return Err("non_gregorian_calendar");
    }
    let mut parts = Vec::new();
    match (pattern.frequency, pattern.pattern) {
        (_, Pattern::Hijri { .. }) => return Err("hijri_pattern"),
        // [MS-OXOCAL] 2.2.1.44.1: at most 999 days, 99 weeks or 99 months,
        // and 12 months for a yearly series.
        (Frequency::Daily, Pattern::Day) => {
            if !(1..=999).contains(&(pattern.period / 1440)) || !pattern.period.is_multiple_of(1440)
            {
                return Err("daily_period");
            }
            parts.push("FREQ=DAILY".to_string());
            parts.push(format!("INTERVAL={}", pattern.period / 1440));
        }
        (Frequency::Daily | Frequency::Weekly, Pattern::Week { days }) => {
            if !(1..=99).contains(&pattern.period) {
                return Err("week_period");
            }
            parts.push("FREQ=WEEKLY".to_string());
            parts.push(format!("INTERVAL={}", pattern.period));
            parts.push(format!("BYDAY={}", by_day(days).ok_or("week_days")?));
            parts.push(format!(
                "WKST={}",
                BYDAY[pattern.first_day_of_week as usize]
            ));
        }
        (Frequency::Monthly | Frequency::Yearly, month_pattern) => {
            let yearly = pattern.frequency == Frequency::Yearly;
            if !(1..=99).contains(&pattern.period) || (yearly && pattern.period != 12) {
                return Err("month_period");
            }
            if yearly {
                parts.push("FREQ=YEARLY".to_string());
                parts.push(format!("INTERVAL={}", pattern.period / 12));
                // StartDate is the date of the first occurrence, so its
                // month is the yearly month (FirstDateTime is an offset).
                let month = local_from_minutes(pattern.start_date)
                    .ok_or("start_date")?
                    .month();
                parts.push(format!("BYMONTH={month}"));
            } else {
                parts.push("FREQ=MONTHLY".to_string());
                parts.push(format!("INTERVAL={}", pattern.period));
            }
            match month_pattern {
                // A day past the month's end is the month's last day.
                Pattern::Month { day: 31 } | Pattern::MonthEnd { day: 31 } => {
                    parts.push("BYMONTHDAY=-1".to_string())
                }
                Pattern::Month { day } if (1..=28).contains(&day) => {
                    parts.push(format!("BYMONTHDAY={day}"))
                }
                Pattern::Month { day } if (29..=30).contains(&day) => {
                    let days: Vec<String> = (28..=day).map(|day| day.to_string()).collect();
                    parts.push(format!("BYMONTHDAY={};BYSETPOS=-1", days.join(",")));
                }
                Pattern::MonthNth { days, nth } if (1..=5).contains(&nth) => {
                    parts.push(format!("BYDAY={}", by_day(days).ok_or("nth_days")?));
                    parts.push(format!(
                        "BYSETPOS={}",
                        if nth == 5 { -1 } else { nth as i32 }
                    ));
                }
                _ => return Err("month_pattern"),
            }
        }
        _ => return Err("frequency_pattern"),
    }
    if start_on_pattern(pattern) != Some(true) {
        return Err("start_date_off_pattern");
    }
    // [MS-OXOCAL] 2.2.1.44.1.1 computes FirstDateTime by frequency, so a
    // daily series with a one-week pattern, such as every weekday, may
    // carry the daily value, StartDate % 1; a one-week period makes the
    // week's congruence hold either way.
    let every_weekday = pattern.frequency == Frequency::Daily
        && matches!(pattern.pattern, Pattern::Week { .. })
        && pattern.period == 1
        && pattern.first_date_time == 0;
    if first_date_time(pattern) != Some(pattern.first_date_time) && !every_weekday {
        return Err("first_date_time");
    }
    match pattern.end {
        RecurrenceEnd::Never => {}
        RecurrenceEnd::AfterOccurrences(count) => parts.push(format!("COUNT={count}")),
        RecurrenceEnd::AfterDate => {
            let local = local_from_minutes(pattern.end_date)
                .ok_or("end_date")?
                .checked_add_signed(Duration::minutes(i64::from(recurrence.start_time_offset)))
                .ok_or("end_date")?;
            let utc = zone.to_utc(local).ok_or("end_date")?;
            parts.push(format!("UNTIL={}", utc.format("%Y%m%dT%H%M%SZ")));
        }
    }
    Ok(parts.join(";"))
}

/// Occurrences that were removed, not moved: deleted dates with no
/// modified occurrence whose original start falls on that date.
pub fn cancelled_instance_dates(recurrence: &AppointmentRecurrence) -> Vec<u32> {
    let moved: std::collections::HashSet<u32> = recurrence
        .exceptions
        .iter()
        .map(|exception| exception.original_start / 1440 * 1440)
        .collect();
    recurrence
        .pattern
        .deleted_instance_dates
        .iter()
        .copied()
        .filter(|date| !moved.contains(date))
        .collect()
}

/// Whether the series' first date is itself an occurrence of its pattern:
/// RFC 5545 always counts `DTSTART`, so a start off the pattern would add an
/// occurrence Outlook never shows.
fn start_on_pattern(pattern: &RecurrencePattern) -> Option<bool> {
    days_match(pattern, local_from_minutes(pattern.start_date)?.date())
}

/// The first day of the week holding `date`, for weeks starting on
/// `first_day_of_week` (0 is Sunday).
fn week_start(date: NaiveDate, first_day_of_week: u32) -> NaiveDate {
    let back = (date.weekday().num_days_from_sunday() + 7 - first_day_of_week) % 7;
    date - Duration::days(i64::from(back))
}

/// Calendar months since January 1601.
fn months_since_1601(date: NaiveDate) -> i64 {
    i64::from(date.year() - 1601) * 12 + i64::from(date.month0())
}

/// Minutes from 1601-01-01 to a date's midnight.
fn minutes_since_1601(date: NaiveDate) -> Option<u32> {
    let epoch = NaiveDate::from_ymd_opt(1601, 1, 1)?;
    u32::try_from((date - epoch).num_minutes()).ok()
}

/// The `FirstDateTime` a Gregorian pattern's `StartDate`, `Period` and
/// `FirstDOW` give ([MS-OXOCAL] 2.2.1.44.1.1).
fn first_date_time(pattern: &RecurrencePattern) -> Option<u32> {
    let start = local_from_minutes(pattern.start_date)?.date();
    match pattern.pattern {
        Pattern::Day => pattern.start_date.checked_rem(pattern.period),
        Pattern::Week { .. } => minutes_since_1601(week_start(start, pattern.first_day_of_week))?
            .checked_rem(pattern.period.checked_mul(10080)?),
        Pattern::Month { .. } | Pattern::MonthEnd { .. } | Pattern::MonthNth { .. } => {
            let offset = months_since_1601(start).checked_rem(i64::from(pattern.period))?;
            let month = NaiveDate::from_ymd_opt(1601, 1, 1)?
                .checked_add_months(chrono::Months::new(u32::try_from(offset).ok()?))?;
            minutes_since_1601(month)
        }
        Pattern::Hijri { .. } => None,
    }
}

/// The whole periods (days in minutes, weeks or months) from the period
/// holding `StartDate` to the one holding a later local midnight, and
/// whether the midnight's period is a whole number of periods on.
fn periods_from_start(pattern: &RecurrencePattern, minutes: u32) -> Option<(u32, bool)> {
    let start = local_from_minutes(pattern.start_date)?.date();
    let date = local_from_minutes(minutes)?.date();
    let units = match pattern.pattern {
        Pattern::Day => minutes.checked_sub(pattern.start_date)?,
        Pattern::Week { .. } => {
            let first_day = pattern.first_day_of_week;
            u32::try_from((week_start(date, first_day) - week_start(start, first_day)).num_weeks())
                .ok()?
        }
        Pattern::Month { .. } | Pattern::MonthEnd { .. } | Pattern::MonthNth { .. } => {
            u32::try_from(months_since_1601(date) - months_since_1601(start)).ok()?
        }
        Pattern::Hijri { .. } => return None,
    };
    let period = pattern.period;
    Some((units.checked_div(period)?, units.checked_rem(period)? == 0))
}

/// Whether a local midnight is one of the series' occurrence dates, its end
/// aside: on or after `StartDate`, a whole number of periods from it, and on
/// the pattern's days. As `StartDate` is an occurrence and a derived rule's
/// `FirstDateTime` agrees with it, that is congruence with `FirstDateTime`
/// ([MS-OXOCAL] 2.2.1.44.1.2).
fn on_pattern(pattern: &RecurrencePattern, minutes: u32) -> Option<bool> {
    if minutes < pattern.start_date {
        return Some(false);
    }
    let (_, whole) = periods_from_start(pattern, minutes)?;
    Some(whole && days_match(pattern, local_from_minutes(minutes)?.date())?)
}

/// The 1-based number of an occurrence date in its series: one occurrence
/// per active day or month, and one per pattern day in each active week.
fn occurrence_number(pattern: &RecurrencePattern, minutes: u32) -> Option<u32> {
    let (periods, _) = periods_from_start(pattern, minutes)?;
    match pattern.pattern {
        Pattern::Week { days } => {
            // Pattern days earlier in the week than a date.
            let first_day = pattern.first_day_of_week;
            let place = |weekday: u32| (weekday + 7 - first_day) % 7;
            let before = |minutes: u32| -> Option<u32> {
                let weekday = local_from_minutes(minutes)?
                    .date()
                    .weekday()
                    .num_days_from_sunday();
                Some(
                    (0..7)
                        .filter(|day| days & (1 << day) != 0 && place(*day) < place(weekday))
                        .count() as u32,
                )
            };
            periods
                .checked_mul(days.count_ones())?
                .checked_add(before(minutes)?)?
                .checked_sub(before(pattern.start_date)?)?
                .checked_add(1)
        }
        _ => periods.checked_add(1),
    }
}

/// Whether every deleted date is an occurrence of the series, within its
/// end date or count; a derived rule has checked its fields.
pub fn deleted_dates_on_pattern(recurrence: &AppointmentRecurrence) -> bool {
    let pattern = &recurrence.pattern;
    pattern.deleted_instance_dates.iter().all(|&date| {
        on_pattern(pattern, date) == Some(true)
            && match pattern.end {
                RecurrenceEnd::Never => true,
                RecurrenceEnd::AfterDate => date <= pattern.end_date,
                RecurrenceEnd::AfterOccurrences(count) => {
                    occurrence_number(pattern, date).is_some_and(|number| number <= count)
                }
            }
    })
}

/// Whether a date falls on the pattern's days, its period aside.
fn days_match(pattern: &RecurrencePattern, start: NaiveDate) -> Option<bool> {
    let weekday_bit = 1u32 << start.weekday().num_days_from_sunday();
    let last_day = |date: NaiveDate| {
        let next = if date.month() == 12 {
            NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)
        };
        next.map(|next| (next - Duration::days(1)).day())
    };
    Some(match pattern.pattern {
        Pattern::Day => true,
        Pattern::Week { days } => days & weekday_bit != 0,
        Pattern::Month { day } | Pattern::MonthEnd { day } => {
            start.day() == day.min(last_day(start)?)
        }
        Pattern::MonthNth { days, nth } => {
            let matching: Vec<u32> = (1..=last_day(start)?)
                .filter(|day| {
                    NaiveDate::from_ymd_opt(start.year(), start.month(), *day).is_some_and(|date| {
                        days & (1 << date.weekday().num_days_from_sunday()) != 0
                    })
                })
                .collect();
            let chosen = if nth == 5 {
                matching.last()
            } else {
                matching.get(nth.checked_sub(1)? as usize)
            };
            chosen == Some(&start.day())
        }
        Pattern::Hijri { .. } => false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `PidLidAppointmentRecur` of java-libpst-dist-list's "Test appointment":
    /// weekly on Tuesday 08:00-08:30 local, no end, one occurrence deleted
    /// and two moved.
    pub(crate) const FIXTURE_RECUR: &str = "043004300b2001000000c0210000010000000000000004000000232000000a0000000000000003000000805c070d40ab070da0d2070d0200000040ab070da0d2070d2035070ddf80e95a0630000009300000e0010000fe01000002005cad070d7aad070d20ad070d0002f8d4070d16d5070d80d4070d00020000000004000000000000000000000004000000000000000000000000000000";
    /// Its `PidLidTimeZoneStruct`: Pacific time.
    pub(crate) const FIXTURE_ZONE: &str = "e001000000000000c4ffffff000000000b00000001000200000000000000000000000300000002000200000000000000";

    pub(crate) fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn decodes_the_fixture_weekly_series_and_its_exceptions() {
        let recurrence = parse_appointment_recurrence(&hex(FIXTURE_RECUR)).unwrap();
        let pattern = &recurrence.pattern;
        assert_eq!(pattern.frequency, Frequency::Weekly);
        assert_eq!(pattern.pattern, Pattern::Week { days: 0x04 });
        assert_eq!(pattern.end, RecurrenceEnd::Never);
        assert_eq!(pattern.period, 1);
        assert_eq!(
            local_from_minutes(pattern.start_date),
            Some(at("2016-08-02 00:00"))
        );
        assert_eq!(
            (recurrence.start_time_offset, recurrence.end_time_offset),
            (480, 510)
        );
        assert_eq!(recurrence.writer_version, 0x3009);
        assert_eq!(recurrence.exceptions.len(), 2);
        let moved = &recurrence.exceptions[0];
        assert_eq!(
            local_from_minutes(moved.original_start),
            Some(at("2016-08-23 08:00"))
        );
        assert_eq!(
            local_from_minutes(moved.start),
            Some(at("2016-08-23 09:00"))
        );
        assert_eq!(local_from_minutes(moved.end), Some(at("2016-08-23 09:30")));
        assert_eq!(moved.subject, None);
        let cancelled = cancelled_instance_dates(&recurrence);
        assert_eq!(
            cancelled
                .iter()
                .map(|date| local_from_minutes(*date).unwrap())
                .collect::<Vec<_>>(),
            [at("2016-08-09 00:00")]
        );
        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        assert_eq!(
            rrule(&recurrence, Some(&zone)).unwrap(),
            "FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU"
        );
        // The pattern is local time, so no rule is written without its zone.
        assert_eq!(rrule(&recurrence, None), Err("rule_needs_time_zone"));
    }

    #[test]
    fn converts_local_times_by_the_fixture_time_zone_rule() {
        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        assert_eq!(zone.bias, 480);
        assert_eq!(zone.daylight_bias, -60);
        // Pacific daylight time in August, standard time in January.
        assert_eq!(
            zone.to_utc(at("2016-08-02 08:00")),
            Some(at("2016-08-02 15:00"))
        );
        assert_eq!(
            zone.to_utc(at("2016-01-05 08:00")),
            Some(at("2016-01-05 16:00"))
        );
        // Second Sunday of March 2016 is the 13th; first Sunday of November the 6th.
        assert_eq!(
            zone.to_utc(at("2016-03-13 03:00")),
            Some(at("2016-03-13 10:00"))
        );
        assert_eq!(
            zone.to_utc(at("2016-11-06 02:00")),
            Some(at("2016-11-06 10:00"))
        );
        // The repeated hour reads as daylight time.
        assert_eq!(
            zone.to_utc(at("2016-11-06 01:30")),
            Some(at("2016-11-06 08:30"))
        );
        // UTC back to local in both periods, and across the UTC date line.
        for local in [
            "2016-08-02 08:00",
            "2016-11-08 08:00",
            "2016-12-13 17:00",
            "2016-07-05 17:30",
            // The last standard hour before the clocks go forward, the first
            // daylight minute, and both sides of the year's end.
            "2016-03-13 01:30",
            "2016-03-13 03:00",
            "2016-11-06 02:00",
            "2016-12-31 23:30",
            "2017-01-01 00:30",
        ] {
            assert_eq!(
                zone.to_local(zone.to_utc(at(local)).unwrap()),
                Some(at(local))
            );
        }
        assert_eq!(
            zone.to_local(at("2016-07-06 00:30")),
            Some(at("2016-07-05 17:30"))
        );
        assert_eq!(
            zone.to_utc(at("2016-03-13 01:30")),
            Some(at("2016-03-13 09:30"))
        );
        // A skipped time keeps the offset before the gap, so it names 03:30.
        assert_eq!(
            zone.to_utc(at("2016-03-13 02:30")),
            Some(at("2016-03-13 10:30"))
        );
        assert_eq!(
            zone.to_local(at("2016-03-13 10:30")),
            Some(at("2016-03-13 03:30"))
        );
        // Both occurrences of the repeated hour read as 01:30.
        for utc in ["2016-11-06 08:30", "2016-11-06 09:30"] {
            assert_eq!(zone.to_local(at(utc)), Some(at("2016-11-06 01:30")));
        }
    }

    #[test]
    fn values_outside_their_spec_ranges_are_errors() {
        let good = hex(FIXTURE_RECUR);
        let with = |offset: usize, value: u32| {
            let mut bytes = good.clone();
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            parse_appointment_recurrence(&bytes).err()
        };
        // An end after a count of zero occurrences.
        let mut zero_count = good.clone();
        zero_count[26..30].copy_from_slice(&0x2022u32.to_le_bytes());
        zero_count[30..34].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            parse_appointment_recurrence(&zero_count).err(),
            Some("occurrence_count")
        );
        // A deleted instance date that is not a midnight.
        let first_deleted = u32::from_le_bytes(good[42..46].try_into().unwrap());
        assert_eq!(
            with(42, first_deleted + 1),
            Some("instance_date_not_midnight")
        );
        // Series dates that are not midnights, and an end before the start.
        let start_date = u32::from_le_bytes(good[66..70].try_into().unwrap());
        assert_eq!(with(66, start_date + 60), Some("start_date"));
        for end_date in [start_date + 1441, start_date - 1440] {
            let mut ends = good.clone();
            ends[26..30].copy_from_slice(&0x2021u32.to_le_bytes());
            ends[70..74].copy_from_slice(&end_date.to_le_bytes());
            assert_eq!(parse_appointment_recurrence(&ends).err(), Some("end_date"));
        }
        // StartTimeOffset past the day, and an end before the start.
        assert_eq!(with(82, 1440), Some("time_offset"));
        assert_eq!(with(86, 0), Some("time_offset"));
        // A moved occurrence whose original date is not a deleted instance
        // (one week earlier), or not at the series' start time.
        let original = u32::from_le_bytes(good[100..104].try_into().unwrap());
        assert_eq!(
            with(100, original - 7 * 1440),
            Some("exception_reference_mismatch")
        );
        assert_eq!(
            with(100, original + 60),
            Some("exception_reference_mismatch")
        );
    }

    #[test]
    fn any_disagreement_in_the_blob_is_an_error() {
        let good = hex(FIXTURE_RECUR);
        for cut in [0, 10, 60, good.len() - 1] {
            assert!(
                parse_appointment_recurrence(&good[..cut]).is_err(),
                "cut {cut}"
            );
        }
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(
            parse_appointment_recurrence(&trailing),
            Err("trailing_bytes")
        );
        let mut version = good.clone();
        version[0] = 0x05;
        assert_eq!(
            parse_appointment_recurrence(&version),
            Err("pattern_version")
        );
        let mut frequency = good.clone();
        frequency[4] = 0x0f;
        assert_eq!(
            parse_appointment_recurrence(&frequency),
            Err("recur_frequency")
        );
        let mut sliding = good.clone();
        sliding[18] = 1; // SlidingFlag
        assert_eq!(
            parse_appointment_recurrence(&sliding),
            Err("sliding_pattern")
        );
        let mut repeated = good.clone();
        repeated.copy_within(42..46, 46); // the second deleted date
        assert_eq!(
            parse_appointment_recurrence(&repeated),
            Err("deleted_instance_repeated")
        );
        let mut flags = good.clone();
        flags[105] |= 0x04; // 0x0400 in the first exception's OverrideFlags
        assert_eq!(
            parse_appointment_recurrence(&flags),
            Err("exception_override_flags")
        );
        // A modified date that no occurrence starts on.
        let mut moved = good;
        let date = u32::from_le_bytes(moved[58..62].try_into().unwrap()) + 7 * 1440;
        moved[58..62].copy_from_slice(&date.to_le_bytes());
        assert_eq!(
            parse_appointment_recurrence(&moved),
            Err("exception_reference_mismatch")
        );
    }

    /// The fixture's series with its two moved occurrences rewritten: the
    /// first overrides its subject and location, and the extended data is
    /// laid out for `writer_version`, optionally with a wrong start.
    fn with_texts(writer_version: u32, change_highlight: bool, shifted: bool) -> Vec<u8> {
        let good = hex(FIXTURE_RECUR);
        let mut bytes = good[..92].to_vec();
        bytes[78..82].copy_from_slice(&writer_version.to_le_bytes());
        let ansi = |bytes: &mut Vec<u8>, text: &str| {
            bytes.extend((text.len() as u16 + 1).to_le_bytes());
            bytes.extend((text.len() as u16).to_le_bytes());
            bytes.extend(text.as_bytes());
        };
        let wide = |bytes: &mut Vec<u8>, text: &str| {
            bytes.extend((text.len() as u16).to_le_bytes());
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        };
        // Start, end and original start of each, from the fixture.
        let times = [&good[92..104], &good[106..118]];
        bytes.extend(times[0]);
        bytes.extend((ARO_SUBJECT | ARO_LOCATION).to_le_bytes());
        ansi(&mut bytes, "Moved");
        ansi(&mut bytes, "Room");
        bytes.extend(times[1]);
        bytes.extend(0u16.to_le_bytes());
        bytes.extend(0u32.to_le_bytes()); // ReservedBlock1
        for (index, time) in times.iter().enumerate() {
            if change_highlight {
                bytes.extend(4u32.to_le_bytes());
                bytes.extend(0u32.to_le_bytes());
            }
            bytes.extend(0u32.to_le_bytes()); // ReservedBlockEE1
            if index == 0 {
                let mut time = time.to_vec();
                if shifted {
                    time[0] = time[0].wrapping_add(1);
                }
                bytes.extend(time);
                wide(&mut bytes, "Moved");
                wide(&mut bytes, "Room");
                bytes.extend(0u32.to_le_bytes()); // ReservedBlockEE2
            }
        }
        bytes.extend(0u32.to_le_bytes()); // ReservedBlock2
        bytes
    }

    #[test]
    fn reads_overridden_text_for_each_writer_version() {
        for (version, highlight) in [(0x3009, true), (0x3008, false)] {
            let recurrence =
                parse_appointment_recurrence(&with_texts(version, highlight, false)).unwrap();
            let moved = &recurrence.exceptions[0];
            assert_eq!(
                (moved.subject.as_deref(), moved.location.as_deref()),
                (Some("Moved"), Some("Room"))
            );
            assert_eq!(recurrence.exceptions[1].subject, None);
        }
        // ChangeHighlight is present exactly from writer version 0x3009.
        assert!(parse_appointment_recurrence(&with_texts(0x3008, true, false)).is_err());
        assert!(parse_appointment_recurrence(&with_texts(0x3009, false, false)).is_err());
        // The extended data must name the same occurrence.
        assert_eq!(
            parse_appointment_recurrence(&with_texts(0x3009, true, true)).err(),
            Some("extended_exception_mismatch")
        );
    }

    fn series(
        frequency: Frequency,
        pattern: Pattern,
        period: u32,
        end: RecurrenceEnd,
    ) -> AppointmentRecurrence {
        let mut recurrence = parse_appointment_recurrence(&hex(FIXTURE_RECUR)).unwrap();
        recurrence.pattern.frequency = frequency;
        recurrence.pattern.pattern = pattern;
        recurrence.pattern.period = period;
        recurrence.pattern.end = end;
        // StartDate is the first occurrence: move it to the first date on the
        // pattern, if any.
        let start = recurrence.pattern.start_date;
        recurrence.pattern.start_date = (0..400)
            .map(|day| start + day * 1440)
            .find(|date| {
                let mut moved = recurrence.pattern.clone();
                moved.start_date = *date;
                start_on_pattern(&moved) == Some(true)
            })
            .unwrap_or(start);
        // And FirstDateTime agrees with it, when it can.
        if let Some(first) = first_date_time(&recurrence.pattern) {
            recurrence.pattern.first_date_time = first;
        }
        recurrence
    }

    #[test]
    fn periods_and_first_date_time_follow_ms_oxocal() {
        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        let rule = |r: &AppointmentRecurrence| rrule(r, Some(&zone));
        let weekly = |days, period| {
            series(
                Frequency::Weekly,
                Pattern::Week { days },
                period,
                RecurrenceEnd::Never,
            )
        };
        // [MS-OXOCAL] 2.2.1.44.1.1's example: every 3 weeks from Thursday
        // 8 February 1601, weeks starting on Sunday.
        let mut example = weekly(0x10, 3).pattern;
        example.start_date = 38 * 1440;
        example.first_day_of_week = 0;
        assert_eq!(first_date_time(&example), Some(18720));
        // A FirstDateTime that disagrees gives no rule.
        let mut wrong = weekly(0x04, 2);
        wrong.pattern.first_date_time += 10080;
        assert_eq!(rule(&wrong), Err("first_date_time"));
        // An every-weekday series may carry the daily value, 0.
        let mut weekdays = series(
            Frequency::Daily,
            Pattern::Week { days: 0x3e },
            1,
            RecurrenceEnd::Never,
        );
        weekdays.pattern.first_date_time = 0;
        assert!(rule(&weekdays).is_ok());
        weekdays.pattern.first_date_time = 1440;
        assert_eq!(rule(&weekdays), Err("first_date_time"));
        // Period bounds: 1 to 999 whole days, 1 to 99 weeks or months, 12
        // months for a yearly series.
        let daily = |period| {
            rule(&series(
                Frequency::Daily,
                Pattern::Day,
                period,
                RecurrenceEnd::Never,
            ))
        };
        assert!(daily(999 * 1440).is_ok());
        for period in [0, 1440 + 60, 1000 * 1440] {
            assert_eq!(daily(period), Err("daily_period"), "{period}");
        }
        assert!(rule(&weekly(0x04, 99)).is_ok());
        assert_eq!(rule(&weekly(0x04, 100)), Err("week_period"));
        let monthly = |frequency, period| {
            rule(&series(
                frequency,
                Pattern::Month { day: 15 },
                period,
                RecurrenceEnd::Never,
            ))
        };
        assert!(monthly(Frequency::Monthly, 99).is_ok());
        assert_eq!(monthly(Frequency::Monthly, 100), Err("month_period"));
        assert_eq!(monthly(Frequency::Yearly, 24), Err("month_period"));
    }

    #[test]
    fn deleted_dates_must_be_occurrences_within_the_end() {
        let day = 1440;
        let deleted = |mut recurrence: AppointmentRecurrence, offsets: &[u32]| {
            let start = recurrence.pattern.start_date;
            recurrence.pattern.deleted_instance_dates =
                offsets.iter().map(|days| start + days * day).collect();
            deleted_dates_on_pattern(&recurrence)
        };
        // Every other Tuesday, three times: weeks 0, 2 and 4.
        let fortnightly = series(
            Frequency::Weekly,
            Pattern::Week { days: 0x04 },
            2,
            RecurrenceEnd::AfterOccurrences(3),
        );
        assert!(deleted(fortnightly.clone(), &[14, 28]));
        // An off week, a Wednesday, and a fourth occurrence are not.
        for offsets in [[7], [15], [42]] {
            assert!(!deleted(fortnightly.clone(), &offsets), "{offsets:?}");
        }
        // Monday, Wednesday and Friday four times, from Wednesday 3 August:
        // the fourth is Wednesday 10 August, Friday 12 August the fifth.
        let mwf = series(
            Frequency::Weekly,
            Pattern::Week { days: 0x2a },
            1,
            RecurrenceEnd::AfterOccurrences(4),
        );
        assert!(deleted(mwf.clone(), &[7]));
        assert!(!deleted(mwf, &[9]));
        // Weeks starting on Monday put Sunday last: every other week's
        // Wednesday and Sunday, three times, are 3, 7 and 17 August.
        let mut monday_weeks = series(
            Frequency::Weekly,
            Pattern::Week { days: 0x09 },
            2,
            RecurrenceEnd::AfterOccurrences(3),
        );
        monday_weeks.pattern.first_day_of_week = 1;
        assert!(deleted(monday_weeks.clone(), &[4, 14]));
        for offsets in [[7], [18]] {
            assert!(!deleted(monday_weeks.clone(), &offsets), "{offsets:?}");
        }
        // A date past the end date is not.
        let mut until = series(
            Frequency::Weekly,
            Pattern::Week { days: 0x04 },
            1,
            RecurrenceEnd::AfterDate,
        );
        until.pattern.end_date = until.pattern.start_date + 7 * day;
        assert!(deleted(until.clone(), &[7]));
        assert!(!deleted(until, &[14]));
        // Nor is a far date checked day by day: this returns at once.
        let mut far = series(
            Frequency::Daily,
            Pattern::Day,
            day,
            RecurrenceEnd::AfterOccurrences(2),
        );
        far.pattern.deleted_instance_dates = vec![u32::MAX / day * day];
        assert!(!deleted_dates_on_pattern(&far));
    }

    #[test]
    fn derives_rules_for_each_gregorian_pattern() {
        let zone = parse_time_zone_struct(&hex(FIXTURE_ZONE)).unwrap();
        let rule = |r: &AppointmentRecurrence| rrule(r, Some(&zone));
        assert_eq!(
            rule(&series(
                Frequency::Daily,
                Pattern::Day,
                2880,
                RecurrenceEnd::AfterOccurrences(5)
            )),
            Ok("FREQ=DAILY;INTERVAL=2;COUNT=5".to_string())
        );
        assert_eq!(
            rule(&series(
                Frequency::Daily,
                Pattern::Week { days: 0x3e },
                1,
                RecurrenceEnd::Never
            )),
            Ok("FREQ=WEEKLY;INTERVAL=1;BYDAY=MO,TU,WE,TH,FR;WKST=SU".to_string())
        );
        assert_eq!(
            rule(&series(
                Frequency::Monthly,
                Pattern::Month { day: 15 },
                2,
                RecurrenceEnd::Never
            )),
            Ok("FREQ=MONTHLY;INTERVAL=2;BYMONTHDAY=15".to_string())
        );
        // Day 30 falls on the last day of a shorter month, as Outlook does.
        assert_eq!(
            rule(&series(
                Frequency::Monthly,
                Pattern::Month { day: 30 },
                1,
                RecurrenceEnd::Never
            )),
            Ok("FREQ=MONTHLY;INTERVAL=1;BYMONTHDAY=28,29,30;BYSETPOS=-1".to_string())
        );
        // Only day 31 is known to mean the month's end.
        let month_end = |day| {
            rule(&series(
                Frequency::Monthly,
                Pattern::MonthEnd { day },
                1,
                RecurrenceEnd::Never,
            ))
        };
        assert_eq!(
            month_end(31),
            Ok("FREQ=MONTHLY;INTERVAL=1;BYMONTHDAY=-1".to_string())
        );
        for day in [0, 30, 999] {
            assert_eq!(month_end(day), Err("month_pattern"));
        }
        assert_eq!(
            rule(&series(
                Frequency::Weekly,
                Pattern::Week { days: 0x04 },
                0,
                RecurrenceEnd::Never
            )),
            Err("week_period")
        );
        assert_eq!(
            rule(&series(
                Frequency::Monthly,
                Pattern::MonthNth { days: 0x02, nth: 5 },
                1,
                RecurrenceEnd::Never
            )),
            Ok("FREQ=MONTHLY;INTERVAL=1;BYDAY=MO;BYSETPOS=-1".to_string())
        );
        // StartDate of the fixture is 2016-08-02, moved to 2016-08-31.
        assert_eq!(
            rule(&series(
                Frequency::Yearly,
                Pattern::Month { day: 31 },
                12,
                RecurrenceEnd::Never
            )),
            Ok("FREQ=YEARLY;INTERVAL=1;BYMONTH=8;BYMONTHDAY=-1".to_string())
        );
        assert_eq!(
            rule(&series(
                Frequency::Monthly,
                Pattern::Hijri { pattern_type: 0x0a },
                1,
                RecurrenceEnd::Never
            )),
            Err("hijri_pattern")
        );
        // A start off the pattern would add an occurrence through DTSTART.
        let mut off = series(
            Frequency::Monthly,
            Pattern::Month { day: 15 },
            1,
            RecurrenceEnd::Never,
        );
        off.pattern.start_date += 1440;
        assert_eq!(rule(&off), Err("start_date_off_pattern"));
        let mut until = series(
            Frequency::Weekly,
            Pattern::Week { days: 0x04 },
            1,
            RecurrenceEnd::AfterDate,
        );
        until.pattern.end_date = until.pattern.start_date + 28 * 1440;
        assert_eq!(
            rrule(&until, Some(&zone)),
            Ok("FREQ=WEEKLY;INTERVAL=1;BYDAY=TU;WKST=SU;UNTIL=20160830T150000Z".to_string())
        );
    }

    #[test]
    fn time_zone_structs_must_be_whole_relative_rules() {
        let good = hex(FIXTURE_ZONE);
        assert_eq!(parse_time_zone_struct(&good[..47]), Err("time_zone_length"));
        let mut half = good.clone();
        half[34] = 0; // daylight month 0 while standard has a rule
        half[35] = 0;
        assert_eq!(parse_time_zone_struct(&half), Err("time_zone_half_rule"));
        let mut absolute = good.clone();
        // A stStandardDate year, repeated in wStandardYear, is an absolute date.
        absolute[12] = 0xe0;
        absolute[14] = 0xe0;
        assert_eq!(
            parse_time_zone_struct(&absolute),
            Err("time_zone_absolute_transition")
        );
        let mut unrepeated = good.clone();
        unrepeated[14] = 0xe0;
        assert_eq!(
            parse_time_zone_struct(&unrepeated),
            Err("time_zone_year_mismatch")
        );
        let mut huge = good.clone();
        huge[0..4].copy_from_slice(&i32::MAX.to_le_bytes());
        assert_eq!(parse_time_zone_struct(&huge), Err("time_zone_bias"));
        // Biases are checked together: -23:59 is an offset, -24:00 is not.
        let mut day = good.clone();
        day[0..4].copy_from_slice(&1439i32.to_le_bytes());
        assert!(parse_time_zone_struct(&day).is_ok());
        day[4..8].copy_from_slice(&1i32.to_le_bytes());
        assert_eq!(parse_time_zone_struct(&day), Err("time_zone_bias"));
        let mut seconds = good.clone();
        seconds[26] = 60; // stStandardDate.wSecond
        assert_eq!(
            parse_time_zone_struct(&seconds),
            Err("time_zone_transition")
        );
        // 23:59:59.999 is a real Windows transition, not a malformed one.
        let mut end_of_day = good;
        end_of_day[22..30].copy_from_slice(&[23, 0, 59, 0, 59, 0, 0xe7, 0x03]);
        assert_eq!(
            parse_time_zone_struct(&end_of_day),
            Err(TIME_ZONE_END_OF_DAY)
        );
        // A malformed daylight transition is reported over it.
        let mut both = end_of_day.clone();
        both[44] = 60; // stDaylightDate.wSecond
        assert_eq!(parse_time_zone_struct(&both), Err("time_zone_transition"));
        both[34] = 0; // no daylight transition at all
        both[44] = 0;
        assert_eq!(parse_time_zone_struct(&both), Err("time_zone_half_rule"));
        end_of_day[28] = 0xe6; // 998 milliseconds
        assert_eq!(
            parse_time_zone_struct(&end_of_day),
            Err("time_zone_transition")
        );
    }

    #[test]
    fn converts_southern_and_fixed_offset_zones() {
        let rule = |month, week, hour| TransitionRule {
            month,
            day_of_week: 0,
            week,
            hour,
            minute: 0,
        };
        // Sydney: daylight from October into April of the next year.
        let sydney = TimeZoneRule {
            bias: -600,
            standard_bias: 0,
            daylight_bias: -60,
            standard: Some(rule(4, 1, 3)),
            daylight: Some(rule(10, 1, 2)),
        };
        assert_eq!(
            sydney.to_utc(at("2016-01-05 08:00")),
            Some(at("2016-01-04 21:00"))
        );
        assert_eq!(
            sydney.to_utc(at("2016-07-05 08:00")),
            Some(at("2016-07-04 22:00"))
        );
        for local in [
            "2016-01-05 08:00",
            "2016-07-05 08:00",
            "2016-12-25 23:30",
            "2016-10-02 01:30",
            "2016-12-31 23:30",
            "2017-01-01 00:30",
        ] {
            assert_eq!(
                sydney.to_local(sydney.to_utc(at(local)).unwrap()),
                Some(at(local))
            );
        }
        let fixed = TimeZoneRule {
            bias: -330,
            standard_bias: 0,
            daylight_bias: 0,
            standard: None,
            daylight: None,
        };
        assert_eq!(
            fixed.to_utc(at("2016-07-05 08:00")),
            Some(at("2016-07-05 02:30"))
        );
        assert_eq!(
            fixed.to_local(at("2016-07-05 02:30")),
            Some(at("2016-07-05 08:00"))
        );
    }
}
