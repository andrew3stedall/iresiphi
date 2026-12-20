//! How a file writes its dates and numbers, as its binding declares.
//!
//! Nothing here is guessed. Without a declared format a date is `2026-12-31` and a number
//! is `-1234.50`, and text written any other way is refused.
use super::err;
use crate::model::*;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

/// The settings that declare a format, in the bindings of files that hold text.
pub(super) const DATE_FORMAT: &str = "date_format";
pub(super) const TIMESTAMP_FORMAT: &str = "timestamp_format";
pub(super) const TIMEZONE: &str = "timezone";
pub(super) const NUMBER_FORMAT: &str = "number_format";

/// How the text of one field is written.
#[derive(Clone, Copy, Default)]
pub(super) enum Format<'a> {
    #[default]
    Plain,
    Date(&'a DateFormat),
    Timestamp {
        format: Option<&'a DateFormat>,
        timezone: Option<crate::dates::DeclaredTimeZone>,
    },
    Number(&'a NumberFormat),
}

/// The declared format of each field of a source that has one.
#[derive(Default)]
pub(super) struct Formats {
    dates: BTreeMap<String, DateFormat>,
    timestamps: BTreeMap<String, DateFormat>,
    timezones: BTreeMap<String, (String, crate::dates::DeclaredTimeZone)>,
    numbers: BTreeMap<String, NumberFormat>,
}

impl Formats {
    /// Each setting is one format for every field of its type, or names the fields that
    /// have one.
    pub(super) fn from_binding(source: &Source, binding: &Binding) -> Result<Self> {
        let setting = |key: &str| binding.settings.get(key);
        let fields = &source.projection.fields;
        let dates = match setting(DATE_FORMAT) {
            None => BTreeMap::new(),
            Some(declared) => by_field(
                (DATE_FORMAT, "date"),
                fields,
                |data_type| *data_type == Type::Date,
                declared.as_object(),
                declared,
                DateFormat::from_json,
            )?,
        };
        let timestamps = match setting(TIMESTAMP_FORMAT) {
            None => BTreeMap::new(),
            Some(declared) => by_field(
                (TIMESTAMP_FORMAT, "timestamp"),
                fields,
                |data_type| *data_type == Type::Timestamp,
                declared.as_object(),
                declared,
                DateFormat::from_json,
            )?,
        };
        let timezones = match setting(TIMEZONE) {
            None => BTreeMap::new(),
            Some(declared) => by_field(
                (TIMEZONE, "timestamp"),
                fields,
                |data_type| *data_type == Type::Timestamp,
                declared.as_object(),
                declared,
                |value| {
                    let name = value.as_str().ok_or_else(|| {
                        "expected a time zone such as \"UTC\" or \"America/New_York\"".to_owned()
                    })?;
                    let parsed = crate::dates::DeclaredTimeZone::parse(name, Phase::Binding)
                        .map_err(|e| e.message)?;
                    Ok((name.to_owned(), parsed))
                },
            )?,
        };
        let numbers = match setting(NUMBER_FORMAT) {
            None => BTreeMap::new(),
            Some(declared) => by_field(
                (NUMBER_FORMAT, "number"),
                fields,
                |data_type| matches!(data_type, Type::Decimal | Type::Int64),
                // The rules of one format are texts, and the formats of fields are not.
                declared
                    .as_object()
                    .filter(|entries| entries.values().any(Json::is_object)),
                declared,
                NumberFormat::from_json,
            )?,
        };
        Ok(Self {
            dates,
            timestamps,
            timezones,
            numbers,
        })
    }

    pub(super) fn of(&self, name: &str) -> Format<'_> {
        if let Some(date) = self.dates.get(name) {
            Format::Date(date)
        } else if self.timestamps.contains_key(name) || self.timezones.contains_key(name) {
            Format::Timestamp {
                format: self.timestamps.get(name),
                timezone: self.timezones.get(name).map(|(_, tz)| *tz),
            }
        } else if let Some(number) = self.numbers.get(name) {
            Format::Number(number)
        } else {
            Format::Plain
        }
    }

    pub(super) fn timezone(&self, name: &str) -> Option<crate::dates::DeclaredTimeZone> {
        self.timezones.get(name).map(|(_, tz)| *tz)
    }

    /// The format of every field that has one, for the manifest.
    pub(super) fn describe(&self) -> serde_json::Map<String, Json> {
        let mut described = serde_json::Map::new();
        if !self.dates.is_empty() {
            let dates = self.dates.iter().map(|(name, f)| (name, &f.pattern));
            described.insert(DATE_FORMAT.into(), json!(dates.collect::<BTreeMap<_, _>>()));
        }
        if !self.timestamps.is_empty() {
            let timestamps = self.timestamps.iter().map(|(name, f)| (name, &f.pattern));
            described.insert(
                TIMESTAMP_FORMAT.into(),
                json!(timestamps.collect::<BTreeMap<_, _>>()),
            );
        }
        if !self.timezones.is_empty() {
            let timezones = self.timezones.iter().map(|(name, (tz, _))| (name, tz));
            described.insert(
                TIMEZONE.into(),
                json!(timezones.collect::<BTreeMap<_, _>>()),
            );
        }
        if !self.numbers.is_empty() {
            let numbers = self.numbers.iter().map(|(name, f)| (name, f.describe()));
            let numbers = numbers.collect::<BTreeMap<_, _>>();
            described.insert(NUMBER_FORMAT.into(), json!(numbers));
        }
        described
    }

    /// Each format with the fields written in it, for a person to read.
    pub(super) fn in_words(&self) -> Vec<(&'static str, String)> {
        let mut dates = BTreeMap::<String, Vec<&str>>::new();
        for (name, format) in &self.dates {
            dates.entry(format.pattern.clone()).or_default().push(name);
        }
        let mut timestamps = BTreeMap::<String, Vec<&str>>::new();
        for (name, format) in &self.timestamps {
            timestamps
                .entry(format.pattern.clone())
                .or_default()
                .push(name);
        }
        let mut timezones = BTreeMap::<String, Vec<&str>>::new();
        for (name, (tz, _)) in &self.timezones {
            timezones.entry(tz.clone()).or_default().push(name);
        }
        let mut numbers = BTreeMap::<String, Vec<&str>>::new();
        for (name, format) in &self.numbers {
            let examples = [format.sample(false), format.negative()];
            let examples = examples.join(" or ");
            numbers.entry(examples).or_default().push(name);
        }
        let line =
            |(format, names): (String, Vec<&str>)| format!("{format} in {}", names.join(", "));
        let dates = dates.into_iter().map(line).map(|text| ("Dates", text));
        let timestamps = timestamps
            .into_iter()
            .map(line)
            .map(|text| ("Timestamps", text));
        let timezones = timezones
            .into_iter()
            .map(line)
            .map(|text| ("Time zones", text));
        let numbers = numbers.into_iter().map(line).map(|text| ("Numbers", text));
        dates
            .chain(timestamps)
            .chain(timezones)
            .chain(numbers)
            .collect()
    }
}

