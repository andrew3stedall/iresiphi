//! Date and timestamp operations: calendar arithmetic, UTC timestamp parsing and
//! canonicalization, explicit time-zone conversion, part extraction and truncation.
//!
//! Dates are business-local calendar days (`YYYY-MM-DD`) with no time or time zone.
//! Timestamps are exact UTC instants formatted as canonical RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`
//! or `YYYY-MM-DDTHH:MM:SS.<trimmed_fraction>Z` up to nanosecond precision). Nothing ever
//! consults the host machine's local time zone.
use crate::model::{Calendar, Error, Phase, Result, TruncateUnit};
use chrono::{
    DateTime, Datelike, FixedOffset, LocalResult, Months, NaiveDate, NaiveDateTime, NaiveTime,
    Offset, TimeDelta, TimeZone as ChronoTimeZone, Timelike, Utc,
};
use chrono_tz::Tz;
use smol_str::{SmolStr, SmolStrBuilder, ToSmolStr};
use std::cmp::Ordering;
use std::str::FromStr;

/// An explicit time zone: either an IANA zone or a fixed UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclaredTimeZone {
    Iana(Tz),
    Fixed(FixedOffset),
}

impl DeclaredTimeZone {
    /// Parse `"UTC"`, `"Z"`, a fixed offset `±HH:MM`, or any IANA zone name.
    pub(crate) fn parse(name: &str, phase: Phase) -> Result<Self> {
        if name == "UTC" || name == "Z" {
            return Ok(Self::Fixed(FixedOffset::east_opt(0).unwrap()));
        }
        if let Some(offset) = parse_fixed_offset(name) {
            return Ok(Self::Fixed(offset));
        }
        if let Ok(tz) = Tz::from_str(name) {
            return Ok(Self::Iana(tz));
        }
        Err(Error::new(
            "INVALID_TIMEZONE",
            phase,
            format!("unknown or malformed time zone {name:?}"),
        ))
    }

    /// Resolve a local wall-clock datetime to a UTC instant, failing on DST gaps
    /// or ambiguous fall-back times rather than guessing.
    pub(crate) fn local_to_utc(self, local: NaiveDateTime, phase: Phase) -> Result<DateTime<Utc>> {
        let resolved = match self {
            Self::Fixed(offset) => offset
                .from_local_datetime(&local)
                .map(|dt| dt.with_timezone(&Utc)),
            Self::Iana(tz) => tz
                .from_local_datetime(&local)
                .map(|dt| dt.with_timezone(&Utc)),
        };
        match resolved {
            LocalResult::Single(utc) => Ok(utc),
            LocalResult::None => Err(Error::new(
                "INVALID_TIMESTAMP",
                phase,
                "local timestamp does not exist in the declared time zone (DST gap)",
            )),
            LocalResult::Ambiguous(_, _) => Err(Error::new(
                "INVALID_TIMESTAMP",
                phase,
                "local timestamp is ambiguous in the declared time zone (DST overlap); use an explicit UTC offset",
            )),
        }
    }

    /// Local wall-clock date, time, and UTC offset at `utc`.
    fn wall_clock(self, utc: DateTime<Utc>) -> (NaiveDateTime, FixedOffset) {
        match self {
            Self::Fixed(offset) => {
                let dt = utc.with_timezone(&offset);
                (dt.naive_local(), offset)
            }
            Self::Iana(tz) => {
                let dt = utc.with_timezone(&tz);
                (dt.naive_local(), dt.offset().fix())
            }
        }
    }
}

/// Parse a strict fixed offset `+HH:MM` or `-HH:MM` within `-23:59..=+23:59`.
fn parse_fixed_offset(text: &str) -> Option<FixedOffset> {
    let bytes = text.as_bytes();
    if bytes.len() != 6 || bytes[3] != b':' || !matches!(bytes[0], b'+' | b'-') {
        return None;
    }
    let hours = two_digits(bytes[1], bytes[2])?;
    let minutes = two_digits(bytes[4], bytes[5])?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    let seconds = (hours as i32 * 3600) + (minutes as i32 * 60);
    if bytes[0] == b'+' {
        FixedOffset::east_opt(seconds)
    } else {
        FixedOffset::west_opt(seconds)
    }
}

