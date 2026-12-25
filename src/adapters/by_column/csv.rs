//! Read the records of CSV files straight into columns.
//!
//! The cells of many records are found first, and then the values of one column after
//! another are read. This takes files that are written as RFC 4180 says. One with anything
//! else in it is given up, and the reader of single records then says what is wrong and
//! where.
use super::super::{
    check_cancel,
    csv::{CsvRecords, text_of},
    csv_settings::CsvDialect,
    formats::Formats,
    leave_out::NotRecords,
};
use super::cells::{CellFinder, Syntax};
use super::scan::any_of_64;
use super::takes::{Take, Use, takes_of_columns};
use super::{GiveUp, Read};
use crate::columns::{FilePlaces, Form, Numbered, Part, Spans};
use crate::model::*;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Reads files of one source, or parts of them.
pub(super) struct CsvReader<'a> {
    dialect: &'a CsvDialect,
    missing: Missing<'a>,
    field_bytes: usize,
    cancel: &'a AtomicBool,
    takes: Vec<Take<'a>>,
    /// The column of a file that each field is read from.
    names: Vec<&'a str>,
    /// What becomes of the values of each column of the file being read.
    uses: Vec<Use>,
    /// The rows of that file that the binding says are no records, if it names any.
    leaves_out: Option<Arc<NotRecords<'a>>>,
    files: Vec<FilePlaces>,
}

/// The cells that say a value is missing.
#[derive(Clone, Copy)]
struct Missing<'a> {
    tokens: &'a [String],
    /// A bit for each length that a token has, the last one for all longer ones.
    lens: u32,
    /// The same without the tokens that start with a backslash. Reading many cells at once
    /// stops at a backslash anyway.
    plain_lens: u32,
}

impl<'a> Missing<'a> {
    fn new(tokens: &'a [String]) -> Self {
        let [mut lens, mut plain_lens] = [0; 2];
        for token in tokens {
            lens |= Self::len(token.len());
            if !token.starts_with('\\') {
                plain_lens |= Self::len(token.len());
            }
        }
        Self {
            tokens,
            lens,
            plain_lens,
        }
    }

    #[inline]
    fn len(len: usize) -> u32 {
        1 << len.min(31)
    }

    #[inline]
    fn has(self, cell: &[u8]) -> bool {
        self.lens & Self::len(cell.len()) != 0
            && self.tokens.iter().any(|token| token.as_bytes() == cell)
    }
}

impl<'a> CsvReader<'a> {
    pub(super) fn new(
        source: &'a Source,
        dialect: &'a CsvDialect,
        formats: &'a Formats,
        limits: &Limits,
        cancel: &'a AtomicBool,
    ) -> Self {
        let (takes, names) = takes_of_columns(source, Adapter::Csv, formats);
        Self {
            dialect,
            missing: Missing::new(&dialect.nulls),
            field_bytes: limits.field_bytes,
            cancel,
            takes,
            names,
            uses: Vec::new(),
            leaves_out: None,
            files: Vec::new(),
        }
    }

    pub(super) fn quote(&self) -> u8 {
        self.dialect.quote
    }

    /// A reader that goes on with the same file, and has read no records yet.
    pub(super) fn copy(&self) -> Self {
        Self {
            takes: self.takes.iter().map(Take::again).collect(),
            names: self.names.clone(),
            uses: self.uses.clone(),
            leaves_out: self.leaves_out.clone(),
            files: Vec::new(),
            ..*self
        }
    }

    /// Read a whole file: the first `len` bytes of `text`, which zeros follow.
    pub(super) fn document(&mut self, text: &[u8], len: usize, file: usize) -> Read<()> {
        let first = self.header(&text[..len])?;
        self.records(text, len, first..len, file)
    }

    /// Read the names of the columns. Gives where the first record starts.
    pub(super) fn header(&mut self, text: &[u8]) -> Read<usize> {
        let mut reader = CsvRecords::new(text, self.dialect, self.field_bytes, self.cancel);
        let before = text.len() - reader.bytes.len();
        let header = reader.header().map_err(|_| GiveUp)?;
        let column = |name: &str| header.iter().position(|column| *column == name);
        self.uses = Use::of_columns(header.len(), column, &self.names)?;
        let rules = &self.dialect.leave_out;
        self.leaves_out = match rules.columns().next() {
            Some(_) => Some(Arc::new(rules.locate(column).map_err(|_| GiveUp)?)),
            None => None,
        };
        Ok(before + reader.pos)
    }

