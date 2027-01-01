//! Read the records of JSON documents into columns.
//!
//! The objects of a document mostly repeat the same keys in the same order. The reader
//! notes for every key which one followed it, and how the text between their two values
//! was written. At the next object it compares that whole text at once, and knows from the
//! note what to do with the value: the key is never read again. An object that differs is
//! read key by key, and what it teaches is noted too.
//!
//! Every byte is still checked, also of values no field reads: the whole document must be
//! valid, without a repeated key and within the limits. What the notes have no case for is
//! read by `unnoted.rs`. When a value is not what its field expects, the reader notes which
//! record that is and goes on, because the document can still have something worse.
mod notes;
mod scalars;
mod unnoted;
mod wanted;
mod wrong;

use super::super::{err, formats::Formats, schemas::UnreadNames};
use super::failed_rows::{FailedRows, Verdict};
use super::pieces::Failure;
use super::takes::{Take, boxed};
use super::{SHORT, scan};
use crate::columns::{FilePlaces, Form, Nest, Part};
use crate::model::*;
use notes::{MANY_EDGES, NONE, SLOW, Shapes, Use, Walk, pass};
use scalars::{Found, Kind, astray, escape, unescape, word};
use smallvec::SmallVec;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use wanted::Cursor;
pub(super) use wanted::Wanted;
pub(super) use wrong::Rules;

/// Why a document is not read on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Halt {
    /// It is not valid here, has a key twice, or is beyond a limit.
    Invalid,
    /// An element does not have the array inside it that has the records.
    NoArray,
    /// It has more records than a source may have.
    TooMany,
    Cancelled,
    /// It has to be read on one thread.
    Whole,
}

impl Halt {
    /// Whether the document can be read on, but only in one piece.
    pub(super) fn needs_one_thread(self) -> bool {
        self == Self::Whole
    }
}

pub(super) type Walked<T> = std::result::Result<T, Halt>;

/// The records of one source that are being read.
#[derive(Default)]
struct Records {
    /// Those of this file so far.
    rows: usize,
    /// How many fields of the record being read have their value.
    filled: usize,
    /// Its columns among those of all sources.
    first_column: usize,
    own: usize,
    /// The elements of the outermost array.
    elements: u32,
    /// Whether the document has its array.
    found: bool,
    /// For each array around the innermost, what is known of the element being read.
    around: Vec<Around>,
    /// The records before the innermost array.
    before: usize,
    nest: Nest,
    /// What is wrong with the record being read: for its first field that failed, where that
    /// is among all fields, and why.
    failure: Option<(u32, Box<Error>)>,
    /// The records that failed in this document, then those in the element being read of
    /// each array around the innermost.
    failed: Vec<FailedRows>,
    /// Why the pointer of the outermost array leads nowhere.
    astray: Option<Kind>,
}

#[derive(Default, Clone)]
struct Around {
    /// The records before this element.
    rows: usize,
    index: u32,
    /// Whether it has its own array.
    found: bool,
}

/// Where to stop reading elements of the outermost array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    /// Before the first element there or after it.
    From(usize),
    /// At the end of the array.
    Never,
}

/// Where reading elements of the outermost array ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// At the element that another thread starts with.
    Before(usize),
    /// After the bracket that closes the array.
    After(usize),
}

/// The outermost array that a reader went past: where its first element is, and what
/// follows its last bracket.
pub(super) type Passed = (usize, usize);

/// What reading a document, or a piece of one, came to beside the columns.
pub(super) struct Reached {
    /// For each source its records, the elements of its outermost array, and which failed.
    sources: Vec<(usize, u64, FailedRows)>,
    /// Why it was not read to its end, and in which element of each array.
    halt: Option<(Halt, Vec<u32>)>,
    unread_columns: Vec<UnreadNames>,
}

/// Which records of a source it is that a reader reads.
#[derive(Clone, Copy)]
pub(super) struct Task<'a> {
    pub(super) wanted: &'a [Wanted<'a>],
    pub(super) formats: &'a [Formats],
    /// How many records each source may have.
    pub(super) most: &'a [usize],
    pub(super) rules: Rules<'a>,
    /// For each file, whether another source checks what this one does not read of it.
    pub(super) skips: &'a [bool],
}

/// Reads documents, one after another, on one thread.
pub(super) struct JsonReader<'a> {
    task: Task<'a>,
    wanted: &'a [Wanted<'a>],
    shapes: Shapes,
    /// How many objects were read. Their keys note the number of the last one.
    objects: u64,
    /// Notes with a more recent observation belong to this piece of the file.
    previous_objects: u64,
    unread_columns: Vec<UnreadNames>,
    longest: usize,
    deepest: u32,
    /// Whether what no field reads of this file is checked by another source.
    skips: bool,
    /// Whether each record is on a line of its own.
    by_line: bool,
    records: Vec<Records>,
    /// The fields of every source, one after another.
    takes: Vec<Take<'a>>,
    /// The values that wait for the records they stand around.
    later: Vec<Found>,
    files: Vec<Vec<FilePlaces>>,
    scratch: Vec<u8>,
    /// The keys that there was no room to note, of the objects around the place being read,
    /// by the number of each.
    unnoted: Vec<(u64, HashSet<Box<[u8]>>)>,
    /// Set to stop at an outermost array, unless it is one of `passed`.
    stops: bool,
    passed: Vec<Passed>,
    stopped: Option<(u32, usize)>,
    /// How many arrays are around the element that has none inside it.
    lost: usize,
}

/// How many elements are read between two looks at whether to stop.
const CANCEL_EVERY: u32 = 256;

/// What stands where an object can have a key.
enum Key {
    /// A key with this note, and where its value starts.
    Noted(u32, usize),
    /// A key that there is no more room for, which is left in `scratch`, and where its value
    /// starts.
    Unnoted(usize),
    /// The end of the object.
    None,
}

/// Why a document without the array that a source reads its records from has none.
fn no_array(pointer: &str, why: Option<Kind>) -> Error {
    match why {
        Some(kind) => err("INVALID_VALUE", astray(pointer, kind)),
        None => err(
            "INVALID_PROJECTION",
            format!("declared JSON array is missing or not an array at {pointer:?}"),
        ),
    }
}

impl Records {
    fn new(first_column: usize, own: usize, around: usize) -> Self {
        Self {
            first_column,
            own,
            around: vec![Around::default(); around],
            failed: (0..=around).map(|_| FailedRows::default()).collect(),
            ..Self::default()
        }
    }
}