/// Read a setting that is one format for every field `takes` accepts, or maps the names
/// of some of them, `named`, to a format each.
fn by_field<T: Clone>(
    (setting, kind): (&str, &str),
    fields: &BTreeMap<String, Field>,
    takes: impl Fn(&Type) -> bool,
    named: Option<&serde_json::Map<String, Json>>,
    declared: &Json,
    read: impl Fn(&Json) -> std::result::Result<T, String>,
) -> Result<BTreeMap<String, T>> {
    let invalid = |message: String| err("INVALID_BINDING", format!("{setting}{message}"));
    let Some(named) = named else {
        let format = read(declared).map_err(|why| invalid(format!(": {why}")))?;
        return Ok(fields
            .iter()
            .filter(|(_, field)| takes(&field.data_type))
            .map(|(name, _)| (name.clone(), format.clone()))
            .collect());
    };
    let mut formats = BTreeMap::new();
    for (name, format) in named {
        if !fields.get(name).is_some_and(|f| takes(&f.data_type)) {
            return Err(invalid(format!(
                " names {name}, which is not a declared {kind} field"
            )));
        }
        let format = read(format).map_err(|why| invalid(format!(" of {name}: {why}")))?;
        formats.insert(name.clone(), format);
    }
    Ok(formats)
}

/// One part of a date as a file writes it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    /// `YYYY`
    Year,
    /// `YY`, a year from 2000 to 2099.
    ShortYear,
    /// `MM`, or `M` without a leading zero.
    Month(Width),
    /// `MMM`, such as `Dec`, or `MMMM`, such as `December`.
    MonthName { whole: bool },
    /// `DD`, or `D` without a leading zero.
    Day(Width),
    /// `HH` or `H`, from 0 to 23.
    Hour(Width),
    /// `hh` or `h`, from 1 to 12.
    HalfDayHour(Width),
    /// `mm`
    Minute,
    /// `ss`
    Second,
    /// `S`, the digits of a fraction of a second.
    Fraction,
    /// `A`, which is AM or PM.
    HalfDay,
    /// `Z`, which is `Z` or an offset such as `+10:00`.
    Offset,
    /// Anything that is not a letter, and `T`.
    Text(char),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Width {
    Two,
    OneOrTwo,
}