/// Parse an offset suffix in timestamp text. `relaxed` also accepts `±HHMM` and `±HH`
/// as emitted by PostgreSQL (`+00`) and Snowflake (`+0000`).
fn parse_offset_suffix(text: &str, relaxed: bool) -> Option<FixedOffset> {
    if text == "Z" {
        return FixedOffset::east_opt(0);
    }
    if let Some(offset) = parse_fixed_offset(text) {
        return Some(offset);
    }
    if !relaxed {
        return None;
    }
    let bytes = text.as_bytes();
    let sign = match *bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (hours, minutes) = match bytes.len() {
        3 => (two_digits(bytes[1], bytes[2])?, 0),
        5 => (
            two_digits(bytes[1], bytes[2])?,
            two_digits(bytes[3], bytes[4])?,
        ),
        _ => return None,
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    let seconds = sign * ((hours as i32 * 3600) + (minutes as i32 * 60));
    FixedOffset::east_opt(seconds)
}

#[inline]
fn two_digits(hi: u8, lo: u8) -> Option<u32> {
    let h = hi.checked_sub(b'0')?;
    let l = lo.checked_sub(b'0')?;
    (h <= 9 && l <= 9).then(|| u32::from(h) * 10 + u32::from(l))
}

#[inline]
fn four_digits(b: &[u8]) -> Option<i32> {
    let hi = two_digits(b[0], b[1])?;
    let lo = two_digits(b[2], b[3])?;
    Some((hi * 100 + lo) as i32)
}

/// Parse `YYYY-MM-DD<sep>HH:MM:SS[.d{1,9}]` and return `(naive, remainder)`.
fn split_iso_datetime(text: &str, allow_space: bool) -> Option<(NaiveDateTime, &str)> {
    let b = text.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let sep_ok = b[10] == b'T' || (allow_space && b[10] == b' ');
    if !sep_ok {
        return None;
    }
    let year = four_digits(&b[0..4])?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let month = two_digits(b[5], b[6])?;
    let day = two_digits(b[8], b[9])?;
    let hour = two_digits(b[11], b[12])?;
    let minute = two_digits(b[14], b[15])?;
    let second = two_digits(b[17], b[18])?;
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let mut pos = 19;
    let mut nanos = 0u32;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        let mut scale = 100_000_000u32;
        while let Some(&digit) = b.get(pos) {
            if !digit.is_ascii_digit() {
                break;
            }
            if pos - start >= 9 {
                return None;
            }
            nanos += u32::from(digit - b'0') * scale;
            scale /= 10;
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }
    let time = NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)?;
    Some((NaiveDateTime::new(date, time), &text[pos..]))
}

/// Format a UTC instant in Iresiphi's one canonical RFC 3339 UTC form:
/// `YYYY-MM-DDTHH:MM:SSZ` when whole seconds, else `YYYY-MM-DDTHH:MM:SS.<trimmed>Z`.
pub(crate) fn format_timestamp_utc(dt: DateTime<Utc>, phase: Phase) -> Result<SmolStr> {
    let year = dt.year();
    if !(1..=9999).contains(&year) {
        return Err(Error::new(
            "DATE_OUT_OF_RANGE",
            phase,
            "the timestamp would be outside the years 1 to 9999",
        ));
    }
    let mut out = SmolStrBuilder::new();
    use std::fmt::Write;
    let _ = write!(
        out,
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        year,
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    );
    let nanos = dt.timestamp_subsec_nanos();
    if nanos > 0 {
        let mut frac = [b'0'; 9];
        let mut rem = nanos;
        for slot in frac.iter_mut().rev() {
            *slot = b'0' + (rem % 10) as u8;
            rem /= 10;
        }
        let mut len = 9;
        while len > 0 && frac[len - 1] == b'0' {
            len -= 1;
        }
        out.push('.');
        out.push_str(std::str::from_utf8(&frac[..len]).expect("ASCII digits"));
    }
    out.push('Z');
    Ok(out.finish())
}

