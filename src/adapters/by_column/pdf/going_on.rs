//! Join the parts of a table that goes on over several pages. Pages are drawn on several
//! threads, and what they have is put together here one page after another. A part is only
//! joined where the rule of the binding holds, and the last record of a page waits for the next
//! one, as its text can go on there.
use super::super::super::table_settings::{Continuation, Naming, TableSettings, TableStrategy};
use super::super::super::{TablesRead, budgets::limit};
use super::super::Checked;
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::takes::Take;
use super::aligned::{Columns, are_same};
use super::document::Seen;
use super::gutters::Extent;
use super::headings::{Box4, Heading};
use super::invalid;
use super::tables::{Found, Part, Table, of_page};
use crate::columns::{Form, PageUnits, Region};
use crate::model::*;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// The last table that was read, which the next page can go on with.
pub(super) struct Before {
    names: Vec<Option<String>>,
    headings: Vec<Heading>,
    edges: Vec<i64>,
    extent: Extent,
    /// The position of the page where it starts, and its number there.
    pub(super) origin: (usize, u32),
    /// How many rows it has so far, with its names once.
    pub(super) rows: usize,
    /// What the columns that repeat had last, and where.
    pub(super) carried: Vec<Option<(String, Region)>>,
    /// Whether text above the line with the other values belongs to a row.
    pub(super) has_above: bool,
    pub(super) has_records: bool,
}

impl Before {
    pub(super) fn new(table: &Table, origin: (usize, u32)) -> Self {
        Self {
            names: table.names.clone(),
            headings: table.headings.clone(),
            edges: table.grid.xs.clone(),
            extent: table.extent.clone(),
            origin,
            rows: 0,
            carried: Vec::new(),
            has_above: false,
            has_records: false,
        }
    }

    fn fits(&self, lines: &[Vec<Box4>]) -> bool {
        seems_to_go_on(&self.extent, lines)
    }
}

/// Whether so many of `lines` are like rows of a table that they can be of it. Two columns are
/// not enough to tell that by one line.
pub(super) fn seems_to_go_on(extent: &Extent, lines: &[Vec<Box4>]) -> bool {
    let least = if extent.edges.len() > 3 { 1 } else { 2 };
    let rows = lines.iter().filter(|line| extent.has_row(line));
    rows.take(least).count() == least
}

/// How a table goes on with the one before.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Joined {
    WithNames,
    WithoutNames,
}

/// What is needed to look at a page again.
pub(super) struct Again<'a> {
    pub(super) seen: &'a Seen,
    pub(super) settings: &'a TableSettings,
    pub(super) wanted: &'a BTreeSet<&'a str>,
    pub(super) units: PageUnits,
    pub(super) limits: &'a Limits,
    pub(super) cancel: &'a AtomicBool,
}