impl Part {
    /// The fewest and most digits of a part that is a number.
    fn digits(self) -> Option<(usize, usize)> {
        Some(match self {
            Part::Year => (4, 4),
            Part::ShortYear | Part::Minute | Part::Second => (2, 2),
            Part::Month(width)
            | Part::Day(width)
            | Part::Hour(width)
            | Part::HalfDayHour(width) => match width {
                Width::Two => (2, 2),
                Width::OneOrTwo => (1, 2),
            },
            Part::Fraction => (1, 9),
            Part::MonthName { .. } | Part::HalfDay | Part::Offset | Part::Text(_) => return None,
        })
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A declared way to write dates, such as `DD/MM/YYYY`. It may have a time, which is
/// checked and left out of the value.
#[derive(Clone)]
pub(super) struct DateFormat {
    pub(super) pattern: String,
    parts: Vec<Part>,
}

impl DateFormat {
    pub(super) fn from_json(declared: &Json) -> std::result::Result<Self, String> {
        declared
            .as_str()
            .ok_or_else(|| "expected a pattern such as \"DD/MM/YYYY\"".to_owned())
            .and_then(Self::new)
    }

    pub(super) fn new(pattern: &str) -> std::result::Result<Self, String> {
        let letters: Vec<char> = pattern.chars().collect();
        let mut parts = Vec::new();
        for run in letters.chunk_by(|a, b| a == b && a.is_alphabetic()) {
            parts.push(match (run[0], run.len()) {
                ('Y', 4) => Part::Year,
                ('Y', 2) => Part::ShortYear,
                ('M', 1) => Part::Month(Width::OneOrTwo),
                ('M', 2) => Part::Month(Width::Two),
                ('M', 3) => Part::MonthName { whole: false },
                ('M', 4) => Part::MonthName { whole: true },
                ('D', 1) => Part::Day(Width::OneOrTwo),
                ('D', 2) => Part::Day(Width::Two),
                ('H', 1) => Part::Hour(Width::OneOrTwo),
                ('H', 2) => Part::Hour(Width::Two),
                ('h', 1) => Part::HalfDayHour(Width::OneOrTwo),
                ('h', 2) => Part::HalfDayHour(Width::Two),
                ('m', 2) => Part::Minute,
                ('s', 2) => Part::Second,
                ('S', _) => Part::Fraction,
                ('A', 1) => Part::HalfDay,
                ('Z', 1) => Part::Offset,
                ('T', 1) => Part::Text('T'),
                (c, _) if !c.is_alphanumeric() => Part::Text(c),
                (c, n) => {
                    return Err(format!(
                        "{pattern:?} has {:?}, which stands for nothing; write years as YYYY or YY, months as MM, M, MMM or MMMM, days as DD or D, and a time as HH, H, hh, h, mm, ss, S, A or Z",
                        String::from(c).repeat(n)
                    ));
                }
            });
        }
        let count = |wanted: fn(&Part) -> bool| parts.iter().filter(|part| wanted(part)).count();
        let years = count(|p| matches!(p, Part::Year | Part::ShortYear));
        let months = count(|p| matches!(p, Part::Month(_) | Part::MonthName { .. }));
        let days = count(|p| matches!(p, Part::Day(_)));
        if [years, months, days] != [1, 1, 1] {
            return Err(format!(
                "{pattern:?} must have one year, one month and one day, as DD/MM/YYYY has"
            ));
        }
        let half_hours = count(|p| matches!(p, Part::HalfDayHour(_)));
        if half_hours != count(|p| matches!(p, Part::HalfDay)) {
            return Err(format!(
                "{pattern:?} needs both an hour from 1 to 12, written h or hh, and AM or PM, written A"
            ));
        }
        for wanted in [
            |p: &Part| matches!(p, Part::Hour(_) | Part::HalfDayHour(_)),
            |p: &Part| matches!(p, Part::Minute),
            |p: &Part| matches!(p, Part::Second),
            |p: &Part| matches!(p, Part::Fraction),
            |p: &Part| matches!(p, Part::Offset),
        ] {
            if count(wanted) > 1 {
                return Err(format!("{pattern:?} has the same part of a time twice"));
            }
        }
        let unclear = |pair: &[Part]| {
            pair[0].digits().is_some_and(|(least, most)| least != most)
                && pair[1].digits().is_some()
        };
        if parts.windows(2).any(unclear) {
            return Err(format!(
                "{pattern:?} does not say where one number ends and the next starts; write two digits, such as DD, or put a separator between them"
            ));
        }
        Ok(Self {
            pattern: pattern.into(),
            parts,
        })
    }

    /// The date `text` says, written `2026-12-31`.
    pub(super) fn read(&self, text: &str) -> Option<String> {
        let mut rest = text;
        let (mut year, mut month, mut day) = (0, 0, 0);
        for &part in &self.parts {
            if let Some((least, most)) = part.digits() {
                let digits = rest.bytes().take(most);
                let length = digits.take_while(u8::is_ascii_digit).count();
                if length < least {
                    return None;
                }
                let (digits, after) = rest.split_at(length);
                rest = after;
                let number: u32 = digits.parse().ok()?;
                match part {
                    Part::Year => year = number,
                    Part::ShortYear => year = 2000 + number,
                    Part::Month(_) => month = number,
                    Part::Day(_) => day = number,
                    Part::Hour(_) if number > 23 => return None,
                    Part::HalfDayHour(_) if !(1..=12).contains(&number) => return None,
                    Part::Minute if number > 59 => return None,
                    // The sixtieth is a leap second.
                    Part::Second if number > 60 => return None,
                    _ => {}
                }
                continue;
            }
            rest = match part {
                Part::MonthName { whole } => {
                    let names = MONTHS
                        .iter()
                        .map(|name| if whole { name } else { &name[..3] });
                    let (at, after) = names
                        .enumerate()
                        .find_map(|(at, name)| Some((at, strip_word(rest, name)?)))?;
                    month = at as u32 + 1;
                    after
                }
                Part::HalfDay => strip_word(rest, "AM").or_else(|| strip_word(rest, "PM"))?,
                Part::Offset => strip_offset(rest)?,
                Part::Text(c) => rest.strip_prefix(c)?,
                _ => unreachable!("a number was read above"),
            };
        }
        let date = chrono::NaiveDate::from_ymd_opt(year as i32, month, day)?;
        rest.is_empty().then(|| date.format("%Y-%m-%d").to_string())
    }

    /// Parse a timestamp matching this pattern into canonical UTC text. Requires an
    /// explicit offset (`Z` in pattern) or a declared `timezone`.
    pub(super) fn read_timestamp(
        &self,
        text: &str,
        timezone: Option<crate::dates::DeclaredTimeZone>,
    ) -> std::result::Result<smol_str::SmolStr, Option<Error>> {
        use chrono::{FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
        let mut rest = text;
        let (mut year, mut month, mut day) = (0u32, 0u32, 0u32);
        let (mut hour, mut minute, mut second, mut nanos) = (0u32, 0u32, 0u32, 0u32);
        let mut half_day_pm: Option<bool> = None;
        let mut is_half_day = false;
        let mut offset: Option<FixedOffset> = None;
        for &part in &self.parts {
            if let Some((least, most)) = part.digits() {
                let digits = rest.bytes().take(most);
                let length = digits.take_while(u8::is_ascii_digit).count();
                if length < least {
                    return Err(None);
                }
                let (digits, after) = rest.split_at(length);
                rest = after;
                if part == Part::Fraction {
                    let mut scale = 100_000_000u32;
                    for b in digits.bytes() {
                        nanos += u32::from(b - b'0') * scale;
                        scale /= 10;
                    }
                    continue;
                }
                let number: u32 = digits.parse().map_err(|_| None)?;
                match part {
                    Part::Year => year = number,
                    Part::ShortYear => year = 2000 + number,
                    Part::Month(_) => month = number,
                    Part::Day(_) => day = number,
                    Part::Hour(_) if number > 23 => return Err(None),
                    Part::Hour(_) => hour = number,
                    Part::HalfDayHour(_) if !(1..=12).contains(&number) => return Err(None),
                    Part::HalfDayHour(_) => {
                        hour = number;
                        is_half_day = true;
                    }
                    Part::Minute if number > 59 => return Err(None),
                    Part::Minute => minute = number,
                    Part::Second if number > 59 => return Err(None),
                    Part::Second => second = number,
                    _ => {}
                }
                continue;
            }
            rest = match part {
                Part::MonthName { whole } => {
                    let names = MONTHS
                        .iter()
                        .map(|name| if whole { name } else { &name[..3] });
                    let (at, after) = names
                        .enumerate()
                        .find_map(|(at, name)| Some((at, strip_word(rest, name)?)))
                        .ok_or(None)?;
                    month = at as u32 + 1;
                    after
                }
                Part::HalfDay => {
                    if let Some(after) = strip_word(rest, "AM") {
                        half_day_pm = Some(false);
                        after
                    } else if let Some(after) = strip_word(rest, "PM") {
                        half_day_pm = Some(true);
                        after
                    } else {
                        return Err(None);
                    }
                }
                Part::Offset => {
                    let after = strip_offset(rest).ok_or(None)?;
                    let token = &rest[..rest.len() - after.len()];
                    offset = Some(parse_pattern_offset(token).ok_or(None)?);
                    after
                }
                Part::Text(c) => rest.strip_prefix(c).ok_or(None)?,
                _ => unreachable!("a number was read above"),
            };
        }
        if !rest.is_empty() {
            return Err(None);
        }
        if is_half_day {
            hour = match (hour, half_day_pm) {
                (12, Some(false)) => 0,
                (12, Some(true)) => 12,
                (h, Some(true)) => h + 12,
                (h, Some(false)) => h,
                _ => return Err(None),
            };
        }
        let date = NaiveDate::from_ymd_opt(year as i32, month, day).ok_or(None)?;
        let time = NaiveTime::from_hms_nano_opt(hour, minute, second, nanos).ok_or(None)?;
        let naive = NaiveDateTime::new(date, time);
        let utc = if let Some(off) = offset {
            off.from_local_datetime(&naive)
                .single()
                .ok_or(None)?
                .with_timezone(&Utc)
        } else if let Some(tz) = timezone {
            tz.local_to_utc(naive, Phase::Source).map_err(Some)?
        } else {
            return Err(Some(err(
                "INVALID_TIMESTAMP",
                "timestamp format has no UTC offset; include Z in timestamp_format or declare timezone in the binding",
            )));
        };
        crate::dates::format_timestamp_utc(utc, Phase::Source).map_err(Some)
    }
}

fn parse_pattern_offset(token: &str) -> Option<chrono::FixedOffset> {
    if token == "Z" {
        return chrono::FixedOffset::east_opt(0);
    }
    let bytes = token.as_bytes();
    let sign = match *bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &token[1..];
    let (h, m) = match rest.len() {
        2 => (rest.parse::<u32>().ok()?, 0u32),
        4 => (
            rest[..2].parse::<u32>().ok()?,
            rest[2..].parse::<u32>().ok()?,
        ),
        5 if rest.as_bytes()[2] == b':' => (
            rest[..2].parse::<u32>().ok()?,
            rest[3..].parse::<u32>().ok()?,
        ),
        _ => return None,
    };
    if h > 23 || m > 59 {
        return None;
    }
    chrono::FixedOffset::east_opt(sign * (i32::from(h as i16) * 3600 + i32::from(m as i16) * 60))
}

/// What follows `word` in `text`, whatever the case of its letters.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(word.len())?;
    start.eq_ignore_ascii_case(word).then_some(rest)
}

/// What follows `Z`, `+10`, `+1000` or `+10:00`.
fn strip_offset(text: &str) -> Option<&str> {
    if let Some(rest) = text.strip_prefix('Z') {
        return Some(rest);
    }
    let two_digits = |text: &'_ str| {
        let (digits, _) = text.split_at_checked(2)?;
        digits.bytes().all(|b| b.is_ascii_digit()).then_some(2)
    };
    let hours = text.strip_prefix(['+', '-'])?;
    let rest = &hours[two_digits(hours)?..];
    let minutes = rest.strip_prefix(':');
    match two_digits(minutes.unwrap_or(rest)) {
        Some(length) => Some(&minutes.unwrap_or(rest)[length..]),
        // A colon has minutes after it.
        None => minutes.is_none().then_some(rest),
    }
}

/// How a file writes a number below zero, besides a minus sign in front of it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Negative {
    Minus,
    /// `(10.50)`
    Brackets,
    /// `10.50-`
    TrailingMinus,
}