impl<'a> JsonReader<'a> {
    pub(super) fn new(task: Task<'a>) -> Self {
        let Task {
            wanted,
            formats,
            rules,
            ..
        } = task;
        let takes = wanted.iter().zip(formats).flat_map(|(wanted, formats)| {
            let fields = wanted.fields.iter();
            fields.map(|(name, field)| Take::new(name, field, formats))
        });
        let takes: Vec<_> = takes.collect();
        let mut first_column = 0;
        let records = wanted.iter().map(|wanted| {
            let records = Records::new(first_column, wanted.own, wanted.around.len());
            first_column += wanted.fields.len();
            records
        });
        Self {
            task,
            records: records.collect(),
            shapes: Shapes::default(),
            objects: 0,
            previous_objects: 0,
            unread_columns: vec![UnreadNames::default(); wanted.len()],
            longest: rules.limits.field_bytes,
            // The library that says what is wrong with a document goes no deeper.
            deepest: rules.limits.json_depth.min(127) as u32,
            skips: false,
            by_line: rules.by_line,
            later: vec![Found::default(); takes.len()],
            takes,
            files: wanted.iter().map(|_| Vec::new()).collect(),
            wanted,
            scratch: Vec::new(),
            unnoted: Vec::new(),
            stops: false,
            passed: Vec::new(),
            stopped: None,
            lost: 0,
        }
    }

    /// Another reader that knows what this one knows, for another thread.
    pub(super) fn copy(&self) -> Self {
        let records = self
            .records
            .iter()
            .map(|records| Records::new(records.first_column, records.own, records.around.len()));
        Self {
            shapes: self.shapes.clone(),
            objects: self.objects,
            records: records.collect(),
            unread_columns: vec![UnreadNames::default(); self.wanted.len()],
            takes: self.takes.iter().map(Take::again).collect(),
            later: vec![Found::default(); self.later.len()],
            files: self.files.iter().map(|_| Vec::new()).collect(),
            scratch: Vec::new(),
            unnoted: Vec::new(),
            stops: false,
            passed: Vec::new(),
            stopped: None,
            ..*self
        }
    }

    /// Read a whole document. `text` has [`scan::PADDING`] zeros after its `len` bytes. Gives
    /// what is wrong with it.
    pub(super) fn document(&mut self, text: &[u8], len: usize, file: usize) -> Option<Failure> {
        self.begin(file);
        if self.shapes.edges.len() > MANY_EDGES {
            self.shapes = Shapes::default();
        }
        let read = self.admit(&text[..len]).and_then(|()| match self.by_line {
            // Blank lines may end a file, and stand nowhere else.
            true => self.lines(text, 0, text[..len].trim_ascii_end().len()),
            false => self.whole(text, len),
        });
        if read.is_ok() {
            for source in 0..self.wanted.len() {
                let rows = self.records[source].rows;
                let failure = self.fill_document(text, source, rows);
                if let Some((order, error)) = failure {
                    self.records[source].failed[0].all(0..rows, order, error);
                }
            }
        }
        let reached = self.reached(file, read);
        self.verdict(&text[..len], vec![reached])
    }

    /// Whether the values of a text are short enough, when the limit is so low that values are
    /// not compared with it.
    fn admit(&self, text: &[u8]) -> Walked<()> {
        match self.longest >= SHORT || self.task.rules.admit(text).is_ok() {
            true => Ok(()),
            false => Err(Halt::Invalid),
        }
    }

    /// Note what was read of `file` since [`JsonReader::begin`].
    fn reached(&mut self, file: usize, read: Walked<()>) -> Reached {
        let mut indexes = Vec::new();
        let sources = (0..self.wanted.len()).map(|source| {
            let records = &mut self.records[source];
            if read == Err(Halt::NoArray) && indexes.is_empty() {
                let around = records.around.iter().take(self.lost);
                indexes.extend(around.map(|around| around.index));
            }
            let rows = records.rows;
            let own = (
                rows,
                u64::from(records.elements),
                std::mem::take(&mut records.failed[0]),
            );
            if read.is_err() {
                self.complete(source);
            }
            self.note_file(source, file);
            own
        });
        let sources = sources.collect();
        Reached {
            sources,
            halt: read.err().map(|halt| (halt, indexes)),
            unread_columns: self.columns_in_piece(),
        }
    }

    /// Keys in the projected record observed here. The notes can also contain keys
    /// learned from an earlier file or the sample read before splitting the file.
    fn columns_in_piece(&mut self) -> Vec<UnreadNames> {
        let mut columns = self.unread_columns();
        for object in &self.shapes.objects {
            for (key, (_, edges)) in &object.keys {
                if !edges
                    .iter()
                    .any(|&edge| self.shapes.edges[edge as usize].seen > self.previous_objects)
                {
                    continue;
                }
                for &(source, node) in &object.cursors {
                    if self.wanted[source].unread_key(node, key)
                        && let Ok(name) = std::str::from_utf8(key)
                    {
                        columns[source].insert(name);
                    }
                }
            }
        }
        columns
    }

    pub(super) fn unread_columns(&mut self) -> Vec<UnreadNames> {
        self.unread_columns.iter_mut().map(std::mem::take).collect()
    }

    /// Fill the columns of a source up where reading stopped inside a record, so that they are
    /// equally long and what they hold can be measured like that of any table.
    #[cold]
    fn complete(&mut self, source: usize) {
        let records = &mut self.records[source];
        let takes = &mut self.takes[records.first_column..];
        let takes = &mut takes[..self.wanted[source].fields.len()];
        let before: usize = self.files[source].iter().map(|file| file.rows).sum();
        let longest = takes.iter().map(|take| take.filling.len()).max();
        let all = longest.unwrap_or(0).max(before + records.rows);
        for take in takes {
            let lacks = all - take.filling.len();
            if lacks > 0 {
                take.failed();
                take.filling.repeat(lacks - 1);
            }
        }
        records.rows = all - before;
        let ends = &mut records.nest.ends;
        let is_nested = !records.around.is_empty() && records.rows > 0;
        if is_nested && ends.last().is_none_or(|end| *end < records.rows as u32) {
            ends.push(records.rows as u32);
            let around = records.around.iter().map(|around| around.index);
            records.nest.around.extend(around);
        }
    }

