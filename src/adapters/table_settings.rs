//! What a PDF binding says about the tables that it reads: how their lines are found, on which
//! part of which pages, and how their columns are named. This is always compiled, so that a
//! binding is checked the same in every build.
use super::{
    csv_settings::HEADER_ROW,
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    label_settings::{LABELS, STARTS_AT},
    leave_out::{LEAVE_OUT, LeaveOut, STOP_AT},
    page_area::{CROP, IN_ONE, Length, OUTSIDE, PAGES, PageArea, WITHIN, counted, furthest},
};
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};

const VERTICAL: &str = "vertical_strategy";
const HORIZONTAL: &str = "horizontal_strategy";
const SNAP: &str = "snap_tolerance";
const JOIN: &str = "join_tolerance";
const INTERSECTION: &str = "intersection_tolerance";
const MIN_LENGTH: &str = "edge_min_length";
const TABLE_INDEX: &str = "table_index";
const HEADER_ROWS: &str = "header_rows";
const COLUMNS: &str = "columns";
const REPEATED: &str = "repeated_columns";
const WRAPPED: &str = "wrapped_columns";
const UPRIGHT_GUIDES: &str = "explicit_vertical_lines";
const LEVEL_GUIDES: &str = "explicit_horizontal_lines";
const CONTINUATION: &str = "continuation";

/// The settings of tables, beside those that every PDF has.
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
    WRAPPED,
    UPRIGHT_GUIDES,
    LEVEL_GUIDES,
    CONTINUATION,
    STOP_AT,
    LEAVE_OUT,
    LABELS,
    STARTS_AT,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

