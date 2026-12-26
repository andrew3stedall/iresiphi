//! Read one large file on several threads.
//!
//! What can be read on its own differs: some lines, some elements of an array, some whole
//! rows of a sheet, or a column of some records. One thread finds where such parts start,
//! or decodes what the others then read, and the parts are put in order again at the end.
use super::arrays::{self, ArrayReader};
use super::csv::{CsvReader, Turns};
use super::json::{Ended, JsonReader, Next, Passed, Reached, Stop};
use super::pieces::{self, Failure};
use super::scan::PADDING;
use super::sheet::{self, Book, Piece, Rows, SheetReader, Top};
use super::tables::TableReader;
use super::takes::boxed;
use super::workbook::{Package, formulas};
use super::{Checked, Done, GiveUp, Layout, Read, ReadOf, Reader, Reading, Sizes, Workbook, lock};
use crate::adapters::{
    budgets::no_room,
    check_cancel, columnar,
    encodings::{encoding_of, to_utf8},
    loading::SourceReader,
    micros, sqlite,
    xlsx_package::inspect_part,
    xlsx_settings::XlsxSettings,
};
use crate::columns::{Formulas, Part};
use crate::fingerprints::Fingerprint;
use crate::model::*;
use crate::parallel::{Crew, Gather};
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// One large file, read by several threads.
struct Large<'a> {
    file: usize,
    text: Bytes,
    len: usize,
    /// What to do with its records, once all are read.
    after: Mutex<Option<AfterLarge<'a>>>,
}

type AfterLarge<'a> = Box<dyn FnOnce(&Crew<'a>, Read<Records>) + Send + 'a>;

impl<'a> Large<'a> {
    fn done(&self, crew: &Crew<'a>, records: Read<Records>) {
        let after = lock(&self.after).take();
        after.expect("a file is read once")(crew, records);
    }
}

/// The bytes of a file, with zeros after the first `len` of them.
struct Opened {
    text: Bytes,
    len: usize,
    fingerprint: Fingerprint,
    object_version: Option<serde_json::Value>,
}

/// Goes through a JSON document, but not through the elements of its arrays.
struct Walker<'a, 'r> {
    reading: &'a Reading<'a, 'r>,
    reader: JsonReader<'a>,
    parts: Vec<Vec<Part>>,
    /// What else was found in each of the parts.
    reached: Vec<Reached>,
    passed: Vec<Passed>,
}

/// How a walk through a document goes on.
enum Onward {
    /// With the elements of an array: what is known of them, where the first one is, and where
    /// to split the rest.
    Split(u32, usize, Vec<usize>),
    /// Nothing more is read.
    Done,
    /// The document has to be read on one thread.
    Whole,
}

/// The records of a file, and what else a workbook says.
#[derive(Default)]
struct Records {
    parts: Vec<Vec<Part>>,
    workbook: Option<Workbook>,
    failure: Option<Failure>,
}

impl From<Vec<Vec<Part>>> for Records {
    fn from(parts: Vec<Vec<Part>>) -> Self {
        Self {
            parts,
            ..Self::default()
        }
    }
}

impl From<Failure> for Records {
    fn from(failure: Failure) -> Self {
        Self {
            failure: Some(failure),
            ..Self::default()
        }
    }
}

/// What the tasks that read a workbook give.
enum OfWorkbook {
    /// The start of its sheet, and whether rows without any value are left out.
    Top(Top, Workbook, bool),
    /// The rows of a piece of the sheet.
    Rows(Rows, Vec<Part>),
    /// Another part, with nothing wrong in it.
    Unread,
}