impl Negative {
    const NAMES: [(&'static str, Self); 3] = [
        ("minus", Self::Minus),
        ("brackets", Self::Brackets),
        ("trailing_minus", Self::TrailingMinus),
    ];
    fn name(self) -> &'static str {
        let named = Self::NAMES.iter().find(|(_, value)| *value == self);
        named.expect("every way has a name").0
    }
}

/// A declared way to write numbers, such as `$1,234.50`.
#[derive(Clone)]
pub(super) struct NumberFormat {
    /// What may separate each three digits before the decimal sign.
    pub(super) thousands: Option<char>,
    pub(super) decimal: char,
    /// Text that may stand before or after the number, such as `$`. It is left out of the
    /// value, and means nothing here.
    pub(super) symbol: Option<String>,
    pub(super) negative: Negative,
}

impl NumberFormat {
    pub(super) fn from_json(declared: &Json) -> std::result::Result<Self, String> {
        let rules = declared.as_object().ok_or_else(|| {
            "expected rules such as {\"thousands\": \",\", \"symbol\": \"$\"}".to_owned()
        })?;
        for key in rules.keys() {
            if !["thousands", "decimal", "symbol", "negative"].contains(&key.as_str()) {
                return Err(format!(
                    "there is no rule {key}; the rules are thousands, decimal, symbol and negative"
                ));
            }
        }
        let text = |key: &str| match rules.get(key) {
            None => Ok(None),
            Some(Json::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(format!("{key} must be text")),
        };
        let one_of = |key: &str, allowed: &str| -> std::result::Result<Option<char>, String> {
            let Some(text) = text(key)? else {
                return Ok(None);
            };
            let mut letters = text.chars();
            match (letters.next(), letters.next()) {
                (Some(c), None) if allowed.contains(c) => Ok(Some(c)),
                _ => {
                    let allowed = allowed.chars().map(|c| format!("{:?}", c.to_string()));
                    let allowed = allowed.collect::<Vec<_>>().join(", ");
                    Err(format!("{key} must be one of {allowed}"))
                }
            }
        };
        let thousands = one_of("thousands", ",. '")?;
        let decimal = one_of("decimal", ".,")?.unwrap_or('.');
        if thousands == Some(decimal) {
            return Err(format!(
                "{decimal:?} cannot separate both the thousands and the decimals; set decimal to the other sign"
            ));
        }
        let symbol = text("symbol")?.map(str::to_owned);
        let confusing = |c: char| c.is_ascii_digit() || "+-()".contains(c);
        if let Some(symbol) = &symbol
            && (symbol.trim() != symbol
                || symbol.chars().any(confusing)
                || matches!(symbol.as_str(), "" | "." | ","))
        {
            return Err(
                "symbol must be text such as \"$\" or \"AUD\", with no digit, sign, bracket or space around it"
                    .into(),
            );
        }
        let negative = match text("negative")? {
            None => Negative::Minus,
            Some(name) => Negative::NAMES
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| *value)
                .ok_or("negative must be minus, brackets or trailing_minus")?,
        };
        Ok(Self {
            thousands,
            decimal,
            symbol,
            negative,
        })
    }