impl Again<'_> {
    pub(super) fn find(&self, part: Part<'_>) -> Result<Found> {
        of_page(
            self.seen,
            self.settings,
            self.wanted,
            part,
            self.units,
            self.limits,
            self.cancel,
        )
    }

    /// What is `found` on a page after one with the table `before`. Without lines, text can only
    /// be put in the columns of that table once they are known.
    pub(super) fn after(&self, found: Found, before: &Before) -> Result<Found> {
        let settings = self.settings;
        let of_text = |strategy| strategy == TableStrategy::Text;
        if !of_text(settings.vertical) && !of_text(settings.horizontal) {
            return Ok(found);
        }
        let named = (found.tables.iter()).position(|table| table.names == before.names);
        let is_drawn = settings.vertical.is_drawn();
        let seems_to = match is_drawn || !of_text(settings.horizontal) {
            true => named.is_none(),
            false => before.fits(&found.lines),
        };
        let has_names = matches!(settings.naming, Naming::Header { .. });
        if settings.continuation == Continuation::SameColumns && has_names && seems_to {
            let columns = Columns {
                names: &before.names,
                headings: &before.headings,
                extent: &before.extent,
            };
            let again = self.find(Part {
                before: Some(&columns),
                is_one: true,
            })?;
            if again.tables.first().is_some_and(|table| table.goes_on) {
                return Ok(Found {
                    lines: Vec::new(),
                    ..again
                });
            }
        }
        if settings.continuation == Continuation::SameColumns
            && has_names
            && !is_drawn
            && named.is_none()
        {
            let wrapped = settings.wrapped.iter().flatten();
            let goes_on = wrapped.filter_map(|name| {
                let mut names = before.names.iter();
                names.position(|own| own.as_ref() == Some(name))
            });
            let goes_on: BTreeSet<usize> = goes_on.collect();
            let mut lines = found.lines.iter();
            if lines.any(|line| before.extent.may_have(line, &goes_on)) {
                return Err(invalid("text is where the columns of the table before it are, but no line has enough texts to tell that the table goes on")
                    .with_remediation("Look at the page. If it is not of the table, leave the page out with pages, or the text with crop. A total that ends the table can be named in stop_at when it is on the page before."));
            }
        }
        // Text above the first row can be of the last one before the page break.
        match named.map(|at| (at, found.tables[at].leads)) {
            Some((0, true)) => self.find(Part {
                before: None,
                is_one: true,
            }),
            Some((_, true)) => Err(unclear()),
            _ => Ok(found),
        }
    }

    /// Whether `table` goes on with the one before. If so, it gets the names of that.
    pub(super) fn join(&self, table: &mut Table, before: &Before) -> Result<Option<Joined>> {
        let rule = self.settings.continuation;
        if rule == Continuation::None || table.grid.columns() != before.names.len() {
            return Ok(None);
        }
        if table.goes_on {
            self.check_names(table)?;
            return Ok(Some(Joined::WithoutNames));
        }
        let snap = self.settings.snap.0.0 / 100;
        let places = |headings: &[Heading]| -> Vec<i64> {
            headings.iter().map(|heading| heading.from).collect()
        };
        let is_same = match table.headings.is_empty() {
            true => are_same(&table.grid.xs, &before.edges, snap),
            false => are_same(&places(&table.headings), &places(&before.headings), snap),
        };
        let fits = rule == Continuation::RepeatedHeader || is_same;
        let is_text = self.settings.horizontal == TableStrategy::Text;
        let has_own = table.headings.is_empty() && !is_text;
        if let Naming::Header { row, rows } = self.settings.naming
            && has_own
            && table.names != before.names
        {
            // What is above the names on the first page need not be there again.
            let (names, start) = (std::mem::take(&mut table.names), table.start);
            let uneven = std::mem::take(&mut table.uneven);
            for row in 1..row {
                table.name_from(row, rows, self.limits.field_bytes)?;
                if table.names == before.names {
                    break;
                }
            }
            if table.names != before.names {
                (table.names, table.start, table.uneven) = (names, start, uneven);
            }
        }
        if table.names == before.names {
            let named = match self.settings.naming {
                Naming::Header { .. } => Joined::WithNames,
                Naming::Columns(_) => Joined::WithoutNames,
            };
            return Ok(fits.then_some(named));
        }
        if rule != Continuation::SameColumns || !is_same || !has_own {
            return Ok(None);
        }
        table.go_on(&before.names);
        self.check_names(table)?;
        Ok(Some(Joined::WithoutNames))
    }

    /// Refuse rows at the top of a table without names that have some of them: these are names
    /// that changed, and no record.
    fn check_names(&self, table: &Table) -> Result<()> {
        let Naming::Header { row, rows } = self.settings.naming else {
            return Ok(());
        };
        let named = table.names.iter().flatten().count();
        let least = if named > 2 { 2 } else { 1 };
        for at in 0..(row - 1 + rows).min(table.end) {
            let names = table.names.iter().enumerate();
            let same = names.filter(|(column, name)| {
                name.as_deref().is_some_and(|name| {
                    let own = table.raw(at, *column);
                    let last = name.rsplit(" / ").next();
                    !own.is_empty() && (own == name || Some(own) == last)
                })
            });
            if same.count() >= least {
                return Err(invalid(
                    "the first rows have some of the names of the table before, but not all",
                )
                .with_remediation("Look at the page. If its table is another one, leave it out with pages, or read it with a source of its own."));
            }
        }
        Ok(())
    }
}

fn unclear() -> Error {
    invalid("it is not clear whether text at the top of the page belongs to the row below it or to the last one of the page before")
        .with_remediation("Look at the pages. Read each of them by itself with continuation none, or say where the rows are with horizontal_strategy explicit.")
}

/// How many tables were joined, and where they stopped.
#[derive(Default)]
pub(super) struct Counts {
    pub(super) parts: usize,
    pub(super) headers: usize,
    pub(super) rows: usize,
    pub(super) lines_above: usize,
    pub(super) stopped: usize,
    pub(super) stopped_rows: usize,
}