    /// What is wrong with a document that was read in `pieces`, if anything is. When several
    /// sources read it, only that something is, because each has to be read by itself then.
    pub(super) fn verdict(&mut self, text: &[u8], pieces: Vec<Reached>) -> Option<Failure> {
        let mut all: Vec<_> = self
            .wanted
            .iter()
            .map(|_| (0, FailedRows::default()))
            .collect();
        let mut elements = 0;
        for piece in pieces {
            for (columns, found) in self.unread_columns.iter_mut().zip(piece.unread_columns) {
                columns.merge(&found);
            }
            let mut halt = piece.halt;
            let before = elements;
            for (at, (rows, own, failed)) in piece.sources.into_iter().enumerate() {
                let (all_rows, all_failed) = &mut all[at];
                all_failed.append(failed, *all_rows);
                *all_rows += rows;
                elements = before + own;
                if self.wanted[at].arrays.len() > 1 && *all_rows > self.task.most[at] {
                    halt = Some((Halt::TooMany, Vec::new()));
                }
            }
            if halt.is_some() && self.wanted.len() > 1 {
                return Some(self.something());
            }
            if let Some((halt, indexes)) = halt {
                let rules = &self.task.rules;
                let skips = self.skips.then(|| &self.wanted[0]);
                let other = || match halt {
                    Halt::NoArray => self.no_inner_array(&indexes, before),
                    _ => err("RESOURCE_LIMIT", "source row count"),
                };
                return Some(Failure::of(boxed(rules.why(text, skips, halt, other))));
            }
        }
        for (wanted, records) in self.wanted.iter().zip(&self.records) {
            if wanted.has_array() && !records.found {
                return Some(Failure::of(boxed(no_array(
                    wanted.arrays[0],
                    records.astray,
                ))));
            }
        }
        let wrong = all.into_iter().find(|(_, failed)| !failed.is_empty());
        let (rows, failed) = wrong?;
        if self.wanted.len() > 1 {
            return Some(self.something());
        }
        Some(match failed.verdict()? {
            Verdict::Refused(error) => Failure::of(error),
            Verdict::Values(failures) => Failure {
                usable: rows - failures.count(),
                failures,
                stop: None,
                panic: None,
            },
        })
    }

    /// That something is wrong with a document for one of several sources. Nobody reads this.
    fn something(&self) -> Failure {
        let what = "a JSON document has to be read for each source by itself";
        Failure::of(boxed(err("INTERNAL_ERROR", what)))
    }

    /// The error for an element that lacks the array with its records, at these `indexes` of
    /// each array around it, where the outermost has `before` elements in other pieces.
    fn no_inner_array(&self, indexes: &[u32], before: u64) -> Error {
        use std::fmt::Write;
        let wanted = &self.wanted[0];
        let mut at = wanted.arrays[0].to_owned();
        for (depth, index) in indexes.iter().enumerate() {
            let index = u64::from(*index) + if depth == 0 { before } else { 0 };
            let _ = match self.by_line && depth == 0 {
                true => write!(at, "line:{}", index + 1),
                false => write!(at, "/{index}"),
            };
            at += wanted.arrays[depth + 1];
        }
        let what = format!("missing or invalid JSON array at {at}");
        err("INVALID_PROJECTION", what)
    }

    fn begin(&mut self, file: usize) {
        self.previous_objects = self.objects;
        self.unread_columns.fill_with(UnreadNames::default);
        self.skips = self.task.skips[file];
        self.unnoted.clear();
        for records in &mut self.records {
            records.rows = 0;
            records.elements = 0;
            // A document that is one record has no array to find.
            records.found = false;
            records.astray = None;
            records.failure = None;
            records.failed.fill_with(FailedRows::default);
        }
        // Their positions go too, because those of a longer text are not in this one.
        self.later.fill(Found::default());
    }

    /// The edge whose value is the document. For lines it is the array of them all.
    fn root(&mut self) -> u32 {
        if self.shapes.edges.is_empty() {
            let wanted = self.wanted.iter().enumerate();
            let cursors: Vec<Cursor> = wanted.map(|(at, wanted)| (at, wanted.root)).collect();
            let edge = self.shapes.edge(self.wanted, &[], 0, &cursors, 0);
            edge.expect("there is room for the first note");
        }
        0
    }

    /// Read the value that the document is, up to its end.
    fn whole(&mut self, text: &[u8], len: usize) -> Walked<()> {
        let root = self.root();
        let at = self.space(text, 0)?;
        for records in &mut self.records {
            records.filled = 0;
        }
        let at = self.value(text, root, at)?;
        if self.stopped.is_some() {
            return Ok(());
        }
        if self.space(text, at)? != len {
            return Err(Halt::Invalid);
        }
        for source in 0..self.wanted.len() {
            // A source without an array reads each document as one record.
            if !self.wanted[source].has_array() {
                self.records[source].elements = 1;
                self.end_record(source);
            }
        }
        Ok(())
    }

    fn note_file(&mut self, source: usize, file: usize) {
        let records = &mut self.records[source];
        self.files[source].push(FilePlaces {
            file,
            rows: records.rows,
            elements: records.elements,
            nest: std::mem::take(&mut records.nest),
            ..FilePlaces::default()
        });
    }

    /// Give `rows` records the fields that the document has once. Gives the first of these
    /// that failed, and why.
    fn fill_document(
        &mut self,
        text: &[u8],
        source: usize,
        rows: usize,
    ) -> Option<(u32, Box<Error>)> {
        // Nothing reads them when there are no records.
        if rows > 0 {
            let wanted = self.wanted;
            self.fill_later(text, source, &wanted[source].document, rows);
        }
        self.records[source].failure.take()
    }

    /// Give `rows` records the values of `fields` that waited for them.
    fn fill_later(&mut self, text: &[u8], source: usize, fields: &[usize], rows: usize) {
        for field in fields {
            let column = self.records[source].first_column + field;
            self.give(text, source, column, self.later[column]);
            self.takes[column].filling.repeat(rows - 1);
        }
    }

    /// Everything read since the last call, for each source.
    pub(super) fn parts(&mut self) -> Vec<Part> {
        let mut takes = self.takes.iter_mut();
        let wanted = self.wanted.iter().zip(&mut self.files);
        let parts = wanted.map(|(wanted, files)| Part {
            columns: takes
                .by_ref()
                .take(wanted.fields.len())
                .map(Take::filled)
                .collect(),
            files: std::mem::take(files),
        });
        parts.collect()
    }

    /// Skip white space. Within a line it has no line ending.
    #[inline]
    fn space(&self, text: &[u8], mut at: usize) -> Walked<usize> {
        while matches!(text[at], b' ' | b'\n' | b'\r' | b'\t') {
            if self.by_line && text[at] == b'\n' {
                return Err(Halt::Invalid);
            }
            at += 1;
        }
        Ok(at)
    }

    /// Whether the text of `edge` stands at `at`, with a value right after it.
    #[inline]
    fn stands(&self, text: &[u8], edge: u32, at: usize) -> bool {
        let noted = self.shapes.edges.get(edge as usize);
        // Another edge of the same key can have more white space.
        noted.is_some_and(|noted| noted.stands(text, at) && text[at + noted.len as usize] > b' ')
    }

