//! The records that one source makes of the tables on the pages of a PDF: which tables have the
//! columns that it reads, and a record for each of their rows. A table that does not have them is
//! counted, and refused when it is as wide as one that has, as it can go on with that one.
use super::super::super::{
    TablesRead,
    leave_out::NotRecords,
    pdf_settings::{PdfColumn, PdfSettings, TableField},
    schemas::UnreadNames,
    table_settings::{Naming, TableSettings, TableStrategy},
};
use super::super::Checked;
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::takes::{Take, boxed};
use super::document::Seen;
use super::gutters::is_row;
use super::headings::Box4;
use super::tables::{Found, Kind, Table, in_table, of_page, wrong};
use super::{err, invalid};
use crate::columns::Form;
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

/// What was found of the tables on some pages.
#[derive(Default)]
pub(super) struct Tally {
    found: usize,
    read: usize,
    passed_over: usize,
    /// How wide those are that were read, and the first page and table of each width that was not.
    widths: BTreeSet<usize>,
    passed: BTreeMap<usize, (usize, u32)>,
    /// Of a table that lacks the fewest columns: how many, and the first of them.
    closest: Option<(usize, String)>,
    unread: UnreadNames,
    /// The lines of text below tables, where these have no lines between their rows.
    below: Option<usize>,
    /// Where the columns of the last table are, when the last page that was read has one that only
    /// starts at its names.
    ends: Option<Vec<i64>>,
    /// Whether a page was read, and the lines of the first one if it has no table: its number and
    /// their words. That page can go on with a table of the pages before.
    has_pages: bool,
    begins: Option<(usize, Vec<Vec<Box4>>)>,
    /// The first page that seems to go on with a table, but does not have its names.
    goes_on: Option<usize>,
    /// Whether some tables were not looked at, because there are too many records before them.
    has_enough: bool,
}

impl Tally {
    /// Say that there are more records than the source may have.
    pub(super) fn enough(&mut self) {
        self.has_enough = true;
    }

    pub(super) fn has_enough(&self) -> bool {
        self.has_enough
    }

    /// Add what was found on later pages.
    pub(super) fn append(&mut self, later: Self) {
        self.found += later.found;
        self.read += later.read;
        self.passed_over += later.passed_over;
        self.widths.extend(later.widths);
        for (width, place) in later.passed {
            self.passed.entry(width).or_insert(place);
        }
        if let Some((lacks, name)) = later.closest {
            self.lacks(lacks, name);
        }
        self.unread.merge(&later.unread);
        self.below = match (self.below, later.below) {
            (None, None) => None,
            (own, later) => Some(own.unwrap_or(0) + later.unwrap_or(0)),
        };
        if later.has_pages {
            let goes_on = later
                .begins
                .as_ref()
                .and_then(|(page, lines)| self.fits(*page, lines));
            self.goes_on = self.goes_on.or(goes_on).or(later.goes_on);
            if !self.has_pages {
                self.begins = later.begins;
            }
            self.has_pages = true;
            self.ends = later.ends;
        }
        self.has_enough |= later.has_enough;
    }

    /// Note the lines of a page that was read, by its number, and where the columns of its last
    /// table are. One without a table has none.
    fn turn(&mut self, page: usize, ends: Option<Vec<i64>>, lines: Vec<Vec<Box4>>) {
        if ends.is_none() {
            self.goes_on = self.goes_on.or(self.fits(page, &lines));
            if !self.has_pages {
                self.begins = Some((page, lines));
            }
        }
        self.has_pages = true;
        self.ends = ends;
    }

    /// The page, if several of its lines are like rows of the table before it.
    fn fits(&self, page: usize, lines: &[Vec<Box4>]) -> Option<usize> {
        let edges = self.ends.as_ref()?;
        let least = if edges.len() > 3 { 1 } else { 2 };
        let rows = lines.iter().filter(|line| is_row(edges, line));
        (rows.take(least).count() == least).then_some(page)
    }

    fn lacks(&mut self, count: usize, name: String) {
        if self
            .closest
            .as_ref()
            .is_none_or(|(least, _)| count < *least)
        {
            self.closest = Some((count, name));
        }
    }

    pub(super) fn unread(&self) -> UnreadNames {
        self.unread.clone()
    }

    pub(super) fn counts(&self) -> TablesRead {
        TablesRead {
            read: self.read,
            passed_over: self.passed_over,
            lines_below: self.below,
        }
    }

