//! The records of a source held by column: the values of a field one after another, in
//! the form that calculations use. A record as a [`Row`] takes a map and several texts
//! for each value; this takes a few bytes, and thousands of values can be read at once.
//!
//! A column also knows how the source writes its values, so that a [`Row`] made from it
//! is the one that reading the record by itself would give.
mod building;
pub(crate) mod calculate;
mod cell_numbers;
pub(crate) mod csv;
mod filling;
pub(crate) mod keys;
pub(crate) mod ordered;
pub(crate) mod packed;
mod places;
mod sheets;
mod sizes;
mod spans;
mod texts;
mod vectors;

pub(crate) use building::{Building, GrowingDecimals};
pub(crate) use cell_numbers::FromNumber;
pub(crate) use filling::{Filling, Part, apart};
pub(crate) use places::{
    FilePlaces, FileReference, Nest, Numbered, OtherPlace, PageUnits, Places, Region, Steps,
};
pub(crate) use sheets::{DateSystem, FormulaTexts, Formulas, SheetColumn};
pub(crate) use sizes::digits;
pub(crate) use spans::{Span, Spans};
pub(crate) use texts::{PADDING, TextCells, Texts, View};
pub(crate) use vectors::{At, NOWHERE, Nulls, Vector};

use crate::model::*;
use crate::record::{FieldMap, FieldNames};
use crate::scalar::Decimal;
use smol_str::{SmolStr, SmolStrBuilder, ToSmolStr};
use std::fmt::Write;
use std::sync::{Arc, OnceLock};

/// Whether threads take small parts, so that a few records are split and put together again.
/// Only a test asks for it.
pub(crate) fn splits_few() -> bool {
    cfg!(debug_assertions) && std::env::var_os("IRESIPHI_COLUMNS").is_some_and(|set| set == "split")
}

/// How many records a thread takes at a time, where `usual` many are worth it.
pub(crate) fn part_of(usual: usize) -> usize {
    if splits_few() { usual.min(100) } else { usual }
}

/// A date in one word. Later dates are larger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct Day(u32);

impl Day {
    /// The date `text` says, when it is written as the date `YYYY-MM-DD` of the calendar.
    #[inline]
    pub(crate) fn parse(text: &[u8]) -> Option<Self> {
        let text: &[u8; 10] = text.try_into().ok()?;
        let mut word = [0; 16];
        word[..10].copy_from_slice(text);
        Self::of_word(u128::from_le_bytes(word))
    }

    /// [`Day::parse`] for the first ten bytes of `word`, the first of them lowest.
    #[inline(always)]
    fn of_word(word: u128) -> Option<Self> {
        // Digits become the numbers they say, and dashes zeros.
        let first = word as u64 ^ u64::from_le_bytes(*b"0000-00-");
        let last = u64::from((word >> 64) as u16 ^ u16::from_le_bytes(*b"00"));
        // The high bit of each byte that is above nine, or above zero for a dash.
        let high = 0x8080_8080_8080_8080;
        let other = (first.wrapping_add(0x7f76_767f_7676_7676) | first) & high;
        let other = other | (last + 0x7676 | last) & 0x8080;
        let pairs = first.wrapping_mul(10).wrapping_add(first >> 8);
        let pair = |at: u32| (pairs >> (8 * at)) as u32 & 0xff;
        let year = pair(0) * 100 + pair(2);
        let month = pair(5);
        let day = (last as u32 & 0xff) * 10 + (last >> 8) as u32;
        let days = *DAYS.get(month as usize)?;
        let known = day.wrapping_sub(1) < days || (month, day) == (2, 29) && is_leap(year);
        (year != 0 && known && other == 0).then_some(Self(year << 9 | month << 5 | day))
    }

    /// The date `days` after 1970-01-01, in the years 1 to 9999.
    #[inline]
    pub(crate) fn of_epoch(days: i32) -> Option<Self> {
        // Counted from 0000-03-01, every year of 400 has the same days, and the day that
        // some years have more comes last.
        if !(-719_162..=2_932_896).contains(&days) {
            return None;
        }
        let days = (days + BEFORE_EPOCH) as u32;
        let (era, day) = (days / DAYS_OF_400_YEARS, days % DAYS_OF_400_YEARS);
        let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
        let day = day - (365 * year + year / 4 - year / 100);
        // Of five months in a row from March or August on, the first has 31 days, and then
        // every other one.
        let month = (5 * day + 2) / 153;
        let day = day - (153 * month + 2) / 5 + 1;
        let (month, next) = if month < 10 {
            (month + 3, 0)
        } else {
            (month - 9, 1)
        };
        Some(Self((era * 400 + year + next) << 9 | month << 5 | day))
    }

