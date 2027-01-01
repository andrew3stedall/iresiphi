//! Read the records of CSV files straight into columns.
//!
//! The cells of many records are found first, and then the values of one column after
//! another are read. This takes records that are written as RFC 4180 says, with a field for
//! each column. Where some are not, they are read one at a time, which finds what is wrong
//! and where, or that they are rows to leave out.
use super::super::{
    check_cancel,
    csv::{CsvRecords, is_left_out, text_of, width_error},
    csv_settings::CsvDialect,
    formats::Formats,
    leave_out::NotRecords,
    schemas::{UnreadNames, missing_column, unread_headers},
    values::ValueFailures,
};
use super::Checked;
use super::cells::{CellFinder, Syntax};
use super::pieces::Scanned;
use super::scan::any_of_64;
use super::takes::{LONGEST_TEXT, Take, Use, boxed, takes_of_columns};
use crate::columns::{FilePlaces, Form, Numbered, Part, Spans};
use crate::model::*;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// How many bytes are read one record at a time before many are tried again.
const ONE_BY_ONE: usize = 64 << 10;

/// Reads files of one source, or parts of them.
pub(super) struct CsvReader<'a> {
    source: &'a Source,
    dialect: &'a CsvDialect,
    /// How the values are written, or what is wrong with how the binding says it.
    formats: &'a Result<Formats>,
    missing: Missing<'a>,
    policy: &'a Policy,
    cancel: &'a AtomicBool,
    /// Those of all fields, once a file had a header.
    takes: Vec<Take<'a>>,
    /// The column of a file that each field is read from.
    names: Vec<&'a str>,
    /// What becomes of the values of each column of the file being read.
    uses: Vec<Use>,
    unread_columns: UnreadNames,
    /// The rows of that file that the binding says are no records, if it names any.
    leaves_out: Option<Arc<NotRecords<'a>>>,
    /// How many bytes stand before its first line: those of a byte order mark.
    mark: usize,
    files: Vec<FilePlaces>,
}

/// What was read of a file so far.
#[derive(Default)]
struct Done {
    /// Records, also those with a value that failed.
    rows: usize,
    /// These and the rows that are none.
    elements: usize,
    numbered: Numbered,
    failures: ValueFailures<usize>,
    /// How many records can be used, if there is one after which nothing can be read.
    ended: Option<usize>,
}

/// Why nothing more can be read of a file. Records are counted from where reading started,
/// because others are read at the same time that come before.
enum Stop {
    Error(Box<Error>),
    /// The record after so many others has so many fields.
    Width(usize, usize),
}