    /// What is wrong with the tables of a file, of which all pages were read.
    pub(super) fn check(&self, settings: Option<&TableSettings>) -> Result<()> {
        if let Some(page) = self.goes_on {
            return Err(err(
                "INVALID_PROJECTION",
                format!("page {page}: lines fit the columns of the table before it, but the names of the columns are not there"),
            )
            .with_remediation("The table can go on there. Read these pages by themselves, with the names of the columns in columns, or leave the page out with pages."));
        }
        let is_spaced = settings.is_some_and(|settings| settings.vertical == TableStrategy::Text);
        if self.found == 0 && is_spaced {
            let named =
                settings.is_some_and(|settings| matches!(settings.naming, Naming::Columns(_)));
            let message = match named {
                true => "no line has as many texts as the binding names columns",
                false => "no line has the names of all columns that are read",
            };
            return Err(err("INVALID_PROJECTION", message).with_remediation("Name each column as the page does, on one line, or say with header_rows how many lines the names take. A heading above others is part of the name, as in \"Price / Unit\". Use inspect to see which names there can be."));
        }
        if self.found == 0
            && settings.is_some_and(|settings| {
                !settings.vertical.is_drawn() || !settings.horizontal.is_drawn()
            })
        {
            return Err(invalid("there is no table with these columns and rows in what is read")
                .with_remediation("Look at the pages. Lines have to be drawn across the places that the binding gives, and text rows need a line with all names of columns that are read."));
        }
        if self.found == 0 {
            return Err(invalid("there is no table with drawn lines in what is read")
                .with_remediation("A table needs both level and upright lines between its cells. Use inspect to see which tables a file has, and the words or lines mode for one without."));
        }
        let first = (self.widths.iter()).filter_map(|width| self.passed.get(width));
        if let Some((page, table)) = first.min() {
            return Err(err(
                "INVALID_PROJECTION",
                format!(
                    "page {page}: table {table} is as wide as one that is read, but does not have its column names"
                ),
            )
            .with_remediation("It may go on with the table before it. Name the columns of all by their position with columns, or leave this table out with table_index, pages or crop."));
        }
        if self.read > 0 {
            return Ok(());
        }
        let message = match &self.closest {
            Some((1, name)) => {
                format!("no table has all columns that are read: the closest does not have {name}")
            }
            Some((count, name)) => format!(
                "no table has all columns that are read: the closest does not have {count} of them, such as {name}"
            ),
            None => "no table is as wide as the columns that the binding names".to_owned(),
        };
        Err(err("INVALID_PROJECTION", message).with_remediation("Name each column as the table does. A heading above others is part of the name, as in \"Price / Unit\", with header_rows set to 2. If the names are not in the first row, say where they are with header_row, or name the columns by their position with columns. Use inspect to see the names."))
    }
}

/// Where a table has the columns that are read.
struct Plan<'a> {
    /// The column of each field, or what the field reads of the place of its record.
    fields: Vec<std::result::Result<usize, PdfColumn>>,
    left_out: NotRecords<'a>,
    repeats: Vec<bool>,
    /// The columns that something is read of.
    read: Vec<usize>,
}

/// What a source reads of the tables, beside its limits.
pub(super) struct Reads<'a> {
    pub(super) settings: &'a PdfSettings,
    pub(super) tables: &'a TableSettings,
    pub(super) fields: &'a [TableField],
    pub(super) file: usize,
    pub(super) most: usize,
}