    /// The days from 1970-01-01 to this date.
    #[inline]
    pub(crate) fn epoch(self) -> i32 {
        // As for the way back, the year starts in March. It is counted 400 years later, so
        // that none is before zero.
        let (year, month) = match self.month() {
            month @ 3.. => (self.year() + 400, month - 3),
            month => (self.year() + 399, month + 9),
        };
        let days = 365 * year + year / 4 - year / 100 + year / 400;
        let day = (153 * month + 2) / 5 + self.day() - 1;
        (days + day) as i32 - DAYS_OF_400_YEARS as i32 - BEFORE_EPOCH
    }

    /// The date as one word, which is larger for a later date.
    pub(crate) fn word(self) -> u32 {
        self.0
    }

    pub(crate) fn year(self) -> u32 {
        self.0 >> 9
    }

    pub(crate) fn month(self) -> u32 {
        self.0 >> 5 & 15
    }

    pub(crate) fn day(self) -> u32 {
        self.0 & 31
    }

    /// The date as `YYYY-MM-DD`.
    #[inline]
    pub(crate) fn text(self) -> [u8; 10] {
        let (year, month, day) = (self.year(), self.month(), self.day());
        let digit = |number: u32| b'0' + (number % 10) as u8;
        [
            digit(year / 1000),
            digit(year / 100),
            digit(year / 10),
            digit(year),
            b'-',
            digit(month / 10),
            digit(month),
            b'-',
            digit(day / 10),
            digit(day),
        ]
    }
}

/// The days from 0000-03-01 to 1970-01-01.
const BEFORE_EPOCH: i32 = 719_468;
const DAYS_OF_400_YEARS: u32 = 146_097;

/// How many days each month has, in most years. No month has the number zero.
const DAYS: [u32; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

fn is_leap(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// One value, as a calculation uses it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Cell<'a> {
    Null,
    Boolean(bool),
    Int64(i64),
    Decimal(Decimal),
    Date(Day),
    String(&'a str),
    Timestamp(&'a str),
}

impl<'a> Cell<'a> {
    pub(crate) fn is_null(self) -> bool {
        matches!(self, Self::Null)
    }

    pub(crate) fn to_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Boolean(value) => Value::Boolean { value },
            Self::Int64(value) => Value::Int64 {
                value: value.to_smolstr(),
            },
            Self::Decimal(value) => Value::Decimal {
                value: value.to_smolstr(),
            },
            Self::Date(value) => Value::Date {
                value: day_text(value),
            },
            Self::String(value) => Value::String {
                value: value.into(),
            },
            Self::Timestamp(value) => Value::Timestamp {
                value: value.into(),
            },
        }
    }

    /// The cell of a value. None when its text is not that of a value a calculation gives,
    /// which none of a run's own values is.
    pub(crate) fn of(value: impl Into<ValueRef<'a>>) -> Option<Self> {
        Some(match value.into() {
            ValueRef::Null => Self::Null,
            ValueRef::Boolean(value) => Self::Boolean(value),
            ValueRef::Int64(value) => Self::Int64(value.parse().ok()?),
            ValueRef::Decimal(value) => Self::Decimal(Decimal::parse(value).ok()?),
            ValueRef::Date(value) => Self::Date(Day::parse(value.as_bytes())?),
            ValueRef::String(value) => Self::String(value),
            ValueRef::Timestamp(value) => Self::Timestamp(value),
        })
    }
}

/// Add the text of `value` to `to`, and nothing for a missing one.
fn push_text(value: Cell<'_>, to: &mut String) {
    let _ = match value {
        Cell::Null => Ok(()),
        Cell::Boolean(value) => write!(to, "{value}"),
        Cell::Int64(value) => write!(to, "{value}"),
        Cell::Decimal(value) => write!(to, "{value}"),
        Cell::Date(value) => write!(to, "{}", day_text(value)),
        Cell::String(value) | Cell::Timestamp(value) => write!(to, "{value}"),
    };
}

fn day_text(day: Day) -> SmolStr {
    let text = day.text();
    let mut built = SmolStrBuilder::new();
    text.iter().for_each(|&byte| built.push(char::from(byte)));
    built.finish()
}

/// The values of a column. One that is missing has any value here.
#[derive(Debug, Clone)]
pub(crate) enum Cells {
    Boolean(Vec<bool>),
    Int64(Vec<i64>),
    Decimal(Decimals),
    Date(Vec<Day>),
    String(Texts),
    Timestamp(Texts),
}

impl Cells {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Boolean(all) => all.len(),
            Self::Int64(all) => all.len(),
            Self::Decimal(all) => match &all.coefficients {
                Coefficients::Narrow(all) => all.len(),
                Coefficients::Wide(all) => all.len(),
            },
            Self::Date(all) => all.len(),
            Self::String(all) | Self::Timestamp(all) => all.len(),
        }
    }
}