    /// Read the object whose first key is at `at`, and give where it ends.
    fn object(&mut self, text: &[u8], object: u32, at: usize) -> Walked<usize> {
        self.objects += 1;
        let this = self.objects;
        let mut walk = Walk {
            at,
            expected: self.shapes.objects[object as usize].first[0],
            last: NONE,
            fresh: 0,
        };
        loop {
            if walk.expected & SLOW == 0
                && let Some(end) = pass(&mut self.shapes.edges, text, this, &mut walk)
            {
                return Ok(end);
            }
            let expected = walk.expected & !SLOW;
            let (edge, value) = if self.stands(text, expected, walk.at) {
                let len = self.shapes.edges[expected as usize].len as usize;
                (expected, walk.at + len)
            } else {
                match self.unexpected(text, object, walk.last, walk.at)? {
                    Key::Noted(edge, value) => (edge, value),
                    Key::Unnoted(value) => {
                        let (next, goes_on) = self.unnoted(text, object, this, value)?;
                        if !goes_on {
                            return Ok(next);
                        }
                        walk.at = next;
                        continue;
                    }
                    Key::None => return Ok(self.space(text, walk.at)? + 1),
                }
            };
            let key = self.shapes.edges[edge as usize].key;
            if key < walk.fresh && self.shapes.has_seen(edge, this) {
                return Err(Halt::Invalid);
            }
            self.shapes.edges[edge as usize].seen = this;
            walk.last = edge;
            walk.fresh = walk.fresh.max(key + 1);
            let mut at = self.value(text, edge, value)?;
            if self.stopped.is_some() {
                return Ok(at);
            }
            // The value may have taught something about the edge.
            walk.expected = self.shapes.edges[edge as usize].next;
            if text[at] != b',' {
                at = self.space(text, at)?;
                match text[at] {
                    b',' => {}
                    b'}' => return Ok(at + 1),
                    _ => return Err(Halt::Invalid),
                }
            }
            walk.at = at + 1;
        }
    }

    /// Read the value at `at` of a key in object `this` that there was no room to note, which
    /// is in `scratch`. Gives what follows, and whether the object goes on there.
    #[cold]
    fn unnoted(&mut self, text: &[u8], object: u32, this: u64, at: usize) -> Walked<(usize, bool)> {
        // Objects that began later have ended.
        while self.unnoted.last().is_some_and(|(of, _)| *of > this) {
            self.unnoted.pop();
        }
        if self.unnoted.last().is_none_or(|(of, _)| *of < this) {
            self.unnoted.push((this, HashSet::new()));
        }
        let depth = self.shapes.objects[object as usize].depth;
        let cursors = self.inside(object, &self.scratch);
        self.note_unread(object);
        let (_, keys) = self.unnoted.last_mut().expect("this object is there");
        if !keys.insert(self.scratch.as_slice().into()) {
            return Err(Halt::Invalid);
        }
        let after = self.any(text, at, &cursors, depth)?;
        if self.stopped.is_some() {
            return Ok((after, false));
        }
        self.after_value(text, after)
    }

    fn note_unread(&mut self, object: u32) {
        let key = &self.scratch;
        let Ok(name) = std::str::from_utf8(key) else {
            return;
        };
        for &(source, node) in &self.shapes.objects[object as usize].cursors {
            if self.wanted[source].unread_key(node, key) {
                self.unread_columns[source].insert(name);
            }
        }
    }

    /// Go past the comma or the closing brace after the value that ends at `at`. Gives whether
    /// the object goes on.
    fn after_value(&self, text: &[u8], at: usize) -> Walked<(usize, bool)> {
        let at = self.space(text, at)?;
        match text[at] {
            b',' => Ok((at + 1, true)),
            b'}' => Ok((at + 1, false)),
            _ => Err(Halt::Invalid),
        }
    }

    /// Read the key at `at`, up to its value. Gives where its text is, whether that has
    /// escapes, and where the value starts. None when there is no key.
    fn key(&self, text: &[u8], at: usize) -> Walked<Option<(std::ops::Range<usize>, bool, usize)>> {
        let quote = self.space(text, at)?;
        if text[quote] != b'"' {
            return Ok(None);
        }
        let (end, escaped) = self.string(text, quote + 1)?;
        let colon = self.space(text, end + 1)?;
        if text[colon] != b':' {
            return Err(Halt::Invalid);
        }
        let value = self.space(text, colon + 1)?;
        Ok(Some((quote + 1..end, escaped, value)))
    }

    /// The key at `at` when it is not the expected one.
    fn unexpected(&mut self, text: &[u8], object: u32, last: u32, at: usize) -> Walked<Key> {
        let other = match self.shapes.edges.get(last as usize) {
            Some(edge) => edge.other_next,
            None => self.shapes.objects[object as usize].first[1],
        };
        let other = other & !SLOW;
        if self.stands(text, other, at) {
            let len = self.shapes.edges[other as usize].len as usize;
            return Ok(Key::Noted(other, at + len));
        }
        let Some((place, escaped, value)) = self.key(text, at)? else {
            return match text[self.space(text, at)?] {
                b'}' if last == NONE => Ok(Key::None),
                _ => Err(Halt::Invalid),
            };
        };
        let mut key = std::mem::take(&mut self.scratch);
        key.clear();
        match escaped {
            true => unescape(text, place.start, place.end, &mut key)?,
            false => key.extend_from_slice(&text[place]),
        }
        let edge = self.edge(object, &key, &text[at..value]);
        let Some(edge) = edge else {
            let known = self.shapes.objects[object as usize].keys.get(&*key);
            // It has the note of the same key when that is written in another way.
            let found = match known.and_then(|(_, edges)| edges.first()) {
                Some(edge) => Key::Noted(*edge, value),
                None => Key::Unnoted(value),
            };
            self.scratch = key;
            return Ok(found);
        };
        self.scratch = key;
        let before = self.shapes.edges.get(last as usize).map(|edge| edge.key);
        let slow = self.shapes.edges[edge as usize].is_slow(before);
        let expected = if slow { edge | SLOW } else { edge };
        match self.shapes.edges.get_mut(last as usize) {
            Some(before) => {
                before.other_next = before.next;
                before.next = expected;
            }
            None => {
                let first = &mut self.shapes.objects[object as usize].first;
                *first = [expected, first[0]];
            }
        }
        Ok(Key::Noted(edge, value))
    }

    /// Where the value of `key` is in what the sources read, in the objects that `object` is.
    fn inside(&self, object: u32, key: &[u8]) -> SmallVec<[Cursor; 2]> {
        let cursors = self.shapes.objects[object as usize].cursors.iter();
        let next = cursors.filter_map(|&(source, node)| {
            let next = self.wanted[source].next(node, key)?;
            Some((source, next))
        });
        next.collect()
    }