impl Counts {
    pub(super) fn append(&mut self, later: &Self) {
        self.parts += later.parts;
        self.headers += later.headers;
        self.rows += later.rows;
        self.lines_above += later.lines_above;
        self.stopped += later.stopped;
        self.stopped_rows += later.stopped_rows;
    }

    /// What the manifest says of them, where the binding asks for it.
    pub(super) fn describe(&self, settings: &TableSettings) -> TablesRead {
        let joins = settings.continuation != Continuation::None;
        let of_text =
            settings.vertical == TableStrategy::Text || settings.horizontal == TableStrategy::Text;
        let stops = !settings.stop_at.is_empty();
        TablesRead {
            continued_parts: joins.then_some(self.parts),
            repeated_headers: joins.then_some(self.headers),
            joined_rows: joins.then_some(self.rows),
            lines_above: (joins && of_text).then_some(self.lines_above),
            stopped: stops.then_some(self.stopped),
            stopped_rows: stops.then_some(self.stopped_rows),
            ..TablesRead::default()
        }
    }
}

/// A record that can still go on.
pub(super) struct Pending {
    /// The position of its page, the number of its table there, and that of its row.
    pub(super) place: (usize, u32, usize),
    /// The column of each field, if it has one, and what the field reads.
    pub(super) fields: Vec<(Option<usize>, Option<String>)>,
    /// Where each field is, when that is kept.
    pub(super) regions: Vec<Region>,
    pub(super) others: Vec<(usize, Region)>,
}

impl Pending {
    /// Add the rest of what it has in some columns, which is on another page: for each of them
    /// its text and place, and the place of the whole row.
    pub(super) fn go_on(
        &mut self,
        rest: &[(usize, &str, Region)],
        row: Region,
        longest: usize,
    ) -> Result<()> {
        for (at, (column, text)) in self.fields.iter_mut().enumerate() {
            let Some(column) = column else {
                if !self.regions.is_empty() {
                    self.others.push((at, row));
                }
                continue;
            };
            let own = rest.iter().find(|(own, ..)| own == column);
            let Some((_, more, region)) = own else {
                continue;
            };
            match text {
                Some(text) => {
                    limit(text.len() + 1 + more.len() <= longest, "PDF field bytes")?;
                    text.push(' ');
                    text.push_str(more);
                    if !self.regions.is_empty() {
                        self.others.push((at, *region));
                    }
                }
                None => {
                    *text = Some((*more).to_owned());
                    if let Some(own) = self.regions.get_mut(at) {
                        *own = *region;
                    }
                }
            }
        }
        Ok(())
    }
}

/// How far a source is with the tables that go on.
#[derive(Default)]
pub(super) struct Going {
    pub(super) before: Option<Before>,
    pending: Option<Pending>,
    /// The page and table of the last record that was given on.
    around: Option<(usize, u32)>,
}

impl Going {
    /// Give the record that waited on, and let this one wait.
    pub(super) fn next(
        &mut self,
        record: Option<Pending>,
        records: &mut OneByOne<'_, '_>,
    ) -> Checked<()> {
        let Some(own) = std::mem::replace(&mut self.pending, record) else {
            return Ok(());
        };
        let (page, table, row) = own.place;
        if self.around.replace((page, table)) != Some((page, table)) {
            records.within(&[page as u32, table]);
        }
        records.number(row as u64 + 1);
        for region in own.regions {
            records.region(region);
        }
        // In the order of the fields, whatever the order in which they were found.
        for (field, region) in own.others {
            records.other_region(field, region);
        }
        records.record(After::Every, |at, take| {
            add(take, own.fields[at].1.as_deref()).map_err(Wrong::Value)
        })
    }

    /// The record that waits, if the rest of one can only be of that.
    pub(super) fn last(&mut self, before: &Before, has_above: bool) -> Result<&mut Pending> {
        let is_clear = before.has_records && !before.has_above && !has_above;
        let pending = self.pending.as_mut().filter(|_| is_clear);
        pending.ok_or_else(unclear)
    }
}

/// Add what a cell says. One without text holds nothing, as in a workbook.
fn add(take: &mut Take<'_>, text: Option<&str>) -> Checked<()> {
    match text.filter(|text| !text.is_empty()) {
        Some(text) => take.text(text.as_bytes(), Form::Text),
        None => take.missing(None),
    }
}
