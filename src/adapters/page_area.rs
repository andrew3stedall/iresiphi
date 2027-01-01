//! Which pages of a PDF a binding reads, and which part of them, for its tables and for the
//! labels of a document. Lengths are exact, and are counted in the units of the binding. This is
//! always compiled, so that a binding is checked the same in every build.
use super::err;
use crate::columns::PageUnits;
use crate::model::*;
use serde_json::{Value as Json, json};

pub(super) const PAGES: &str = "pages";
pub(super) const CROP: &str = "crop";
pub(super) const WITHIN: &str = "within_bbox";
pub(super) const OUTSIDE: &str = "outside_bbox";

/// How many of what a [`Length`] counts make a point, or a whole side of the page.
pub(super) const IN_ONE: i64 = 1_000_000;

/// An exact length: millionths of a point, or of a side of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Length(pub(super) i64);

impl Length {
    /// A whole number, or a decimal number as a text. Binary numbers are refused, as in every
    /// other setting, because 0.1 is none of them.
    pub(super) fn from_json(value: &Json) -> Option<Self> {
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

    /// The same, which can also be before what it is counted from.
    pub(super) fn signed(value: &Json) -> Option<Self> {
        let text = match value {
            Json::Number(number) => number.as_i64()?.to_string(),
            Json::String(text) => text.clone(),
            _ => return None,
        };
        match text.strip_prefix('-') {
            Some(text) => Self::from_json(&json!(text)).map(|length| Self(-length.0)),
            None => Self::from_json(&json!(text)),
        }
    }
}

/// Pages that follow each other, by their numbers from 1. Without a last one they go to the end
/// of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageRange {
    first: usize,
    last: Option<usize>,
}

fn invalid(message: impl Into<String>) -> Error {
    err("INVALID_BINDING", message.into())
}

pub(super) fn counted(value: &Json) -> Option<usize> {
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

pub(super) fn corners(key: &str, value: &Json, units: PageUnits) -> Result<[Length; 4]> {
    let most = furthest(units);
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

/// The furthest that a place can be from the top left of the page.
pub(super) fn furthest(units: PageUnits) -> i64 {
    match units {
        PageUnits::Points => i64::from(i32::MAX / PageUnits::Points.in_one()) * IN_ONE,
        PageUnits::Normalized => IN_ONE,
    }
}

/// The pages that a binding reads, and the part of each.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
#[derive(Default)]
pub(super) struct PageArea {
    pages: Vec<PageRange>,
    /// The left, top, right and bottom edges of each of these, in the units of the binding.
    pub(super) crop: Option<[Length; 4]>,
    pub(super) within: Option<[Length; 4]>,
    pub(super) outside: Option<[Length; 4]>,
}

impl PageArea {
    pub(super) fn from_binding(binding: &Binding, units: PageUnits) -> Result<Self> {
        let get = |key: &str| binding.settings.get(key);
        let area = |key: &str| get(key).map(|value| corners(key, value, units)).transpose();
        Ok(Self {
            pages: get(PAGES).map(pages).transpose()?.unwrap_or_default(),
            crop: area(CROP)?,
            within: area(WITHIN)?,
            outside: area(OUTSIDE)?,
        })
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
