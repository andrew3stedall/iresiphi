//! Read the records of SQLite tables straight into columns.
//!
//! SQLite itself opens the database, and says where a table starts in the file and what
//! columns it has. The pages with its records are then read here, by several threads at
//! once. Anything there is no case for, such as a float, is given up: SQLite then reads the
//! table, or says what is wrong with it.
use super::super::{check_cancel, formats::Formats, sqlite};
use super::pages::{Cell, Pages, varint};
use super::takes::{Take, Use, takes_of_columns};
use super::{GiveUp, Read};
use crate::columns::{FilePlaces, Form, Numbered, Part, Span, Spans};
use crate::model::*;
use rusqlite::Connection;
use std::sync::atomic::AtomicBool;

/// How many records are taken apart before their values are read, one column after another.
/// What is known of them then fits in the cache of a processor.
const BLOCK_ROWS: usize = 512;
/// How many bytes of records that do not fit in a page are put together for them at most,
/// before their values are read.
const BESIDE: usize = 1 << 20;
/// Bytes that follow such a record, so that a whole word can be read from where a value is.
const AFTER: usize = 16;

/// The kinds of values in a record: numbers up to [`LAST_WHOLE`] are whole, and the last
/// two of those say the value themselves.
const NULL: u8 = 0;
const ZERO: u8 = 8;
const LAST_WHOLE: u8 = 9;
const FLOAT: u8 = 7;
const TEXT: u8 = 13;
/// The sizes of the values of each kind below [`TEXT`].
const SIZES: [u8; 12] = [0, 1, 2, 3, 4, 6, 8, 8, 0, 0, 0, 0];

/// Reads pages of one table for one source.
pub(super) struct TableReader<'a> {
    pages: Pages,
    field_bytes: usize,
    cancel: &'a AtomicBool,
    takes: Vec<Take<'a>>,
    /// What becomes of the rowids, beside that they say where the records are.
    rowids: Use,
    /// Whether each column of a record is read, up to the last that is.
    wanted: Vec<bool>,
    /// Those that are.
    slots: Vec<Slot>,
    /// Whether the table has an index, in which SQLite may count its records.
    pub(super) is_indexed: bool,
    block: Block,
}

/// A column of a table that at least one field reads.
#[derive(Clone)]
struct Slot {
    uses: Use,
    /// Whether SQLite may make a float of a whole number here.
    reads_real: bool,
    /// Whether the value is missing in a record that ends before it.
    null_before: bool,
}

/// Some records that are taken apart.
#[derive(Default)]
struct Block {
    rowids: Vec<i64>,
    /// The place and the kind of each value that is read, one record's after another's.
    spans: Vec<Span>,
    kinds: Vec<u8>,
    /// Records that do not fit in a page, put together.
    beside: Vec<u8>,
    /// How many pages may still be read to put them together.
    left: usize,
}

impl Block {
    /// Go on without records.
    fn clear(&mut self) {
        self.rowids.clear();
        self.spans.clear();
        self.kinds.clear();
        self.beside.clear();
    }
}

