//! The tables on a page: the text of their cells, the names of their columns, and what each of
//! their rows is. What a merged cell says stands in the first row and column that it covers, and
//! in the others only where the binding asks for it, so that no amount counts twice.
use super::super::super::table_settings::{Naming, TableSettings, TableStrategy, Tolerance};
use super::super::super::{budgets::limit, leave_out::NotRecords};
use super::area::{Area, box_of, middle};
use super::document::Seen;
use super::frame::{Frame, from_ticks};
use super::grid::{Exactness, Grid, Work, grids};
use super::invalid;
use super::words::Word;
use crate::columns::{PageUnits, Region};
use crate::model::*;
use hayro_interpret::kurbo::Rect;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// How far a word may go over a line between two columns, as a part of its height. The slanted
/// end of a letter can do so.
const OVERHANG: i64 = 5;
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
    /// The first row that is a record.
    pub(super) start: usize,
    /// The name of each column, if it has one.
    pub(super) names: Vec<Option<String>>,
    /// The columns with a heading that goes beyond the rows with the names.
    pub(super) uneven: Vec<usize>,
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
}

impl Fault {
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::Across => "ROW_ACROSS_TABLE",
            Self::Lost => "WORDS_NOT_IN_CELLS",
            Self::Crossing => "TEXT_ACROSS_LINE",
        }
    }

    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::Across => "one cell goes across the whole table, so the row is no record",
            Self::Lost => "text is in no cell, because the lines around it are not closed",
            Self::Crossing => {
                "text goes over the line between two columns, so it is not clear which it belongs to"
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
                "Look at the page there. The words mode gives the text with its place, for a table whose text does not stay in its cells."
            }
        }
    }
}

/// The tables of the page `seen` in the part that the binding reads.
pub(super) fn of_page(
    seen: &Seen,
    settings: &TableSettings,
    units: PageUnits,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Vec<Table>> {
    let area = Area::new(&seen.frame, settings, units);
    let counts = |is_level: bool, is_side: bool| {
        let strategy = match is_level {
            true => settings.horizontal,
            false => settings.vertical,
        };
        !is_side || strategy == TableStrategy::Lines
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
    let middles: Vec<_> = words.iter().map(|(middle, ..)| *middle).collect();
    let grids = grids(rules, &middles, exact, &mut work)?;
    let mut looks = Work {
        most: limits.pdf_tokens().saturating_mul(LOOKS),
        done: 0,
        cancel,
    };
    let mut tables = Vec::with_capacity(grids.len());
    for (number, grid) in (1..).zip(grids) {
        let table = Table::new(
            number,
            grid,
            &words,
            &seen.words,
            settings,
            &mut looks,
            limits,
        );
        tables.push(table.map_err(|error| in_table(error, number, None))?);
    }
    Ok(tables)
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
        grid: Grid,
        placed: &[Placed],
        words: &[Word],
        settings: &TableSettings,
        looks: &mut Work<'_>,
        limits: &Limits,
    ) -> Result<Self> {
        let [left, top, right, bottom] = grid.bounds(&(0..grid.rows()), &(0..grid.columns()));
        let from = placed.partition_point(|((_, y), ..)| *y < top);
        let to = placed.partition_point(|((_, y), ..)| *y <= bottom);
        looks.add(to - from)?;
        let mut of_cells: Vec<Vec<usize>> = grid.cells.iter().map(|_| Vec::new()).collect();
        let (mut lost, mut crossing) = (BTreeSet::new(), Vec::new());
        // The row or column that a place is in. One on a line is in that after it.
        let within = |lines: &[i64], place: i64| {
            let after = lines.partition_point(|line| *line <= place);
            after.clamp(1, lines.len() - 1) - 1
        };
        for ((x, y), bounds, at) in &placed[from..to] {
            if *x < left || *x > right {
                continue;
            }
            let (row, column) = (within(&grid.ys, *y), within(&grid.xs, *x));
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
            start: 0,
            names: Vec::new(),
            uneven: Vec::new(),
        };
        table.name(&settings.naming, limits.field_bytes)?;
        Ok(table)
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

    /// What a row has in a column: the text of the cell, which is empty where a merged one only
    /// covers it. None where there is no cell.
    pub(super) fn text(&self, row: usize, column: usize, repeats: &[bool]) -> Option<&str> {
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
        match self.crossing.iter().any(is_read) {
            true => Kind::Wrong(Fault::Crossing),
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
            Some(column) => match self.grid.cell(row, column) {
                Some(cell) => {
                    let cell = &self.grid.cells[cell];
                    self.grid.bounds(&cell.rows, &cell.columns)
                }
                None => self.grid.bounds(&(row..row + 1), &(column..column + 1)),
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