/// Parse a strict RFC 3339 timestamp with an explicit offset (`Z` or `±HH:MM`) into UTC.
/// Naive timestamps (without an offset) are always rejected.
pub(crate) fn parse_timestamp_strict(text: &str, phase: Phase) -> Result<DateTime<Utc>> {
    let (naive, rest) = split_iso_datetime(text, false).ok_or_else(|| {
        Error::new(
            "INVALID_TIMESTAMP",
            phase,
            "timestamp must be ISO 8601 YYYY-MM-DDTHH:MM:SS[.fff](Z|+HH:MM|-HH:MM)",
        )
    })?;
    let offset = parse_offset_suffix(rest, false).ok_or_else(|| {
        Error::new(
            "INVALID_TIMESTAMP",
            phase,
            "timestamp requires an explicit UTC indicator Z or offset ±HH:MM",
        )
    })?;
    let dt = offset
        .from_local_datetime(&naive)
        .single()
        .ok_or_else(|| Error::new("INVALID_TIMESTAMP", phase, "invalid timestamp"))?
        .with_timezone(&Utc);
    if !(1..=9999).contains(&dt.year()) {
        return Err(Error::new(
            "DATE_OUT_OF_RANGE",
            phase,
            "the timestamp would be outside the years 1 to 9999",
        ));
    }
    Ok(dt)
}

/// Parse an adapter timestamp text: allows `T` or space separator and `Z`/`±HH:MM`/`±HHMM`/`±HH`
/// offsets. When `timezone` is `Some`, a naive timestamp without offset is resolved in that
/// declared time zone; when `None`, an explicit offset is required.
pub(crate) fn parse_timestamp_adapter(
    text: &str,
    timezone: Option<DeclaredTimeZone>,
    phase: Phase,
) -> Result<DateTime<Utc>> {
    let (naive, rest) = split_iso_datetime(text, true)
        .ok_or_else(|| Error::new("INVALID_TIMESTAMP", phase, "invalid ISO 8601 timestamp"))?;
    let utc = if rest.is_empty() {
        let Some(tz) = timezone else {
            return Err(Error::new(
                "INVALID_TIMESTAMP",
                phase,
                "timestamp has no UTC offset; supply Z or ±HH:MM, or declare timezone in the binding",
            ));
        };
        tz.local_to_utc(naive, phase)?
    } else {
        let offset = parse_offset_suffix(rest, true).ok_or_else(|| {
            Error::new(
                "INVALID_TIMESTAMP",
                phase,
                "invalid UTC offset in timestamp",
            )
        })?;
        offset
            .from_local_datetime(&naive)
            .single()
            .ok_or_else(|| Error::new("INVALID_TIMESTAMP", phase, "invalid timestamp"))?
            .with_timezone(&Utc)
    };
    if !(1..=9999).contains(&utc.year()) {
        return Err(Error::new(
            "DATE_OUT_OF_RANGE",
            phase,
            "the timestamp would be outside the years 1 to 9999",
        ));
    }
    Ok(utc)
}

/// Canonicalize a strict timestamp string into its single UTC RFC 3339 representation.
pub(crate) fn canonical_timestamp(text: &str, phase: Phase) -> Result<SmolStr> {
    let dt = parse_timestamp_strict(text, phase)?;
    format_timestamp_utc(dt, phase)
}

/// Compare two validated canonical timestamps chronologically.
pub(crate) fn compare_timestamps(a: &str, b: &str) -> Result<Ordering> {
    let a = parse_timestamp_strict(a, Phase::Execution)?;
    let b = parse_timestamp_strict(b, Phase::Execution)?;
    Ok(a.cmp(&b))
}

