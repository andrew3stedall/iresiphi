//! The tables on a page: the text of their cells, the names of their columns, and what each of
//! their rows is. What a merged cell says stands in the first row and column that it covers, and
//! in the others only where the binding asks for it, so that no amount counts twice.
use super::super::super::table_settings::{Naming, TableSettings, TableStrategy, Tolerance};
use super::super::super::{
    budgets::limit,
    leave_out::{LeaveOut, NotRecords},
};
use super::aligned::{Columns, Finder, Shape, boxes, says};
use super::area::{Area, box_of, middle};
use super::document::Seen;
use super::frame::{Frame, from_ticks};
use super::grid::{Exactness, Grid, Work, grids};
use super::gutters::{Extent, OVERHANG, is_close};
use super::headings::{Box4, Heading, Line, Names, lines};
use super::invalid;
use super::words::Word;
use crate::columns::{PageUnits, Region};
use crate::model::*;
use hayro_interpret::kurbo::Rect;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// How many times a word may be looked at for tables that are inside each other, for each unit of
/// the limit on the work of a page.
const LOOKS: usize = 16;

/// A table of a page.
pub(super) struct Table {
    /// Its number on the page, from 1.
    pub(super) number: u32,
    pub(super) grid: Grid,
    /// The text of each cell.
    texts: Vec<String>,
    /// The rows with a word that is in none of the cells.
    lost: BTreeSet<usize>,
    /// The row, and the first and last column, of each word that goes over a line between them.
    crossing: Vec<(usize, usize, usize)>,
    /// The same for texts of two columns that are so close that they can be one.
    touching: Vec<(usize, usize, usize)>,
    /// The rows with a word beside the table, where no line says that it is not of it.
    beside: BTreeSet<usize>,
    /// The rows with text in one column only, which can go on with another row.
    alone: BTreeSet<usize>,
    /// Where the value of each column that repeats comes from, row by row.
    above: Vec<Option<Vec<Option<Above>>>>,
    /// What the columns that repeat had last on the page before, and where.
    carried: Vec<Option<(String, Region)>>,
    /// Whether lines of text or given places divide its cells, so that a merged one looks empty.
    is_drawn: bool,
    /// How many lines of text below it are not read.
    pub(super) below: usize,
    /// Whether the names of its columns are only proposed.
    pub(super) is_proposed: bool,
    /// Where its names are, when only space divides its columns.
    pub(super) headings: Vec<Heading>,
    pub(super) extent: Extent,
    /// Whether it was found without names, as going on with a table before.
    pub(super) goes_on: bool,
    /// Whether text that can go on is above the first row, and above another one.
    pub(super) leads: bool,
    pub(super) has_above: bool,
    /// How many lines of text above it are not read, for one that goes on.
    pub(super) lines_above: usize,
    /// Whether the binding says that it ends in it or below it, and how many rows are not read
    /// because of that.
    pub(super) is_stopped: bool,
    pub(super) stopped: usize,
    /// The first row that is a record, and the place after the last one that is read.
    pub(super) start: usize,
    pub(super) end: usize,
    /// The name of each column, if it has one.
    pub(super) names: Vec<Option<String>>,
    /// The columns with a heading that goes beyond the rows with the names.
    pub(super) uneven: Vec<usize>,
}

/// Where the value of a column that repeats comes from.
#[derive(Clone, Copy)]
enum Above {
    Cell(usize),
    /// From the page before.
    Before,
}

/// What a row of a table is.
pub(super) enum Kind {
    Record,
    /// The binding says that it is none.
    LeftOut,
    /// There is a gap in the table.
    Nothing,
    /// Something in it cannot be read.
    Wrong(Fault),
}

/// Why a row cannot be read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    Across,
    Lost,
    Crossing,
    Touching,
    Beside,
    Alone,
}