impl<'a, 'r> Reading<'a, 'r> {
    /// Read one file on several threads, and give what it has to `after`.
    pub(super) fn large(
        &'a self,
        crew: &Crew<'a>,
        file: usize,
        after: impl FnOnce(&Crew<'a>, Read<Done>) + Send + 'a,
    ) {
        let only = self.group.has_one_reader();
        if only && !self.progress.needs((file, 0)) {
            return after(crew, Err(GiveUp));
        }
        let accessed = Instant::now();
        let Opened {
            text,
            len: size,
            fingerprint,
            object_version,
        } = match self.open(file) {
            Ok(opened) => opened,
            Err((size, error)) => {
                let done = self.refused(file, error).map(|records| Done {
                    parts: records.parts,
                    files: vec![ReadOf::unread(size)],
                    failure: records.failure,
                });
                return after(crew, done);
            }
        };
        let (access_us, parsing) = (micros(accessed), Instant::now());
        let after = move |crew: &Crew<'a>, records: Read<Records>| {
            let done = records.map(|records| Done {
                parts: records.parts,
                files: vec![ReadOf {
                    size,
                    fingerprint,
                    access_us,
                    parse_us: micros(parsing),
                    workbook: records.workbook,
                    object_version,
                }],
                failure: records.failure,
            });
            after(crew, done);
        };
        let reader = self.in_utf8(text, size);
        let reader = reader.and_then(|text| Ok((text, self.new_reader()?)));
        let ((text, len), reader) = match reader {
            Ok(read) => read,
            Err(error) => return after(crew, self.refused(file, error)),
        };
        let large = Arc::new(Large {
            file,
            text,
            len,
            after: Mutex::new(Some(Box::new(after))),
        });
        match reader {
            Reader::Csv(reader) => self.large_records(crew, large, reader),
            Reader::Sheet(settings) => self.sheet(crew, large, settings),
            Reader::Arrays(reader) if self.group.adapter == Adapter::Arrow => {
                self.batches(crew, large, reader);
            }
            Reader::Arrays(reader) => self.arrays(crew, large, reader),
            Reader::Tables => self.tables(crew, large),
            Reader::Json(reader) if self.group.adapter == Adapter::Ndjson => {
                self.large_lines(crew, large, reader);
            }
            Reader::Json(reader) if !self.splits() => self.whole_document(crew, &large, reader),
            Reader::Json(reader) => {
                let walker = Walker {
                    reading: self,
                    reader,
                    parts: Vec::new(),
                    reached: Vec::new(),
                    passed: Vec::new(),
                };
                self.large_document(crew, large, Arc::new(Mutex::new(walker)));
            }
        }
    }

    /// Read all of a file. When that fails, gives how much of it counts, and why.
    fn open(&self, file: usize) -> std::result::Result<Opened, (usize, Box<Error>)> {
        let source = self.group.files[file];
        if super::cloud_uri(source).is_none() {
            let (text, len) = self.large_text(file).map_err(|error| (0, error))?;
            // Hash a large local file while the workers parse it.
            let fingerprint = self
                .known_fingerprint(file)
                .unwrap_or_else(|| self.hashing.add(text.slice(..len)));
            return Ok(Opened {
                text,
                len,
                fingerprint,
                object_version: None,
            });
        }
        let SourceReader { policy, cancel, .. } = *self.reader;
        let read = self.reader.cloud.open(source, policy, cancel);
        self.progress.size(file, read.counts);
        let input = read.input.map_err(|error| (read.counts, boxed(error)))?;
        if !read.is_kept && !self.group.has_one_reader() {
            return Err((read.counts, boxed(no_room())));
        }
        let len = input.bytes.len();
        let mut text = Vec::with_capacity(len + PADDING);
        text.extend_from_slice(&input.bytes);
        text.resize(len + PADDING, 0);
        Ok(Opened {
            text: text.into(),
            len,
            fingerprint: Fingerprint::known(input.fingerprint),
            object_version: input.object_version,
        })
    }

    /// What there is of a file that cannot be read from the start.
    fn refused(&self, file: usize, error: Box<Error>) -> Read<Records> {
        if !self.group.has_one_reader() {
            return Err(GiveUp);
        }
        self.progress.wrong((file, 0));
        Ok(Failure::of(error).into())
    }

    /// The text of a file, whose first `len` bytes are its own, as its readers take it.
    fn in_utf8(&self, text: Bytes, len: usize) -> Checked<(Bytes, usize)> {
        let (_, binding) = self.group.sources[0];
        if let Layout::Json(Some(unfit)) = &self.group.layout {
            return Err(boxed(self.rules().refuse(&text[..len], unfit)));
        }
        if binding.adapter != Adapter::Csv {
            return Ok((text, len));
        }
        if encoding_of(binding, &text[..len]).map_err(boxed)? == encoding_rs::UTF_8 {
            return Ok((text, len));
        }
        let SourceReader { policy, cancel, .. } = *self.reader;
        let own = text[..len].to_vec();
        drop(text);
        let mut text = to_utf8(binding, own, policy, cancel).map_err(boxed)?;
        let len = text.len();
        text.resize(len + PADDING, 0);
        Ok((text.into(), len))
    }