impl<'a> Reads<'a> {
    /// Add the records of the page at a position, which has shown what is `seen`.
    pub(super) fn page(
        &self,
        page: usize,
        seen: &Seen,
        records: &mut OneByOne<'_, '_>,
        tally: &mut Tally,
        (limits, cancel): (&Limits, &AtomicBool),
    ) -> Checked<()> {
        let on_page = |mut error: Error| {
            let place = format!("page {}: ", page + 1);
            error.message.insert_str(0, &place);
            boxed(error)
        };
        let units = self.settings.units;
        let wanted: BTreeSet<&str> = self.wanted().collect();
        let found = of_page(seen, self.tables, &wanted, units, limits, cancel);
        let Found { mut tables, lines } = found.map_err(on_page)?;
        if self.tables.horizontal == TableStrategy::Text {
            let below = tables.iter().map(|table| table.below).sum::<usize>();
            tally.below = Some(tally.below.unwrap_or(0) + below);
            // Lines around the columns would say where the table goes on.
            if !self.tables.vertical.is_drawn() {
                let ends = tables.last().map(|table| table.grid.xs.clone());
                tally.turn(page + 1, ends, lines);
            }
        }
        tally.found += tables.len();
        if let Some(index) = self.tables.index
            && tables.len() < index
        {
            let count = tables.len();
            let message = format!("there is no table {index}, as the page has {count}");
            return Err(on_page(invalid(&message).with_remediation(
                "Say which pages have the table with pages, or leave table_index out.",
            )));
        }
        let is_wanted = |table: &&mut Table| {
            self.tables
                .index
                .is_none_or(|own| table.number as usize == own)
        };
        for table in tables.iter_mut().filter(is_wanted) {
            let in_this = |error| on_page(in_table(error, table.number, None));
            let width = table.grid.columns();
            let Some(plan) = self.plan(table, tally).map_err(in_this)? else {
                tally.passed_over += 1;
                let place = (page + 1, table.number);
                tally.passed.entry(width).or_insert(place);
                continue;
            };
            table.fill(&plan.repeats, &plan.left_out);
            let table = &*table;
            tally.read += 1;
            tally.widths.insert(width);
            let names = table.names.iter().enumerate();
            let unread = names.filter(|(at, _)| !plan.read.contains(at));
            unread.for_each(|(_, name)| {
                name.iter().for_each(|name| tally.unread.insert(name));
            });
            records.within(&[page as u32, table.number]);
            for row in table.start..table.grid.rows() {
                match table.kind(row, &plan.left_out, &plan.repeats, &plan.read) {
                    Kind::Nothing => continue,
                    Kind::LeftOut => {
                        records.leave_out();
                        continue;
                    }
                    Kind::Wrong(fault) => {
                        return Err(on_page(wrong(fault, table.number, row)));
                    }
                    Kind::Record => {}
                }
                records.number(row as u64 + 1);
                if self.settings.field_bboxes {
                    for field in &plan.fields {
                        let column = field.as_ref().ok().copied();
                        records.region(table.region(page, &seen.frame, row, column, units));
                    }
                }
                records.record(After::Every, |at, take| {
                    match &plan.fields[at] {
                        Ok(column) => add(take, table.text(row, *column, &plan.repeats)),
                        Err(place) => {
                            take.text(self.place(*place, page, table, row).as_bytes(), Form::Text)
                        }
                    }
                    .map_err(Wrong::Value)
                })?;
                if records.usable() > self.most {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The names of the columns that the recipe or the binding needs.
    fn wanted(&self) -> impl Iterator<Item = &'a str> {
        let own = self.fields.iter().filter_map(|field| match field {
            TableField::Named(name) => Some(name.as_str()),
            TableField::Place(..) => None,
        });
        own.chain(self.tables.named_columns())
    }

    /// What a record says of its own place.
    fn place(&self, column: PdfColumn, page: usize, table: &Table, row: usize) -> String {
        let number = match column {
            PdfColumn::File => self.file,
            PdfColumn::Page => page,
            PdfColumn::Table => return table.number.to_string(),
            _ => row,
        };
        (number + 1).to_string()
    }

    /// Where `table` has what is read. None when it does not have all of it.
    fn plan(&self, table: &Table, tally: &mut Tally) -> Result<Option<Plan<'a>>> {
        let wanted: BTreeSet<&str> = self.wanted().collect();
        let named = matches!(self.tables.naming, Naming::Columns(_));
        if named && table.names.is_empty() {
            return Ok(None);
        }
        let mut lacking = wanted
            .iter()
            .filter(|name| table.named(name).next().is_none());
        if let Some(first) = lacking.next() {
            let count = 1 + lacking.count();
            if self.tables.index.is_some() {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!("the table does not have the column {first}"),
                )
                .with_remediation(
                    "Name each column as the table does. Use inspect to see the names.",
                ));
            }
            tally.lacks(count, (*first).to_owned());
            return Ok(None);
        }
        for name in &wanted {
            if table.named(name).count() > 1 {
                return Err(invalid(&format!("there are several columns named {name}"))
                    .with_remediation("If there is a heading above them, set header_rows to 2, which makes both part of the name. Or name the columns by their position with columns."));
            }
        }
        for field in self.fields {
            if let TableField::Place(name, _) = field
                && table.named(name).next().is_some()
            {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!("{name} is both a column of the table and the place of a record in the file"),
                )
                .with_remediation("Name the columns of the table by their position with columns, so that this one gets another name."));
            }
        }
        let place = |name: &str| table.named(name).next();
        let read: BTreeSet<usize> = wanted.iter().filter_map(|name| place(name)).collect();
        if table.uneven.iter().any(|column| read.contains(column)) {
            return Err(invalid("a heading covers more rows than those with the column names")
                .with_remediation("Set header_rows to the number of rows that the headings take, and header_row to the first of them."));
        }
        let mut repeats = vec![false; table.grid.columns()];
        for name in &self.tables.repeated {
            place(name).into_iter().for_each(|at| repeats[at] = true);
        }
        let fields = self.fields.iter().map(|field| match field {
            TableField::Named(name) => Ok(place(name).expect("the table has every column")),
            TableField::Place(_, column) => Err(*column),
        });
        Ok(Some(Plan {
            fields: fields.collect(),
            left_out: self.tables.leave_out.locate(place)?,
            repeats,
            read: read.into_iter().collect(),
        }))
    }
}

/// Add what a cell says. One without text holds nothing, as in a workbook.
fn add(take: &mut Take<'_>, text: Option<&str>) -> Checked<()> {
    match text.filter(|text| !text.is_empty()) {
        Some(text) => take.text(text.as_bytes(), Form::Text),
        None => take.missing(None),
    }
}