/// Exact decimals. Those of a column mostly have one scale.
#[derive(Debug, Clone)]
pub(crate) struct Decimals {
    pub(crate) coefficients: Coefficients,
    pub(crate) scales: Scales,
}

#[derive(Debug, Clone)]
pub(crate) enum Coefficients {
    Narrow(Vec<i64>),
    Wide(Vec<i128>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scales {
    One(u8),
    Each(Vec<u8>),
}

impl Decimals {
    #[inline]
    pub(crate) fn at(&self, index: usize) -> Decimal {
        Decimal {
            coefficient: match &self.coefficients {
                Coefficients::Narrow(all) => i128::from(all[index]),
                Coefficients::Wide(all) => all[index],
            },
            scale: match &self.scales {
                Scales::One(scale) => *scale,
                Scales::Each(all) => all[index],
            },
        }
    }
}

/// How a source writes a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// As text: a JSON string, a CSV field or a workbook cell that holds a text.
    Text,
    /// As a number, of JSON or in a workbook cell.
    Number,
    /// As `true` or `false`, of JSON or in a workbook cell.
    Boolean,
    /// As a number in a workbook cell that is shown as a date.
    Serial,
    /// As the text of a date or a timestamp in a workbook cell that says it is one.
    Iso,
    /// As 1 or 0, for true or false, in a database that knows only numbers.
    Bit,
    /// As a JSON `null`, as a blank cell, or not at all.
    Null,
}

/// How the values of a column are written in its source.
#[derive(Debug, Clone)]
pub(crate) struct Written {
    /// How most values are written: in this form, as the text of the value or as
    /// [`DateSystem::push_number`] says.
    form: Form,
    /// The text that says a value is missing. None when that is a JSON `null`, or when the
    /// value is not there at all.
    missing: Option<Box<str>>,
    /// Records whose value is written in another way, in order.
    odd: Vec<(u32, Odd)>,
    /// What says more about the cells of a workbook, by the first record it is for. Empty
    /// for other sources.
    sheets: Vec<(u32, SheetColumn)>,
}

/// What `sheets` say about the cell of record `index`.
fn sheet_of(sheets: &[(u32, SheetColumn)], index: usize) -> Option<&SheetColumn> {
    let after = sheets.partition_point(|(first, _)| *first as usize <= index);
    Some(&sheets[after.checked_sub(1)?].1)
}

/// Add to `to` how `value` is written in `form`, when that is the usual way for a cell of a
/// workbook that counts days as `system`, or for a value of another source.
fn push_usual(value: Cell<'_>, form: Form, system: Option<DateSystem>, to: &mut String) {
    match (system, form) {
        (Some(system), Form::Number | Form::Serial) => system.push_number(value, to),
        (_, Form::Bit) => to.push(if let Cell::Boolean(true) = value {
            '1'
        } else {
            '0'
        }),
        _ => push_text(value, to),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Odd {
    form: Form,
    text: Box<str>,
}

/// The values of one field.
#[derive(Debug, Clone)]
pub(crate) struct Column {
    pub(crate) cells: Cells,
    /// Whether each value is missing. None when none is.
    pub(crate) nulls: Option<Vec<bool>>,
    written: Written,
    /// The text of each value, made when something reads the values as texts.
    texts: OnceLock<Texts>,
}

impl Column {
    /// A calculated column, whose values are not written anywhere.
    pub(crate) fn calculated(cells: Cells, nulls: Option<Vec<bool>>) -> Self {
        Self {
            cells,
            nulls,
            written: Written {
                form: Form::Text,
                missing: None,
                odd: Vec::new(),
                sheets: Vec::new(),
            },
            texts: OnceLock::new(),
        }
    }

    #[inline]
    pub(crate) fn is_null(&self, index: usize) -> bool {
        self.nulls.as_ref().is_some_and(|nulls| nulls[index])
    }

    #[inline]
    pub(crate) fn cell(&self, index: usize) -> Cell<'_> {
        if self.is_null(index) {
            return Cell::Null;
        }
        match &self.cells {
            Cells::Boolean(all) => Cell::Boolean(all[index]),
            Cells::Int64(all) => Cell::Int64(all[index]),
            Cells::Decimal(all) => Cell::Decimal(all.at(index)),
            Cells::Date(all) => Cell::Date(all[index]),
            Cells::String(all) => Cell::String(all.at(index)),
            Cells::Timestamp(all) => Cell::Timestamp(all.at(index)),
        }
    }

    /// The value as a [`ValueRef`], whose text the column then holds.
    pub(crate) fn value(&self, index: usize) -> ValueRef<'_> {
        if self.is_null(index) {
            return ValueRef::Null;
        }
        match &self.cells {
            Cells::Boolean(all) => ValueRef::Boolean(all[index]),
            Cells::Int64(_) => ValueRef::Int64(self.texts().at(index)),
            Cells::Decimal(_) => ValueRef::Decimal(self.texts().at(index)),
            Cells::Date(_) => ValueRef::Date(self.texts().at(index)),
            Cells::String(all) => ValueRef::String(all.at(index)),
            Cells::Timestamp(all) => ValueRef::Timestamp(all.at(index)),
        }
    }

    /// The text of each value that is not held as text.
    fn texts(&self) -> &Texts {
        self.texts.get_or_init(|| {
            let mut filling = texts::Filling::default();
            let mut buffer = String::new();
            for index in 0..self.len() {
                buffer.clear();
                push_text(self.cell(index), &mut buffer);
                filling
                    .push(buffer.as_bytes())
                    .expect("the text of a number or a date is short");
            }
            Texts::join(vec![filling])
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.cells.len()
    }

    /// The value as its source writes it. `number` is that of its row in a workbook, whose
    /// sheet may have `formulas`.
    fn original(
        &self,
        index: usize,
        number: u64,
        formulas: Option<&Formulas>,
    ) -> serde_json::Value {
        let odd = &self.written.odd;
        let sheet = sheet_of(&self.written.sheets, index);
        let mut buffer = String::new();
        let (form, text) = match odd.binary_search_by_key(&(index as u32), |(at, _)| *at) {
            Ok(at) => (odd[at].1.form, &*odd[at].1.text),
            Err(_) if self.is_null(index) => match &self.written.missing {
                Some(text) => (Form::Text, &**text),
                None => (Form::Null, ""),
            },
            Err(_) => {
                let form = self.written.form;
                let system = sheet.map(|sheet| sheet.system);
                push_usual(self.cell(index), form, system, &mut buffer);
                (form, buffer.as_str())
            }
        };
        if let Some(sheet) = sheet {
            return sheet.cell(number, (form, text), self.is_decimal(), formulas);
        }
        match form {
            Form::Null => serde_json::Value::Null,
            Form::Text => serde_json::Value::String(text.into()),
            Form::Boolean => serde_json::Value::Bool(text == "true"),
            Form::Number | Form::Bit => {
                serde_json::from_str(text).expect("the text was read as a number")
            }
            Form::Serial | Form::Iso => unreachable!("only a workbook has cells of dates"),
        }
    }

    fn is_decimal(&self) -> bool {
        matches!(self.cells, Cells::Decimal(_))
    }
}

/// Every record of a source, by column.
#[derive(Debug, Clone)]
pub(crate) struct Table {
    names: FieldNames,
    /// One for each name.
    columns: Vec<Arc<Column>>,
    rows: usize,
    places: Places,
}

impl Table {
    pub(crate) fn new(
        names: FieldNames,
        columns: Vec<Column>,
        rows: usize,
        places: Places,
    ) -> Self {
        debug_assert_eq!(names.len(), columns.len());
        debug_assert!(columns.iter().all(|column| column.len() == rows));
        Self {
            names,
            columns: columns.into_iter().map(Arc::new).collect(),
            rows,
            places,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.rows
    }

    pub(crate) fn columns(&self) -> &[Arc<Column>] {
        &self.columns
    }

    pub(crate) fn places(&self) -> &Places {
        &self.places
    }

    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        let found = self.names.binary_search_by(|held| held.as_str().cmp(name));
        found.ok()
    }

    pub(crate) fn column(&self, name: &str) -> Option<&Arc<Column>> {
        self.position(name).map(|at| &self.columns[at])
    }

    /// Record `index` as reading it by itself gives it.
    pub(crate) fn row(&self, index: usize) -> Row {
        let number = self.places.number(index);
        let formulas = self.places.formulas(index);
        Row {
            fields: self.fields(index),
            reference: self.places.reference(index),
            raw: FieldMap::from_values(
                self.names.clone(),
                self.columns
                    .iter()
                    .map(|column| column.original(index, number, formulas))
                    .collect(),
            ),
            field_locations: self.field_locations(index),
        }
    }

    /// Where on its page record `index` is, for each of its fields. All of them can come from
    /// the same place.
    fn field_locations(&self, index: usize) -> Option<FieldLocations> {
        let regions = self.places.regions(index);
        let place = |region: &Region| -> Arc<[FieldLocation]> {
            match *region == Region::NOWHERE {
                true => Arc::new([]),
                false => Arc::new([region.describe()]),
            }
        };
        let mut places: Vec<_> = match regions {
            [] => return None,
            [one] => vec![place(one); self.names.len()],
            each => each.iter().map(place).collect(),
        };
        for (field, region) in self.places.others(index) {
            let own = places[field].iter().cloned();
            places[field] = own.chain([region.describe()]).collect();
        }
        Some(FieldMap::from_values(self.names.clone(), places))
    }

    /// The values of record `index`.
    pub(crate) fn fields(&self, index: usize) -> FieldMap<Value> {
        let values = self.columns.iter().map(|c| c.cell(index).to_value());
        FieldMap::from_values(self.names.clone(), values.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_is_read_as_the_calendar_has_it() {
        let years = ["0000", "0001", "1900", "2000", "2023", "2024", "9999"];
        for year in years {
            for month in 0..=13 {
                for day in 0..=32 {
                    let text = format!("{year}-{month:02}-{day:02}");
                    let expected = year != "0000"
                        && chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d").is_ok();
                    let found = Day::parse(text.as_bytes());
                    assert_eq!(found.is_some(), expected, "{text}");
                    if let Some(found) = found {
                        assert_eq!(found.text(), *text.as_bytes());
                        assert_eq!(day_text(found), text);
                    }
                }
            }
        }
        for text in [
            "",
            "2024-1-01",
            "2024/01/01",
            "2024-01-0a",
            "+024-01-01",
            "2024-01-01 ",
        ] {
            assert_eq!(Day::parse(text.as_bytes()), None, "{text}");
        }
        assert!(Day::parse(b"2023-12-31") < Day::parse(b"2024-01-01"));
    }

    #[test]
    fn a_count_of_days_is_the_date_that_the_calendar_has_there() {
        use chrono::Datelike;
        let first = chrono::NaiveDate::from_ymd_opt(1, 1, 1).unwrap();
        let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
        let before = (first - epoch).num_days() as i32;
        let mut days = before;
        for date in first.iter_days().take_while(|date| date.year() <= 9999) {
            let found = Day::of_epoch(days).unwrap();
            let parts = [found.year(), found.month(), found.day()];
            assert_eq!(parts, [date.year() as u32, date.month(), date.day()]);
            assert_eq!(found.epoch(), days);
            days += 1;
        }
        for outside in [before - 1, days, i32::MIN, i32::MAX] {
            assert_eq!(Day::of_epoch(outside), None, "{outside}");
        }
    }

    #[test]
    fn a_cell_has_the_value_it_was_made_from() {
        let text = |value: &str| SmolStr::from(value);
        let values = [
            Value::Null,
            Value::Boolean { value: true },
            Value::Int64 {
                value: text("-9223372036854775808"),
            },
            Value::Decimal {
                value: text("-0.050"),
            },
            Value::Date {
                value: text("2024-02-29"),
            },
            Value::String { value: text("ü") },
            Value::Timestamp {
                value: text("2024-01-01T00:00:00Z"),
            },
        ];
        for value in &values {
            assert_eq!(Cell::of(value).unwrap().to_value(), *value);
        }
    }
}