    fn describe(&self) -> Json {
        json!({"thousands": self.thousands, "decimal": self.decimal, "symbol": self.symbol,
            "negative": self.negative.name()})
    }

    /// The setting that declares this format, without the rules that go unsaid.
    pub(super) fn setting(&self) -> Json {
        let mut rules = serde_json::Map::new();
        if let Some(thousands) = self.thousands {
            rules.insert("thousands".into(), thousands.to_string().into());
        }
        if self.decimal != '.' {
            rules.insert("decimal".into(), self.decimal.to_string().into());
        }
        if let Some(symbol) = &self.symbol {
            rules.insert("symbol".into(), symbol.as_str().into());
        }
        if self.negative != Negative::Minus {
            rules.insert("negative".into(), self.negative.name().into());
        }
        rules.into()
    }

    /// The number `text` says, written `-1234.50`. Its digits are as many as in `text`.
    /// None when it is not written this way.
    pub(super) fn read(&self, text: &str) -> Option<String> {
        let mut symbol = self.symbol.as_deref();
        let mut negative = None;
        let mut rest = trim(text);
        // A sign, a symbol and brackets come in any order around the digits, once each.
        loop {
            let without_symbol = symbol.and_then(|symbol| {
                rest.strip_prefix(symbol)
                    .or_else(|| rest.strip_suffix(symbol))
            });
            if let Some(inner) = without_symbol {
                symbol = None;
                rest = trim(inner);
                continue;
            }
            let without_sign = if negative.is_some() {
                None
            } else if let Some(inner) = rest.strip_prefix('-') {
                Some((true, inner))
            } else if let Some(inner) = rest.strip_prefix('+') {
                Some((false, inner))
            } else {
                match self.negative {
                    Negative::Minus => None,
                    Negative::Brackets => rest
                        .strip_prefix('(')
                        .and_then(|inner| inner.strip_suffix(')')),
                    Negative::TrailingMinus => rest.strip_suffix('-'),
                }
                .map(|inner| (true, inner))
            };
            let Some((below_zero, inner)) = without_sign else {
                break;
            };
            negative = Some(below_zero);
            rest = trim(inner);
        }
        let (whole, fraction) = match rest.split_once(self.decimal) {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (rest, None),
        };
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let mut plain = String::with_capacity(rest.len() + 1);
        if negative == Some(true) {
            plain.push('-');
        }
        let groups = || whole.split(|c| self.separates(c));
        if self.thousands.is_some() && groups().count() > 1 {
            let mut first = true;
            for group in groups() {
                let fits = if first {
                    group.len() <= 3 && !group.starts_with('0')
                } else {
                    group.len() == 3
                };
                if !fits || !digits(group) {
                    return None;
                }
                first = false;
                plain.push_str(group);
            }
        } else if digits(whole) {
            plain.push_str(whole);
        } else {
            return None;
        }
        if let Some(fraction) = fraction {
            if !digits(fraction) {
                return None;
            }
            plain.push('.');
            plain.push_str(fraction);
        }
        Some(plain)
    }

