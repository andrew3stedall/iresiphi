//! What a PDF binding says about the tables that it reads: how their lines are found, on which
//! part of which pages, and how their columns are named. This is always compiled, so that a
//! binding is checked the same in every build.
use super::{
    csv_settings::HEADER_ROW,
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    leave_out::{LEAVE_OUT, LeaveOut},
};
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;

const VERTICAL: &str = "vertical_strategy";
const HORIZONTAL: &str = "horizontal_strategy";
const SNAP: &str = "snap_tolerance";
const JOIN: &str = "join_tolerance";
const INTERSECTION: &str = "intersection_tolerance";
const MIN_LENGTH: &str = "edge_min_length";
const PAGES: &str = "pages";
const CROP: &str = "crop";
const WITHIN: &str = "within_bbox";
const OUTSIDE: &str = "outside_bbox";
const TABLE_INDEX: &str = "table_index";
const HEADER_ROWS: &str = "header_rows";
const COLUMNS: &str = "columns";
const REPEATED: &str = "repeated_columns";

/// The settings that only tables have.
pub(super) const TABLE_SETTINGS: &[&str] = &[
    VERTICAL,
    HORIZONTAL,
    SNAP,
    JOIN,
    INTERSECTION,
    MIN_LENGTH,
    PAGES,
    CROP,
    WITHIN,
    OUTSIDE,
    TABLE_INDEX,
    HEADER_ROW,
    HEADER_ROWS,
    COLUMNS,
    REPEATED,
    LEAVE_OUT,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

/// Those whose values the manifest gets from elsewhere.
const DESCRIBED_ELSEWHERE: [&str; 5] = [
    LEAVE_OUT,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

names! {
    /// What counts as a line between the cells of a table.
    pub(super) enum TableStrategy {
        /// What is drawn as a line, and the sides of areas that are filled with a color.
        Lines = "lines",
        /// Only what is drawn as a line.
        LinesStrict = "lines_strict",
    }
}

/// How many of what a [`Length`] counts make a point, or a whole side of the page.
pub(super) const IN_ONE: i64 = 1_000_000;

/// An exact length: millionths of a point, or of a side of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Length(pub(super) i64);

impl Length {
    /// A whole number, or a decimal number as a text. Binary numbers are refused, as in every
    /// other setting, because 0.1 is none of them.
    fn from_json(value: &Json) -> Option<Self> {
        let text = match value {
            Json::Number(number) => number.as_u64()?.to_string(),
            Json::String(text) => text.clone(),
            _ => return None,
        };
        let (whole, part) = text.split_once('.').unwrap_or((&text, "0"));
        let is_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if !is_digits(whole) || !is_digits(part) || part.len() > 6 {
            return None;
        }
        let whole = whole.parse::<i64>().ok()?.checked_mul(IN_ONE)?;
        let part = format!("{part:0<6}").parse::<i64>().ok()?;
        whole.checked_add(part).map(Self)
    }
}

/// Pages that follow each other, by their numbers from 1. Without a last one they go to the end
/// of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageRange {
    first: usize,
    last: Option<usize>,
}

/// How the columns of a table get their names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Naming {
    /// From some of its rows, of which the first is this one, counted from 1.
    Header { row: usize, rows: usize },
    /// From the binding, by their position. A column without a name is not read.
    Columns(Vec<Option<String>>),
}

/// What a binding says about the tables of a PDF.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) struct TableSettings {
    pub(super) vertical: TableStrategy,
    pub(super) horizontal: TableStrategy,
    /// Lines this close beside each other are one.
    pub(super) snap: Tolerance,
    /// Lines on one line with a gap up to this are one.
    pub(super) join: Tolerance,
    /// How far a line may end before the one that it meets, or go beyond it.
    pub(super) intersection: Tolerance,
    /// Shorter lines do not count.
    pub(super) min_length: Tolerance,
    pages: Vec<PageRange>,
    /// The left, top, right and bottom edges of each of these, in the units of the binding.
    pub(super) crop: Option<[Length; 4]>,
    pub(super) within: Option<[Length; 4]>,
    pub(super) outside: Option<[Length; 4]>,
    /// The number of the table on its page, from 1. All that have the columns when left out.
    pub(super) index: Option<usize>,
    pub(super) naming: Naming,
    /// The columns whose merged cells say the same for every row that they cover.
    pub(super) repeated: Vec<String>,
    pub(super) leave_out: LeaveOut,
    described: Vec<(&'static str, Json)>,
}

