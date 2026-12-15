//! Date operations of an expression: move a date by days or months, and count the days
//! between two. A date is a calendar day, with no time or time zone.
use crate::model::{Error, Phase, Result};
use chrono::{Datelike, Months, NaiveDate, TimeDelta};
use smol_str::{SmolStr, ToSmolStr};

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