/// A value that no column takes: the position of its record, its field, and why.
type Failed<'a> = (usize, &'a str, Box<Error>);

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
        formats: &'a Result<Formats>,
        policy: &'a Policy,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            source,
            dialect,
            formats,
            missing: Missing::new(&dialect.nulls),
            policy,
            cancel,
            takes: Vec::new(),
            names: Vec::new(),
            uses: Vec::new(),
            unread_columns: Default::default(),
            leaves_out: None,
            mark: 0,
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
            unread_columns: Default::default(),
            leaves_out: self.leaves_out.clone(),
            files: Vec::new(),
            ..*self
        }
    }

    /// Read a whole file: the first `len` bytes of `text`, which zeros follow.
    pub(super) fn document(&mut self, text: &[u8], len: usize, file: usize) -> Scanned {
        match self.header(&text[..len]) {
            Ok(first) => self.records(text, len, first..len, file),
            Err(error) => Scanned::nothing(error),
        }
    }

    /// Read the names of the columns. Gives where the first record starts.
    pub(super) fn header(&mut self, text: &[u8]) -> Checked<usize> {
        self.unread_columns = UnreadNames::default();
        let field_bytes = self.policy.limits.field_bytes;
        let mut reader = CsvRecords::new(text, self.dialect, field_bytes, self.cancel);
        self.mark = text.len() - reader.bytes.len();
        let header = reader.header().map_err(boxed)?;
        if self.names.is_empty() {
            let formats = self
                .formats
                .as_ref()
                .map_err(|error| boxed(error.clone()))?;
            (self.takes, self.names) = takes_of_columns(self.source, Adapter::Csv, formats);
        }
        let column = |name: &str| header.iter().position(|column| *column == name);
        let mut fields = self.takes.iter().zip(&self.names);
        if let Some((take, path)) = fields.find(|(_, name)| column(name).is_none()) {
            let names = header.iter().map(|name| name.as_ref());
            let (source, policy) = (self.source, self.policy);
            let missing = missing_column("CSV column", take.name, path, source, names, policy);
            return Err(boxed(missing));
        }
        let uses = Use::of_columns(header.len(), column, &self.names);
        self.uses = uses.expect("every name has a column");
        let rules = &self.dialect.leave_out;
        self.leaves_out = match rules.columns().next() {
            Some(_) => Some(Arc::new(rules.locate(column).map_err(boxed)?)),
            None => None,
        };
        self.unread_columns = unread_headers(
            Adapter::Csv,
            self.source,
            header.iter().map(|name| name.as_ref()),
            rules.columns(),
        )
        .into_iter()
        .collect();
        Ok(self.mark + reader.pos)
    }

    pub(super) fn unread_columns(&mut self) -> UnreadNames {
        std::mem::take(&mut self.unread_columns)
    }

    /// Read the records in `range` of a file of `len` bytes, up to one after which nothing
    /// can be read. The range has to be of whole records.
    pub(super) fn records(
        &mut self,
        text: &[u8],
        len: usize,
        range: Range<usize>,
        file: usize,
    ) -> Scanned {
        let mut done = Done::default();
        let stop = self.all(text, len, range, &mut done).err();
        self.files.push(FilePlaces {
            file,
            rows: done.rows,
            // Only a file that is read in one piece can have more, and nothing comes after
            // that.
            elements: u32::try_from(done.elements).unwrap_or(u32::MAX),
            numbered: done.numbered,
            counts_elements: true,
            left_out: done.elements - done.rows,
            ..FilePlaces::default()
        });
        let first = self.dialect.header_row + 1;
        let columns = self.uses.len();
        Scanned {
            usable: done.ended.unwrap_or(done.rows - done.failures.count()),
            failures: done.failures,
            stop: stop.map(|stop| -> super::pieces::Stop {
                Box::new(move |before| match stop {
                    Stop::Error(error) => error,
                    Stop::Width(nth, fields) => {
                        boxed(width_error(first + before as usize + nth, fields, columns))
                    }
                })
            }),
            panic: None,
        }
    }

    fn all(
        &mut self,
        text: &[u8],
        len: usize,
        range: Range<usize>,
        done: &mut Done,
    ) -> std::result::Result<(), Stop> {
        // Zeros follow the text, and where one of them would be a mark, many cells cannot be
        // found at once. Each cell is valid when all of them together are.
        let marks = [self.dialect.delimiter, self.dialect.quote];
        let many = !marks.contains(&0) && std::str::from_utf8(&text[range.clone()]).is_ok();
        let mut at = range.start;
        loop {
            check_cancel(self.cancel).map_err(|error| Stop::Error(boxed(error)))?;
            if many {
                match self.many(text, len, at..range.end, done)? {
                    Some(odd) => at = odd,
                    None => return Ok(()),
                }
            }
            if at == range.end {
                return Ok(());
            }
            at = self.one_by_one(&text[..len], at..range.end, done)?;
        }
    }

    /// Read many records at a time. Gives where the first starts of some that have to be
    /// looked at by themselves, if there are any.
    fn many(
        &mut self,
        text: &[u8],
        len: usize,
        range: Range<usize>,
        done: &mut Done,
    ) -> std::result::Result<Option<usize>, Stop> {
        let syntax = Syntax {
            delimiter: self.dialect.delimiter,
            quote: self.dialect.quote,
        };
        let longest = self.policy.limits.field_bytes.min(LONGEST_TEXT);
        let Self {
            takes,
            uses,
            leaves_out,
            missing,
            ..
        } = self;
        let mut finder = CellFinder::new(text, len, range, syntax, uses.len());
        let mut failed: Vec<Failed<'a>> = Vec::new();
        // Rows that follow each other and are records.
        let mut runs: Vec<Range<usize>> = Vec::new();
        loop {
            let at = finder.start();
            let Ok(found) = finder.next() else {
                return Ok(Some(at));
            };
            let Some(found) = found else {
                return Ok(None);
            };
            if found.longest() > longest {
                return Ok(Some(at));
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
                let mut before = done.rows;
                for run in &runs {
                    let cells = found.column(column).first(run.end).after(run.start);
                    to.each(takes, |take| {
                        add_all(take, *missing, cells, before, &mut failed);
                    });
                    before += run.len();
                }
            }
            for run in &runs {
                if leaves_out.is_some() {
                    done.numbered
                        .push(done.rows, (done.elements + run.start) as u64);
                }
                done.rows += run.len();
            }
            done.elements += found.records;
            if !failed.is_empty() {
                done.note(&mut failed).map_err(Stop::Error)?;
            }
        }
    }

    /// Read records one at a time, until one of another width was left out or there were
    /// some. Gives where the next one starts.
    #[cold]
    #[inline(never)]
    fn one_by_one(
        &mut self,
        text: &[u8],
        range: Range<usize>,
        done: &mut Done,
    ) -> std::result::Result<usize, Stop> {
        let (mark, width) = (self.mark, self.uses.len());
        let field_bytes = self.policy.limits.field_bytes;
        let mut reader = CsvRecords::new(b"", self.dialect, field_bytes, self.cancel);
        // An error counts the bytes from after the mark.
        reader.bytes = &text[mark..];
        reader.pos = range.start - mark;
        let end = range.end.min(range.start.saturating_add(ONE_BY_ONE));
        let mut failed = Vec::new();
        while mark + reader.pos < end {
            let record = reader.next_record();
            let record = record.map_err(|error| Stop::Error(boxed(error)))?;
            let record = record.expect("the range has a record more");
            let nth = done.elements;
            if let Some(rules) = &self.leaves_out {
                if is_left_out(rules, &record, width) {
                    done.elements += 1;
                    match record.len() == width {
                        true => continue,
                        false => break,
                    }
                }
                done.numbered.push(done.rows, nth as u64);
            }
            if record.len() != width {
                return Err(Stop::Width(nth, record.len()));
            }
            for (cell, to) in record.iter().zip(&self.uses) {
                to.each(&mut self.takes, |take| {
                    if let Err(error) = add(take, self.missing, cell.as_bytes()) {
                        take.failed();
                        failed.push((done.rows, take.name.as_str(), error));
                    }
                });
            }
            done.elements += 1;
            done.rows += 1;
            if !failed.is_empty() {
                done.note(&mut failed).map_err(Stop::Error)?;
            }
        }
        Ok(mark + reader.pos)
    }

    /// Take the records read so far, and go on with none.
    pub(super) fn part(&mut self) -> Part {
        Part {
            columns: self.takes.iter_mut().map(Take::filled).collect(),
            files: std::mem::take(&mut self.files),
        }
    }
}