/// A distance in points up to which lines are not exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tolerance(pub(super) Length);

impl Default for Tolerance {
    fn default() -> Self {
        Self(Length(3 * IN_ONE))
    }
}

fn invalid(message: impl Into<String>) -> Error {
    err("INVALID_BINDING", message.into())
}

fn counted(value: &Json) -> Option<usize> {
    let count = value.as_u64().filter(|count| *count > 0)?;
    // More than any page has, and small enough to add to.
    usize::try_from(count)
        .ok()
        .filter(|count| *count <= 1 << 32)
}

fn page_range(value: &Json) -> Option<PageRange> {
    if let Some(page) = counted(value) {
        return Some(PageRange {
            first: page,
            last: Some(page),
        });
    }
    let number = |text: &str| counted(&json!(text.parse::<u64>().ok()?));
    let (first, last) = value.as_str()?.split_once('-')?;
    let first = number(first)?;
    let last = match last {
        "" => None,
        last => Some(number(last).filter(|last| *last >= first)?),
    };
    Some(PageRange { first, last })
}

fn pages(value: &Json) -> Result<Vec<PageRange>> {
    let wrong = || {
        invalid(format!(
            "{PAGES} must be a list of page numbers from 1 and ranges such as \"3-5\" or \"7-\", in ascending order and each page once"
        ))
    };
    let ranges = value.as_array().filter(|ranges| !ranges.is_empty());
    let ranges = ranges.ok_or_else(wrong)?.iter().map(page_range);
    let ranges = ranges.collect::<Option<Vec<_>>>().ok_or_else(wrong)?;
    let follow = |pair: &[PageRange]| pair[0].last.is_some_and(|last| last < pair[1].first);
    match ranges.windows(2).all(follow) {
        true => Ok(ranges),
        false => Err(wrong()),
    }
}

fn corners(key: &str, value: &Json, units: PageUnits) -> Result<[Length; 4]> {
    let most = match units {
        PageUnits::Points => i64::from(i32::MAX / PageUnits::Points.in_one()) * IN_ONE,
        PageUnits::Normalized => IN_ONE,
    };
    let edges = value
        .as_array()
        .into_iter()
        .flatten()
        .map(Length::from_json);
    let edges = edges.collect::<Option<Vec<_>>>().unwrap_or_default();
    match <[Length; 4]>::try_from(edges) {
        Ok([x0, y0, x1, y1]) if x0 < x1 && y0 < y1 && x1.0 <= most && y1.0 <= most => {
            Ok([x0, y0, x1, y1])
        }
        _ => Err(invalid(format!(
            "{key} must be the left, top, right and bottom edge of a box in {units} from the top left of the page, each a whole number or a text such as \"72.5\""
        ))),
    }
}

/// Names that are each there once, and are not blank.
fn distinct<'n>(key: &str, names: impl IntoIterator<Item = &'n str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        if name.trim() != name || name.is_empty() {
            return Err(invalid(format!(
                "{key} has a name that is blank, or that starts or ends with a space"
            )));
        }
        if !seen.insert(name) {
            return Err(invalid(format!("{key} names {name} twice")));
        }
    }
    Ok(())
}

