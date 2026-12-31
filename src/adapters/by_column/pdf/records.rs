//! The records that one source makes of the words on the pages of a PDF: its words, lines or
//! blocks. The words are the same for every source, and what each keeps of them is its own.
use super::super::super::{
    budgets::limit,
    loading::Panic,
    pdf_settings::{PdfColumn, PdfMode, PdfSettings},
};
use super::super::Checked;
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::pieces::Scanned;
use super::super::takes::{Take, boxed};
use super::frame::Frame;
use super::words::Word;
use crate::columns::{Form, PageUnits, Part, Region};
use crate::model::*;
use std::borrow::Cow;

/// What a source reads of a PDF.
pub(super) struct Wanted {
    pub(super) settings: PdfSettings,
    /// What each of its fields reads.
    pub(super) columns: Vec<PdfColumn>,
    /// The position of the file in the source.
    pub(super) file: usize,
    /// The most records that the source may have.
    pub(super) most: usize,
    /// The most bytes that a value may have.
    pub(super) longest: usize,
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
    wanted: &'a Wanted,
    records: OneByOne<'a, 'a>,
    state: State,
}

impl<'a> Records<'a> {
    pub(super) fn new(wanted: &'a Wanted, records: OneByOne<'a, 'a>) -> Self {
        Self {
            wanted,
            records,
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

    /// Say that nothing can be read from here on.
    pub(super) fn stop(&mut self, error: Box<Error>, panic: Option<Panic>) {
        self.state = State::Stopped(error, panic);
    }

    /// Add what the source reads of the page at a position.
    pub(super) fn page(&mut self, page: usize, frame: &Frame, words: &[Word]) {
        match self.add(page, frame, words) {
            Ok(()) if self.records.usable() > self.wanted.most => self.state = State::Enough,
            Ok(()) => {}
            Err(error) => self.stop(error, None),
        }
    }

    fn add(&mut self, page: usize, frame: &Frame, words: &[Word]) -> Checked<()> {
        let Wanted {
            settings,
            columns,
            file,
            most,
            longest,
        } = self.wanted;
        let records = &mut self.records;
        records.page(page as u32);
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

    /// What the source has of the pages. None when they do not count.
    pub(super) fn finish(self) -> Option<(Part, Scanned)> {
        let (stop, panic) = match self.state {
            State::Reading | State::Enough => (None, None),
            State::GaveUp => return None,
            State::Stopped(error, panic) => (Some(error), panic),
        };
        Some(self.records.into_piece(stop, panic))
    }
}

/// The number on its page of what `word` is a record of, or a part of. Those that are one record
/// follow each other.
pub(super) fn number(mode: PdfMode, word: &Word) -> u32 {
    match mode {
        PdfMode::Words => word.word,
        PdfMode::Lines => word.line,
        PdfMode::Blocks => word.block,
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
        PdfColumn::Edge(edge) => region.edge_text(edge).into(),
        // Nothing was recognized, so there is nothing to be sure of.
        PdfColumn::Confidence => return Ok(None),
        PdfColumn::Origin => Cow::Borrowed(TextOrigin::Native.as_str()),
    }))
}