    /// Read the records of a CSV file: first find where some of them start, and then read
    /// from each of these places on, both on all threads.
    fn large_records(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, mut reader: CsvReader<'a>) {
        let first = match reader.header(&large.text[..large.len]) {
            Ok(first) => first,
            Err(error) => return large.done(crew, self.refused(large.file, error)),
        };
        let len = large.len;
        let pieces = (first..len).step_by(self.sizes.part);
        let pieces: Vec<_> = pieces
            .map(|from| from..(from + self.sizes.part).min(len))
            .collect();
        let (looked, quote) = (Arc::clone(&large), reader.quote());
        let look = move |piece| Turns::of(&looked.text, piece, quote);
        crew.each(pieces, look, move |crew, turns| {
            let starts = Turns::starts(first, &turns);
            let ends = starts.iter().skip(1).copied().chain([len]);
            let parts = starts.iter().zip(ends).map(|(&from, to)| from..to);
            let parts = parts.enumerate().map(|part| (reader.copy(), part));
            let read = Arc::clone(&large);
            crew.each(
                parts.collect(),
                move |(mut reader, (nth, part)): (CsvReader<'a>, _)| {
                    let place = (read.file, nth);
                    if !self.progress.needs(place) {
                        return None;
                    }
                    let scanned = reader.records(&read.text, len, part, read.file);
                    let part = reader.part();
                    self.progress.read(place, std::slice::from_ref(&part));
                    self.progress.found(place, &scanned);
                    Some((part, scanned))
                },
                move |crew, pieces| {
                    let records = pieces::in_order(pieces).map(|(parts, failure)| Records {
                        parts: parts.into_iter().map(|part| vec![part]).collect(),
                        failure,
                        workbook: None,
                    });
                    large.done(crew, records.ok_or(GiveUp));
                },
            );
        });
    }

