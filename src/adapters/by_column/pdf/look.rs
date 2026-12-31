//! Go through a PDF for `inspect`, which has no recipe yet: what each page is, and the records
//! or tables that a binding makes of it. Everything is read and checked as a run does it, but in order.
use super::super::super::leave_out::LeaveOut;
use super::super::super::pdf_settings::{PdfColumn, PdfMode, PdfSettings};
use super::super::super::table_settings::Naming;
use super::document::{Document, Seen};
use super::records::{number, records_of, region, value};
use super::tables::{Kind, Table, in_table, of_page};
use crate::adapters::{DrawnTable, Note, PageContent, PageGroup, check_cancel};
use crate::columns::PageUnits;
use crate::model::{Error, Limits, Result};
use bytes::Bytes;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// A page, and what is needed to make records of it.
pub(in super::super::super) struct Look<'a> {
    page: usize,
    seen: Seen,
    settings: &'a PdfSettings,
    file: usize,
    longest: usize,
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
    for page in 0..document.pages() {
        check_cancel(cancel)?;
        each(Look {
            page,
            seen: document.page(page, &mut kept, takes_rules, limits, cancel)?,
            settings,
            file,
            longest: limits.field_bytes,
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
    Record(Vec<Option<&'a str>>),
    LeftOut,
}

/// A table on a page.
pub(in super::super::super) struct TableSeen<'a> {
    look: &'a Look<'a>,
    table: Table,
}

impl Look<'_> {
    /// Give each table that the binding reads of the page.
    pub(in super::super::super) fn tables(
        &self,
        limits: &Limits,
        cancel: &AtomicBool,
        mut each: impl FnMut(TableSeen<'_>) -> Result<()>,
    ) -> Result<()> {
        let settings = self.settings.tables.as_ref();
        let Some(settings) = settings.filter(|settings| settings.reads_page(self.page)) else {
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
        let found = of_page(&self.seen, settings, &wanted, units, limits, cancel);
        let tables = found.map_err(on_page)?.tables;
        let is_read =
            |table: &Table| (settings.index).is_none_or(|index| table.number as usize == index);
        for mut table in tables.into_iter().filter(is_read) {
            let number = table.number;
            let is_repeated = |name: &Option<String>| {
                name.as_ref()
                    .is_some_and(|name| settings.repeated.contains(name))
            };
            let repeats: Vec<bool> = table.names.iter().map(is_repeated).collect();
            let none = LeaveOut::default();
            let left_out = rules(&table, &settings.leave_out, &none);
            let left_out = left_out.locate(|name| table.named(name).next());
            let left_out = left_out.map_err(on_page)?;
            table.fill(&repeats, &left_out);
            each(TableSeen { look: self, table })
                .map_err(|error| on_page(in_table(error, number, None)))?;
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
        for row in table.start..table.grid.rows() {
            match table.kind(row, &left_out, &repeats, &read) {
                Kind::Nothing => {}
                Kind::LeftOut => each(row + 1, RowSeen::LeftOut)?,
                Kind::Record => {
                    let texts = read.iter().map(|column| table.text(row, *column, &repeats));
                    let texts = texts.map(|text| text.filter(|text| !text.is_empty()));
                    each(row + 1, RowSeen::Record(texts.collect()))?;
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