    /// The edge of `key` written as `text` in an object, noted now if it is new. None when
    /// there is no room for that.
    fn edge(&mut self, object: u32, key: &[u8], text: &[u8]) -> Option<u32> {
        let noted = &self.shapes.objects[object as usize];
        let (depth, known) = (noted.depth, noted.keys.get(key));
        if let Some((_, edges)) = known {
            let mut edges = edges.iter().copied();
            if let Some(edge) = edges.find(|&edge| self.shapes.edges[edge as usize].is(text)) {
                return Some(edge);
            }
        }
        let number = known.map_or(self.shapes.keys, |(number, _)| *number);
        let is_new = known.is_none();
        let cursors = self.inside(object, key);
        let edge = self
            .shapes
            .edge(self.wanted, text, number, &cursors, depth)?;
        let keys = &mut self.shapes.objects[object as usize].keys;
        if is_new {
            self.shapes.keys += 1;
            keys.insert(key.into(), (number, SmallVec::new()));
        }
        let (_, edges) = keys.get_mut(key).expect("the key is there");
        edges.push(edge);
        // Go round from the first to the last, which is this one, and back.
        let first = edges[0];
        if let [.., before, _] = edges[..] {
            self.shapes.edges[before as usize].twin = edge;
            self.shapes.edges[edge as usize].twin = first;
        }
        Some(edge)
    }

    /// Read the value of `edge`, and give where it ends.
    #[inline]
    fn value(&mut self, text: &[u8], edge: u32, at: usize) -> Walked<usize> {
        match self.shapes.edges[edge as usize].to {
            Use::Skip => self.skip(text, edge, at),
            Use::Column { source, column } => {
                self.records[source as usize].filled += 1;
                self.column(text, edge, (source as usize, column as usize), at)
            }
            Use::Later(column) => {
                if matches!(text[at], b'{' | b'[') {
                    self.later[column as usize] = Found::of(Kind::Composite);
                    return self.composite(text, edge, at);
                }
                let found = self.scalar(text, at)?;
                self.later[column as usize] = found;
                Ok(found.after())
            }
            Use::Records(uses) => match text[at] {
                b'[' => self.array_of_records(text, edge, uses, at + 1),
                _ => self.unusual(text, edge, uses, at),
            },
            Use::Enter(uses) => match text[at] {
                b'{' => {
                    let object = match self.shapes.edges[edge as usize].object {
                        NONE => {
                            let cursors = self.shapes.cursors[uses as usize].clone();
                            self.new_object(edge, cursors)?
                        }
                        object => object,
                    };
                    self.object(text, object, at + 1)
                }
                // A null here still supplies the fields inside it.
                _ => self.unusual(text, edge, uses, at),
            },
            Use::Several(uses) => self.unusual(text, edge, uses, at),
        }
    }

    /// Read a value that is not what the sources expect at the nodes that `uses` says.
    #[cold]
    fn unusual(&mut self, text: &[u8], edge: u32, uses: u32, at: usize) -> Walked<usize> {
        let cursors = self.shapes.cursors[uses as usize].clone();
        let depth = self.shapes.edges[edge as usize].depth;
        self.any(text, at, &cursors, depth)
    }

    /// Check a value that no field reads.
    #[inline]
    fn skip(&mut self, text: &[u8], edge: u32, at: usize) -> Walked<usize> {
        match text[at] {
            b'0'..=b'9' if matches!(text[at + 1], b',' | b'}') => Ok(at + 1),
            b'0'..=b'9' | b'-' => self.number(text, at),
            b'"' | b'{' | b'[' if self.skips => self.unread(text, at),
            b'"' => Ok(self.string(text, at + 1)?.0 + 1),
            b'{' => {
                let object = match self.shapes.edges[edge as usize].object {
                    NONE => self.new_object(edge, SmallVec::new())?,
                    object => object,
                };
                self.object(text, object, at + 1)
            }
            b'[' => self.array(text, edge, at + 1),
            _ => Ok(word(text, at)?.end),
        }
    }

    /// Check an object or an array that stands where a field expects another value.
    #[cold]
    fn composite(&mut self, text: &[u8], edge: u32, at: usize) -> Walked<usize> {
        if self.skips && text[at] == b'{' {
            // It is what this source reads, so its keys are checked here too.
            let depth = self.shapes.edges[edge as usize].depth;
            return self.any_object(text, at + 1, &[], depth + 1);
        }
        self.skip(text, edge, at)
    }

    fn new_object(&mut self, edge: u32, cursors: SmallVec<[Cursor; 2]>) -> Walked<u32> {
        let depth = self.shapes.edges[edge as usize].depth + 1;
        if depth > self.deepest {
            return Err(Halt::Invalid);
        }
        self.shapes.object(edge, cursors, SmallVec::new(), depth);
        Ok(self.shapes.edges[edge as usize].object)
    }

    /// Check an array that no field reads anything of.
    fn array(&mut self, text: &[u8], edge: u32, at: usize) -> Walked<usize> {
        let element = match self.shapes.edges[edge as usize].array {
            NONE => {
                let depth = self.shapes.edges[edge as usize].depth + 1;
                if depth > self.deepest {
                    return Err(Halt::Invalid);
                }
                let Some(element) = self.shapes.edge(self.wanted, &[], 0, &[], depth) else {
                    return self.any(text, at - 1, &[], depth - 1);
                };
                self.shapes.edges[edge as usize].array = element;
                element
            }
            element => element,
        };
        let mut at = self.space(text, at)?;
        if text[at] == b']' {
            return Ok(at + 1);
        }
        loop {
            at = self.skip(text, element, at)?;
            at = self.space(text, at)?;
            match text[at] {
                b',' => at = self.space(text, at + 1)?,
                b']' => return Ok(at + 1),
                _ => return Err(Halt::Invalid),
            }
        }
    }

    /// Add the value at `at` to a column of a source.
    #[inline]
    fn column(
        &mut self,
        text: &[u8],
        edge: u32,
        (source, column): (usize, usize),
        at: usize,
    ) -> Walked<usize> {
        self.takes[column].filling.supplied = true;
        let (added, end) = match text[at] {
            b'"' => {
                let (end, escaped) = self.string(text, at + 1)?;
                if escaped {
                    let found = Found {
                        kind: Kind::Escaped,
                        start: at + 1,
                        end,
                    };
                    self.give(text, source, column, found);
                    return Ok(end + 1);
                }
                let written = &text[at + 1..end];
                (self.takes[column].text(written, Form::Text), end + 1)
            }
            b'0'..=b'9' | b'-' => {
                let end = self.number(text, at)?;
                (self.takes[column].number(&text[at..end]), end)
            }
            b'{' | b'[' => {
                self.give(text, source, column, Found::of(Kind::Composite));
                return self.composite(text, edge, at);
            }
            _ => {
                let found = word(text, at)?;
                self.give(text, source, column, found);
                return Ok(found.end);
            }
        };
        if let Err(error) = added {
            self.failed(source, column, error);
        }
        Ok(end)
    }