    /// Read the sheet of a workbook: expand it here, and read its rows on all threads.
    fn sheet(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, settings: &'a XlsxSettings) {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let (limits, file) = (&policy.limits, large.file);
        let done = Arc::clone(&large);
        let after = move |crew: &Crew<'a>, all: Vec<Read<OfWorkbook>>| {
            let all = all.into_iter().collect::<Read<Vec<_>>>();
            let file = done.text.slice(..done.len);
            let records = all.and_then(|all| whole_sheet(all, file, (limits, cancel)));
            done.done(crew, records);
        };
        let gather = Gather::new(1, after);
        // Do `task` on a thread that has nothing else to do, when there are several.
        type Task<'a> = Box<dyn FnOnce() -> Read<OfWorkbook> + Send + 'a>;
        let add = |task: Task<'a>| {
            let at = gather.one_more();
            if !self.splits {
                return gather.put(crew, at, task());
            }
            let gather = Arc::clone(&gather);
            crew.add(move |crew| gather.put(crew, at, task()));
        };
        let expand = || {
            let bytes = large.text.slice(..large.len);
            let package = Arc::new(Package::open(bytes, &settings.wanted, limits, cancel)?);
            let place = &package.place;
            // The names of the columns have to be near the start of the sheet.
            if place.header_row >= 1000 {
                return Err(GiveUp);
            }
            // Together the workbooks of a run may expand to as much as one of them.
            let expanded = package.expanded;
            let all = self.expanded.fetch_add(expanded, Ordering::Relaxed) + expanded;
            if all > limits.xlsx_bytes {
                return Err(GiveUp);
            }
            for part in package.unread.clone() {
                let package = Arc::clone(&package);
                add(Box::new(move || {
                    package.check(part, limits, cancel)?;
                    Ok(OfWorkbook::Unread)
                }));
            }
            let book = Book {
                texts: package.shared_texts(limits, cancel)?,
                styles: package.styles.clone(),
                system: package.system,
            };
            let source = (self.group.sources[0].0, &self.group.formats[0]);
            let cells = (self.sizes.part >> 8).max(24);
            let book = Arc::new(book);
            let mut reader = SheetReader::new(
                source,
                (settings, place.clone()),
                (limits, cancel),
                cells,
                book,
            );
            let empty = || lock(&self.pieces).pop().unwrap_or_default();
            let mut top: Option<Top> = None;
            let take = |piece: Piece, last: bool| {
                check_cancel(cancel).map_err(|_| GiveUp)?;
                let mut from = 0;
                if top.is_none() {
                    let found = reader.top(&piece)?;
                    from = found.next;
                    top = Some(found);
                }
                let mut reader = reader.copy();
                add(Box::new(move || {
                    self.has_room()?;
                    let rows = reader.rows(&piece, from, last, file);
                    lock(&self.pieces).push(piece.emptied());
                    let (rows, part) = rows?;
                    Ok(OfWorkbook::Rows(rows, self.hold(vec![part])?))
                }));
                Ok(())
            };
            let header = place.header_row as usize + 1;
            package.read_sheet(|sheet, size| {
                sheet::pieces(sheet, (size, self.sizes.part), header, empty, take)
            })?;
            let workbook = Workbook {
                sheet: place.sheet.clone(),
                columns: reader.columns(),
                expanded,
                recalculates: package.recalculates,
                formulas: None,
            };
            let leaves_out_blank = reader.leaves_out_blank();
            Ok(OfWorkbook::Top(
                top.ok_or(GiveUp)?,
                workbook,
                leaves_out_blank,
            ))
        };
        gather.put(crew, 0, expand());
    }

    /// Read the columns of a Parquet file on all threads.
    fn arrays(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, reader: ArrayReader<'a>) {
        let opened = match reader.takes_arrays && self.progress.needs((large.file, 0)) {
            true => reader.parquet(large.text.slice(..large.len)),
            false => Err(GiveUp),
        };
        let Ok(file) = opened else {
            return self.by_record(crew, &large, reader);
        };
        let file = Arc::new(file);
        let (read, at) = (Arc::clone(&file), large.file);
        crew.each(
            file.pieces(),
            move |piece| match self.progress.needs((at, 0)) {
                true => read.read(piece),
                false => Err(GiveUp),
            },
            move |crew, taken| {
                let taken = taken.into_iter().collect::<Read<Vec<_>>>();
                match taken.and_then(|taken| file.parts(taken, large.file)) {
                    Ok(parts) => {
                        for (nth, parts) in parts.iter().enumerate() {
                            self.progress.read((large.file, nth), parts);
                        }
                        large.done(crew, Ok(parts.into()));
                    }
                    Err(GiveUp) => self.by_record(crew, &large, reader),
                }
            },
        );
    }

    /// Read the batches of an Arrow file: decode them here, one after another, and take over
    /// their columns on all threads.
    fn batches(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, reader: ArrayReader<'a>) {
        if !reader.takes_arrays {
            return self.by_record(crew, &large, reader);
        }
        let limits = reader.limits;
        let file = large.file;
        let done = Arc::clone(&large);
        let gather = Gather::new(1, move |crew, parts: Vec<Read<Vec<Part>>>| {
            match parts.into_iter().collect::<Read<Vec<_>>>() {
                Ok(parts) => done.done(crew, Ok(parts.into())),
                Err(GiveUp) => self.by_record(crew, &done, reader),
            }
        });
        let read = move |at: usize, batch: &_| {
            let parts = vec![reader.batch(batch, file)?];
            self.progress.read((file, at), &parts);
            Ok(parts)
        };
        // How many batches are decoded and still held.
        let waiting = Arc::new(AtomicUsize::new(0));
        let decode = || {
            let ((source, binding), text) = (self.group.sources[0], &large.text[..large.len]);
            let batches = columnar::open(binding, text, Some(source), false, limits, reader.cancel);
            let mut rows = 0usize;
            for batch in batches.map_err(|_| GiveUp)?.1 {
                check_cancel(reader.cancel).map_err(|_| GiveUp)?;
                let batch = batch.map_err(|_| GiveUp)?;
                rows = rows.saturating_add(batch.num_rows());
                if batch.get_array_memory_size() > limits.engine_bytes || rows > limits.lookup_rows
                {
                    return Err(GiveUp);
                }
                let at = gather.one_more();
                if !self.progress.needs((file, at)) {
                    gather.put(crew, at, Err(GiveUp));
                    return Err(GiveUp);
                }
                if !self.splits || waiting.load(Ordering::Relaxed) >= WAITING_BATCHES {
                    gather.put(crew, at, read(at, &batch));
                    continue;
                }
                waiting.fetch_add(1, Ordering::Relaxed);
                let (gather, waiting) = (Arc::clone(&gather), Arc::clone(&waiting));
                crew.add(move |crew| {
                    let part = read(at, &batch);
                    drop(batch);
                    waiting.fetch_sub(1, Ordering::Relaxed);
                    gather.put(crew, at, part);
                });
            }
            Ok(vec![reader.no_records(file)])
        };
        let first = arrays::guarded(decode);
        gather.put(crew, 0, first);
    }

    /// Read a Parquet or Arrow file on this thread, one record after another.
    fn by_record(&self, crew: &Crew<'a>, large: &Large<'a>, reader: ArrayReader<'a>) {
        let file = large.file;
        self.progress.again(file);
        let (_, binding) = self.group.sources[0];
        let opened = (binding, &large.text[..large.len]);
        let read = reader.by_record(opened, file, self.group.most[0], &self.progress);
        let records = read.map(|(parts, failure)| {
            if failure.is_some() {
                self.progress.wrong((file, usize::MAX));
            }
            Records {
                parts: parts.into_iter().map(|part| vec![part]).collect(),
                failure,
                workbook: None,
            }
        });
        large.done(crew, records);
    }

    /// Read the tables of a database: find the pages that have their records here, and read
    /// those on all threads.
    fn tables(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>) {
        let Ok(tables) = self.find_tables(&large) else {
            return large.done(crew, Err(GiveUp));
        };
        let mut tasks: Vec<OfTable<'a>> = Vec::new();
        for (at, (reader, leaves)) in tables.iter().enumerate() {
            // One thread counts while the others read.
            tasks.extend(reader.is_indexed.then_some(OfTable::Count(at)));
            let leaves = leaves.chunks((self.sizes.part / reader.page_size()).max(1));
            tasks.extend(leaves.map(|leaves| OfTable::Records(at, reader.copy(), leaves.to_vec())));
        }
        let read = Arc::clone(&large);
        crew.each(
            tasks,
            move |task| match task {
                OfTable::Records(at, reader, leaves) => {
                    self.has_room()?;
                    let part = reader.records(&read.text, &leaves, read.file)?;
                    Ok((at, OfTableRead::Records(self.hold(vec![part])?)))
                }
                OfTable::Count(at) => Ok((at, OfTableRead::Count(self.count(&read, at)?))),
            },
            move |crew, found: Vec<Read<(usize, OfTableRead)>>| {
                let found = found.into_iter().collect::<Read<Vec<_>>>();
                let readers: Vec<_> = tables.iter().map(|(reader, _)| reader).collect();
                let parts = found.and_then(|found| of_each_table(found, &readers));
                large.done(crew, parts.map(Records::from));
            },
        );
    }

    /// How many records SQLite counts in the table that source `at` reads.
    fn count(&self, large: &Large<'_>, at: usize) -> Read<usize> {
        let (source, binding) = self.group.sources[at];
        let conn = sqlite::open(&large.text.slice(..large.len)).map_err(|_| GiveUp)?;
        sqlite::count(&conn, source, binding, self.reader.cancel).map_err(|_| GiveUp)
    }

    /// A reader for each source of a database, and the pages that have its records.
    fn find_tables(&self, large: &Large<'_>) -> Read<Vec<(TableReader<'a>, Vec<u32>)>> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let image = large.text.slice(..large.len);
        let conn = sqlite::open(&image).map_err(|_| GiveUp)?;
        let sources = self.group.sources.iter().zip(&self.group.formats);
        let tables = sources.map(|(source, formats)| {
            TableReader::new(&image, &conn, *source, formats, &policy.limits, cancel)
        });
        tables.collect()
    }

    /// Read the lines of a file: the first ones here, and then the rest on all threads.
    fn large_lines(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, mut reader: JsonReader<'a>) {
        let text = &large.text[..large.len];
        let end = text.trim_ascii_end().len();
        // Where a line starts, at `from` or after it.
        let line = |from: usize| {
            let rest = text.get(from..end)?;
            let ending = rest.iter().position(|byte| *byte == b'\n')?;
            Some(from + ending + 1)
        };
        let mut starts: Vec<usize> = Vec::new();
        let mut from = self.sizes.sample;
        while let Some(start) = line(from) {
            starts.push(start);
            from = start + self.sizes.part;
        }
        let first = starts.first().copied().unwrap_or(end);
        let sample = reader.part_of_lines(&large.text, 0, first, large.file);
        let sample = (reader.parts(), sample);
        self.progress.read((large.file, 0), &sample.0);
        let ends = starts.iter().skip(1).copied().chain([end]);
        let parts = starts.iter().copied().zip(ends);
        let parts = (1..)
            .zip(parts)
            .map(|(nth, part)| (reader.copy(), nth, part));
        let read = Arc::clone(&large);
        crew.each(
            parts.collect(),
            move |(mut reader, nth, (from, to)): (JsonReader<'a>, usize, _)| {
                let place = (read.file, nth);
                if !self.progress.needs(place) {
                    return None;
                }
                let reached = reader.part_of_lines(&read.text, from, to, read.file);
                let parts = reader.parts();
                self.progress.read(place, &parts);
                if reached.is_last() {
                    self.progress.wrong(place);
                }
                Some((parts, reached))
            },
            move |crew, others: Vec<Option<(Vec<Part>, Reached)>>| {
                let (mut parts, mut reached) = (Vec::new(), Vec::new());
                for one in std::iter::once(Some(sample)).chain(others) {
                    let Some((part, own)) = one else {
                        return large.done(crew, Err(GiveUp));
                    };
                    let is_last = own.is_last();
                    parts.push(part);
                    reached.push(own);
                    if is_last {
                        break;
                    }
                }
                let failure = reader.verdict(&large.text[..large.len], reached);
                self.document_done(crew, &large, parts, failure);
            },
        );
    }

    /// Read a document on this thread.
    fn whole_document(&self, crew: &Crew<'a>, large: &Large<'a>, mut reader: JsonReader<'a>) {
        let failure = reader.document(&large.text, large.len, large.file);
        let parts = vec![reader.parts()];
        self.progress.read((large.file, 0), &parts[0]);
        self.document_done(crew, large, parts, failure);
    }

    /// Go on with what was read of a document, and what is wrong with it.
    fn document_done(
        &self,
        crew: &Crew<'a>,
        large: &Large<'a>,
        parts: Vec<Vec<Part>>,
        failure: Option<Failure>,
    ) {
        if failure.is_some() {
            self.progress.wrong((large.file, usize::MAX));
        }
        let records = Records {
            parts,
            failure,
            workbook: None,
        };
        large.done(crew, Ok(records));
    }

    /// Go on with a document until the next array that is worth splitting, or its end.
    fn large_document(
        &'a self,
        crew: &Crew<'a>,
        large: Arc<Large<'a>>,
        walking: Arc<Mutex<Walker<'a, 'r>>>,
    ) {
        let mut walker = lock(&walking);
        let (object, first, starts) = match walker.walk(&large, self.sizes) {
            Ok(Onward::Split(object, first, starts)) => (object, first, starts),
            Ok(Onward::Done) => {
                let parts = std::mem::take(&mut walker.parts);
                let reached = std::mem::take(&mut walker.reached);
                let failure = walker.reader.verdict(&large.text[..large.len], reached);
                return self.document_done(crew, &large, parts, failure);
            }
            Ok(Onward::Whole) => {
                self.progress.again(large.file);
                return self.whole_document(crew, &large, walker.reader.copy());
            }
            Err(GiveUp) => return large.done(crew, Err(GiveUp)),
        };
        let stops = starts.iter().skip(1).map(|start| Stop::From(*start));
        let spans: Vec<(usize, Stop)> = starts
            .iter()
            .copied()
            .zip(stops.chain([Stop::Never]))
            .collect();
        let parts = spans.iter().map(|span| (walker.reader.copy(), *span));
        let parts = parts.collect();
        drop(walker);
        let read = Arc::clone(&large);
        crew.each(
            parts,
            move |(mut reader, (from, stop)): (JsonReader<'a>, _)| {
                // Where it starts is a guess, so what it finds may not count. It only counts
                // toward the memory once it is known to.
                self.has_room().ok()?;
                let (ended, reached) = reader.part(&read.text, object, from, stop, read.file);
                let parts = self.hold(reader.parts()).ok()?;
                Some((ended, reached, parts))
            },
            move |crew, parts: Vec<Option<Elements>>| {
                let mut walker = lock(&walking);
                let end = walker.follow(&large, object, &spans, parts);
                if let Ok(Some(end)) = end {
                    walker.passed.push((first, end));
                }
                drop(walker);
                match end {
                    Ok(_) => self.large_document(crew, large, walking),
                    Err(GiveUp) => large.done(crew, Err(GiveUp)),
                }
            },
        );
    }
}