impl Fault {
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::Across => "ROW_ACROSS_TABLE",
            Self::Lost => "WORDS_NOT_IN_CELLS",
            Self::Crossing => "TEXT_ACROSS_LINE",
            Self::Touching => "TEXTS_TOUCH",
            Self::Beside => "TEXT_BESIDE_TABLE",
            Self::Alone => "ONE_TEXT_IN_ROW",
        }
    }

    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::Across => "one cell goes across the whole table, so the row is no record",
            Self::Lost => "text is in no cell, because the lines around it are not closed",
            Self::Crossing => {
                "text goes over the line between two columns, so it is not clear which it belongs to"
            }
            Self::Touching => {
                "the texts of two columns are so close that it is not clear where one ends"
            }
            Self::Beside => "text is beside the table, on the same line as this row",
            Self::Alone => {
                "only one column has text, which can go on from the row above, or be a title"
            }
        }
    }

    pub(super) const fn remediation(self) -> &'static str {
        match self {
            Self::Across => {
                "If it is a title or a total, say so in the binding, such as leave_out {\"Item\": {\"starts_with\": \"Subtotal\"}} with the name of the first column."
            }
            Self::Lost => {
                "Look at the page there. A larger join_tolerance or intersection_tolerance closes gaps, and crop leaves out what is beside the table."
            }
            Self::Crossing => {
                "Look at the page there. If the row is a total or a remark, leave it out with leave_out, such as {\"Item\": \"\"} for rows without an item. The words mode gives the text with its place, for a table whose text does not stay in its cells."
            }
            Self::Touching => {
                "Look at the page there. Say where the columns are with vertical_strategy explicit and explicit_vertical_lines."
            }
            Self::Beside => "Leave out what is beside the table with crop or outside_bbox.",
            Self::Alone => {
                "If the text of a column goes on over several lines, name it in wrapped_columns. If each line is a row, set wrapped_columns to []. Leave out a title or remark by its text with leave_out."
            }
        }
    }
}

/// The tables of a page.
pub(super) struct Found {
    pub(super) tables: Vec<Table>,
    /// The lines of text above the first one, where tables start at their names.
    pub(super) lines: Vec<Vec<Box4>>,
    /// All lines of text, where the binding says that some end a table.
    pub(super) texts: Vec<Line>,
}

/// What a page has before it is known whether its first table goes on with another.
#[derive(Default)]
pub(super) struct Part<'a> {
    /// The table that its first lines can go on with.
    pub(super) before: Option<&'a Columns<'a>>,
    /// Whether its first table is known to go on with one.
    pub(super) is_one: bool,
}