    /// The value at `at`, which is no object or array.
    fn scalar(&self, text: &[u8], at: usize) -> Walked<Found> {
        match text[at] {
            b'"' => {
                let (end, escaped) = self.string(text, at + 1)?;
                Ok(Found {
                    kind: if escaped { Kind::Escaped } else { Kind::Text },
                    start: at + 1,
                    end,
                })
            }
            b'0'..=b'9' | b'-' => Ok(Found {
                kind: Kind::Number,
                start: at,
                end: self.number(text, at)?,
            }),
            _ => word(text, at),
        }
    }

    /// Add a value found before to a column of a source.
    fn give(&mut self, text: &[u8], source: usize, column: usize, found: Found) {
        let take = &mut self.takes[column];
        take.filling.supplied |= found.kind != Kind::Absent;
        let written = &text[found.start..found.end];
        let added = match found.kind {
            Kind::Text => take.text(written, Form::Text),
            Kind::Number => take.number(written),
            Kind::Escaped => {
                self.scratch.clear();
                let read = unescape(text, found.start, found.end, &mut self.scratch);
                read.expect("the string is checked");
                take.text(&self.scratch, Form::Text)
            }
            kind => take.other(kind),
        };
        if let Err(error) = added {
            self.failed(source, column, error);
        }
    }

    /// Note that a column does not take the value it has for the record being read.
    #[cold]
    #[inline(never)]
    fn failed(&mut self, source: usize, column: usize, error: Box<Error>) {
        self.takes[column].failed();
        let records = &mut self.records[source];
        // A value that is right but has no room is found once all values are known.
        let is_late = matches!(error.code.as_str(), "RESOURCE_LIMIT" | "INTERNAL_ERROR");
        let order = (column - records.first_column) as u32 | u32::from(is_late) << 31;
        let known = records.failure.as_ref();
        if known.is_none_or(|(known, _)| order < *known) {
            records.failure = Some((order, error));
        }
    }

    /// Read the elements of an array of records, from after its bracket.
    fn array_of_records(&mut self, text: &[u8], edge: u32, uses: u32, at: usize) -> Walked<usize> {
        let object = match self.shapes.edges[edge as usize].object {
            NONE => self.new_records(edge, uses)?,
            object => object,
        };
        self.begin_arrays(object);
        let mut at = self.space(text, at)?;
        if text[at] == b']' {
            return Ok(at + 1);
        }
        if self.stops && self.is_outermost(object) {
            match self.passed.iter().find(|(first, _)| *first == at) {
                Some((_, after)) => return Ok(*after),
                None => {
                    self.stopped = Some((object, at));
                    return Ok(at);
                }
            }
        }
        match self.elements(text, object, &mut at, Stop::Never)? {
            Ended::After(end) => Ok(end),
            Ended::Before(_) => unreachable!("there is nowhere to stop"),
        }
    }

    /// Note the elements of the array that is the value of `edge`.
    fn new_records(&mut self, edge: u32, uses: u32) -> Walked<u32> {
        let cursors = self.shapes.cursors[uses as usize].clone();
        let records = cursors.iter().filter_map(|&(source, node)| {
            let depth = self.wanted[source].nodes[node].array?;
            Some((source, depth))
        });
        let records: SmallVec<[(usize, usize); 2]> = records.collect();
        let elements = records.iter();
        let elements =
            elements.map(|&(source, depth)| (source, self.wanted[source].elements[depth]));
        let elements: SmallVec<[Cursor; 2]> = elements.collect();
        let mut nodes = elements.iter();
        let is_taken =
            nodes.any(|&(source, node)| !self.wanted[source].nodes[node].fields.is_empty());
        // The array is one level, and its elements are the next.
        let depth = self.shapes.edges[edge as usize].depth + 1;
        if depth > self.deepest {
            return Err(Halt::Invalid);
        }
        let is_wrong = is_taken || depth == self.deepest;
        let object = self.shapes.object(edge, elements, records, depth + 1);
        object.is_wrong = is_wrong;
        Ok(self.shapes.edges[edge as usize].object)
    }

    /// The source that reads something of the elements that are at `object`, and the depth
    /// of their array: the first one, or `nth` after it.
    #[inline(always)]
    fn reads(&self, object: u32, nth: usize) -> Option<(usize, usize)> {
        self.shapes.objects[object as usize]
            .records
            .get(nth)
            .copied()
    }

    /// Whether the elements that are at `object` are those of an outermost array.
    fn is_outermost(&self, object: u32) -> bool {
        let records = &self.shapes.objects[object as usize].records;
        records.iter().any(|(_, depth)| *depth == 0)
    }

    /// Note that an array starts whose elements are at `object`.
    #[inline]
    fn begin_arrays(&mut self, object: u32) {
        let mut nth = 0;
        while let Some(array) = self.reads(object, nth) {
            nth += 1;
            self.begin_array(array);
        }
    }

    /// Note that an array of a source starts, which is at `depth` among those of its records.
    fn begin_array(&mut self, (source, depth): (usize, usize)) {
        let records = &mut self.records[source];
        match depth.checked_sub(1) {
            None => records.found = true,
            Some(around) => records.around[around].found = true,
        }
        records.before = records.rows;
    }

    /// Note that an array ends of which `count` elements were read.
    fn end_array(&mut self, (source, depth): (usize, usize), count: u32) {
        let records = &mut self.records[source];
        if depth == 0 {
            records.elements += count;
        }
        if depth > 0 && depth == records.around.len() && records.rows > records.before {
            records.nest.ends.push(records.rows as u32);
            let around = records.around.iter().map(|around| around.index);
            records.nest.around.extend(around);
        }
    }

    /// Read elements from the one at `at` until the array ends, or up to `stop`.
    fn elements(&mut self, text: &[u8], object: u32, at: &mut usize, stop: Stop) -> Walked<Ended> {
        let stop = match stop {
            Stop::From(place) => place,
            Stop::Never => usize::MAX,
        };
        let mut index = 0u32;
        let ended = loop {
            if *at >= stop {
                break Ended::Before(*at);
            }
            if index % CANCEL_EVERY == 0 && self.task.rules.cancel.load(Ordering::Relaxed) {
                return Err(Halt::Cancelled);
            }
            *at = self.element(text, object, index, *at)?;
            index += 1;
            if text[*at] != b',' {
                *at = self.space(text, *at)?;
                match text[*at] {
                    b',' => {}
                    b']' => break Ended::After(*at + 1),
                    _ => return Err(Halt::Invalid),
                }
            }
            *at += 1;
            if text[*at] != b'{' {
                *at = self.space(text, *at)?;
            }
        };
        let mut nth = 0;
        while let Some(array) = self.reads(object, nth) {
            nth += 1;
            self.end_array(array, index);
        }
        Ok(ended)
    }

