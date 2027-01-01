//! Go through a PDF for `inspect`, which has no recipe yet: what each page is, and the records
//! or tables that a binding makes of it. Everything is read and checked as a run does it, but in order.
use super::super::super::leave_out::{LeaveOut, NotRecords};
use super::super::super::pdf_settings::{PdfColumn, PdfMode, PdfSettings};
use super::super::super::table_settings::{Continuation, Naming};
use super::document::{Document, Seen};
use super::going_on::{Again, Before};
use super::records::{number, records_of, region, value};
use super::tables::{Kind, Part, Table, in_table};
use crate::adapters::contents_pages::{BoxKind, LayoutPage, PdfLayout};
use crate::adapters::{DrawnTable, Note, PageContent, PageGroup, check_cancel};
use crate::columns::PageUnits;
use crate::model::{Error, Limits, Result};
use bytes::Bytes;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// A page, and what is needed to make records of it.
pub(in super::super::super) struct Look<'a> {
    pub(super) page: usize,
    pub(super) seen: Seen,
    pub(super) settings: &'a PdfSettings,
    file: usize,
    longest: usize,
    /// The table that this page can go on with.
    before: &'a RefCell<Option<Before>>,
}

/// Go through the pages of `bytes`, which is the file at a position in the source.
pub(in super::super::super) fn look(
    bytes: Bytes,
    file: usize,
    settings: &PdfSettings,
    limits: &Limits,
    cancel: &AtomicBool,
    mut each: impl FnMut(Look<'_>) -> Result<()>,
) -> Result<()> {
    let document = Document::open(bytes, limits, cancel)?;
    let mut kept = document.kept();
    let takes_rules = settings.mode == PdfMode::Table;
    let before = RefCell::new(None);
    for page in 0..document.pages() {
        check_cancel(cancel)?;
        each(Look {
            page,
            seen: document.page(page, &mut kept, takes_rules, limits, cancel)?,
            settings,
            file,
            longest: limits.field_bytes,
            before: &before,
        })?;
    }
    Ok(())
}

impl Look<'_> {
    /// What the page is, as a group of its own.
    pub(in super::super::super) fn group(&self) -> PageGroup {
        let Seen { frame, .. } = &self.seen;
        let [width_pt, height_pt] = frame.size().map(|side| PageUnits::Points.text(side));
        PageGroup {
            file: self.file + 1,
            first: self.page + 1,
            last: self.page + 1,
            width_pt,
            height_pt,
            rotation: frame.rotation.degrees(),
            content: match (self.seen.words.is_empty(), self.seen.has_images) {
                (false, false) => PageContent::NativeText,
                (false, true) => PageContent::NativeTextAndImages,
                (true, true) => PageContent::OnlyImages,
                (true, false) => PageContent::Neither,
            },
            invisible_text: self.seen.has_invisible_text,
        }
    }

    /// Add the native text on the whole page, including what is outside the binding's crop.
    pub(in super::super::super) fn layout<'a>(
        &self,
        layout: Option<&'a mut PdfLayout>,
        has_values: bool,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Result<Option<&'a mut LayoutPage>> {
        let Some(layout) = layout.filter(|_| self.settings.reads_page(self.page)) else {
            return Ok(None);
        };
        let layout = layout.page(self.group(), limits.retained_bytes)?;
        let units = self.settings.units;
        for (mode, kind) in [
            (PdfMode::Words, BoxKind::Word),
            (PdfMode::Lines, BoxKind::Line),
            (PdfMode::Blocks, BoxKind::Block),
        ] {
            for record in records_of(&self.seen.words, mode) {
                check_cancel(cancel)?;
                let place = region(self.page, &self.seen.frame, record, units);
                let text = (has_values && mode == PdfMode::Words).then(|| record[0].text.as_str());
                layout.add(kind, place, None, text)?;
            }
        }
        Ok(Some(layout))
    }

    /// Give each record with its number on the page, and what `columns` have of it.
    pub(in super::super::super) fn records(
        &self,
        columns: &[PdfColumn],
        mut each: impl FnMut(u32, &[Option<Cow<'_, str>>]) -> Result<()>,
    ) -> Result<()> {
        let mode = self.settings.mode;
        for record in records_of(&self.seen.words, mode) {
            let region = region(self.page, &self.seen.frame, record, self.settings.units);
            let values = columns.iter();
            let values =
                values.map(|column| value(*column, self.file, record, region, self.longest));
            each(
                number(mode, &record[0]),
                &values.collect::<Result<Vec<_>>>()?,
            )?;
        }
        Ok(())
    }
}

/// What a row of a table has in each of its columns.
pub(in super::super::super) enum RowSeen<'a> {
    /// With its number, which counts on from the pages that the table goes on from.
    Record(usize, Vec<Option<&'a str>>),
    LeftOut,
}

/// A table on a page.
pub(in super::super::super) struct TableSeen<'a> {
    look: &'a Look<'a>,
    table: Table,
    /// The position of the page where it starts, and its number there.
    origin: (usize, u32),
    /// How many rows it had before this page, if it goes on from one.
    before: Option<usize>,
}

