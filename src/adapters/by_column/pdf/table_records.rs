//! The records that one source makes of the tables on the pages of a PDF: which tables have the
//! columns that it reads, and a record for each of their rows. `going_on.rs` says which of them
//! go on with a table of the page before. A table that does not have them is
//! counted, and refused when it is as wide as one that has, as it can go on with that one.
use super::super::super::{
    LabelsRead, TablesRead,
    leave_out::NotRecords,
    pdf_settings::{PdfColumn, PdfSettings, TableField},
    schemas::UnreadNames,
    table_settings::{Continuation, Naming, TableSettings, TableStrategy},
};
use super::super::Checked;
use super::super::one_by_one::OneByOne;
use super::super::takes::boxed;
use super::document::Seen;
use super::frame::Frame;
use super::going_on::{Again, Before, Counts, From, Going, Joined, Pending, seems_to_go_on};
use super::gutters::Extent;
use super::headings::Box4;
use super::tables::{Fault, Found, Kind, Part, Table, in_table, of_page, wrong};
use super::{err, invalid};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

/// What was found of the tables on some pages.
#[derive(Default)]
pub(super) struct Tally {
    /// What was found of the labels of documents, for a source that reads those.
    pub(super) labels: Option<LabelsRead>,
    /// How many documents there are, and how many without a row, where rows have their labels.
    documents: Option<(usize, usize)>,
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
    ends: Option<Extent>,
    /// Whether a page was read, and the lines of the first one above its tables: its number and
    /// their words. They can go on with a table of the pages before.
    has_pages: bool,
    begins: Option<(usize, Vec<Vec<Box4>>)>,
    /// The first page that seems to go on with a table, but does not have its names.
    goes_on: Option<usize>,
    pub(super) counts: Counts,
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