    /// Whether `c` separates thousands. Files write a declared space or apostrophe in
    /// more than one way.
    fn separates(&self, c: char) -> bool {
        match self.thousands {
            Some(' ') => is_space(c),
            Some('\'') => matches!(c, '\'' | '\u{2019}'),
            declared => declared == Some(c),
        }
    }

    /// A number written this way.
    pub(super) fn sample(&self, whole: bool) -> String {
        let mut text = self.symbol.clone().unwrap_or_default();
        if text.ends_with(char::is_alphabetic) {
            text.push(' ');
        }
        text.push('1');
        text.extend(self.thousands);
        text.push_str("234");
        if !whole {
            text.push(self.decimal);
            text.push_str("50");
        }
        text
    }

    fn negative(&self) -> String {
        let number = self.sample(false);
        match self.negative {
            Negative::Minus => format!("-{number}"),
            Negative::Brackets => format!("({number})"),
            Negative::TrailingMinus => format!("{number}-"),
        }
    }
}

/// A space, or one that keeps a number on one line.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}')
}

fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(pattern: &str, text: &str) -> Option<String> {
        DateFormat::new(pattern).unwrap().read(text)
    }

    #[test]
    fn dates_are_read_as_their_pattern_says() {
        for (pattern, text, expected) in [
            ("DD/MM/YYYY", "01/12/2026", "2026-12-01"),
            ("MM/DD/YYYY", "01/12/2026", "2026-01-12"),
            ("D/M/YYYY", "1/2/2026", "2026-02-01"),
            ("D/M/YYYY", "01/12/2026", "2026-12-01"),
            ("DD.MM.YY", "31.12.26", "2026-12-31"),
            ("YYYYMMDD", "20240229", "2024-02-29"),
            ("D MMM YYYY", "1 dec 2026", "2026-12-01"),
            ("MMMM D, YYYY", "May 3, 2026", "2026-05-03"),
            ("YYYY-MM-DDTHH:mm:ss", "2026-12-01T23:59:60", "2026-12-01"),
            (
                "YYYY-MM-DDTHH:mm:ss.SSSZ",
                "2026-12-01T00:00:00.123456+10:00",
                "2026-12-01",
            ),
            ("YYYY-MM-DD HH:mmZ", "2026-12-01 09:30Z", "2026-12-01"),
            ("YYYY-MM-DD HH:mmZ", "2026-12-01 09:30-0330", "2026-12-01"),
            ("YYYY-MM-DD HH:mmZ", "2026-12-01 09:30+10", "2026-12-01"),
            ("M/D/YYYY h:mm:ss A", "12/1/2026 12:00:00 am", "2026-12-01"),
        ] {
            assert_eq!(
                date(pattern, text).as_deref(),
                Some(expected),
                "{pattern} {text}"
            );
        }
    }

    #[test]
    fn a_date_written_another_way_is_not_read() {
        for (pattern, text) in [
            ("DD/MM/YYYY", "1/12/2026"),
            ("DD/MM/YYYY", "31/02/2026"),
            ("DD/MM/YYYY", "12/31/2026"),
            ("DD/MM/YYYY", "01/12/26"),
            ("DD/MM/YYYY", "01-12-2026"),
            ("DD/MM/YYYY", "2026-12-01"),
            ("DD/MM/YYYY", "01/12/2026 00:00"),
            ("DD/MM/YYYY", " 01/12/2026"),
            ("DD/MM/YYYY", "+1/12/2026"),
            ("DD/MM/YYYY", "\u{0661}1/12/2026"),
            ("DD/MM/YYYY", ""),
            ("D MMM YYYY", "1 Dez 2026"),
            ("D MMM YYYY", "1 d\u{e9}c 2026"),
            ("YYYY-MM-DD HH:mm", "2026-12-01"),
            ("YYYY-MM-DD HH:mm", "2026-12-01 24:00"),
            ("YYYY-MM-DD HH:mm", "2026-12-01 23:60"),
            ("YYYY-MM-DD hh:mm A", "2026-12-01 13:00 PM"),
            ("YYYY-MM-DD hh:mm A", "2026-12-01 12:00"),
            ("YYYY-MM-DD HH:mmZ", "2026-12-01 09:30+10:"),
            ("YYYY-MM-DD HH:mmZ", "2026-12-01 09:30+1"),
        ] {
            assert_eq!(date(pattern, text), None, "{pattern} {text}");
        }
    }

    #[test]
    fn a_pattern_that_leaves_something_open_is_refused() {
        for (pattern, why) in [
            ("dd/mm/yyyy", "\"dd\", which stands for nothing"),
            ("%d/%m/%Y", "\"d\", which stands for nothing"),
            ("DD/MM/YYY", "\"YYY\", which stands for nothing"),
            ("DD/mm/YYYY", "one year, one month and one day"),
            ("DD/MM/YYYY DD", "one year, one month and one day"),
            ("", "one year, one month and one day"),
            ("DMYYYY", "where one number ends"),
            ("YYYY-MM-DD hh:mm", "AM or PM"),
            ("YYYY-MM-DD HH:mm A", "AM or PM"),
            ("YYYY-MM-DD HH:mm:mm", "twice"),
        ] {
            let error = DateFormat::new(pattern).err().expect(pattern);
            assert!(error.contains(why), "{pattern}: {error}");
        }
    }

    fn number(rules: Json) -> impl Fn(&str) -> Option<String> {
        let format = NumberFormat::from_json(&rules).unwrap();
        move |text| format.read(text)
    }

    #[test]
    fn numbers_are_read_as_their_rules_say() {
        let dollars = number(json!({"thousands": ",", "symbol": "$", "negative": "brackets"}));
        for (text, expected) in [
            ("1,234.50", "1234.50"),
            ("12,345,678.900", "12345678.900"),
            ("1234.50", "1234.50"),
            ("$10", "10"),
            (" $ 1,234.50 ", "1234.50"),
            ("10.50 $", "10.50"),
            ("(10.50)", "-10.50"),
            ("($10.50)", "-10.50"),
            ("$(10.50)", "-10.50"),
            ("-$10.50", "-10.50"),
            ("$-10.50", "-10.50"),
            ("+10.50", "10.50"),
        ] {
            assert_eq!(dollars(text).as_deref(), Some(expected), "{text}");
        }
        let european = number(json!({"thousands": ".", "decimal": ",", "symbol": "EUR"}));
        assert_eq!(european("1.234,50 EUR").as_deref(), Some("1234.50"));
        assert_eq!(european("-0,5").as_deref(), Some("-0.5"));
        let spaced =
            number(json!({"thousands": " ", "decimal": ",", "negative": "trailing_minus"}));
        for text in ["1 234,5-", "1\u{a0}234,5 -", "1\u{202f}234,5-", "-1 234,5"] {
            assert_eq!(spaced(text).as_deref(), Some("-1234.5"), "{text}");
        }
        let swiss = number(json!({"thousands": "'"}));
        assert_eq!(swiss("1'234\u{2019}567.5").as_deref(), Some("1234567.5"));
    }

    #[test]
    fn a_number_written_another_way_is_not_read() {
        let dollars = number(json!({"thousands": ",", "symbol": "$", "negative": "brackets"}));
        for text in [
            "",
            "$",
            "-",
            "()",
            "1,50",
            "1,2345",
            "12,34,567",
            "1234,567",
            "0,123",
            ",123",
            "1,,234",
            "1.234,50",
            "1.5E2",
            "1.",
            ".5",
            "1.2.3",
            "1 234",
            "\u{20ac}10",
            "$$10",
            "--1",
            "(-1)",
            "(1",
            "1)",
            "1-",
            "USD 10",
            "\u{0661}",
        ] {
            assert_eq!(dollars(text), None, "{text}");
        }
        assert_eq!(number(json!({"symbol": "$"}))("1,234"), None);
        assert_eq!(number(json!({"symbol": "$"}))("(1)"), None);
    }

    #[test]
    fn rules_that_leave_something_open_are_refused() {
        for (rules, why) in [
            (json!("1,234.50"), "expected rules such as"),
            (json!({"thousand": ","}), "there is no rule thousand"),
            (
                json!({"thousands": ","  , "decimal": ","}),
                "cannot separate both",
            ),
            (json!({"thousands": "."}), "cannot separate both"),
            (json!({"thousands": "_"}), "thousands must be one of"),
            (json!({"decimal": 1}), "decimal must be text"),
            (json!({"symbol": " $"}), "symbol must be text"),
            (json!({"symbol": ""}), "symbol must be text"),
            (json!({"symbol": "(1)"}), "symbol must be text"),
            (json!({"negative": "red"}), "negative must be"),
        ] {
            let error = NumberFormat::from_json(&rules).err().expect("refused");
            assert!(error.contains(why), "{rules}: {error}");
        }
    }
}