impl Look<'_> {
    /// A table cannot continue across the start of another document.
    pub(in super::super::super) fn start_document(&self) {
        self.before.replace(None);
    }

    /// Give each table that the binding reads of the page.
    pub(in super::super::super) fn tables(
        &self,
        limits: &Limits,
        cancel: &AtomicBool,
        mut each: impl FnMut(TableSeen<'_>) -> Result<()>,
    ) -> Result<()> {
        let settings = self.settings.tables.as_ref();
        let Some(settings) = settings.filter(|settings| settings.area.reads_page(self.page)) else {
            return Ok(());
        };
        let on_page = |mut error: Error| {
            let place = format!("page {}: ", self.page + 1);
            error.message.insert_str(0, &place);
            error
        };
        let units = self.settings.units;
        let wanted: BTreeSet<&str> = match settings.naming {
            Naming::Header { .. } => settings.named_columns().collect(),
            Naming::Columns(_) => BTreeSet::new(),
        };
        let again = Again {
            seen: &self.seen,
            settings,
            wanted: &wanted,
            units,
            limits,
            cancel,
        };
        let mut before = self.before.take();
        let found = again.find(Part::default());
        let found = found.and_then(|found| match &before {
            Some(before) => again.after(found, before),
            None => Ok(found),
        });
        let found = found.map_err(on_page)?;
        let is_read =
            |table: &Table| (settings.index).is_none_or(|index| table.number as usize == index);
        let tables: Vec<_> = found.tables.into_iter().filter(is_read).collect();
        let tops: Vec<_> = (tables.iter())
            .map(|table| (table.grid.ys[0], table.grid.columns()))
            .collect();
        for mut table in tables {
            let number = table.number;
            let joined = match &before {
                Some(before) => again.join(&mut table, before).map_err(on_page)?,
                None => None,
            };
            let is_repeated = |name: &Option<String>| {
                name.as_ref()
                    .is_some_and(|name| settings.repeated.contains(name))
            };
            let repeats: Vec<bool> = table.names.iter().map(is_repeated).collect();
            let none = LeaveOut::default();
            let left_out = rules(&table, &settings.leave_out, &none);
            let left_out = left_out.locate(|name| table.named(name).next());
            let left_out = left_out.map_err(on_page)?;
            let on_table = |error| on_page(in_table(error, number, None));
            let mut own = match joined {
                Some(_) => before.take().expect("it was joined to that"),
                None => Before::new(&table, (self.page, number)),
            };
            let next = tops.iter();
            let next =
                next.filter(|(top, width)| *width == repeats.len() && *top > table.grid.ys[0]);
            let next = next.map(|(top, _)| *top).min().unwrap_or(i64::MAX);
            table.stop(&settings.stop_at, &found.texts, next, &self.seen.words);
            table.fill(&repeats, &left_out, std::mem::take(&mut own.carried));
            let mut rows = (table.start..table.end).rev();
            let read: Vec<_> = (0..repeats.len()).collect();
            let last = rows.find(|row| {
                let kind = table.kind(*row, &left_out, &repeats, &read);
                matches!(kind, Kind::Record)
            });
            own.carried = match last {
                Some(row) => table.values(row, &repeats, self.page, &self.seen.frame, units),
                None => table.carried(),
            };
            let table = TableSeen {
                look: self,
                origin: own.origin,
                before: joined.is_some().then_some(own.rows),
                table,
            };
            own.rows = table.count(&left_out);
            let is_open = !table.table.is_stopped && settings.continuation != Continuation::None;
            self.before.replace(is_open.then_some(own));
            each(table).map_err(on_table)?;
        }
        Ok(())
    }
}

