//! Put the records of a file into columns one after another, and keep what is wrong with them.
//! A record with a value that failed stays among the others, with every value missing from
//! there on, so that all columns are equally long and each record keeps its place.
use super::super::{loading::Panic, values::ValueFailures};
use super::Checked;
use super::pieces::{Failure, Place, Progress};
#[cfg(feature = "pdf")]
use super::pieces::{Scanned, Stop};
use super::takes::Take;
use crate::columns::{FilePlaces, Nest, Numbered, OtherPlace, Part, Region, part_of};
use crate::model::*;

/// About how many records come in one part.
const PART_ROWS: usize = 128 << 10;

/// What is wrong with a value.
pub(super) enum Wrong {
    /// The value itself, or the column does not take it.
    Value(Box<Error>),
    /// Nothing can be read from it on.
    Rest(Box<Error>),
}

/// Which of the fields of a record are looked at after one whose value failed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum After {
    Every,
    None,
}

/// The records of a file so far.
pub(super) struct OneByOne<'a, 'p> {
    takes: Vec<Take<'a>>,
    progress: &'p Progress,
    /// The place of the next part.
    place: Place,
    parts: Vec<Part>,
    /// Those of all parts, also with a value that failed, and those among them that are in
    /// `parts`.
    rows: usize,
    cut: usize,
    /// How many rows since the last part the binding says are no records.
    left_out: usize,
    /// The numbers of the others, when they have some of their own.
    numbered: Numbered,
    /// The position of the page that the next record is on, for a file with pages, with what it
    /// is in there, and the same of those since the last part.
    around: Vec<u32>,
    pages: Nest,
    /// Where they are on their pages, or each of their fields, when that is kept.
    regions: Vec<Region>,
    others: Vec<OtherPlace>,
    /// Those that can be used.
    usable: usize,
    failures: ValueFailures<usize>,
}

impl<'a, 'p> OneByOne<'a, 'p> {
    /// Without records yet. The first part will be at `place`.
    pub(super) fn new(takes: Vec<Take<'a>>, place: Place, progress: &'p Progress) -> Self {
        Self {
            takes,
            progress,
            place,
            parts: Vec::new(),
            rows: 0,
            cut: 0,
            left_out: 0,
            numbered: Numbered::default(),
            around: Vec::new(),
            pages: Nest::default(),
            regions: Vec::new(),
            others: Vec::new(),
            usable: 0,
            failures: ValueFailures::default(),
        }
    }

    /// How many records there are, also with a value that failed.
    pub(super) fn rows(&self) -> usize {
        self.rows
    }

    /// How many of them can be used.
    pub(super) fn usable(&self) -> usize {
        self.usable
    }

    /// Say the number that the next record has in the file.
    pub(super) fn number(&mut self, number: u64) {
        self.numbered.push(self.rows - self.cut, number);
    }

    /// Say what the next records are in: the page at a position, and what `around` them is on it.
    #[cfg(feature = "pdf")]
    pub(super) fn within(&mut self, around: &[u32]) {
        self.end_page();
        self.around = around.to_vec();
    }

    /// Note what the records are in since the last one that was noted.
    fn end_page(&mut self) {
        let rows = (self.rows - self.cut) as u32;
        let noted = self.pages.ends.last().copied().unwrap_or(0);
        if !self.around.is_empty() && rows > noted {
            self.pages.ends.push(rows);
            self.pages.around.extend_from_slice(&self.around);
        }
    }

    /// Keep where the next record is on its page, or where its next field is. All records have
    /// equally many of these.
    #[cfg(feature = "pdf")]
    pub(super) fn region(&mut self, region: Region) {
        self.regions.push(region);
    }

    /// Keep one more place of a field of the next record, whose value goes on there.
    #[cfg(feature = "pdf")]
    pub(super) fn other_region(&mut self, field: usize, region: Region) {
        self.others.push(OtherPlace {
            row: (self.rows - self.cut) as u32,
            field: field as u32,
            region,
        });
    }

