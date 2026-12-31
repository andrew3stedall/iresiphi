//! Read one large file on several threads.
//!
//! What can be read on its own differs: some lines, some elements of an array, some whole
//! rows of a sheet, or a column of some records. One thread finds where such parts start,
//! or decodes what the others then read, and the parts are put in order again at the end.
use super::arrays::{self, ArrayReader};
use super::csv::{CsvReader, Turns};
use super::json::{Ended, JsonReader, Next, Passed, Reached, Stop};
use super::pieces::{self, Failure, Place};
use super::scan::PADDING;
use super::sheet::{self, Book, Piece, Rows, SheetReader, Top};
use super::tables::{TableReader, by_record};
use super::takes::boxed;
use super::workbook::{Package, formulas};
use super::{
    Checked, Done, GiveUp, Layout, Read, ReadOf, Reader, Reading, SHORT, Sizes, Workbook, lock,
};
use crate::adapters::{
    budgets::no_room,
    check_cancel, columnar,
    encodings::{encoding_of, to_utf8},
    formats::Formats,
    json::mark_length,
    loading::SourceReader,
    micros,
    schemas::{UnreadNames, unread_headers},
    sqlite,
    xlsx_package::inspect_part,
    xlsx_settings::XlsxSettings,
};
use crate::columns::{Formulas, Part};
use crate::fingerprints::Fingerprint;
use crate::model::*;
use crate::parallel::{Crew, Gather};
use bytes::Bytes;
use std::collections::BTreeMap;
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
    /// How many records a database says each source has.
    counts: Vec<usize>,
    unread_columns: Vec<UnreadNames>,
    /// What is wrong with the file for each source at a position.
    failures: BTreeMap<usize, Failure>,
}

impl From<Vec<Vec<Part>>> for Records {
    fn from(parts: Vec<Vec<Part>>) -> Self {
        Self {
            parts,
            ..Self::default()
        }
    }
}