    /// Read the records in `range` of a file of `len` bytes. The range has to be of whole
    /// records.
    pub(super) fn records(
        &mut self,
        text: &[u8],
        len: usize,
        range: Range<usize>,
        file: usize,
    ) -> Read<()> {
        check_cancel(self.cancel).map_err(|_| GiveUp)?;
        // Each cell is valid when all of them together are.
        std::str::from_utf8(&text[range.clone()]).map_err(|_| GiveUp)?;
        let syntax = Syntax {
            delimiter: self.dialect.delimiter,
            quote: self.dialect.quote,
        };
        let Self {
            takes,
            uses,
            leaves_out,
            ..
        } = self;
        let mut finder = CellFinder::new(text, len, range, syntax, uses.len());
        let (mut rows, mut elements) = (0, 0);
        let mut numbered = Numbered::default();
        // Rows that follow each other and are records.
        let mut runs: Vec<Range<usize>> = Vec::new();
        while let Some(found) = finder.next()? {
            if found.longest() > self.field_bytes {
                return Err(GiveUp);
            }
            runs.clear();
            match leaves_out {
                None => runs.push(0..found.records),
                Some(rules) => {
                    let cell = |column, row| std::str::from_utf8(found.column(column).text(row));
                    let is_record = |row: &usize| !rules.has(|column| cell(column, *row).ok());
                    for row in (0..found.records).filter(is_record) {
                        match runs.last_mut() {
                            Some(run) if run.end == row => run.end += 1,
                            _ => runs.push(row..row + 1),
                        }
                    }
                }
            }
            for (column, to) in uses.iter().enumerate() {
                for run in &runs {
                    let cells = found.column(column).first(run.end).after(run.start);
                    to.each(takes, |take| add_all(take, self.missing, cells))?;
                }
            }
            for run in &runs {
                if leaves_out.is_some() {
                    numbered.push(rows, (elements + run.start) as u64);
                }
                rows += run.len();
            }
            elements += found.records;
        }
        self.files.push(FilePlaces {
            file,
            rows,
            elements: u32::try_from(elements).map_err(|_| GiveUp)?,
            numbered,
            counts_elements: true,
            left_out: elements - rows,
            ..FilePlaces::default()
        });
        Ok(())
    }

    /// Take the records read so far, and go on with none.
    pub(super) fn parts(&mut self) -> Vec<Part> {
        vec![Part {
            columns: self.takes.iter_mut().map(Take::filled).collect(),
            files: std::mem::take(&mut self.files),
        }]
    }
}

/// Add the values that `cells` say.
fn add_all(take: &mut Take<'_>, missing: Missing<'_>, cells: Spans<'_>) -> Read<()> {
    let mut at = 0;
    while at < cells.len() {
        at += take.texts(cells.after(at), missing.plain_lens)?;
        if at < cells.len() {
            add(take, missing, cells.text(at))?;
            at += 1;
        }
    }
    Ok(())
}

/// Add the value that `cell` says.
fn add(take: &mut Take<'_>, missing: Missing<'_>, cell: &[u8]) -> Read<()> {
    if missing.has(cell) || cell.is_empty() && !take.is_string() {
        return take.missing(Some(valid(cell)?));
    }
    // The first of two backslashes says that the text is not a missing value.
    if cell.first() == Some(&b'\\') {
        let cell = valid(cell)?;
        return take.said(text_of(cell), cell, Form::Text);
    }
    take.text(cell, Form::Text)
}

fn valid(cell: &[u8]) -> Read<&str> {
    std::str::from_utf8(cell).map_err(|_| GiveUp)
}

/// What some bytes of a file say about where its records end, whatever stands before them.
pub(super) struct Turns {
    /// Whether the bytes have an odd number of quotes, so that quotes that are open before
    /// them are closed after them, and the other way around.
    odd: bool,
    /// Where the first line that ends outside quotes ends, when no quotes are open before
    /// the bytes, and when they are.
    ends: [Option<usize>; 2],
}

impl Turns {
    pub(super) fn of(text: &[u8], range: Range<usize>, quote: u8) -> Self {
        let mut turns = Self {
            odd: false,
            ends: [None; 2],
        };
        for block in range.clone().step_by(64) {
            let within = match range.end - block {
                64.. => u64::MAX,
                rest => (1 << rest) - 1,
            };
            let quotes = any_of_64(text, block, [quote]) & within;
            if turns.ends.contains(&None) {
                let mut lines = any_of_64(text, block, [b'\n']) & within;
                while lines != 0 {
                    let line = lines.trailing_zeros();
                    let before = (quotes & ((1 << line) - 1)).count_ones() % 2 == 1;
                    let end = &mut turns.ends[usize::from(turns.odd ^ before)];
                    end.get_or_insert(block + line as usize + 1);
                    lines &= lines - 1;
                }
            }
            turns.odd ^= quotes.count_ones() % 2 == 1;
        }
        turns
    }

    /// Where to split a file: a record starts at each of these places. The first is
    /// `first`, where `turns`, which follow each other, start as well.
    pub(super) fn starts(first: usize, turns: &[Turns]) -> Vec<usize> {
        let mut open = false;
        let mut starts = vec![first];
        for (nth, turn) in turns.iter().enumerate() {
            let end = turn.ends[usize::from(open)].filter(|_| nth > 0);
            starts.extend(end);
            open ^= turn.odd;
        }
        starts
    }
}