    /// Note a row that the binding says is no record.
    pub(super) fn leave_out(&mut self) {
        self.left_out += 1;
    }

    /// Add a record, whose values `add` adds: each to the field at a position. Fails when
    /// nothing more can be read.
    pub(super) fn record(
        &mut self,
        after: After,
        mut add: impl FnMut(usize, &mut Take<'a>) -> std::result::Result<(), Wrong>,
    ) -> Checked<()> {
        let row = self.rows;
        self.rows += 1;
        let (mut failed, mut refused) = (None, None);
        for at in 0..self.takes.len() {
            let error = match add(at, &mut self.takes[at]) {
                Ok(()) => continue,
                Err(Wrong::Rest(error)) => {
                    self.stand_in(at);
                    return Err(error);
                }
                Err(Wrong::Value(error)) => error,
            };
            // A column refuses a value only when all values of the record are right.
            if !ValueFailures::<usize>::is_of_value(&error) {
                self.takes[at].failed();
                refused.get_or_insert(error);
                continue;
            }
            failed.get_or_insert(error);
            if after == After::None {
                self.stand_in(at);
                break;
            }
            self.takes[at].failed();
        }
        if let Some(error) = failed {
            let recorded = self.failures.record(*error, &row);
            return recorded.map_err(super::takes::boxed);
        }
        self.usable += 1;
        refused.map_or(Ok(()), Err)
    }

    /// Stand in for the values of a record from the field at `at` on.
    fn stand_in(&mut self, at: usize) {
        self.takes[at..].iter_mut().for_each(Take::failed);
    }

    /// Whether more records can still count.
    pub(super) fn needs_more(&mut self) -> bool {
        if self.rows - self.cut >= part_of(PART_ROWS) {
            self.cut();
        }
        self.still_counts()
    }

    /// Whether what is read here can still count.
    pub(super) fn still_counts(&self) -> bool {
        self.progress.needs(self.place)
    }

    /// End a part.
    fn cut(&mut self) {
        self.end_page();
        let (file, piece) = self.place;
        let rows = self.rows - self.cut;
        let places = FilePlaces {
            file,
            rows,
            // A page has its own position, wherever a part of the file starts.
            elements: if self.around.is_empty() {
                rows as u32
            } else {
                0
            },
            nest: std::mem::take(&mut self.pages),
            numbered: std::mem::take(&mut self.numbered),
            regions: std::mem::take(&mut self.regions),
            others: std::mem::take(&mut self.others),
            left_out: std::mem::take(&mut self.left_out),
            ..FilePlaces::default()
        };
        let part = Part {
            columns: self.takes.iter_mut().map(Take::filled).collect(),
            files: vec![places],
        };
        self.progress.read(self.place, std::slice::from_ref(&part));
        self.parts.push(part);
        self.place = (file, piece + 1);
        self.cut = self.rows;
    }

    /// All records as one piece of a file that several threads read, and what else was found
    /// there. `stop` and `panic` are those of [`Self::finish`].
    #[cfg(feature = "pdf")]
    pub(super) fn into_piece(
        mut self,
        stop: Option<Box<Error>>,
        panic: Option<Panic>,
    ) -> (Part, Scanned) {
        let place = self.place;
        self.cut();
        let scanned = Scanned {
            usable: self.usable,
            failures: self.failures,
            stop: stop.map(|error| -> Stop { Box::new(|_| error) }),
            panic,
        };
        self.progress.found(place, &scanned);
        let part = self.parts.pop().expect("a part was just added");
        (part, scanned)
    }

    /// All records, and what is wrong with the file. `stop` says why the rest of it cannot be
    /// read, and `panic` how a library panicked there.
    pub(super) fn finish(
        mut self,
        stop: Option<Box<Error>>,
        panic: Option<Panic>,
    ) -> (Vec<Part>, Option<Failure>) {
        self.cut();
        let failed = stop.is_some() || self.failures.count() > 0;
        let failure = failed.then_some(Failure {
            usable: self.usable,
            failures: self.failures,
            stop,
            panic,
        });
        (self.parts, failure)
    }
}