/// Convert a UTC timestamp to exact signed nanoseconds since Unix epoch (i128 never
/// overflows for years 0001..=9999).
pub(crate) fn timestamp_epoch_nanos(text: &str) -> Result<i128> {
    let dt = parse_timestamp_strict(text, Phase::Execution)?;
    Ok(i128::from(dt.timestamp()) * 1_000_000_000 + i128::from(dt.timestamp_subsec_nanos()))
}

fn parse(text: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| Error::new("INVALID_VALUE", Phase::Execution, "invalid calendar date"))
}

/// The date as text, if its year has the four digits that a date is written with.
fn write(date: Option<NaiveDate>) -> Result<SmolStr> {
    date.filter(|date| (1..=9999).contains(&date.year()))
        .map(|date| date.to_smolstr())
        .ok_or_else(|| {
            Error::new(
                "DATE_OUT_OF_RANGE",
                Phase::Execution,
                "the date would be outside the years 1 to 9999",
            )
        })
}

/// The date `days` later, or earlier when negative.
pub(crate) fn add_days(date: &str, days: i64) -> Result<SmolStr> {
    let date = parse(date)?;
    write(TimeDelta::try_days(days).and_then(|days| date.checked_add_signed(days)))
}

/// The same day `months` later, or earlier when negative. A month too short to have
/// that day gives its last one.
pub(crate) fn add_months(date: &str, months: i64) -> Result<SmolStr> {
    let date = parse(date)?;
    let count = u32::try_from(months.unsigned_abs()).ok().map(Months::new);
    write(count.and_then(|count| {
        if months < 0 {
            date.checked_sub_months(count)
        } else {
            date.checked_add_months(count)
        }
    }))
}

/// How many days `end` is after `start`, which is negative when it is before.
pub(crate) fn days_between(start: &str, end: &str) -> Result<i64> {
    Ok((parse(end)? - parse(start)?).num_days())
}

/// The UTC timestamp `seconds` later, or earlier when negative.
pub(crate) fn add_seconds(ts: &str, seconds: i64) -> Result<SmolStr> {
    let dt = parse_timestamp_strict(ts, Phase::Execution)?;
    let delta = TimeDelta::try_seconds(seconds).ok_or_else(|| {
        Error::new(
            "DATE_OUT_OF_RANGE",
            Phase::Execution,
            "the timestamp offset is out of range",
        )
    })?;
    let shifted = dt.checked_add_signed(delta).ok_or_else(|| {
        Error::new(
            "DATE_OUT_OF_RANGE",
            Phase::Execution,
            "the timestamp would be outside the years 1 to 9999",
        )
    })?;
    format_timestamp_utc(shifted, Phase::Execution)
}

/// Whole seconds `end` is after `start` (truncating toward zero, negative when before).
pub(crate) fn seconds_between(start: &str, end: &str) -> Result<i64> {
    let s = parse_timestamp_strict(start, Phase::Execution)?;
    let e = parse_timestamp_strict(end, Phase::Execution)?;
    Ok((e - s).num_seconds())
}

/// Convert a UTC timestamp into the business-local calendar date in `timezone`.
pub(crate) fn timestamp_to_date(ts: &str, timezone: &str) -> Result<SmolStr> {
    let dt = parse_timestamp_strict(ts, Phase::Execution)?;
    let tz = DeclaredTimeZone::parse(timezone, Phase::Execution)?;
    let (local, _) = tz.wall_clock(dt);
    write(Some(local.date()))
}

/// Convert a business-local calendar date (at `00:00:00` in `timezone`) into a UTC timestamp.
pub(crate) fn date_to_timestamp(date: &str, timezone: &str) -> Result<SmolStr> {
    let d = parse(date)?;
    let tz = DeclaredTimeZone::parse(timezone, Phase::Execution)?;
    let local = d.and_hms_opt(0, 0, 0).unwrap();
    let utc = tz.local_to_utc(local, Phase::Execution)?;
    format_timestamp_utc(utc, Phase::Execution)
}