impl Done {
    /// Count the records with a value that failed, each by its first field. Gives the error
    /// of the first one that says more than that a value is wrong.
    #[cold]
    #[inline(never)]
    fn note(&mut self, failed: &mut Vec<Failed<'_>>) -> Checked<()> {
        // A column refuses a text only when all values of the record are right.
        let refused = |error: &Error| error.code == "RESOURCE_LIMIT";
        failed.sort_by_key(|(row, name, error)| (*row, refused(error), *name));
        failed.dedup_by_key(|(row, ..)| *row);
        for (row, _, error) in failed.drain(..) {
            let usable = row - self.failures.count() + usize::from(refused(&error));
            if let Err(error) = self.failures.record(*error, &row) {
                self.ended = Some(usable);
                return Err(boxed(error));
            }
        }
        Ok(())
    }
}

/// Add the values that `cells` say, and to `failed` each that the column does not take. The
/// first is of the record at `first`.
fn add_all<'a>(
    take: &mut Take<'a>,
    missing: Missing<'_>,
    cells: Spans<'_>,
    first: usize,
    failed: &mut Vec<Failed<'a>>,
) {
    let mut at = 0;
    while at < cells.len() {
        let added = take.texts(cells.after(at), missing.plain_lens);
        at += added.expect("no cell is that long");
        if at < cells.len() {
            if let Err(error) = add(take, missing, cells.text(at)) {
                take.failed();
                failed.push((first + at, take.name, error));
            }
            at += 1;
        }
    }
}

/// Add the value that `cell` says.
fn add(take: &mut Take<'_>, missing: Missing<'_>, cell: &[u8]) -> Checked<()> {
    if missing.has(cell) || cell.is_empty() && !take.is_string() {
        return take.missing(Some(valid(cell)));
    }
    // The first of two backslashes says that the text is not a missing value.
    if cell.first() == Some(&b'\\') {
        let cell = valid(cell);
        return take.said(text_of(cell), cell, Form::Text);
    }
    take.text(cell, Form::Text)
}

fn valid(cell: &[u8]) -> &str {
    std::str::from_utf8(cell).expect("the text of all cells was checked")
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