impl<'a> TableReader<'a> {
    /// A reader of the table that `source` reads from `image`, which `conn` has open, and
    /// the pages that have its records.
    pub(super) fn new(
        image: &[u8],
        conn: &Connection,
        (source, binding): (&'a Source, &Binding),
        formats: &'a Formats,
        limits: &Limits,
        cancel: &'a AtomicBool,
    ) -> Read<(Self, Vec<u32>)> {
        let table = sqlite::stored(conn, source, binding).map_err(|_| GiveUp)?;
        let table = table.ok_or(GiveUp)?;
        let (takes, names) = takes_of_columns(source, binding.adapter, formats);
        let column = |name: &str| table.columns.iter().position(|column| column.name == name);
        let uses = Use::of_columns(table.columns.len(), column, &names).ok_or(GiveUp)?;
        let mut reader = Self {
            pages: Pages::of(image)?,
            field_bytes: limits.field_bytes,
            cancel,
            takes,
            rowids: Use::Pass,
            wanted: Vec::new(),
            slots: Vec::new(),
            is_indexed: table.is_indexed,
            block: Block::default(),
        };
        for (at, (column, uses)) in table.columns.iter().zip(uses).enumerate() {
            match uses {
                Use::Pass => {}
                uses if column.is_rowid => reader.rowids = uses,
                uses => {
                    reader.wanted.resize(at, false);
                    reader.wanted.push(true);
                    reader.slots.push(Slot {
                        uses,
                        reads_real: column.reads_real,
                        null_before: column.null_before,
                    });
                }
            }
        }
        let leaves = reader.pages.leaves(image, table.root)?;
        Ok((reader, leaves))
    }

    /// A reader of the same table that has read no records yet.
    pub(super) fn copy(&self) -> Self {
        Self {
            takes: self.takes.iter().map(Take::again).collect(),
            rowids: self.rowids.clone(),
            wanted: self.wanted.clone(),
            slots: self.slots.clone(),
            block: Block::default(),
            ..*self
        }
    }

    pub(super) fn page_size(&self) -> usize {
        self.pages.size()
    }

    /// A part of the table without records.
    pub(super) fn no_records(&self) -> Part {
        Part {
            columns: self
                .takes
                .iter()
                .map(|take| take.again().filled())
                .collect(),
            files: Vec::new(),
        }
    }

    /// Read the records in `leaves`. More than sixteen bytes follow the file in `text`.
    pub(super) fn records(mut self, text: &[u8], leaves: &[u32], file: usize) -> Read<Part> {
        check_cancel(self.cancel).map_err(|_| GiveUp)?;
        let pages = self.pages;
        let mut numbered = Numbered::default();
        let (mut rows, mut last) = (0, None);
        self.block.left = pages.count();
        for leaf in leaves {
            pages.records(text, *leaf, |cell| {
                // Locations count from zero, and the records are in the order of their rowids.
                if cell.rowid < 0 || last.replace(cell.rowid) >= Some(cell.rowid) {
                    return Err(GiveUp);
                }
                numbered.push(rows, cell.rowid as u64);
                rows += 1;
                self.record(text, &cell)
            })?;
        }
        self.take_values(text)?;
        let places = FilePlaces {
            file,
            rows,
            elements: u32::try_from(rows).map_err(|_| GiveUp)?,
            numbered,
            ..FilePlaces::default()
        };
        Ok(Part {
            columns: self.takes.iter_mut().map(Take::filled).collect(),
            files: vec![places],
        })
    }

    /// Take a record apart.
    #[inline]
    fn record(&mut self, text: &[u8], cell: &Cell) -> Read<()> {
        let end = cell.start + cell.size;
        let here = cell.start + cell.here;
        if !self.values(text, cell.start, (here, end), Span::new)? {
            self.whole_record(text, cell)?;
        }
        self.block.rowids.push(cell.rowid);
        match self.block.rowids.len() == BLOCK_ROWS || self.block.beside.len() > BESIDE {
            true => self.take_values(text),
            false => Ok(()),
        }
    }

    /// Take a record apart that does not fit in its page, after some of its values were found
    /// there.
    #[cold]
    fn whole_record(&mut self, text: &[u8], cell: &Cell) -> Read<()> {
        let values = self.block.rowids.len() * self.slots.len();
        self.block.spans.truncate(values);
        self.block.kinds.truncate(values);
        let mut beside = std::mem::take(&mut self.block.beside);
        let whole = self
            .pages
            .whole(text, cell, &mut beside, &mut self.block.left)?;
        beside.resize(whole.end + AFTER, 0);
        if beside.len() > Span::MOST {
            return Err(GiveUp);
        }
        self.values(&beside, whole.start, (whole.end, whole.end), Span::beside)?;
        self.block.beside = beside;
        Ok(())
    }

    /// Add the place and the kind of each value that is read of the record that starts at
    /// `start` and ends at `end`, but has no more than up to `here` in `text`. Gives whether
    /// that was enough.
    #[inline(always)]
    fn values(
        &mut self,
        text: &[u8],
        start: usize,
        (here, end): (usize, usize),
        span: impl Fn(usize, usize) -> Span,
    ) -> Read<bool> {
        let not_here = || if here < end { Ok(false) } else { Err(GiveUp) };
        let (header, mut at) = varint(text, start);
        // The kinds of all values come first, and then the values.
        if header > (here - start) as u64 {
            return not_here();
        }
        let values = start + header as usize;
        let mut value = values;
        for (column, wanted) in self.wanted.iter().enumerate() {
            if at >= values {
                self.add_missing(column)?;
                break;
            }
            let (kind, next) = varint(text, at);
            at = next;
            let size = match SIZES.get(kind as usize) {
                Some(size) => usize::from(*size),
                None => ((kind - 12) / 2) as usize,
            };
            if size > here - value {
                return not_here();
            }
            if *wanted {
                self.block.spans.push(span(value, size));
                // All texts are of one kind here, and all blobs.
                let other = u64::from(TEXT) - 1 + kind % 2;
                self.block.kinds.push(kind.min(other) as u8);
            }
            value += size;
        }
        // SQLite finds a record damaged for the same reasons.
        match at > values || at == values && value != end {
            true => Err(GiveUp),
            false => Ok(true),
        }
    }

    /// Add the values from column `from` on for a record from before these were added.
    #[cold]
    fn add_missing(&mut self, from: usize) -> Read<()> {
        let there = self.wanted[..from].iter().filter(|wanted| **wanted).count();
        for slot in &self.slots[there..] {
            if !slot.null_before {
                return Err(GiveUp);
            }
            self.block.spans.push(Span::default());
            self.block.kinds.push(NULL);
        }
        Ok(())
    }

    /// Read the values of the records that are taken apart, and go on without records.
    fn take_values(&mut self, text: &[u8]) -> Read<()> {
        let Self {
            block,
            takes,
            slots,
            ..
        } = self;
        let rowids = || block.rowids.iter().copied();
        self.rowids
            .try_each(takes, |take| take.integers(rowids()))?;
        for (first, slot) in slots.iter().enumerate() {
            let kinds = || block.kinds.iter().skip(first).step_by(slots.len());
            let mut from = 0;
            let mut left = kinds().map(|kind| group_of(*kind)).peekable();
            // Mostly all values of a column are of one kind.
            while let Some(kind) = left.next() {
                let mut to = from + 1;
                while left.next_if_eq(&kind).is_some() {
                    to += 1;
                }
                let places =
                    &block.spans[from * slots.len() + first..=(to - 1) * slots.len() + first];
                let spans = Spans::new(text, &block.beside, places, slots.len());
                slot.uses.try_each(takes, |take| match kind {
                    Group::Missing => Ok((from..to).try_for_each(|_| take.missing(None))?),
                    Group::Whole if !slot.reads_real => {
                        let numbers = spans.numbers().zip(kinds().skip(from));
                        take.integers(numbers.map(|(number, kind)| match *kind {
                            ZERO..=LAST_WHOLE => i64::from(kind - ZERO),
                            _ => number,
                        }))
                    }
                    Group::Text if spans.longest() <= self.field_bytes => add_texts(take, spans),
                    _ => Err(GiveUp),
                })?;
                from = to;
            }
        }
        block.clear();
        Ok(())
    }
}

/// What becomes of a value depends on this.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Missing,
    Whole,
    Text,
    /// There is no case for it.
    Other,
}

fn group_of(kind: u8) -> Group {
    match kind {
        NULL => Group::Missing,
        FLOAT => Group::Other,
        1..=LAST_WHOLE => Group::Whole,
        TEXT => Group::Text,
        _ => Group::Other,
    }
}

/// Add the values that `texts` say.
fn add_texts(take: &mut Take<'_>, texts: Spans<'_>) -> Read<()> {
    // A whole number or a boolean is never read from a text.
    if !take.is_written_as_text() || take.is_string() && !texts.are_valid() {
        return Err(GiveUp);
    }
    let mut at = 0;
    while at < texts.len() {
        at += take.texts(texts.after(at), 0).ok_or(GiveUp)?;
        if at < texts.len() {
            take.text(texts.text(at), Form::Text)?;
            at += 1;
        }
    }
    Ok(())
}