    /// Read element `index`, which starts at `at`, and give where it ends.
    #[inline]
    fn element(&mut self, text: &[u8], object: u32, index: u32, at: usize) -> Walked<usize> {
        let mut nth = 0;
        while let Some(array) = self.reads(object, nth) {
            nth += 1;
            self.begin_element(array, index);
        }
        let end = match text[at] {
            b'{' if !self.shapes.objects[object as usize].is_wrong => {
                self.object(text, object, at + 1)?
            }
            _ => {
                let noted = &self.shapes.objects[object as usize];
                let (cursors, depth) = (noted.cursors.clone(), noted.depth - 1);
                self.any(text, at, &cursors, depth)?
            }
        };
        let mut nth = 0;
        while let Some(array) = self.reads(object, nth) {
            nth += 1;
            self.end_element(text, array)?;
        }
        Ok(end)
    }

    /// Start an element of an array of a source.
    #[inline(always)]
    fn begin_element(&mut self, (source, depth): (usize, usize), index: u32) {
        let records = &mut self.records[source];
        if depth == records.around.len() {
            records.filled = 0;
            return;
        }
        records.around[depth] = Around {
            rows: records.rows,
            index,
            found: false,
        };
        let first = records.first_column;
        for field in &self.wanted[source].around[depth] {
            self.later[first + field] = Found::default();
        }
    }

    /// Finish an element of an array of a source: a record, or something with records inside.
    #[inline(always)]
    fn end_element(&mut self, text: &[u8], (source, depth): (usize, usize)) -> Walked<()> {
        if depth < self.records[source].around.len() {
            return self.end_around(text, source, depth);
        }
        self.end_record(source);
        Ok(())
    }

    /// Finish a record: a field without a value is missing.
    #[inline]
    fn end_record(&mut self, source: usize) {
        let records = &mut self.records[source];
        records.rows += 1;
        if records.filled < records.own {
            self.fill_missing(source);
        }
        if self.records[source].failure.is_some() {
            self.end_failed(source);
        }
    }

    /// Finish a record of which a value failed.
    #[cold]
    #[inline(never)]
    fn end_failed(&mut self, source: usize) {
        let records = &mut self.records[source];
        if let Some((order, error)) = records.failure.take() {
            let failed = records.failed.last_mut().expect("it has one at least");
            failed.add(records.rows - 1, order, error);
        }
    }

    fn fill_missing(&mut self, source: usize) {
        let first = self.records[source].first_column;
        let wanted = &self.wanted[source];
        // The columns of the record's own fields have as many values as each other.
        let own = (0..wanted.fields.len()).filter(|&field| wanted.is_own(field));
        let own: SmallVec<[usize; 16]> = own.map(|field| first + field).collect();
        let len = |take: &Take<'_>| take.filling.len();
        let most = own.iter().map(|&column| len(&self.takes[column])).max();
        let least = own.iter().map(|&column| len(&self.takes[column])).min();
        let (most, least) = (most.unwrap_or(0), least.unwrap_or(0));
        // With no value at all in this record, no column is ahead of the others.
        let to = if self.records[source].filled == 0 {
            least + 1
        } else {
            most
        };
        for column in own {
            if len(&self.takes[column]) < to {
                self.give(&[], source, column, Found::default());
            }
        }
    }

    /// Finish an element that has records inside it: they all have its fields.
    fn end_around(&mut self, text: &[u8], source: usize, depth: usize) -> Walked<()> {
        let records = &self.records[source];
        let around = &records.around[depth];
        if !around.found {
            self.lost = depth + 1;
            return Err(Halt::NoArray);
        }
        let rows = around.rows..records.rows;
        if rows.is_empty() {
            return Ok(());
        }
        let wanted = self.wanted;
        self.fill_later(text, source, &wanted[source].around[depth], rows.len());
        let records = &mut self.records[source];
        if let Some((order, error)) = records.failure.take() {
            records.failed[depth + 1].all(rows, order, error);
        }
        if !records.failed[depth + 1].is_empty() {
            let inner = std::mem::take(&mut records.failed[depth + 1]);
            records.failed[depth].append(inner, 0);
        }
        Ok(())
    }

    /// Where the string that starts at `start` has its closing quote, and whether it has
    /// escapes.
    #[inline]
    fn string(&self, text: &[u8], start: usize) -> Walked<(usize, bool)> {
        let mut at = start;
        let (mut escaped, mut foreign) = (false, false);
        loop {
            let (stops, high) = scan::string_stops(scan::block(text, at));
            if stops == 0 {
                foreign |= high != 0;
                at += 16;
                continue;
            }
            let first = stops.trailing_zeros();
            foreign |= high & ((1 << first) - 1) != 0;
            at += first as usize;
            match text[at] {
                b'"' => break,
                b'\\' => {
                    escaped = true;
                    at = escape(text, at + 1)?.1;
                }
                _ => return Err(Halt::Invalid),
            }
        }
        let valid = !foreign || std::str::from_utf8(&text[start..at]).is_ok();
        match valid && at - start <= self.longest {
            true => Ok((at, escaped)),
            false => Err(Halt::Invalid),
        }
    }

    /// Where the number at `at` ends.
    #[inline]
    fn number(&self, text: &[u8], at: usize) -> Walked<usize> {
        let first = at + usize::from(text[at] == b'-');
        let digits = scan::Digits::of(scan::word(text, first));
        let end = first + digits.count();
        if digits.end_before(b',') || digits.end_before(b'}') || digits.end_before(b']') {
            return Ok(end);
        }
        self.any_number(text, at)
    }

    /// [`JsonReader::number`] for any number: its digits, a fraction and an exponent.
    fn any_number(&self, text: &[u8], start: usize) -> Walked<usize> {
        let digits = |mut at: usize| {
            let from = at;
            while text[at].is_ascii_digit() {
                at += 1;
            }
            if at == from {
                Err(Halt::Invalid)
            } else {
                Ok(at)
            }
        };
        let first = start + usize::from(text[start] == b'-');
        let mut at = digits(first)?;
        if text[first] == b'0' && at > first + 1 {
            return Err(Halt::Invalid);
        }
        if text[at] == b'.' {
            at = digits(at + 1)?;
        }
        if matches!(text[at], b'e' | b'E') {
            at += 1 + usize::from(matches!(text[at + 1], b'+' | b'-'));
            at = digits(at)?;
        }
        match at - start <= self.longest {
            true => Ok(at),
            false => Err(Halt::Invalid),
        }
    }
}