/// The tables of the page `seen` in the part that the binding reads. Where nothing is drawn, they
/// are found by the names that are `wanted`.
pub(super) fn of_page(
    seen: &Seen,
    settings: &TableSettings,
    wanted: &BTreeSet<&str>,
    part: Part<'_>,
    units: PageUnits,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Found> {
    let area = Area::new(&seen.frame, &settings.area, units);
    let counts = |is_level: bool, is_side: bool| {
        let strategy = match is_level {
            true => settings.horizontal,
            false => settings.vertical,
        };
        // Between texts in several rows of headings, a line says what a name is above.
        strategy == TableStrategy::Lines || !is_side
    };
    let rules = seen.rules.iter();
    let rules = rules.filter(|rule| counts(rule.is_level, rule.is_side));
    let rules = rules.filter_map(|rule| area.cut(*rule)).collect();
    // Of a millionth of a point each.
    let ticks = |tolerance: Tolerance| tolerance.0.0 / 100;
    let exact = Exactness {
        snap: ticks(settings.snap),
        join: ticks(settings.join),
        intersection: ticks(settings.intersection),
        min_length: ticks(settings.min_length),
    };
    let mut work = Work {
        most: limits.pdf_tokens(),
        done: 0,
        cancel,
    };
    // From the top, so that each table looks only at those at its height.
    let words = (0..).zip(&seen.words).map(|(at, word)| (box_of(word), at));
    let words = words.filter(|(bounds, _)| area.has(*bounds));
    let mut words: Vec<_> = words
        .map(|(bounds, at)| (middle(bounds), bounds, at))
        .collect();
    words.sort_unstable_by_key(|((x, y), _, at)| (*y, *x, *at));
    let is_drawn = settings.vertical.is_drawn() && settings.horizontal.is_drawn();
    let mut rest = Vec::new();
    let shapes = if is_drawn {
        let middles: Vec<_> = words.iter().map(|(middle, ..)| *middle).collect();
        let grids = grids(rules, &middles, exact, &mut work)?;
        grids.into_iter().map(Shape::drawn).collect()
    } else {
        let guides = |places, is_level| {
            let found = seen.frame.guides(places, is_level, units);
            found.ok_or_else(|| {
                let key = match is_level {
                    true => "explicit_horizontal_lines",
                    false => "explicit_vertical_lines",
                };
                invalid(&format!("the page is not large enough for the places in {key}"))
                    .with_remediation("Count the places from the top left of the page, in the units of the binding, or leave out this page with pages.")
            })
        };
        let mut finder = Finder {
            words: &seen.words,
            lines: lines(&seen.words, |bounds| area.has(bounds)),
            rules,
            settings,
            names: Names::new(wanted),
            upright: guides(&settings.upright_guides, false)?,
            level: guides(&settings.level_guides, true)?,
            exact,
            work: &mut work,
            before: part.before,
            known: part.before,
            is_part: part.is_one || part.before.is_some(),
        };
        let shapes = finder.find()?;
        let first = shapes.first().map(|shape| shape.grid.ys[0]);
        let above = finder.lines.iter();
        let above = above.filter(|line| first.is_none_or(|first| line.middle() < first));
        rest = above.map(boxes).collect();
        shapes
    };
    let mut looks = Work {
        most: limits.pdf_tokens().saturating_mul(LOOKS),
        done: 0,
        cancel,
    };
    let mut tables = Vec::with_capacity(shapes.len());
    for (number, shape) in (1..).zip(shapes) {
        let table = Table::new(
            number,
            shape,
            &words,
            &seen.words,
            settings,
            &mut looks,
            limits,
        );
        tables.push(table.map_err(|error| in_table(error, number, None))?);
    }
    let texts = match settings.stop_at.is_empty() {
        true => Vec::new(),
        false => lines(&seen.words, |bounds| area.has(bounds)),
    };
    Ok(Found {
        tables,
        lines: rest,
        texts,
    })
}

/// Say which table and row of the page `error` is about.
pub(super) fn in_table(mut error: Error, table: u32, row: Option<usize>) -> Error {
    let row = row.map_or_else(String::new, |row| format!(" row {}", row + 1));
    error
        .message
        .insert_str(0, &format!("table {table}{row}: "));
    error
}

/// The middle of a word, its box, and its position among those of the page.
type Placed = ((i64, i64), [i64; 4], usize);

impl Table {
    fn new(
        number: u32,
        shape: Shape,
        placed: &[Placed],
        words: &[Word],
        settings: &TableSettings,
        looks: &mut Work<'_>,
        limits: &Limits,
    ) -> Result<Self> {
        let grid = shape.grid;
        let [left, top, right, bottom] = grid.bounds(&(0..grid.rows()), &(0..grid.columns()));
        let from = placed.partition_point(|((_, y), ..)| *y < top);
        let to = placed.partition_point(|((_, y), ..)| *y <= bottom);
        looks.add(to - from)?;
        let mut of_cells: Vec<Vec<usize>> = grid.cells.iter().map(|_| Vec::new()).collect();
        let (mut lost, mut crossing) = (BTreeSet::new(), Vec::new());
        let (mut touching, mut beside) = (Vec::new(), BTreeSet::new());
        // The row or column that a place is in. One on a line is in that after it.
        let within = |lines: &[i64], place: i64| {
            let after = lines.partition_point(|line| *line <= place);
            after.clamp(1, lines.len() - 1) - 1
        };
        for ((x, y), bounds, at) in &placed[from..to] {
            // Raised text can be nearer to the line above than to its own.
            let row = match &shape.rows {
                None => within(&grid.ys, *y),
                Some(rows) => match rows.get(&words[*at].line) {
                    None => continue,
                    Some(row) => *row,
                },
            };
            if *x < left || *x > right {
                if shape.is_spaced {
                    beside.insert(row);
                }
                continue;
            }
            let column = within(&grid.xs, *x);
            let Some(cell) = grid.cell(row, column) else {
                lost.insert(row);
                continue;
            };
            of_cells[cell].push(*at);
            let columns = &grid.cells[cell].columns;
            let over = (bounds[3] - bounds[1]) / OVERHANG;
            let first = within(&grid.xs, bounds[0] + over);
            let last = within(&grid.xs, bounds[2] - over);
            // Beside the table there is no other cell that it could belong to.
            let is_over = columns.start > 0 && bounds[0] + over < grid.xs[columns.start]
                || columns.end < grid.columns() && bounds[2] - over > grid.xs[columns.end];
            // What is next to it on the line, which is after it in the order of the page.
            if shape.is_spaced
                && let Some(next) = words
                    .get(*at + 1)
                    .filter(|next| next.line == words[*at].line)
            {
                let next = box_of(next);
                let other = within(&grid.xs, middle(next).0);
                if other > column && next[0] >= bounds[0] && is_close(bounds, &next) {
                    touching.push((row, column, other));
                }
            }
            if is_over {
                crossing.push((row, first.min(columns.start), last.max(columns.start)));
            }
        }
        let texts = of_cells.into_iter().map(|mut own| {
            // In the order in which the page is read.
            own.sort_unstable();
            let texts = own.iter().map(|at| words[*at].text.as_str());
            let bytes = texts.clone().map(|text| text.len() + 1).sum::<usize>();
            limit(bytes <= limits.field_bytes + 1, "PDF field bytes")?;
            Ok(texts.collect::<Vec<_>>().join(" "))
        });
        let mut table = Self {
            number,
            texts: texts.collect::<Result<_>>()?,
            grid,
            lost,
            crossing,
            touching,
            beside,
            alone: shape.alone,
            above: Vec::new(),
            is_drawn: settings.vertical.is_drawn() && settings.horizontal.is_drawn(),
            below: shape.below,
            is_proposed: shape.is_proposed,
            headings: shape.headings,
            extent: shape.extent,
            goes_on: shape.goes_on,
            leads: shape.leads,
            has_above: shape.has_above,
            lines_above: shape.above,
            is_stopped: shape.stopped > 0,
            stopped: shape.stopped,
            carried: Vec::new(),
            start: 0,
            end: 0,
            names: Vec::new(),
            uneven: Vec::new(),
        };
        match shape.names {
            None => table.name(&settings.naming, limits.field_bytes)?,
            Some((names, start)) => {
                let is_short = |name: &String| name.len() <= limits.field_bytes;
                limit(names.iter().flatten().all(is_short), "PDF field bytes")?;
                (table.names, table.start) = (names, start.min(table.grid.rows()));
            }
        }
        table.end = table.grid.rows();
        Ok(table)
    }

    /// Take the names from this many rows, of which the first is at `row`, counted from 1.
    pub(super) fn name_from(&mut self, row: usize, rows: usize, longest: usize) -> Result<()> {
        self.names.clear();
        self.uneven.clear();
        self.name(&Naming::Header { row, rows }, longest)
    }

    /// Take the names of the table that this one goes on with. All of its rows can be records.
    pub(super) fn go_on(&mut self, names: &[Option<String>]) {
        self.names = names.to_vec();
        self.uneven.clear();
        self.start = 0;
    }

    /// End the table at the first row that `rules` are about, or note that a line below it and
    /// above `until` says the same.
    pub(super) fn stop(&mut self, rules: &LeaveOut, texts: &[Line], until: i64, words: &[Word]) {
        let place = |name: &str| self.named(name).next();
        if self.is_stopped || rules.is_empty() || !rules.columns().all(|name| place(name).is_some())
        {
            return;
        }
        if let Ok(rules) = rules.locate(place) {
            let mut rows = self.start..self.end;
            let stop = rows.find(|row| rules.is_one(|column| Some(self.raw(*row, column))));
            if let Some(stop) = stop {
                self.stopped = self.end - stop;
                self.end = stop;
                self.is_stopped = true;
                return;
            }
        }
        let bottom = self.grid.ys[self.grid.rows()];
        let mut below = texts.iter();
        self.is_stopped = below.any(|line| {
            (bottom..until).contains(&line.middle())
                && says(rules, &self.names, &self.grid.xs, line, words)
        });
    }

    /// The text of the cell that starts in this column, whatever its rows are.
    pub(super) fn raw(&self, row: usize, column: usize) -> &str {
        let cell = self.grid.cell(row, column);
        let cell = cell.filter(|cell| self.grid.cells[*cell].columns.start == column);
        cell.map_or("", |cell| self.texts[cell].as_str())
    }

    /// What the columns that repeat had before this table, for a part without records.
    pub(super) fn carried(&self) -> Vec<Option<(String, Region)>> {
        self.carried.clone()
    }

    /// The columns in which a row has text of its own.
    pub(super) fn filled(&self, row: usize) -> BTreeSet<usize> {
        let columns = 0..self.grid.columns();
        let filled = columns.filter(|column| !self.raw(row, *column).is_empty());
        filled.collect()
    }

    /// Whether a row at the top of a part only has text in the columns whose text goes on.
    pub(super) fn is_rest(&self, row: usize, wrapped: Option<&BTreeSet<usize>>) -> bool {
        let filled = self.filled(row);
        !filled.is_empty() && wrapped.is_some_and(|wrapped| filled.is_subset(wrapped))
    }

    /// The columns whose text can go on over several lines, when `settings` say so.
    pub(super) fn wrapped(&self, settings: &TableSettings) -> Option<BTreeSet<usize>> {
        let names = settings.wrapped.as_ref()?.iter();
        Some(names.filter_map(|name| self.named(name).next()).collect())
    }

    /// What the columns that repeat have in a row, and where.
    pub(super) fn values(
        &self,
        row: usize,
        repeats: &[bool],
        page: usize,
        frame: &Frame,
        units: PageUnits,
    ) -> Vec<Option<(String, Region)>> {
        let values = repeats.iter().enumerate().map(|(column, is_repeated)| {
            let text = self.text(row, column, repeats);
            let text = text.filter(|text| *is_repeated && !text.is_empty())?;
            let region = self.region(page, frame, row, Some(column), units);
            Some((text.to_owned(), region))
        });
        values.collect()
    }

    /// What such a column has there, and where.
    pub(super) fn piece(
        &self,
        (row, column): (usize, usize),
        page: usize,
        frame: &Frame,
        units: PageUnits,
    ) -> (&str, Region) {
        let cell = &self
            .grid
            .cell(row, column)
            .map(|cell| &self.grid.cells[cell]);
        let edges = match cell {
            Some(cell) => self.grid.bounds(&cell.rows, &cell.columns),
            None => self.grid.bounds(&(row..row + 1), &(column..column + 1)),
        };
        (self.raw(row, column), region(page, frame, edges, units))
    }

    /// Whether a rule says of a row by its text, and not by a blank cell, that it is no record.
    pub(super) fn is_said(&self, row: usize, left_out: &NotRecords<'_>) -> bool {
        left_out.has_text(|column| Some(self.raw(row, column).to_owned()))
    }

    /// Find the names of the columns.
    fn name(&mut self, naming: &Naming, longest: usize) -> Result<()> {
        let (first, rows) = match naming {
            Naming::Columns(names) => {
                // One that is not as wide is another table.
                if names.len() == self.grid.columns() {
                    self.names.clone_from(names);
                }
                return Ok(());
            }
            Naming::Header { row, rows } => (*row - 1, *rows),
        };
        self.start = (first + rows).min(self.grid.rows());
        for column in 0..self.grid.columns() {
            let mut name = String::new();
            let mut before = None;
            for row in first.min(self.start)..self.start {
                let cell = self.grid.cell(row, column);
                let is_new = cell != before;
                before = cell;
                let Some(cell) = cell.filter(|_| is_new) else {
                    continue;
                };
                let of = &self.grid.cells[cell].rows;
                if of.end > self.start || of.start < first {
                    self.uneven.push(column);
                }
                let text = &self.texts[cell];
                if !text.is_empty() {
                    if !name.is_empty() {
                        name.push_str(" / ");
                    }
                    name.push_str(text);
                    limit(name.len() <= longest, "PDF field bytes")?;
                }
            }
            self.names.push((!name.is_empty()).then_some(name));
        }
        self.uneven.dedup();
        Ok(())
    }

    /// The columns with this name.
    pub(super) fn named(&self, name: &str) -> impl Iterator<Item = usize> {
        let names = self.names.iter().enumerate();
        names.filter_map(move |(at, own)| (own.as_deref() == Some(name)).then_some(at))
    }

    /// Find the value of each column that `repeats` in the rows where it is empty: without lines,
    /// a merged cell looks like one with text and empty ones below it. The text of a row that is
    /// `left_out` is no value of those below it. A table that goes on starts with what the
    /// columns had on the page before: with lines, only the cell at its top can be the rest of
    /// a merged one.
    pub(super) fn fill(
        &mut self,
        repeats: &[bool],
        left_out: &NotRecords<'_>,
        carried: Vec<Option<(String, Region)>>,
    ) {
        self.carried = carried;
        if self.is_drawn {
            return self.fill_top(repeats, left_out);
        }
        let rows = self.grid.rows();
        let mut above: Vec<_> = (repeats.iter())
            .map(|repeats| repeats.then(|| vec![None; self.start]))
            .collect();
        let has_value = |column: usize| self.carried.get(column).is_some_and(Option::is_some);
        let mut last: Vec<_> = (0..repeats.len())
            .map(|column| has_value(column).then_some(Above::Before))
            .collect();
        for row in self.start..rows {
            let mut now = last.clone();
            for column in (0..repeats.len()).filter(|column| repeats[*column]) {
                let own = self.grid.cell(row, column);
                if own.is_some_and(|cell| !self.texts[cell].is_empty()) {
                    now[column] = own.map(Above::Cell);
                }
            }
            let text = |column: usize| {
                let from = now[column].or(self.grid.cell(row, column).map(Above::Cell));
                Some(from.map_or("", |from| self.text_from(from, column)))
            };
            let is_record = !left_out.is_one(text);
            for (own, now) in above.iter_mut().zip(&now) {
                own.iter_mut().for_each(|own| own.push(*now));
            }
            if is_record {
                last = now;
            }
        }
        self.above = above;
    }

    fn fill_top(&mut self, repeats: &[bool], left_out: &NotRecords<'_>) {
        let own = |row: usize| {
            let text = |column: usize| match self.raw(row, column) {
                "" if repeats[column] && self.carried.get(column).is_some_and(Option::is_some) => {
                    self.text_from(Above::Before, column)
                }
                text => text,
            };
            !self.filled(row).is_empty() && !left_out.is_one(|column| Some(text(column)))
        };
        let Some(first) = (self.start..self.end).find(|row| own(*row)) else {
            return;
        };
        let above = (0..repeats.len()).map(|column| {
            let has_value = self.carried.get(column).is_some_and(Option::is_some);
            if !repeats[column] || !has_value || !self.raw(first, column).is_empty() {
                return None;
            }
            let cell = self.grid.cell(first, column)?;
            let cell = &self.grid.cells[cell];
            // One over several columns is of the first of them.
            let is_own = cell.columns.start == column;
            let mut rows = vec![None; self.grid.rows()];
            rows[cell.rows.clone()].fill(is_own.then_some(Above::Before));
            Some(rows)
        });
        self.above = above.collect();
    }

    fn text_from(&self, from: Above, column: usize) -> &str {
        match from {
            Above::Cell(cell) => &self.texts[cell],
            Above::Before => self.carried[column].as_ref().map_or("", |(text, _)| text),
        }
    }

    /// Where a row has its value of a column from, when that is above it.
    fn above(&self, row: usize, column: usize) -> Option<Above> {
        *self.above.get(column)?.as_ref()?.get(row)?
    }

    /// What a row has in a column: the text of the cell, which is empty where a merged one only
    /// covers it. None where there is no cell.
    pub(super) fn text(&self, row: usize, column: usize, repeats: &[bool]) -> Option<&str> {
        if let Some(from) = self.above(row, column) {
            return Some(self.text_from(from, column));
        }
        let number = self.grid.cell(row, column)?;
        let cell = &self.grid.cells[number];
        let is_first = cell.columns.start == column && (cell.rows.start == row || repeats[column]);
        Some(if is_first { &self.texts[number] } else { "" })
    }

    /// What a row is, of which the columns at these positions are read.
    pub(super) fn kind(
        &self,
        row: usize,
        left_out: &NotRecords<'_>,
        repeats: &[bool],
        read: &[usize],
    ) -> Kind {
        let columns = self.grid.columns();
        let mut cells = (0..columns).map(|column| self.grid.cell(row, column));
        let is_lost = self.lost.contains(&row);
        let first = self.grid.cell(row, 0);
        if cells.clone().all(|cell| cell.is_none()) {
            return match is_lost {
                true => Kind::Wrong(Fault::Lost),
                false => Kind::Nothing,
            };
        }
        // It can be blank where a record goes on, so that only a text says that it is none.
        if self.alone.contains(&row)
            && !left_out.has_text(|column| self.text(row, column, repeats).map(str::to_owned))
        {
            return Kind::Wrong(Fault::Alone);
        }
        if left_out.has(|column| Some(self.text(row, column, repeats).unwrap_or(""))) {
            return Kind::LeftOut;
        }
        if columns > 1 && first.is_some() && cells.all(|cell| cell == first) {
            return Kind::Wrong(Fault::Across);
        }
        if is_lost {
            return Kind::Wrong(Fault::Lost);
        }
        let is_read = |(at, first, last): &(usize, usize, usize)| {
            let cell = self.grid.cell(*at, *first);
            let covers = cell.map(|cell| &self.grid.cells[cell].rows);
            let has_row = *at == row || covers.is_some_and(|rows| rows.contains(&row));
            has_row && read.iter().any(|column| (first..=last).contains(&column))
        };
        if self.beside.contains(&row) {
            return Kind::Wrong(Fault::Beside);
        }
        if self.crossing.iter().any(is_read) {
            return Kind::Wrong(Fault::Crossing);
        }
        match self.touching.iter().any(is_read) {
            true => Kind::Wrong(Fault::Touching),
            false => Kind::Record,
        }
    }

    /// Whether a cell below the names covers several rows in a column that does not repeat it.
    pub(super) fn merges_rows(&self, repeats: &[bool]) -> Option<(usize, usize)> {
        let cells = self.grid.cells.iter().zip(&self.texts);
        let found = cells.filter(|(cell, text)| {
            cell.rows.start >= self.start
                && cell.rows.len() > 1
                && !text.is_empty()
                && !repeats[cell.columns.start]
        });
        let places = found.map(|(cell, _)| (cell.rows.start, cell.columns.start));
        places.min()
    }

    /// Whether a heading covers columns that the row below it divides.
    pub(super) fn has_heading_above_others(&self) -> bool {
        self.grid.cells.iter().any(|cell| {
            let below = cell.rows.end;
            cell.rows.start < self.start
                && below == self.start
                && cell.columns.len() > 1
                && cell.columns.len() < self.grid.columns()
                && below < self.grid.rows()
                && self.grid.cell(below, cell.columns.start)
                    != self.grid.cell(below, cell.columns.end - 1)
        })
    }

    /// The cell that has the value of a row in a column, or where it is on a page before.
    fn cell_with(&self, row: usize, column: usize) -> std::result::Result<Option<usize>, Region> {
        match self.above(row, column) {
            Some(Above::Before) => match &self.carried[column] {
                Some((_, region)) => Err(*region),
                None => Ok(None),
            },
            Some(Above::Cell(cell)) => Ok(Some(cell)),
            None => Ok(self.grid.cell(row, column)),
        }
    }

    /// Where on the page a value is: in its cell, also when that covers other rows, or in the
    /// whole row for what no column has.
    pub(super) fn region(
        &self,
        page: usize,
        frame: &Frame,
        row: usize,
        column: Option<usize>,
        units: PageUnits,
    ) -> Region {
        let edges = match column {
            None => self.grid.bounds(&(row..row + 1), &(0..self.grid.columns())),
            Some(column) => match self.cell_with(row, column) {
                Err(region) => return region,
                Ok(Some(cell)) => {
                    let cell = &self.grid.cells[cell];
                    self.grid.bounds(&cell.rows, &cell.columns)
                }
                Ok(None) => self.grid.bounds(&(row..row + 1), &(column..column + 1)),
            },
        };
        region(page, frame, edges, units)
    }

    /// Where the whole table is.
    pub(super) fn whole(&self, page: usize, frame: &Frame, units: PageUnits) -> Region {
        let edges = self
            .grid
            .bounds(&(0..self.grid.rows()), &(0..self.grid.columns()));
        region(page, frame, edges, units)
    }

    /// The raw text collected for a cell of `self.grid.cells`.
    pub(super) fn cell_text(&self, cell: usize) -> &str {
        &self.texts[cell]
    }
}

fn region(page: usize, frame: &Frame, edges: [i64; 4], units: PageUnits) -> Region {
    let [x0, y0, x1, y1] = edges.map(from_ticks);
    Region {
        page: page as u32 + 1,
        edges: frame.edges(Rect::new(x0, y0, x1, y1), units),
        units,
    }
}

/// The error for a row that cannot be read.
pub(super) fn wrong(fault: Fault, table: u32, row: usize) -> Error {
    let error = invalid(fault.message()).with_remediation(fault.remediation());
    in_table(error, table, Some(row))
}