/// Some elements of an array: where they ended, what else was found, and their records.
type Elements = (Option<Ended>, Reached, Vec<Part>);

/// Something to find out about the table of the source at a position.
enum OfTable<'a> {
    /// The records in some pages.
    Records(usize, TableReader<'a>, Vec<u32>),
    /// How many there are.
    Count(usize),
}

enum OfTableRead {
    Records(Vec<Part>),
    Count(usize),
}

/// The records that were found of the tables of `readers`, as lists of a part for each. The
/// parts of a table come in the order of their records, and it has parts without any when
/// another has more.
fn of_each_table(
    found: Vec<(usize, OfTableRead)>,
    readers: &[&TableReader<'_>],
) -> Read<Vec<Vec<Part>>> {
    let mut tables: Vec<Vec<Part>> = readers.iter().map(|_| Vec::new()).collect();
    let mut counts = vec![None; readers.len()];
    for (at, found) in found {
        match found {
            OfTableRead::Records(part) => tables[at].extend(part),
            OfTableRead::Count(count) => counts[at] = Some(count),
        }
    }
    for (table, count) in tables.iter().zip(counts) {
        let places = || table.iter().flat_map(|part| &part.files);
        // The numbers of the records go up from one part to the next too.
        let ends = places().filter_map(|places| places.numbered.ends(places.rows));
        let rows: usize = places().map(|places| places.rows).sum();
        if !ends.is_sorted_by(|(_, last), (first, _)| last < first)
            || count.is_some_and(|count| count != rows)
        {
            return Err(GiveUp);
        }
    }
    let most = tables.iter().map(Vec::len).max().unwrap_or(0);
    let mut tables: Vec<_> = tables.into_iter().map(Vec::into_iter).collect();
    let next = |_| {
        let tables = tables.iter_mut().zip(readers);
        let next =
            tables.map(|(table, reader)| table.next().unwrap_or_else(|| reader.no_records()));
        next.collect()
    };
    Ok((0..most).map(next).collect())
}

/// How many decoded batches of an Arrow file wait for a thread at most.
const WAITING_BATCHES: usize = 16;

/// All records of a workbook, when nothing is wrong with it.
fn whole_sheet(
    all: Vec<OfWorkbook>,
    file: Bytes,
    (limits, cancel): (&Limits, &AtomicBool),
) -> Read<Records> {
    let (mut top, mut pieces) = (None, Vec::with_capacity(all.len()));
    for one in all {
        match one {
            OfWorkbook::Top(own, workbook, blank) => top = Some((own, workbook, blank)),
            OfWorkbook::Rows(rows, part) => pieces.push((rows, part)),
            OfWorkbook::Unread => {}
        }
    }
    let (top, mut workbook, leaves_out_blank) = top.ok_or(GiveUp)?;
    let mut extent = top.extent;
    let mut has_formulas = top.has_formulas;
    // The sheet without its rows.
    let mut sheet = top.before;
    // The number that the next record has, and the least that the next row can have.
    let mut next = top.row + 2;
    let mut least = next;
    let mut parts = Vec::with_capacity(pieces.len());
    for (rows, mut part) in pieces {
        has_formulas |= rows.has_formulas;
        if !rows.all.is_empty() {
            if rows.all.start < least {
                return Err(GiveUp);
            }
            least = rows.all.end;
        }
        if !rows.records.is_empty() {
            if rows.records.start != next {
                if !leaves_out_blank {
                    return Err(GiveUp);
                }
                // The rows before these have no value.
                part[0].files[0].left_out += (rows.records.start - next) as usize;
            }
            next = rows.records.end;
        }
        extent = extent.and(rows.extent);
        sheet.extend(rows.after);
        parts.push(part);
    }
    if has_formulas {
        // Only the other reader finds out whether a field reads one of them.
        if workbook.recalculates {
            return Err(GiveUp);
        }
        let sheet = workbook.sheet.clone();
        let read = Formulas::new(file.len(), move || formulas(file, &sheet));
        workbook.formulas = Some(Arc::new(read));
    }
    let checked = inspect_part("sheet.xml", &sheet, limits, cancel).map_err(|_| GiveUp)?;
    let is_sheet = checked.is_some_and(|sheet| sheet.is_worksheet && sheet.cells == 0);
    match is_sheet && extent.fits(limits.worksheet_cells) {
        true => Ok(Records {
            parts,
            workbook: Some(workbook),
            failure: None,
        }),
        false => Err(GiveUp),
    }
}

impl Walker<'_, '_> {
    /// Add a piece that is known to count. Fails when there is no room for it.
    fn add(&mut self, file: usize, reached: Reached, parts: Vec<Part>) -> Read<()> {
        let place = (file, self.parts.len());
        self.reading.progress.read(place, &parts);
        self.parts.push(parts);
        self.reached.push(reached);
        match self.reading.progress.needs((file, self.parts.len())) {
            true => Ok(()),
            false => Err(GiveUp),
        }
    }

    /// Take the parts of an array that several threads read, and give where it ends. A
    /// part that did not start at an element is read again from where one does, and so is one
    /// that was not read. None when something is wrong before the end.
    fn follow(
        &mut self,
        large: &Large<'_>,
        object: u32,
        spans: &[(usize, Stop)],
        parts: Vec<Option<Elements>>,
    ) -> Read<Option<usize>> {
        let mut at = spans[0].0;
        for ((from, stop), part) in spans.iter().zip(parts) {
            let (ended, reached, part) = match part.filter(|_| *from == at) {
                Some(part) => part,
                None => {
                    let text = &large.text;
                    let (ended, reached) = self.reader.part(text, object, at, *stop, large.file);
                    (ended, reached, self.reader.parts())
                }
            };
            self.add(large.file, reached, part)?;
            match ended {
                Some(Ended::After(end)) => return Ok(Some(end)),
                Some(Ended::Before(next)) => at = next,
                None => return Ok(None),
            }
        }
        unreachable!("the last part goes on to the end of the array")
    }

    /// Give all records the fields that the document has once.
    fn finish(&mut self, large: &Large<'_>) {
        let (parts, reached) = (&mut self.parts, &mut self.reached);
        self.reader.finish(&large.text, parts, reached);
    }

    /// Go on to the next array with more elements than teach how they are written.
    fn walk(&mut self, large: &Large<'_>, sizes: Sizes) -> Read<Onward> {
        let file = large.file;
        loop {
            if self.reached.last().is_some_and(Reached::is_last) {
                self.reader.forget();
                self.finish(large);
                return Ok(Onward::Done);
            }
            let next = self
                .reader
                .next_array(&large.text, large.len, file, &self.passed);
            let (object, first) = match next {
                Next::Array(object, first) => (object, first),
                Next::End => {
                    self.finish(large);
                    return Ok(Onward::Done);
                }
                Next::Halt(halt) if halt.needs_one_thread() => return Ok(Onward::Whole),
                Next::Halt(halt) => {
                    let reached = self.reader.halted(halt, file);
                    let parts = self.reader.parts();
                    self.add(file, reached, parts)?;
                    continue;
                }
            };
            let stop = Stop::From(first + sizes.sample);
            let (ended, reached) = self.reader.part(&large.text, object, first, stop, file);
            let parts = self.reader.parts();
            self.add(file, reached, parts)?;
            let from = match ended {
                Some(Ended::After(end)) => {
                    self.passed.push((first, end));
                    continue;
                }
                Some(Ended::Before(from)) => from,
                None => continue,
            };
            let mut starts = vec![from];
            let mut at = from + sizes.part;
            while at < large.len {
                let to = (at + sizes.part).min(large.len);
                if let Some(start) = self.reader.element_from(&large.text, object, at, to) {
                    starts.push(start);
                    at = start;
                }
                at += sizes.part;
            }
            return Ok(Onward::Split(object, first, starts));
        }
    }
}
