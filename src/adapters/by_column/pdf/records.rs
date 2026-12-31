//! The records that one source makes of the words on the pages of a PDF: its words, lines or
//! blocks, or with `table_records.rs` the rows of its tables. What a page shows is the same for
//! every source, and what each keeps of it is its own.
use super::super::super::{
    budgets::limit,
    loading::Panic,
    pdf_settings::{PdfColumn, PdfFields, PdfMode, PdfSettings},
};
use super::super::Checked;
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::pieces::{Failure, Scanned};
use super::super::takes::{Take, boxed};
use super::document::Seen;
use super::documents::{self, Document};
use super::frame::Frame;
use super::going_on::{Going, Held};
use super::invalid;
use super::table_records::{Reads, Tally};
use super::tables::Found;
use super::words::Word;
use crate::columns::{Form, PageUnits, Part, Region};
use crate::model::*;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// What a source reads of a PDF.
pub(super) struct Wanted {
    pub(super) settings: PdfSettings,
    /// What each of its fields reads.
    pub(super) fields: PdfFields,
    /// The position of the file in the source.
    pub(super) file: usize,
    /// The most records that the source may have.
    pub(super) most: usize,
    /// The most bytes that a value may have, and those that wait together.
    pub(super) longest: usize,
    pub(super) most_held: usize,
}

impl Wanted {
    /// How it reads tables, if it does.
    pub(super) fn reads(&self) -> Option<Reads<'_>> {
        let PdfFields::OfTables(fields, _) = &self.fields else {
            return None;
        };
        Some(Reads {
            settings: &self.settings,
            tables: self.settings.tables.as_ref()?,
            fields,
            file: self.file,
            most: self.most,
        })
    }

    /// How it reads the labels of documents, if it does: for a record of each, or for the rows
    /// of their tables.
    pub(super) fn reads_labels(&self) -> Option<documents::Reads<'_>> {
        let fields = match &self.fields {
            PdfFields::OfDocuments(fields) => fields,
            PdfFields::OfTables(_, labels) => labels.as_ref()?,
            PdfFields::OfText(_) => return None,
        };
        Some(documents::Reads {
            settings: self.settings.documents.as_ref()?,
            fields,
            file: self.file,
            field_bboxes: self.settings.field_bboxes,
            units: self.settings.units,
        })
    }

    /// Whether what it reads of a page depends on the page before.
    pub(super) fn joins(&self) -> bool {
        self.reads().is_some_and(|reads| reads.joins()) || self.reads_labels().is_some()
    }

    /// What it finds by itself on the page at a position, before the pages are put together.
    pub(super) fn find(
        &self,
        page: usize,
        seen: &Seen,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> OfPage {
        let labels = self.reads_labels();
        OfPage {
            labels: labels.map(|reads| reads.find(page, seen, limits, cancel)),
            tables: (self.reads()).map(|reads| reads.find(seen, limits, cancel)),
        }
    }
}

/// What a page has for a source that takes the pages one after another.
pub(super) struct OfPage {
    labels: Option<Result<documents::OnPage>>,
    tables: Option<Result<Found>>,
}

impl OfPage {
    pub(super) fn is_err(&self) -> bool {
        matches!(self.labels, Some(Err(_))) || matches!(self.tables, Some(Err(_)))
    }
}

/// How far a source is with some pages.
enum State {
    Reading,
    /// It has more records than it may have, which is found once they are counted.
    Enough,
    /// Something before these pages is wrong, so they do not count.
    GaveUp,
    Stopped(Box<Error>, Option<Panic>),
}

/// The records that a source has so far of some pages.
pub(super) struct Records<'a> {
    wanted: Arc<Wanted>,
    records: OneByOne<'a, 'a>,
    /// What was found of the tables, when it reads those.
    tally: Tally,
    /// How far it is with a table that can go on.
    going: Going,
    documents: documents::Going,
    state: State,
}

impl<'a> Records<'a> {
    pub(super) fn new(wanted: &Arc<Wanted>, records: OneByOne<'a, 'a>) -> Self {
        let has_labels = wanted.reads().is_some() && wanted.reads_labels().is_some();
        let held = has_labels.then(|| Held::new(wanted.most, wanted.most_held));
        Self {
            wanted: Arc::clone(wanted),
            records,
            tally: Tally::default(),
            going: held.map(Going::holding).unwrap_or_default(),
            documents: documents::Going::default(),
            state: State::Reading,
        }
    }

    /// The same, when the source still takes the next page.
    pub(super) fn open(&mut self) -> Option<&mut Self> {
        if matches!(self.state, State::Reading) && !self.records.still_counts() {
            self.state = State::GaveUp;
        }
        matches!(self.state, State::Reading).then_some(self)
    }