    /// Say that a document ends, with so many rows. No table goes on after it.
    pub(super) fn document(&mut self, rows: usize) {
        self.ends = None;
        let (documents, without_rows) = self.documents.unwrap_or_default();
        self.documents = Some((documents + 1, without_rows + usize::from(rows == 0)));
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
        self.counts.append(&later.counts);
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

    /// Note the lines above the tables of a page that was read, by its number.
    fn turn(&mut self, page: usize, lines: Vec<Vec<Box4>>) {
        self.goes_on = self.goes_on.or(self.fits(page, &lines));
        if !self.has_pages {
            self.begins = Some((page, lines));
        }
        self.has_pages = true;
        self.ends = None;
    }

    /// The page, if several of its lines are like rows of the table before it.
    fn fits(&self, page: usize, lines: &[Vec<Box4>]) -> Option<usize> {
        let ends = self.ends.as_ref()?;
        seems_to_go_on(ends, lines).then_some(page)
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

    pub(super) fn describe(&self, settings: &TableSettings) -> TablesRead {
        TablesRead {
            read: self.read,
            passed_over: self.passed_over,
            lines_below: self.below,
            documents: self.documents.map(|(all, _)| all),
            documents_without_rows: self.documents.map(|(_, without)| without),
            ..self.counts.describe(settings)
        }
    }

    /// What is wrong with the tables of a file, of which all pages were read.
    pub(super) fn check(&self, settings: Option<&TableSettings>) -> Result<()> {
        if let Some(page) = self.goes_on {
            return Err(err(
                "INVALID_PROJECTION",
                format!("page {page}: lines fit the columns of the table before it, but the names of the columns are not there"),
            )
            .with_remediation("The table can go on there. Set continuation to same_columns to read it as one table, or leave the page out with pages."));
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
            .with_remediation("It may go on with the table before it. Set continuation to same_columns to read both as one, or leave this table out with table_index, pages or crop."));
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

/// Why the rows of a table cannot be read, and whether the message still has to name its page.
enum Stopped {
    OnPage(Error),
    Other(Box<Error>),
}

/// Where a table has the columns that are read.
struct Plan<'a> {
    /// Where each field comes from, with what it reads if that is the place of its record.
    fields: Vec<(From, Option<PdfColumn>)>,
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
    /// Whether tables can go on with those of the page before.
    pub(super) fn joins(&self) -> bool {
        self.tables.continuation != Continuation::None
    }

    /// The tables of a page, before it is known what they go on with.
    pub(super) fn find(&self, seen: &Seen, limits: &Limits, cancel: &AtomicBool) -> Result<Found> {
        let wanted: BTreeSet<&str> = self.wanted().collect();
        let units = self.settings.units;
        of_page(
            seen,
            self.tables,
            &wanted,
            Part::default(),
            units,
            limits,
            cancel,
        )
    }

    /// Add the records of the page at a position, which has shown what is `seen`, and on which
    /// these tables were `found`.
    pub(super) fn page(
        &self,
        page: usize,
        seen: &Seen,
        found: Result<Found>,
        (records, tally, going): (&mut OneByOne<'_, '_>, &mut Tally, &mut Going),
        (limits, cancel): (&Limits, &AtomicBool),
    ) -> Checked<()> {
        let on_page = |mut error: Error| {
            let place = format!("page {}: ", page + 1);
            error.message.insert_str(0, &place);
            boxed(error)
        };
        let units = self.settings.units;
        let wanted: BTreeSet<&str> = self.wanted().collect();
        let again = Again {
            seen,
            settings: self.tables,
            wanted: &wanted,
            units,
            limits,
            cancel,
        };
        let joins = self.joins();
        let mut before = going.before.take();
        let found = found.and_then(|found| match &before {
            Some(before) => again.after(found, before),
            None => Ok(found),
        });
        let Found {
            mut tables,
            lines,
            texts,
        } = found.map_err(on_page)?;
        let of_text = |strategy| strategy == TableStrategy::Text;
        if of_text(self.tables.horizontal) {
            let below = tables.iter().map(|table| table.below).sum::<usize>();
            // A page after a table that does not go on there has only text below it.
            let rest = tables.is_empty() && before.is_some();
            let below = below + if rest { lines.len() } else { 0 };
            tally.below = Some(tally.below.unwrap_or(0) + below);
        }
        // Lines around the columns would say where the table goes on.
        if of_text(self.tables.vertical)
            || of_text(self.tables.horizontal) && !self.tables.vertical.is_drawn()
        {
            tally.turn(page + 1, lines);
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
        let tops: Vec<_> = (tables.iter())
            .map(|table| (table.grid.ys[0], table.grid.columns()))
            .collect();
        let mut last = None;
        for table in tables.iter_mut().filter(is_wanted) {
            let number = table.number;
            let in_this = |error| on_page(in_table(error, number, None));
            let width = table.grid.columns();
            let joined = match &before {
                Some(before) => again.join(table, before).map_err(in_this)?,
                None => None,
            };
            let Some(plan) = self.plan(table, tally).map_err(in_this)? else {
                tally.passed_over += 1;
                let place = (page + 1, table.number);
                tally.passed.entry(width).or_insert(place);
                continue;
            };
            let top = table.region(page, &seen.frame, 0, None, units).edges[1];
            going.table(page, top).map_err(in_this)?;
            // Only the first that is read can go on with one of the page before.
            let mut own = match joined {
                Some(_) => before.take().expect("it was joined to that"),
                None => {
                    going.before = None;
                    before = None;
                    Before::new(table, (page, table.number))
                }
            };
            let next = tops
                .iter()
                .filter(|(top, own)| *own == width && *top > table.grid.ys[0]);
            let next = next.map(|(top, _)| *top).min().unwrap_or(i64::MAX);
            table.stop(&self.tables.stop_at, &texts, next, &seen.words);
            let carried = std::mem::take(&mut own.carried);
            table.fill(&plan.repeats, &plan.left_out, carried);
            let table = &*table;
            match joined {
                None => tally.read += 1,
                Some(joined) => {
                    tally.counts.parts += 1;
                    tally.counts.headers += usize::from(joined == Joined::WithNames);
                    tally.counts.lines_above += table.lines_above;
                }
            }
            tally.counts.stopped += usize::from(table.is_stopped);
            tally.counts.stopped_rows += table.stopped;
            tally.widths.insert(width);
            let names = table.names.iter().enumerate();
            let unread = names.filter(|(at, _)| !plan.read.contains(at));
            unread.for_each(|(_, name)| {
                name.iter().for_each(|name| tally.unread.insert(name));
            });
            let absorbed = self.rows(
                (page, table, &plan, joined.is_some()),
                &mut own,
                &seen.frame,
                (records, going),
                limits,
            );
            let absorbed = absorbed.map_err(|error| match error {
                Stopped::OnPage(error) => on_page(error),
                Stopped::Other(error) => error,
            })?;
            tally.counts.rows += usize::from(absorbed > 0);
            let first = if joined.is_some() { table.start } else { 0 };
            own.rows += table.end - first - absorbed;
            own.has_above |= table.has_above || (joined.is_none() && table.leads);
            let is_open = !table.is_stopped;
            tally.ends = is_open.then(|| table.extent.clone());
            last = is_open.then_some(own);
            if records.usable() > self.most {
                break;
            }
        }
        going.before = last.filter(|_| joins);
        if !joins {
            going.next(None, records)?;
        }
        Ok(())
    }

    /// Add the records of a table, of which some rows can be the rest of one before. Gives how
    /// many of them are.
    fn rows(
        &self,
        (page, table, plan, is_joined): (usize, &Table, &Plan<'_>, bool),
        own: &mut Before,
        frame: &Frame,
        (records, going): (&mut OneByOne<'_, '_>, &mut Going),
        limits: &Limits,
    ) -> std::result::Result<usize, Stopped> {
        let units = self.settings.units;
        let first = if is_joined { table.start } else { 0 };
        let wrapped = table.wrapped(self.tables);
        let (mut absorbed, mut last) = (0, None);
        for row in table.start..table.end {
            if is_joined && last.is_none() && !table.is_said(row, &plan.left_out) {
                if table.is_rest(row, wrapped.as_ref()) {
                    let in_row = |error| Stopped::OnPage(in_table(error, table.number, Some(row)));
                    let rest = table.filled(row).into_iter();
                    let rest: Vec<_> = rest
                        .map(|column| {
                            let (text, region) = table.piece((row, column), page, frame, units);
                            (column, text, region)
                        })
                        .collect();
                    let whole = table.region(page, frame, row, None, units);
                    let pending = going.last(own, table.has_above).map_err(in_row)?;
                    pending
                        .go_on(&rest, whole, limits.field_bytes)
                        .map_err(in_row)?;
                    absorbed += 1;
                    continue;
                }
                if wrapped.is_none() && table.filled(row).len() == 1 && table.grid.columns() > 1 {
                    return Err(Stopped::OnPage(wrong(Fault::Alone, table.number, row)));
                }
            }
            match table.kind(row, &plan.left_out, &plan.repeats, &plan.read) {
                Kind::Nothing => continue,
                Kind::LeftOut => {
                    records.leave_out();
                    continue;
                }
                Kind::Wrong(fault) => {
                    return Err(Stopped::OnPage(wrong(fault, table.number, row)));
                }
                Kind::Record => {}
            }
            last = Some(row);
            let number = own.rows + row - first - absorbed;
            let mut record = Pending {
                place: (page, table.number, row),
                fields: Vec::with_capacity(plan.fields.len()),
                regions: Vec::new(),
                others: Vec::new(),
            };
            for (from, place) in &plan.fields {
                let column = match from {
                    From::Column(column) => Some(*column),
                    From::Place | From::Label(_) => None,
                };
                if self.settings.field_bboxes {
                    let region = table.region(page, frame, row, column, units);
                    record.regions.push(region);
                }
                let text = match column {
                    Some(column) => (table.text(row, column, &plan.repeats))
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned),
                    None => place.map(|place| self.place(place, own.origin, number)),
                };
                record.fields.push((*from, text));
            }
            let given = going.next(Some(record), records);
            given.map_err(Stopped::Other)?;
            if records.usable() > self.most {
                break;
            }
        }
        own.has_records |= last.is_some();
        // What the next page can go on with.
        own.carried = match last {
            Some(row) => table.values(row, &plan.repeats, page, frame, units),
            None => table.carried(),
        };
        Ok(absorbed)
    }

    /// The names of the columns that the recipe or the binding needs.
    fn wanted(&self) -> impl Iterator<Item = &'a str> {
        let own = self.fields.iter().filter_map(|field| match field {
            TableField::Named(name) => Some(name.as_str()),
            TableField::Place(..) | TableField::Label(_) => None,
        });
        own.chain(self.tables.named_columns())
    }

    /// What a record says of its own place.
    fn place(&self, column: PdfColumn, (page, table): (usize, u32), row: usize) -> String {
        let number = match column {
            PdfColumn::File => self.file,
            PdfColumn::Page => page,
            PdfColumn::Table => return table.to_string(),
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
            TableField::Named(name) => {
                let column = place(name).expect("the table has every column");
                (From::Column(column), None)
            }
            TableField::Place(_, column) => (From::Place, Some(*column)),
            TableField::Label(label) => (From::Label(*label), None),
        });
        Ok(Some(Plan {
            fields: fields.collect(),
            left_out: self.tables.leave_out.locate(place)?,
            repeats,
            read: read.into_iter().collect(),
        }))
    }
}