impl Records {
    /// Those of a file that one source reads.
    fn of_one(parts: Vec<Vec<Part>>, failure: Option<Failure>) -> Self {
        Self {
            parts,
            failures: super::of_one(failure),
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
        if !self.progress.needs((file, 0)) {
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
                let records = self.refused(file, error);
                let done = Done {
                    parts: records.parts,
                    files: vec![ReadOf::unread(size)],
                    failures: records.failures,
                };
                return after(crew, Ok(done));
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
                    counts: records.counts,
                    unread_columns: records.unread_columns,
                    object_version,
                }],
                failures: records.failures,
            });
            after(crew, done);
        };
        let reader = self.in_utf8(text, size);
        let reader = reader.and_then(|text| Ok((text, self.new_reader()?)));
        let ((text, len), reader) = match reader {
            Ok(read) => read,
            Err(error) => return after(crew, Ok(self.refused(file, error))),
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
            Reader::Pdf => self.pdf(crew, &large),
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
        // A database is only read from a path, also where it is named like something else.
        if super::cloud_uri(source).is_none() || self.group.adapter == Adapter::Sqlite {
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
    fn refused(&self, file: usize, error: Box<Error>) -> Records {
        self.progress.wrong((file, 0));
        let sources = 0..self.group.sources.len();
        let failures = sources.map(|at| (at, Failure::of(error.clone())));
        Records {
            failures: failures.collect(),
            ..Records::default()
        }
    }

    /// The text of a file, whose first `len` bytes are its own, as its readers take it.
    fn in_utf8(&self, text: Bytes, len: usize) -> Checked<(Bytes, usize)> {
        let (_, binding) = self.group.sources[0];
        if let Layout::Json(unfit) = &self.group.layout {
            let mark = mark_length(&text[..len]);
            let (text, len) = (text.slice(mark..), len - mark);
            return match unfit {
                Some(unfit) => Err(boxed(self.rules().refuse(&text[..len], unfit))),
                None => Ok((text, len)),
            };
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
            Err(error) => return large.done(crew, Ok(self.refused(large.file, error))),
        };
        let unread_columns = reader.unread_columns();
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
                    let records = pieces::in_order(pieces).map(|(parts, failure)| {
                        let parts = parts.into_iter().map(|part| vec![part]);
                        Records {
                            unread_columns: vec![unread_columns],
                            ..Records::of_one(parts.collect(), failure)
                        }
                    });
                    large.done(crew, records.ok_or(GiveUp));
                },
            );
        });
    }

    /// Read the sheet of a workbook: expand it here, and read its rows on all threads. One that
    /// cannot be read this way is then read one record after another.
    fn sheet(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>, settings: &'a XlsxSettings) {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let (limits, file) = (&policy.limits, large.file);
        let (source, binding) = self.group.sources[0];
        // The length of a value is not compared with so low a limit there.
        let is_usual = limits.field_bytes >= SHORT
            && !source.projection.fields.is_empty()
            && Formats::from_binding(source, binding).is_ok();
        if !is_usual {
            return self.sheet_by_record(crew, &large, settings);
        }
        let done = Arc::clone(&large);
        let after = move |crew: &Crew<'a>, all: Vec<Read<OfWorkbook>>| {
            let all = all.into_iter().collect::<Read<Vec<_>>>();
            let file = done.text.slice(..done.len);
            match all.and_then(|all| whole_sheet(all, file, (limits, cancel))) {
                Ok(records) => done.done(crew, Ok(records)),
                Err(GiveUp) => self.sheet_by_record(crew, &done, settings),
            }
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
                referred: AtomicUsize::new(0),
                most_referred: limits.retained_bytes,
            };
            let source = (source, &self.group.formats[0]);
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
            let mut pieces = 0;
            let take = |piece: Piece, last: bool| {
                check_cancel(cancel).map_err(|_| GiveUp)?;
                let mut from = 0;
                if top.is_none() {
                    let found = reader.top(&piece)?;
                    from = found.next;
                    top = Some(found);
                }
                let mut reader = reader.copy();
                let place = (file, pieces);
                pieces += 1;
                add(Box::new(move || {
                    if !self.progress.needs(place) {
                        return Err(GiveUp);
                    }
                    let rows = reader.rows(&piece, from, last, file);
                    lock(&self.pieces).push(piece.emptied());
                    let (rows, part) = rows?;
                    self.progress.read(place, std::slice::from_ref(&part));
                    Ok(OfWorkbook::Rows(rows, vec![part]))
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
                unread_columns: unread_headers(
                    Adapter::Xlsx,
                    source.0,
                    top.as_ref()
                        .ok_or(GiveUp)?
                        .headers
                        .iter()
                        .map(String::as_str),
                    settings.leave_out.columns(),
                )
                .into_iter()
                .collect(),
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

    /// Read the sheet of a workbook on this thread, one record after another.
    fn sheet_by_record(&self, crew: &Crew<'a>, large: &Large<'a>, settings: &XlsxSettings) {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let file = large.file;
        self.progress.again(file, 0..usize::MAX);
        let alone = lock(self.by_record);
        // Calamine holds the whole sheet too, so the room kept for its text goes first.
        *lock(&self.pieces) = Vec::new();
        let read = sheet::by_record::by_record(
            self.group.sources[0],
            (settings, &self.group.formats[0]),
            &large.text[..large.len],
            (policy, cancel),
            self.group.most[0],
            (file, &self.progress),
        );
        drop(alone);
        let records = read.map(|(parts, workbook, failure)| {
            if failure.is_some() {
                self.progress.wrong((file, usize::MAX));
            }
            let parts = parts.into_iter().map(|part| vec![part]);
            Records {
                workbook: Some(workbook),
                ..Records::of_one(parts.collect(), failure)
            }
        });
        large.done(crew, records);
    }

    /// Read the records of a PDF on this thread, one page after another.
    #[cfg(feature = "pdf")]
    fn pdf(&self, crew: &Crew<'a>, large: &Large<'a>) {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let read = super::pdf::by_record(
            self.group.sources[0],
            &self.group.formats[0],
            large.text.slice(..large.len),
            (policy, cancel),
            self.group.most[0],
            (large.file, &self.progress),
        );
        let records = read.map(|(parts, failure)| {
            if failure.is_some() {
                self.progress.wrong((large.file, usize::MAX));
            }
            let parts = parts.into_iter().map(|part| vec![part]);
            Records::of_one(parts.collect(), failure)
        });
        large.done(crew, records);
    }

    #[cfg(not(feature = "pdf"))]
    fn pdf(&self, _: &Crew<'a>, _: &Large<'a>) {
        unreachable!("the binding is refused before its file is read")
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
                        large.done(
                            crew,
                            Ok(Records {
                                unread_columns: vec![file.unread_columns()],
                                ..parts.into()
                            }),
                        );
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
        let ((source, binding), text) = (self.group.sources[0], &large.text[..large.len]);
        let opened = arrays::guarded(|| {
            columnar::open(binding, text, Some(source), false, limits, reader.cancel)
                .map_err(|_| GiveUp)
        });
        let Ok((schema, batches)) = opened else {
            return self.by_record(crew, &large, reader);
        };
        let unread_columns = vec![reader.unread_columns(&schema)];
        let done = Arc::clone(&large);
        let gather = Gather::new(1, move |crew, parts: Vec<Read<Vec<Part>>>| {
            match parts.into_iter().collect::<Read<Vec<_>>>() {
                Ok(parts) => done.done(
                    crew,
                    Ok(Records {
                        unread_columns,
                        ..parts.into()
                    }),
                ),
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
            let mut rows = 0usize;
            for batch in batches {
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
            Ok(vec![reader.no_records()])
        };
        let first = arrays::guarded(decode);
        gather.put(crew, 0, first);
    }

    /// Read a Parquet or Arrow file on this thread, one record after another.
    fn by_record(&self, crew: &Crew<'a>, large: &Large<'a>, reader: ArrayReader<'a>) {
        let file = large.file;
        self.progress.again(file, 0..usize::MAX);
        let (_, binding) = self.group.sources[0];
        let opened = (binding, &large.text[..large.len]);
        let read = reader.by_record(opened, file, self.group.most[0], &self.progress);
        let records = read.map(|(parts, failure, unread_columns)| {
            if failure.is_some() {
                self.progress.wrong((file, usize::MAX));
            }
            let parts = parts.into_iter().map(|part| vec![part]);
            Records {
                unread_columns: vec![unread_columns],
                ..Records::of_one(parts.collect(), failure)
            }
        });
        large.done(crew, records);
    }

    /// Read the tables of a database: find the pages that have their records here, and read
    /// those on all threads. A table that is not read this way is then read through SQLite.
    fn tables(&'a self, crew: &Crew<'a>, large: Arc<Large<'a>>) {
        let image = large.text.slice(..large.len);
        let conn = match sqlite::open(&image, &self.reader.policy.limits) {
            Ok(conn) => conn,
            Err(error) => return large.done(crew, Ok(self.refused(large.file, boxed(error)))),
        };
        let unread_columns = self
            .group
            .sources
            .iter()
            .map(|(source, binding)| {
                let table = binding
                    .settings
                    .get("table")
                    .and_then(serde_json::Value::as_str);
                let names = table
                    .and_then(|table| sqlite::column_names(&conn, table).ok())
                    .unwrap_or_default();
                unread_headers(
                    Adapter::Sqlite,
                    source,
                    names.iter().map(String::as_str),
                    std::iter::empty(),
                )
                .into_iter()
                .collect()
            })
            .collect();
        let mut tasks: Vec<OfTable<'a>> = Vec::new();
        let mut is_read = vec![false; self.group.sources.len()];
        for at in 0..self.group.sources.len() {
            let Ok((reader, leaves)) = self.find_table(&image, &conn, at) else {
                continue;
            };
            // One thread counts while the others read.
            tasks.extend(reader.is_indexed.then_some(OfTable::Count(at)));
            let leaves = leaves.chunks((self.sizes.part / reader.page_size()).max(1));
            tasks.extend(leaves.enumerate().map(|(nth, leaves)| {
                let place = (large.file, piece_of_table(at) + nth);
                OfTable::Records(at, place, reader.copy(), leaves.to_vec())
            }));
            is_read[at] = true;
        }
        let read = Arc::clone(&large);
        crew.each(
            tasks,
            move |task| match task {
                OfTable::Records(at, place, reader, leaves) => {
                    (at, self.records_of_table(&read, place, reader, &leaves))
                }
                OfTable::Count(at) => (at, self.count(&read, at).map(OfTableRead::Count)),
            },
            move |crew, found: Vec<(usize, Read<OfTableRead>)>| {
                let mut tables: Vec<Vec<_>> = self.group.sources.iter().map(|_| vec![]).collect();
                found
                    .into_iter()
                    .for_each(|(at, found)| tables[at].push(found));
                let tables = tables.into_iter().zip(is_read).map(|(found, is_read)| {
                    let found = Some(found).filter(|_| is_read);
                    found.ok_or(GiveUp).and_then(whole_table)
                });
                let tables = tables.enumerate().collect();
                let read = Arc::clone(&large);
                let finish = move |(at, table): (usize, Read<Vec<Part>>)| match table {
                    Ok(parts) => {
                        let rows = parts.iter().map(Part::rows).sum();
                        (parts, None, Some(rows))
                    }
                    Err(GiveUp) => self.table_by_record(&read, at),
                };
                crew.each(tables, finish, move |crew, tables| {
                    large.done(
                        crew,
                        Ok(Records {
                            unread_columns,
                            ..self.of_tables(tables)
                        }),
                    );
                });
            },
        );
    }

    /// A reader of the table of source `at`, and the pages that have its records.
    fn find_table(
        &self,
        image: &Bytes,
        conn: &sqlite::ImageConnection,
        at: usize,
    ) -> Read<(TableReader<'a>, Vec<u32>)> {
        let (source, formats) = (self.group.sources[at], &self.group.formats[at]);
        // What is wrong with these is said after what is wrong with the table.
        Formats::from_binding(source.0, source.1).map_err(|_| GiveUp)?;
        let SourceReader { policy, cancel, .. } = *self.reader;
        TableReader::new(image, conn, source, formats, &policy.limits, cancel)
    }

    fn records_of_table(
        &self,
        large: &Large<'_>,
        place: Place,
        reader: TableReader<'a>,
        leaves: &[u32],
    ) -> Read<OfTableRead> {
        if !self.progress.needs(place) {
            return Err(GiveUp);
        }
        let part = reader.records(&large.text, leaves, large.file)?;
        self.progress.read(place, std::slice::from_ref(&part));
        Ok(OfTableRead::Records(part))
    }

    /// How many records SQLite counts in the table that source `at` reads.
    fn count(&self, large: &Large<'_>, at: usize) -> Read<usize> {
        let (source, binding) = self.group.sources[at];
        let conn = sqlite::open(&large.text.slice(..large.len), &self.reader.policy.limits)
            .map_err(|_| GiveUp)?;
        sqlite::count(&conn, source, binding, self.reader.cancel).map_err(|_| GiveUp)
    }

    /// Read the table of source `at` through SQLite.
    fn table_by_record(&self, large: &Large<'_>, at: usize) -> by_record::OfTable {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let first = piece_of_table(at);
        self.progress
            .again(large.file, first..piece_of_table(at + 1));
        let read = by_record::by_record(
            self.group.sources[at],
            &self.group.formats[at],
            &large.text.slice(..large.len),
            (&policy.limits, cancel),
            self.group.most[at],
            ((large.file, first), &self.progress),
        );
        // The tables of the sources before this one can be all that there is room for.
        read.unwrap_or_else(|GiveUp| (Vec::new(), Some(Failure::of(boxed(no_room()))), None))
    }

    /// What was read of the table of each source. Its parts come in the order of their
    /// records, and it has parts without any when another has more.
    fn of_tables(&self, tables: Vec<by_record::OfTable>) -> Records {
        let mut records = Records::default();
        let mut all = Vec::with_capacity(tables.len());
        for (at, (parts, failure, count)) in tables.into_iter().enumerate() {
            all.push(parts.into_iter());
            records.counts.push(count.unwrap_or_default());
            records
                .failures
                .extend(failure.map(|failure| (at, failure)));
        }
        let most = all.iter().map(ExactSizeIterator::len).max().unwrap_or(0);
        let next = |_| {
            let sources = all.iter_mut().zip(&self.group.sources);
            let next = sources.map(|(parts, (source, _))| {
                let empty = || Part::without_records(source.projection.fields.values());
                parts.next().unwrap_or_else(empty)
            });
            next.collect()
        };
        records.parts = (0..most.max(1)).map(next).collect();
        records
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
                self.document_done(crew, &large, parts, failure, reader.unread_columns());
            },
        );
    }

    /// Read a document on this thread.
    fn whole_document(&self, crew: &Crew<'a>, large: &Large<'a>, mut reader: JsonReader<'a>) {
        let failure = reader.document(&large.text, large.len, large.file);
        let parts = vec![reader.parts()];
        self.progress.read((large.file, 0), &parts[0]);
        self.document_done(crew, large, parts, failure, reader.unread_columns());
    }

    /// Go on with what was read of a document, and what is wrong with it.
    fn document_done(
        &self,
        crew: &Crew<'a>,
        large: &Large<'a>,
        parts: Vec<Vec<Part>>,
        failure: Option<Failure>,
        unread_columns: Vec<UnreadNames>,
    ) {
        if failure.is_some() {
            self.progress.wrong((large.file, usize::MAX));
        }
        large.done(
            crew,
            Ok(Records {
                unread_columns,
                ..Records::of_one(parts, failure)
            }),
        );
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
                let mut parts = std::mem::take(&mut walker.parts);
                if parts.is_empty() {
                    // No array has a record, and a table still needs all of its columns.
                    parts.push(walker.reader.parts());
                }
                let reached = std::mem::take(&mut walker.reached);
                let failure = walker.reader.verdict(&large.text[..large.len], reached);
                return self.document_done(
                    crew,
                    &large,
                    parts,
                    failure,
                    walker.reader.unread_columns(),
                );
            }
            Ok(Onward::Whole) => {
                self.progress.again(large.file, 0..usize::MAX);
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

/// The first piece of the table of the source at `at`, after all pieces of those before it.
fn piece_of_table(at: usize) -> usize {
    at << 32
}

/// Something to find out about the table of the source at a position.
enum OfTable<'a> {
    /// The records in some pages.
    Records(usize, Place, TableReader<'a>, Vec<u32>),
    /// How many there are.
    Count(usize),
}

enum OfTableRead {
    Records(Part),
    Count(usize),
}

/// The records of a table from what was `found` of it, in the order of its pages.
fn whole_table(found: Vec<Read<OfTableRead>>) -> Read<Vec<Part>> {
    let (mut parts, mut count) = (Vec::with_capacity(found.len()), None);
    for found in found {
        match found? {
            OfTableRead::Records(part) => parts.push(part),
            OfTableRead::Count(own) => count = Some(own),
        }
    }
    // The numbers of the records go up from one part to the next too.
    let places = || parts.iter().flat_map(|part: &Part| &part.files);
    let ends = places().filter_map(|places| places.numbered.ends(places.rows));
    let is_sorted = ends.is_sorted_by(|(_, last), (first, _)| (*last as i64) < *first as i64);
    let rows: usize = places().map(|places| places.rows).sum();
    match is_sorted && count.is_none_or(|count| count == rows) {
        true => Ok(parts),
        false => Err(GiveUp),
    }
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
        // Reading by record finds out whether a field reads one of them.
        if workbook.recalculates {
            return Err(GiveUp);
        }
        // It also counts the copies of a formula that many cells share.
        if extent.formula_copies() > limits.retained_bytes {
            return Err(GiveUp);
        }
        let sheet = workbook.sheet.clone();
        let read = Formulas::new(file.len(), move || formulas(file, &sheet));
        workbook.formulas = Some(Arc::new(read));
    }
    let checked = inspect_part("sheet.xml", &sheet, limits, cancel).map_err(|_| GiveUp)?;
    // Reading by record finds out whether a field reads a merged cell. Merged titles and
    // headings, down to the row of the headings, do not matter.
    let headings = top.row as usize + 1;
    let is_sheet = checked
        .is_some_and(|sheet| sheet.is_worksheet && sheet.cells == 0 && sheet.merged_to <= headings);
    match is_sheet && extent.fits(limits.worksheet_cells) {
        true => Ok(Records {
            parts,
            workbook: Some(workbook),
            ..Records::default()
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