    /// Whether it reads the page at a position.
    pub(super) fn reads(&self, page: usize) -> bool {
        self.wanted.settings.reads_page(page)
    }

    pub(super) fn reads_tables(&self) -> bool {
        self.wanted.settings.mode == PdfMode::Table
    }

    /// Say that nothing can be read from here on.
    pub(super) fn stop(&mut self, error: Box<Error>, panic: Option<Panic>) {
        self.state = State::Stopped(error, panic);
    }

    /// Add what the source reads of the page at a position.
    pub(super) fn page(&mut self, page: usize, seen: &Seen, limits: &Limits, cancel: &AtomicBool) {
        let wanted = Arc::clone(&self.wanted);
        match (&wanted.fields, wanted.reads()) {
            (PdfFields::OfText(columns), _) => {
                let added = self.add(page, &seen.frame, &seen.words, columns);
                self.added(added);
            }
            (_, Some(reads)) => {
                let found = reads.find(seen, limits, cancel);
                self.tables(page, seen, found, limits, cancel);
            }
            (_, None) => unreachable!("documents take the pages one after another"),
        }
    }

    /// Add what was found on a page, for a source that takes them one after another.
    pub(super) fn found(
        &mut self,
        page: usize,
        seen: &Seen,
        found: OfPage,
        limits: &Limits,
        cancel: &AtomicBool,
    ) {
        let wanted = Arc::clone(&self.wanted);
        // They say whether the tables of the page are of another document.
        if let (Some(reads), Some(found)) = (wanted.reads_labels(), found.labels) {
            let ended = found.and_then(|found| {
                reads.page(
                    (page, seen),
                    found,
                    &mut self.documents,
                    (limits, cancel),
                    None,
                )
            });
            let added = ended.map_err(boxed).and_then(|ended| match ended {
                Some(document) => self.end(&reads, &document),
                None => Ok(()),
            });
            self.added(added);
            if let Some((top, is_first)) = reads.starts_on(page, &self.documents) {
                self.going.starts(page, top, is_first);
            }
        }
        if let (State::Reading, Some(found)) = (&self.state, found.tables) {
            self.tables(page, seen, found, limits, cancel);
        }
    }

    /// Add the record of a document that ends, or those of the rows in it.
    fn end(&mut self, reads: &documents::Reads<'_>, document: &Document) -> Checked<()> {
        if self.going.held.is_none() {
            return reads.add(document, &mut self.records);
        }
        let rows = self.going.end(reads, document, &mut self.records)?;
        self.tally.document(rows);
        Ok(())
    }

    /// Add what the source reads of the tables that were found on a page.
    fn tables(
        &mut self,
        page: usize,
        seen: &Seen,
        found: Result<Found>,
        limits: &Limits,
        cancel: &AtomicBool,
    ) {
        let wanted = Arc::clone(&self.wanted);
        let Some(reads) = wanted.reads() else {
            return;
        };
        let into = (&mut self.records, &mut self.tally, &mut self.going);
        let added = reads.page(page, seen, found, into, (limits, cancel));
        self.added(added);
    }

    fn added(&mut self, added: Checked<()>) {
        match added {
            Ok(()) if self.records.usable() > self.wanted.most => {
                self.tally.enough();
                self.state = State::Enough;
            }
            Ok(()) => {}
            Err(error) => self.stop(error, None),
        }
    }

    fn add(
        &mut self,
        page: usize,
        frame: &Frame,
        words: &[Word],
        columns: &[PdfColumn],
    ) -> Checked<()> {
        let Wanted {
            settings,
            file,
            most,
            longest,
            ..
        } = &*self.wanted;
        let records = &mut self.records;
        records.within(&[page as u32]);
        for record in records_of(words, settings.mode) {
            records.number(number(settings.mode, &record[0]).into());
            let region = region(page, frame, record, settings.units);
            if settings.field_bboxes {
                records.region(region);
            }
            records.record(After::Every, |at, take| {
                add(take, columns[at], *file, record, region, *longest)
            })?;
            if records.usable() > *most {
                break;
            }
        }
        Ok(())
    }

    /// What the source has of a whole file whose tables go on over its pages. None when that
    /// does not count.
    pub(super) fn finish_file(mut self) -> Option<(Vec<Part>, Option<Failure>, Tally)> {
        if matches!(self.state, State::Reading | State::Enough)
            && let Err(error) = self.going.next(None, &mut self.records)
        {
            self.stop(error, None);
        }
        let wanted = Arc::clone(&self.wanted);
        if let Some(reads) = wanted.reads_labels() {
            if matches!(self.state, State::Reading | State::Enough)
                && let Err(error) = self.last_document(&reads)
            {
                self.stop(error, None);
            }
            self.tally.labels = Some(reads.describe(&self.documents));
        }
        let (stop, panic) = match self.state {
            State::Reading | State::Enough => (None, None),
            State::GaveUp => return None,
            State::Stopped(error, panic) => (Some(error), panic),
        };
        let (parts, failure) = self.records.finish(stop, panic);
        Some((parts, failure, self.tally))
    }