impl TableSettings {
    pub(super) fn from_binding(binding: &Binding, units: PageUnits) -> Result<Self> {
        let get = |key: &str| binding.settings.get(key);
        let strategy = |key: &str| match get(key) {
            None => Ok(TableStrategy::Lines),
            Some(value) => (value.as_str().and_then(TableStrategy::named)).ok_or_else(|| {
                let known: Vec<_> = TableStrategy::ALL
                    .iter()
                    .map(|each| each.as_str())
                    .collect();
                invalid(format!("{key} must be one of {}", known.join(", ")))
            }),
        };
        let tolerance = |key: &str| {
            match get(key) {
            None => Ok(Tolerance::default()),
            Some(value) => Length::from_json(value)
                .filter(|length| length.0 <= 100 * IN_ONE)
                .map(Tolerance)
                .ok_or_else(|| {
                    invalid(format!(
                        "{key} must be from 0 to 100 points, as a whole number or a text such as \"2.5\""
                    ))
                }),
        }
        };
        let number = |key: &str| {
            let value = get(key).map(|value| {
                counted(value).ok_or_else(|| invalid(format!("{key} must be a number from 1")))
            });
            value.transpose()
        };
        let area = |key: &str| get(key).map(|value| corners(key, value, units)).transpose();
        let (row, rows) = (number(HEADER_ROW)?, number(HEADER_ROWS)?);
        let naming = match get(COLUMNS) {
            None => Naming::Header {
                row: row.unwrap_or(1),
                rows: rows.unwrap_or(1),
            },
            Some(_) if row.is_some() || rows.is_some() => {
                return Err(invalid(format!(
                    "{COLUMNS} says that the table has no names of its own, so it does not go with {HEADER_ROW} or {HEADER_ROWS}"
                )));
            }
            Some(value) => Naming::Columns(columns(value)?),
        };
        let repeated = match get(REPEATED) {
            None => Vec::new(),
            Some(value) => {
                let names = value.as_array().and_then(|names| {
                    let names = names.iter().map(|name| name.as_str().map(str::to_owned));
                    names.collect::<Option<Vec<_>>>()
                });
                names
                    .ok_or_else(|| invalid(format!("{REPEATED} must be a list of column names")))?
            }
        };
        distinct(REPEATED, repeated.iter().map(String::as_str))?;
        let mut settings = Self {
            vertical: strategy(VERTICAL)?,
            horizontal: strategy(HORIZONTAL)?,
            snap: tolerance(SNAP)?,
            join: tolerance(JOIN)?,
            intersection: tolerance(INTERSECTION)?,
            min_length: tolerance(MIN_LENGTH)?,
            pages: get(PAGES).map(pages).transpose()?.unwrap_or_default(),
            crop: area(CROP)?,
            within: area(WITHIN)?,
            outside: area(OUTSIDE)?,
            index: number(TABLE_INDEX)?,
            naming,
            repeated,
            leave_out: LeaveOut::from_binding(binding)?,
            described: Vec::new(),
        };
        if let Naming::Columns(names) = &settings.naming {
            let own = settings.leave_out.columns();
            let mut used = own.chain(settings.repeated.iter().map(String::as_str));
            let is_known = |name: &str| names.iter().flatten().any(|known| known == name);
            if let Some(name) = used.find(|name| !is_known(name)) {
                return Err(invalid(format!("{name} is not one of the {COLUMNS}")));
            }
        }
        settings.described = settings.with_defaults(binding);
        Ok(settings)
    }

    /// Every setting that has a value, also where the binding leaves it out.
    fn with_defaults(&self, binding: &Binding) -> Vec<(&'static str, Json)> {
        let known = TABLE_SETTINGS.iter();
        let known = known.filter(|key| !DESCRIBED_ELSEWHERE.contains(key));
        let named = matches!(self.naming, Naming::Columns(_));
        let value = |key: &&'static str| {
            let value = match binding.settings.get(*key) {
                Some(value) => value.clone(),
                None => match *key {
                    VERTICAL | HORIZONTAL => json!(TableStrategy::Lines),
                    SNAP | JOIN | INTERSECTION | MIN_LENGTH => json!(3),
                    HEADER_ROW | HEADER_ROWS if !named => json!(1),
                    _ => return None,
                },
            };
            Some((*key, value))
        };
        known.filter_map(value).collect()
    }

    pub(super) fn describe(&self) -> &[(&'static str, Json)] {
        &self.described
    }

    /// Whether the page at a position is read.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn reads_page(&self, page: usize) -> bool {
        let has = |range: &PageRange| {
            range.first <= page + 1 && range.last.is_none_or(|last| page < last)
        };
        self.pages.is_empty() || self.pages.iter().any(has)
    }

    /// The last page that a file must have.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn last_page(&self) -> usize {
        let named = self.pages.iter().filter_map(|range| range.last);
        named.max().unwrap_or(0)
    }
}

fn columns(value: &Json) -> Result<Vec<Option<String>>> {
    let wrong = || {
        invalid(format!(
            "{COLUMNS} must be a list with the name of each column of the table from the left, or null for one that is not read"
        ))
    };
    let names = value.as_array().ok_or_else(wrong)?.iter().map(|name| {
        let text = name.as_str().map(|name| Some(name.to_owned()));
        text.or_else(|| name.is_null().then_some(None))
    });
    let names = names.collect::<Option<Vec<_>>>().ok_or_else(wrong)?;
    if names.iter().all(Option::is_none) {
        return Err(wrong());
    }
    distinct(COLUMNS, names.iter().flatten().map(String::as_str))?;
    Ok(names)
}