/// What to leave out of a table. One that lacks the columns that say so need not have them.
fn rules<'a>(table: &Table, own: &'a LeaveOut, none: &'a LeaveOut) -> &'a LeaveOut {
    let mut names = own.columns();
    match names.all(|name| table.named(name).next().is_some()) {
        true => own,
        false => none,
    }
}

impl TableSeen<'_> {
    pub(in super::super::super) fn number(&self) -> u32 {
        self.table.number
    }

    /// The page and table of its records as they say it, which are those where it starts.
    pub(in super::super::super) fn origin(&self) -> (usize, usize) {
        (self.origin.0 + 1, self.origin.1 as usize)
    }

    /// For each row at its top that is no record, whether it is the rest of one on a page before.
    fn top(&self, left_out: &NotRecords<'_>) -> impl Iterator<Item = bool> {
        let table = &self.table;
        let settings = self.look.settings.tables.as_ref();
        let wrapped = settings.and_then(|settings| table.wrapped(settings));
        let rows = (table.start..table.end).take_while(|_| self.before.is_some());
        let is_none = |row| table.is_said(row, left_out) || table.filled(row).is_empty();
        rows.map_while(move |row| match is_none(row) {
            true => Some(false),
            false => table.is_rest(row, wrapped.as_ref()).then_some(true),
        })
    }

    /// How many rows the table has up to the end of this page.
    fn count(&self, left_out: &NotRecords<'_>) -> usize {
        let rests = self.top(left_out).filter(|is_rest| *is_rest).count();
        match self.before {
            Some(before) => before + self.table.end - self.table.start - rests,
            None => self.table.end,
        }
    }

    /// The names of its columns, also those that have none.
    pub(in super::super::super) fn names(&self) -> &[Option<String>] {
        &self.table.names
    }

    pub(in super::super::super) fn drawn(&self) -> DrawnTable {
        let (look, table) = (self.look, &self.table);
        let whole = table.whole(look.page, &look.seen.frame, look.settings.units);
        DrawnTable {
            file: look.file + 1,
            page: look.page + 1,
            table: table.number as usize,
            rows: table.grid.rows(),
            columns: table.grid.columns(),
            bbox: [0, 1, 2, 3].map(|edge| whole.edge_text(edge)),
        }
    }

    /// Add the table, its columns, and all of its cells, including merged and empty cells.
    pub(in super::super::super) fn layout(
        &self,
        layout: &mut LayoutPage,
        has_values: bool,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let (look, table) = (self.look, &self.table);
        let (page, frame, units) = (look.page, &look.seen.frame, look.settings.units);
        let table_num = table.number as usize;
        let name = format!("Table {table_num}");
        layout.add_with_table(
            BoxKind::Table,
            table.whole(page, frame, units),
            Some(&name),
            None,
            Some(table_num),
            None,
            None,
        )?;
        let rows = 0..table.grid.rows();
        for col in 0..table.grid.columns() {
            check_cancel(cancel)?;
            let bounds = table.grid.bounds(&rows, &(col..col + 1));
            let place = super::documents::region(page, frame, bounds, units);
            let col_name = table.names.get(col).and_then(Option::as_deref);
            layout.add_with_table(
                BoxKind::Column,
                place,
                col_name,
                None,
                Some(table_num),
                Some(col + 1),
                None,
            )?;
        }
        for (idx, cell) in table.grid.cells.iter().enumerate() {
            check_cancel(cancel)?;
            let bounds = table.grid.bounds(&cell.rows, &cell.columns);
            let place = super::documents::region(page, frame, bounds, units);
            let col_name = table
                .names
                .get(cell.columns.start)
                .and_then(Option::as_deref);
            let text = has_values
                .then(|| table.cell_text(idx))
                .filter(|text| !text.is_empty());
            layout.add_with_table(
                BoxKind::Cell,
                place,
                col_name,
                text,
                Some(table_num),
                Some(cell.columns.start + 1),
                Some(cell.rows.start + 1),
            )?;
        }
        Ok(())
    }

    /// Give each row with its number, and then what a run would refuse or could misread, with
    /// the row where it is first.
    pub(in super::super::super) fn rows(
        &self,
        mut each: impl FnMut(usize, RowSeen<'_>) -> Result<()>,
    ) -> Result<Vec<(Note, usize)>> {
        let table = &self.table;
        let columns = table.grid.columns();
        let settings = self.look.settings.tables.as_ref();
        let settings = settings.expect("a table is only looked at with its settings");
        let mut repeats = vec![false; columns];
        for name in &settings.repeated {
            table.named(name).for_each(|at| repeats[at] = true);
        }
        let place = |name: &str| table.named(name).next();
        let none = LeaveOut::default();
        let left_out = rules(table, &settings.leave_out, &none).locate(place)?;
        let mut notes: Vec<(Note, usize)> = Vec::new();
        if !table.uneven.is_empty() || table.has_heading_above_others() {
            notes.push((
                Note {
                    code: "HEADER_ROWS",
                    message:
                        "a heading covers other headings, or rows below those with the column names"
                            .into(),
                    remediation: "Set header_rows to the number of rows that the headings take."
                        .into(),
                    places: Vec::new(),
                },
                table.start.saturating_sub(1),
            ));
        }
        if table.is_proposed {
            notes.push((
                Note {
                    code: "HEADINGS_PROPOSED",
                    message: "the names of the columns are proposed from the space between texts"
                        .into(),
                    remediation: "Compare them with the page. A recipe that reads some of them finds the table by them.".into(),
                    places: Vec::new(),
                },
                0,
            ));
        }
        if table.below > 0 {
            notes.push((
                Note {
                    code: "TEXT_BELOW_TABLE",
                    message: "lines of text below the table are not read".into(),
                    remediation: "Compare the last row with the page. If the table goes on after a gap, say where its rows are with horizontal_strategy explicit.".into(),
                    places: Vec::new(),
                },
                table.grid.rows() - 1,
            ));
        }
        if let Some((row, _)) = table.merges_rows(&repeats) {
            notes.push((
                Note {
                    code: "MERGED_CELLS",
                    message: "a cell covers several rows, and only the first has its text".into(),
                    remediation: "To have it in every row that it covers, name its column in repeated_columns. Do not do so for amounts, which would then count for each row.".into(),
                    places: Vec::new(),
                },
                row,
            ));
        }
        let read: Vec<usize> = (0..columns).collect();
        // The rest of a row of the page before is no record.
        let rests: Vec<bool> = self.top(&left_out).collect();
        let last = self.count(&left_out);
        for row in table.start..table.end {
            if rests.get(row - table.start) == Some(&true) {
                continue;
            }
            match table.kind(row, &left_out, &repeats, &read) {
                Kind::Nothing => {}
                Kind::LeftOut => each(row + 1, RowSeen::LeftOut)?,
                Kind::Record => {
                    let texts = read.iter().map(|column| table.text(row, *column, &repeats));
                    let texts = texts.map(|text| text.filter(|text| !text.is_empty()));
                    // All rows after this one count too.
                    let number = last + row + 1 - table.end;
                    each(row + 1, RowSeen::Record(number, texts.collect()))?;
                }
                Kind::Wrong(fault) => {
                    if notes.iter().all(|(note, _)| note.code != fault.code()) {
                        notes.push((
                            Note {
                                code: fault.code(),
                                message: format!("{}. A run refuses it", fault.message()),
                                remediation: fault.remediation().into(),
                                places: Vec::new(),
                            },
                            row,
                        ));
                    }
                }
            }
        }
        Ok(notes)
    }
}