    fn last_document(&mut self, reads: &documents::Reads<'_>) -> Checked<()> {
        match reads.end(&mut self.documents).map_err(boxed)? {
            Some(document) => self.end(reads, &document),
            None => Err(boxed(invalid("the file has no page that is read"))),
        }
    }

    /// Whether more pages can still count, for a source that takes them one after another. This
    /// ends a part when it has many records.
    pub(super) fn needs_more(&mut self) -> bool {
        if matches!(self.state, State::Reading) && !self.records.needs_more() {
            self.state = State::GaveUp;
        }
        matches!(self.state, State::Reading)
    }

    /// What the source has of the pages. None when they do not count.
    pub(super) fn finish(self) -> Option<(Part, Scanned, Tally)> {
        let (stop, panic) = match self.state {
            State::Reading | State::Enough => (None, None),
            State::GaveUp => return None,
            State::Stopped(error, panic) => (Some(error), panic),
        };
        let (part, scanned) = self.records.into_piece(stop, panic);
        Some((part, scanned, self.tally))
    }
}

/// The number on its page of what `word` is a record of, or a part of. Those that are one record
/// follow each other.
pub(super) fn number(mode: PdfMode, word: &Word) -> u32 {
    match mode {
        PdfMode::Words => word.word,
        PdfMode::Lines => word.line,
        PdfMode::Blocks => word.block,
        PdfMode::Table | PdfMode::Document => {
            unreachable!("a row or a document is no part of the text")
        }
    }
}

/// The words of each record of a page.
pub(super) fn records_of(words: &[Word], mode: PdfMode) -> impl Iterator<Item = &[Word]> {
    words.chunk_by(move |a, b| number(mode, a) == number(mode, b))
}

/// Where the record of these words is, on the page at a position.
pub(super) fn region(page: usize, frame: &Frame, words: &[Word], units: PageUnits) -> Region {
    let others = words[1..].iter();
    let bounds = others.fold(words[0].bounds, |all, word| all.union(word.bounds));
    Region {
        page: page as u32 + 1,
        edges: frame.edges(bounds, units),
        units,
    }
}

/// The text of the words of a record: with a space between those of a line, and with each line
/// of a block on one of its own. Fails before a text longer than `longest` takes memory.
fn joined(words: &[Word], longest: usize) -> Result<Cow<'_, str>> {
    let separators = words.len() - 1;
    let bytes = words.iter().map(|word| word.text.len()).sum::<usize>() + separators;
    limit(bytes <= longest, "PDF field bytes")?;
    if let [word] = words {
        return Ok(Cow::Borrowed(&word.text));
    }
    let mut text = String::with_capacity(bytes);
    text.push_str(&words[0].text);
    for pair in words.windows(2) {
        text.push(if pair[0].line == pair[1].line {
            ' '
        } else {
            '\n'
        });
        text.push_str(&pair[1].text);
    }
    Ok(Cow::Owned(text))
}

/// Add what the column of a record says to the field that reads it.
fn add(
    take: &mut Take<'_>,
    column: PdfColumn,
    file: usize,
    words: &[Word],
    region: Region,
    longest: usize,
) -> std::result::Result<(), Wrong> {
    let value = value(column, file, words, region, longest);
    match value.map_err(|error| Wrong::Rest(boxed(error)))? {
        Some(text) => take.text(text.as_bytes(), Form::Text),
        None => take.missing(None),
    }
    .map_err(Wrong::Value)
}

/// What the column of a record says, if anything. `file` is the position of the file in the
/// source, and `words` are the ones that the record is made of.
pub(super) fn value(
    column: PdfColumn,
    file: usize,
    words: &[Word],
    region: Region,
    longest: usize,
) -> Result<Option<Cow<'_, str>>> {
    let first = &words[0];
    Ok(Some(match column {
        PdfColumn::File => (file + 1).to_string().into(),
        PdfColumn::Page => region.page.to_string().into(),
        PdfColumn::Block => first.block.to_string().into(),
        PdfColumn::Line => first.line.to_string().into(),
        PdfColumn::Word => first.word.to_string().into(),
        PdfColumn::Text => joined(words, longest)?,
        PdfColumn::Table | PdfColumn::Row | PdfColumn::LastPage => {
            unreachable!("only a table or a document has these")
        }
        PdfColumn::Edge(edge) => region.edge_text(edge).into(),
        // Nothing was recognized, so there is nothing to be sure of.
        PdfColumn::Confidence => return Ok(None),
        PdfColumn::Origin => Cow::Borrowed(TextOrigin::Native.as_str()),
    }))
}