/// Those whose values the manifest gets from elsewhere.
const DESCRIBED_ELSEWHERE: [&str; 7] = [
    LEAVE_OUT,
    LABELS,
    STARTS_AT,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

names! {
    /// What divides the columns or the rows of a table.
    pub(super) enum TableStrategy {
        /// What is drawn as a line, and the sides of areas that are filled with a color.
        Lines = "lines",
        /// Only what is drawn as a line.
        LinesStrict = "lines_strict",
        /// The free space between texts.
        Text = "text",
        /// The places that the binding gives.
        Explicit = "explicit",
    }
}

names! {
    /// When the first table of a page goes on with the last one of the page before it.
    pub(super) enum Continuation {
        /// Never: each page has tables of its own.
        None = "none",
        /// When it has the same column names.
        RepeatedHeader = "repeated_header",
        /// When its columns are at the same places, with their names or without them.
        SameColumns = "same_columns",
    }
}

impl TableStrategy {
    /// Whether what is drawn on the page divides the cells.
    pub(super) const fn is_drawn(self) -> bool {
        matches!(self, Self::Lines | Self::LinesStrict)
    }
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
    pub(super) area: PageArea,
    /// The number of the table on its page, from 1. All that have the columns when left out.
    pub(super) index: Option<usize>,
    pub(super) naming: Naming,
    /// How the table writes the names of some columns that the recipe reads by other ones.
    pub(super) written: BTreeMap<String, String>,
    /// The columns whose merged cells say the same for every row that they cover.
    pub(super) repeated: Vec<String>,
    /// The columns whose text can go on over several lines of one row. None when the binding
    /// does not say.
    pub(super) wrapped: Option<Vec<String>>,
    /// The places that divide the columns and the rows, with the outer edges, in the units of
    /// the binding. Each is empty unless its strategy is explicit.
    pub(super) upright_guides: Vec<Length>,
    pub(super) level_guides: Vec<Length>,
    pub(super) leave_out: LeaveOut,
    pub(super) continuation: Continuation,
    /// The rows where a table ends, and is not read further.
    pub(super) stop_at: LeaveOut,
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

fn guides(key: &str, value: &Json, units: PageUnits) -> Result<Vec<Length>> {
    let places = value.as_array().into_iter().flatten();
    let places = places.map(Length::from_json).collect::<Option<Vec<_>>>();
    let places = places.filter(|places| {
        places.len() > 1
            && places.is_sorted_by(|a, b| a < b)
            && places.last().is_some_and(|last| last.0 <= furthest(units))
    });
    places.ok_or_else(|| {
        invalid(format!(
            "{key} must be at least two places in {units} in ascending order, with both outer edges, each a whole number or a text such as \"72.5\""
        ))
    })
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
        let (row, rows) = (number(HEADER_ROW)?, number(HEADER_ROWS)?);
        let written = get(COLUMNS).and_then(Json::as_object);
        let written = written.map(written_names).transpose()?;
        let naming = match get(COLUMNS).filter(|_| written.is_none()) {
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
        let names = |key: &str| {
            let names = get(key).map(|value| {
                let names = value.as_array().and_then(|names| {
                    let names = names.iter().map(|name| name.as_str().map(str::to_owned));
                    names.collect::<Option<Vec<_>>>()
                });
                let names = names
                    .ok_or_else(|| invalid(format!("{key} must be a list of column names")))?;
                distinct(key, names.iter().map(String::as_str))?;
                Ok(names)
            });
            names.transpose()
        };
        let guides = |key: &str, strategy: TableStrategy, axis: &str| match get(key) {
            Some(value) if strategy == TableStrategy::Explicit => guides(key, value, units),
            None if strategy == TableStrategy::Explicit => Err(invalid(format!(
                "{axis} is explicit, so {key} must say where the lines are"
            ))),
            Some(_) => Err(invalid(format!("{key} is only for {axis} explicit"))),
            None => Ok(Vec::new()),
        };
        let (vertical, horizontal) = (strategy(VERTICAL)?, strategy(HORIZONTAL)?);
        let continuation = match get(CONTINUATION) {
            None => Continuation::None,
            Some(value) => (value.as_str().and_then(Continuation::named)).ok_or_else(|| {
                let known = Continuation::ALL.iter().map(|each| each.as_str());
                let known = known.collect::<Vec<_>>().join(", ");
                invalid(format!("{CONTINUATION} must be one of {known}"))
            })?,
        };
        let refuse = |keys: &[&str], why: &str| match keys.iter().find(|key| get(key).is_some()) {
            Some(key) => Err(invalid(format!("{key} {why}"))),
            None => Ok(()),
        };
        if !vertical.is_drawn() && !horizontal.is_drawn() {
            let tolerances = [SNAP, JOIN, INTERSECTION, MIN_LENGTH];
            refuse(&tolerances, "is only for a table with drawn lines")?;
        }
        if horizontal == TableStrategy::Text {
            refuse(
                &[HEADER_ROW],
                "is not for rows without lines, where the table starts at the line with the column names",
            )?;
        } else if continuation == Continuation::None {
            refuse(
                &[WRAPPED],
                &format!(
                    "is only for {HORIZONTAL} text or with {CONTINUATION}, as the text between two lines is one row"
                ),
            )?;
        }
        if matches!(naming, Naming::Columns(_)) && continuation == Continuation::RepeatedHeader {
            return Err(invalid(format!(
                "{COLUMNS} says that the table has no names of its own, so {CONTINUATION} cannot be repeated_header"
            )));
        }
        if let Naming::Columns(names) = &naming
            && vertical == TableStrategy::Text
            && names.len() < 2
        {
            return Err(invalid(format!(
                "{COLUMNS} must name at least two columns, as there is no space between those of one"
            )));
        }
        let mut settings = Self {
            vertical,
            horizontal,
            snap: tolerance(SNAP)?,
            join: tolerance(JOIN)?,
            intersection: tolerance(INTERSECTION)?,
            min_length: tolerance(MIN_LENGTH)?,
            area: PageArea::from_binding(binding, units)?,
            index: number(TABLE_INDEX)?,
            naming,
            written: written.unwrap_or_default(),
            repeated: names(REPEATED)?.unwrap_or_default(),
            wrapped: names(WRAPPED)?,
            upright_guides: guides(UPRIGHT_GUIDES, vertical, VERTICAL)?,
            level_guides: guides(LEVEL_GUIDES, horizontal, HORIZONTAL)?,
            leave_out: LeaveOut::from_binding(binding)?,
            continuation,
            stop_at: LeaveOut::stops(binding)?,
            described: Vec::new(),
        };
        if let Naming::Columns(names) = &settings.naming {
            let mut used = settings.named_columns();
            let is_known = |name: &str| names.iter().flatten().any(|known| known == name);
            if let Some(name) = used.find(|name| !is_known(name)) {
                return Err(invalid(format!("{name} is not one of the {COLUMNS}")));
            }
        }
        settings.described = settings.with_defaults(binding);
        Ok(settings)
    }

    /// How the table writes the name of a column that the recipe reads.
    pub(super) fn heading<'n>(&'n self, name: &'n str) -> &'n str {
        self.written.get(name).map_or(name, String::as_str)
    }

    /// The columns that the binding itself names, beside those that the recipe reads.
    pub(super) fn named_columns(&self) -> impl Iterator<Item = &str> {
        let lists = self.repeated.iter().chain(self.wrapped.iter().flatten());
        let lists = lists.map(String::as_str).chain(self.leave_out.columns());
        lists.chain(self.stop_at.columns())
    }

    /// Every setting that has a value, also where the binding leaves it out.
    fn with_defaults(&self, binding: &Binding) -> Vec<(&'static str, Json)> {
        let known = TABLE_SETTINGS.iter();
        let known = known.filter(|key| !DESCRIBED_ELSEWHERE.contains(key));
        let named = matches!(self.naming, Naming::Columns(_));
        let has_lines = self.vertical.is_drawn() || self.horizontal.is_drawn();
        let value = |key: &&'static str| {
            let value = match binding.settings.get(*key) {
                Some(value) => value.clone(),
                None => match *key {
                    VERTICAL | HORIZONTAL => json!(TableStrategy::Lines),
                    SNAP | JOIN | INTERSECTION | MIN_LENGTH if has_lines => json!(3),
                    HEADER_ROW if self.horizontal == TableStrategy::Text => return None,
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
}

fn written_names(names: &serde_json::Map<String, Json>) -> Result<BTreeMap<String, String>> {
    let names = names.iter().map(|(name, heading)| {
        let heading = heading.as_str().filter(|text| {
            !text.is_empty() && text.trim() == *text
        });
        let heading = heading.ok_or_else(|| {
            invalid(format!(
                "{COLUMNS} must say how the table writes the name of {name}, as a text that does not start or end with a space"
            ))
        })?;
        Ok((name.clone(), heading.to_owned()))
    });
    names.collect()
}

fn columns(value: &Json) -> Result<Vec<Option<String>>> {
    let wrong = || {
        invalid(format!(
            "{COLUMNS} must be a list with the name of each column of the table from the left, or null for one that is not read, or map names of the recipe to those of the table"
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