/// Convert a local ISO timestamp text (or explicit-offset timestamp text) into a UTC timestamp
/// using `timezone` for naive inputs.
pub(crate) fn text_to_timestamp(text: &str, timezone: &str) -> Result<SmolStr> {
    let tz = DeclaredTimeZone::parse(timezone, Phase::Execution)?;
    let utc = parse_timestamp_adapter(text, Some(tz), Phase::Execution)?;
    format_timestamp_utc(utc, Phase::Execution)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatePart {
    Year,
    Quarter,
    Month,
    Week,
    Day,
    DayOfWeek,
    Hour,
}

fn extract_from_date(d: NaiveDate, part: DatePart) -> i64 {
    match part {
        DatePart::Year => i64::from(d.year()),
        DatePart::Quarter => i64::from((d.month() - 1) / 3 + 1),
        DatePart::Month => i64::from(d.month()),
        DatePart::Week => i64::from(d.iso_week().week()),
        DatePart::Day => i64::from(d.day()),
        DatePart::DayOfWeek => i64::from(d.weekday().number_from_monday()),
        DatePart::Hour => unreachable!("hour requires a timestamp"),
    }
}

pub(crate) fn date_part_date(date: &str, part: DatePart) -> Result<i64> {
    Ok(extract_from_date(parse(date)?, part))
}

pub(crate) fn date_part_timestamp(ts: &str, part: DatePart, timezone: Option<&str>) -> Result<i64> {
    let dt = parse_timestamp_strict(ts, Phase::Execution)?;
    let tz = match timezone {
        Some(name) => DeclaredTimeZone::parse(name, Phase::Execution)?,
        None => DeclaredTimeZone::Fixed(FixedOffset::east_opt(0).unwrap()),
    };
    let (local, _) = tz.wall_clock(dt);
    Ok(match part {
        DatePart::Hour => i64::from(local.hour()),
        other => extract_from_date(local.date(), other),
    })
}

fn truncate_naive_date(d: NaiveDate, unit: TruncateUnit) -> Option<NaiveDate> {
    match unit {
        TruncateUnit::Year => NaiveDate::from_ymd_opt(d.year(), 1, 1),
        TruncateUnit::Quarter => {
            let month = ((d.month() - 1) / 3) * 3 + 1;
            NaiveDate::from_ymd_opt(d.year(), month, 1)
        }
        TruncateUnit::Month => NaiveDate::from_ymd_opt(d.year(), d.month(), 1),
        TruncateUnit::Week => {
            let days = i64::from(d.weekday().num_days_from_monday());
            d.checked_sub_signed(TimeDelta::days(days))
        }
        TruncateUnit::Day => Some(d),
        TruncateUnit::Hour | TruncateUnit::Minute | TruncateUnit::Second => None,
    }
}

pub(crate) fn truncate_date(date: &str, unit: TruncateUnit) -> Result<SmolStr> {
    let d = parse(date)?;
    write(truncate_naive_date(d, unit))
}

pub(crate) fn truncate_timestamp(
    ts: &str,
    unit: TruncateUnit,
    timezone: Option<&str>,
) -> Result<SmolStr> {
    let dt = parse_timestamp_strict(ts, Phase::Execution)?;
    let tz = match timezone {
        Some(name) => DeclaredTimeZone::parse(name, Phase::Execution)?,
        None => DeclaredTimeZone::Fixed(FixedOffset::east_opt(0).unwrap()),
    };
    let (local, current_offset) = tz.wall_clock(dt);
    let truncated_utc = match unit {
        TruncateUnit::Year
        | TruncateUnit::Quarter
        | TruncateUnit::Month
        | TruncateUnit::Week
        | TruncateUnit::Day => {
            let d = truncate_naive_date(local.date(), unit)
                .filter(|d| (1..=9999).contains(&d.year()))
                .ok_or_else(|| {
                    Error::new(
                        "DATE_OUT_OF_RANGE",
                        Phase::Execution,
                        "the truncated timestamp would be outside the years 1 to 9999",
                    )
                })?;
            tz.local_to_utc(d.and_hms_opt(0, 0, 0).unwrap(), Phase::Execution)?
        }
        TruncateUnit::Hour => {
            let local_hour = local.date().and_hms_opt(local.hour(), 0, 0).unwrap();
            // Keep the current instant's UTC offset on fall-back hours so repeated
            // local hours stay unambiguous.
            match tz {
                DeclaredTimeZone::Fixed(offset) => offset
                    .from_local_datetime(&local_hour)
                    .single()
                    .unwrap()
                    .with_timezone(&Utc),
                DeclaredTimeZone::Iana(iana) => match iana.from_local_datetime(&local_hour) {
                    LocalResult::Single(t) => t.with_timezone(&Utc),
                    LocalResult::Ambiguous(a, b) => {
                        if a.offset().fix() == current_offset {
                            a.with_timezone(&Utc)
                        } else {
                            b.with_timezone(&Utc)
                        }
                    }
                    LocalResult::None => {
                        return Err(Error::new(
                            "INVALID_TIMESTAMP",
                            Phase::Execution,
                            "truncated hour does not exist in the declared time zone (DST gap)",
                        ));
                    }
                },
            }
        }
        TruncateUnit::Minute => {
            let delta = TimeDelta::seconds(i64::from(local.second()))
                + TimeDelta::nanoseconds(i64::from(local.nanosecond()));
            dt - delta
        }
        TruncateUnit::Second => {
            let delta = TimeDelta::nanoseconds(i64::from(local.nanosecond()));
            dt - delta
        }
    };
    format_timestamp_utc(truncated_utc, Phase::Execution)
}

/// `YYYY-MM` with a month from 01 to 12.
fn calendar_month(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 7
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_digit())
        && matches!(text[5..].parse::<u8>(), Ok(1..=12))
}