/// Lines of records, each a JSON value of its own.
impl JsonReader<'_> {
    /// Read the lines of `text` from `at` to `end`, where a line ends or the file does.
    fn lines(&mut self, text: &[u8], at: usize, end: usize) -> Walked<()> {
        let root = self.root();
        let object = match self.shapes.edges[root as usize].object {
            NONE => match self.shapes.edges[root as usize].to {
                Use::Records(uses) => self.new_records(root, uses)?,
                _ => unreachable!("the lines are the records"),
            },
            object => object,
        };
        self.begin_arrays(object);
        let mut at = at;
        let mut index = 0;
        while at < end {
            at = self.space(text, at)?;
            if index % CANCEL_EVERY == 0 && self.task.rules.cancel.load(Ordering::Relaxed) {
                return Err(Halt::Cancelled);
            }
            at = self.element(text, object, index, at)?;
            index += 1;
            at = self.space(text, at).or_else(|_| self.line_end(text, at))?;
            match text[at] {
                b'\n' => at += 1,
                _ if at == end => {}
                _ => return Err(Halt::Invalid),
            }
        }
        let mut nth = 0;
        while let Some((source, _)) = self.reads(object, nth) {
            nth += 1;
            self.records[source].elements += index;
        }
        Ok(())
    }

    /// Read some lines of a file as a part of their own.
    pub(super) fn part_of_lines(
        &mut self,
        text: &[u8],
        at: usize,
        end: usize,
        file: usize,
    ) -> Reached {
        self.begin(file);
        let read = self.admit(&text[at..end]);
        let read = read.and_then(|()| self.lines(text, at, end));
        self.reached(file, read)
    }

    /// The line ending that only white space precedes.
    fn line_end(&self, text: &[u8], mut at: usize) -> Walked<usize> {
        while matches!(text[at], b' ' | b'\r' | b'\t') {
            at += 1;
        }
        Ok(at)
    }
}

/// One document read by several threads.
impl<'a> JsonReader<'a> {
    /// Read the document up to the elements of the next outermost array that no thread has
    /// read yet, and give where they start. None when the whole document is read, and
    /// `passed` has every such array.
    pub(super) fn next_array(
        &mut self,
        text: &[u8],
        len: usize,
        file: usize,
        passed: &[Passed],
    ) -> Next {
        self.begin(file);
        self.stops = true;
        self.stopped = None;
        self.passed = passed.to_vec();
        let read = self.whole(text, len);
        self.stops = false;
        match (read, self.stopped.take()) {
            (Err(halt), _) => Next::Halt(halt),
            (Ok(()), Some((object, first))) => Next::Array(object, first),
            (Ok(()), None) => Next::End,
        }
    }

    /// Read the elements of an outermost array from the one at `at`. Gives where they ended,
    /// unless something is wrong before that.
    pub(super) fn part(
        &mut self,
        text: &[u8],
        object: u32,
        at: usize,
        stop: Stop,
        file: usize,
    ) -> (Option<Ended>, Reached) {
        self.begin(file);
        self.begin_arrays(object);
        let mut at = at;
        let ended = self.elements(text, object, &mut at, stop);
        (ended.ok(), self.reached(file, ended.map(drop)))
    }

    /// Where an element seems to start, at `from` or after it: an object with the first
    /// keys that the last ones had. An object inside an element can look the same.
    pub(super) fn element_from(
        &self,
        text: &[u8],
        object: u32,
        from: usize,
        to: usize,
    ) -> Option<usize> {
        (from..to).find(|&at| {
            text[at] == b'{'
                && self.starts_alike(text, object, at + 1)
                && text[..at].trim_ascii_end().last() == Some(&b',')
        })
    }

    /// Whether the object whose first key is at `at` has the first keys of `object`.
    fn starts_alike(&self, text: &[u8], object: u32, mut at: usize) -> bool {
        const COMPARED: usize = 4;
        let mut expected = self.shapes.objects[object as usize].first[0];
        for _ in 0..COMPARED {
            if !self.stands(text, expected & !SLOW, at) {
                return false;
            }
            let edge = &self.shapes.edges[(expected & !SLOW) as usize];
            let Some(end) = self.beyond(text, at + edge.len as usize) else {
                return false;
            };
            expected = edge.next;
            if expected == NONE || text[end] != b',' {
                break;
            }
            at = end + 1;
        }
        true
    }

    /// Where the value at `at` ends, going by its quotes and brackets alone.
    fn beyond(&self, text: &[u8], mut at: usize) -> Option<usize> {
        let mut depth = 0usize;
        loop {
            match text[at] {
                b'"' => at = self.string(text, at + 1).ok()?.0,
                b'{' | b'[' => depth += 1,
                b'}' | b']' | b',' if depth == 0 => return Some(at),
                b'}' | b']' => depth -= 1,
                0 => return None,
                _ => {}
            }
            at += 1;
        }
    }

    /// Give the records in `parts` the fields that the document has once, which
    /// [`JsonReader::next_array`] read when it came to the end.
    pub(super) fn finish(&mut self, text: &[u8], parts: &mut [Vec<Part>], reached: &mut [Reached]) {
        for source in 0..self.wanted.len() {
            let first = self.records[source].first_column;
            for (part, reached) in parts.iter_mut().zip(&mut *reached) {
                let part = &mut part[source];
                let rows = part.files.iter().map(|file| file.rows).sum();
                if let Some((order, error)) = self.fill_document(text, source, rows) {
                    reached.sources[source].2.all(0..rows, order, error);
                }
                for &field in &self.wanted[source].document {
                    part.columns[field] = self.takes[first + field].filled();
                }
            }
        }
    }

    /// Forget what the document has once, because it cannot be read to its end.
    pub(super) fn forget(&mut self) {
        self.later.fill(Found::default());
    }

    /// Why the document cannot be read on from outside of its arrays, as a piece of its own.
    pub(super) fn halted(&mut self, halt: Halt, file: usize) -> Reached {
        self.reached(file, Err(halt))
    }
}

/// What [`JsonReader::next_array`] came to.
pub(super) enum Next {
    /// What is known of the elements of the array, and where the first one starts.
    Array(u32, usize),
    End,
    Halt(Halt),
}

impl Reached {
    /// Whether nothing after it can be read.
    pub(super) fn is_last(&self) -> bool {
        self.halt.is_some()
    }
}