impl Calendar {
    pub(crate) fn key_description(self) -> &'static str {
        match self {
            Self::Month => "calendar month YYYY-MM",
            Self::Day => "calendar day YYYY-MM-DD",
            Self::Quarter => "calendar quarter YYYY-Q1 through YYYY-Q4",
            Self::Custom => "custom period key with a half-open date interval",
            Self::Week { .. } => "week start YYYY-MM-DD on the declared weekday",
        }
    }

    pub(crate) fn derivation(self) -> &'static str {
        match self {
            Self::Month => "calendar_month",
            Self::Day => "calendar_day",
            Self::Quarter => "calendar_quarter",
            Self::Custom => "custom_period",
            Self::Week { .. } => "calendar_week",
        }
    }

    pub(crate) fn valid_key(self, key: &str) -> bool {
        match self {
            Self::Month => calendar_month(key),
            Self::Custom => !key.is_empty(),
            Self::Quarter => {
                let bytes = key.as_bytes();
                matches!(bytes, [_, _, _, _, b'-', b'Q', b'1'..=b'4'])
                    && bytes[..4].iter().all(u8::is_ascii_digit)
            }
            Self::Day | Self::Week { .. } => {
                self.key_of_date(key).is_some_and(|period| period == key)
            }
        }
    }

    pub(crate) fn key_of_date(self, text: &str) -> Option<SmolStr> {
        if self == Self::Month {
            return text
                .get(..7)
                .filter(|text| calendar_month(text))
                .map(Into::into);
        }
        let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
        match self {
            Self::Day => write(Some(date)).ok(),
            Self::Quarter => Some(format!("{:04}-Q{}", date.year(), date.month0() / 3 + 1).into()),
            Self::Week { start } => {
                let offset = (date.weekday().num_days_from_monday() + 7 - start as u32) % 7;
                write(date.checked_sub_signed(TimeDelta::days(i64::from(offset)))).ok()
            }
            Self::Custom => None,
            Self::Month => unreachable!("months use the date prefix"),
        }
    }
}
