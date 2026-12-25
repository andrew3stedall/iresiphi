//! Read whole sources into columns, on all threads of a run.
//!
//! This is the fast way to read a large source, and never the only one. It reads what
//! large files mostly are: valid, within every limit, each record with an identity of its
//! own. For anything else it gives a source up without saying why. The source is then read
//! record by record, which finds what is wrong and says so. So a source that is read here
//! has exactly the records, and counts exactly toward the limits, as the other reader has
//! and counts them.
mod arrays;
mod cell_finder;
mod cells;
mod checks;
mod csv;
mod joining;
mod json;
mod large_files;
mod pages;
mod scan;
mod shared_texts;
mod sheet;
mod tables;
mod takes;
mod workbook;
mod xml_text;

use super::{
    bindings::{binding_identity, check_settings},
    budgets::file_sizes,
    cloud_auth::is_cloud_uri_str,
    collector::Keep,
    csv_settings::{CSV_SETTINGS, CsvDialect},
    files::{read_into, read_large},
    formats::{DATE_FORMAT, Formats, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    loading::{Load, SourceReader},
    materialize::is_remote,
    micros,
    ndjson::source_of_lines,
    snapshots::{document_keys, nested_owners},
    xlsx_settings::{XlsxSettings, xlsx_settings},
};
use crate::columns::{self, Formulas, Part, SheetColumn};
use crate::digest;
use crate::fingerprints::{Fingerprint, Hashing};
use crate::model::*;
use crate::parallel::{Crew, Gather};
use arrays::{ArrayReader, LONGEST_NUMBER};
use bytes::Bytes;
use csv::CsvReader;
use json::{JsonReader, Wanted};
use sheet::Piece;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Another reader has to read the source: this one has no case for something in it, or
/// something is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GiveUp;
type Read<T> = std::result::Result<T, GiveUp>;

/// A value of up to this many bytes is not compared with the limit on its length.
const SHORT: usize = 16;

/// How files are shared out over the threads.
#[derive(Clone, Copy)]
pub(super) struct Sizes {
    /// How much there is to read for each thread of a run. Starting one takes longer than
    /// reading less.
    pub(super) thread: u64,
    /// Files of up to this size are read by one thread each, and larger ones by several.
    pub(super) whole: u64,
    /// How much of whole files one thread reads at a time.
    pub(super) together: u64,
    /// How much of a larger file one thread reads at a time.
    pub(super) part: usize,
    /// How much of a large file teaches the threads that read the rest of it how its
    /// records are written.
    pub(super) sample: usize,
}

impl Sizes {
    /// Those for this run.
    pub(super) fn of_run() -> Self {
        if columns::splits_few() {
            // Small enough that the files of most tests are split over several threads.
            return Self {
                thread: 1,
                whole: 2 << 10,
                together: 4 << 10,
                part: 1 << 10,
                sample: 256,
            };
        }
        Self {
            thread: 64 << 10,
            whole: 4 << 20,
            together: 4 << 20,
            part: 1 << 20,
            sample: 64 << 10,
        }
    }
}

/// Sources that read the same files.
struct Group<'a> {
    adapter: Adapter,
    files: Vec<&'a SourceFile>,
    /// The size of each file.
    sizes: Vec<u64>,
    /// The source that the bytes of each file count for, when they count once for all.
    owners: Vec<Option<&'a str>>,
    sources: Vec<(&'a Source, &'a Binding)>,
    /// Each source as the reader of the document sees it.
    projected: Vec<Cow<'a, Source>>,
    formats: Vec<Formats>,
    identities: Vec<Arc<str>>,
    layout: Layout,
}

/// What the bindings of a group say about how its files are written.
enum Layout {
    Json,
    Csv(CsvDialect),
    Sheet(XlsxSettings),
    /// The file itself says it.
    Arrays,
    /// The file is a database, and says it too.
    Tables,
}

impl Layout {
    /// None when this reader has no case for it.
    fn new(source: &Source, binding: &Binding, limits: &Limits) -> Option<Self> {
        match binding.adapter {
            Adapter::Json | Adapter::Ndjson => Some(Self::Json),
            Adapter::Csv => {
                let dialect = CsvDialect::from_binding(binding).ok()?;
                // Zeros follow a text that is read here.
                let marks = [dialect.delimiter, dialect.quote];
                (!marks.contains(&0)).then_some(Self::Csv(dialect))
            }
            Adapter::Xlsx => {
                let settings = xlsx_settings(source, binding).ok()?;
                // The names of the columns have to be near the start of the sheet.
                (settings.header_row < 1000).then_some(Self::Sheet(settings))
            }
            Adapter::Parquet | Adapter::Arrow => {
                // The length of a number is not compared with the limit.
                (limits.field_bytes >= LONGEST_NUMBER).then_some(Self::Arrays)
            }
            Adapter::Sqlite => Some(Self::Tables),
            _ => None,
        }
    }
}

impl Group<'_> {
    fn is_sheet(&self) -> bool {
        matches!(self.layout, Layout::Sheet(_))
    }

    /// Whether each file is shared out by itself, however small it is.
    fn shares_every_file(&self) -> bool {
        match &self.layout {
            Layout::Sheet(_) | Layout::Arrays | Layout::Tables => true,
            // Its text needs room of its own.
            Layout::Csv(dialect) => dialect.converted,
            Layout::Json => false,
        }
    }

    /// Consecutive files each, so that what the jobs read comes in the order of the source.
    fn jobs(&self, sizes: Sizes) -> Vec<Job> {
        let mut jobs: Vec<Job> = Vec::new();
        for (at, &size) in self.sizes.iter().enumerate() {
            let shared = self.shares_every_file() || size > sizes.whole;
            match jobs.last_mut() {
                Some(job)
                    if !shared
                        && !job.shared
                        && job.files.len() < digest::LANES
                        && job.bytes + size <= sizes.together =>
                {
                    job.files.end += 1;
                    job.bytes += size;
                }
                _ => jobs.push(Job {
                    files: at..at + 1,
                    bytes: size,
                    shared,
                }),
            }
        }
        jobs
    }

    /// Whether the bytes of a file count once for all sources of the group.
    fn shares_bytes(&self) -> bool {
        self.owners.iter().any(Option::is_some)
    }

    /// Whether several sources read a file of the group as one document.
    fn shares_document(&self) -> bool {
        self.adapter.reads_json() && self.shares_bytes()
    }
}

/// The local sources of a run that may be read by column, by the files they read.
fn groups<'a>(reader: &SourceReader<'a>) -> Vec<Group<'a>> {
    let owners = nested_owners(reader.recipe, reader.bindings);
    let mut groups: Vec<Group<'a>> = Vec::new();
    for source in &reader.recipe.sources {
        let binding = &reader.bindings[&source.id];
        let Some((layout, projected, formats, identity)) = readable(reader, source, binding) else {
            continue;
        };
        let files: Vec<_> = binding.path.iter().collect();
        // Two sources can say that the same CSV file is written in two ways.
        let same = |group: &&mut Group<'_>| {
            let names = group.files.iter().map(|file| file.name());
            (binding.adapter.reads_json() || binding.adapter == Adapter::Sqlite)
                && group.adapter == binding.adapter
                && names.eq(files.iter().map(|file| file.name()))
        };
        let group = match groups.iter_mut().find(same) {
            Some(group) => group,
            None => {
                let sizes: Vec<_> = file_sizes(binding).collect();
                let most = reader.policy.limits.file_bytes as u64;
                if sizes.len() != files.len() || sizes.iter().any(|size| *size > most) {
                    continue;
                }
                let owners = document_keys(binding).map(|key| owners.get(&key));
                let owner = |of_document: Option<&&'a Source>| match binding.adapter {
                    // A database is read for the first of its sources.
                    Adapter::Sqlite => Some(source.id.as_str()),
                    _ => Some(of_document?.id.as_str()),
                };
                groups.push(Group {
                    adapter: binding.adapter,
                    owners: owners.map(owner).collect(),
                    files,
                    sizes,
                    sources: Vec::new(),
                    projected: Vec::new(),
                    formats: Vec::new(),
                    identities: Vec::new(),
                    layout,
                });
                groups.last_mut().expect("a group was just added")
            }
        };
        group.sources.push((source, binding));
        group.projected.push(projected);
        group.formats.push(formats);
        group.identities.push(identity);
    }
    // Sources that read a document as one, or a database, all see the same bytes of it, so
    // either all of them are read here or none is.
    let whole = |group: &Group<'_>| {
        let documents: Vec<_> = document_keys(group.sources[0].1).collect();
        let reads = |source: &&Source| {
            let mut own = document_keys(&reader.bindings[&source.id]);
            own.any(|document| documents.contains(&document))
        };
        let readers = reader.recipe.sources.iter().filter(reads).count();
        !group.shares_bytes() || readers == group.sources.len()
    };
    groups.retain(whole);
    groups
}

/// What reading `source` takes, when this reader has a case for how it is bound.
fn readable<'a>(
    reader: &SourceReader<'_>,
    source: &'a Source,
    binding: &Binding,
) -> Option<(Layout, Cow<'a, Source>, Formats, Arc<str>)> {
    let known = |setting: &&str| match binding.adapter {
        Adapter::Csv => CSV_SETTINGS.contains(setting),
        // Its other settings are looked at when the binding is read.
        Adapter::Xlsx => true,
        Adapter::Sqlite => ["table", TIMEZONE].contains(setting),
        _ => [DATE_FORMAT, TIMESTAMP_FORMAT, TIMEZONE, NUMBER_FORMAT].contains(setting),
    };
    let local = |file: &SourceFile| {
        let path = file.path().and_then(std::path::Path::to_str);
        file.document().is_some() || path.is_some_and(|path| !is_cloud_uri_str(path))
    };
    if !binding.settings.keys().all(|key| known(&key.as_str()))
        || !binding.path.iter().all(local)
        || reader.keep(source, binding) == Keep::Periods
        || reader.plan.pushed.contains_key(&source.id)
        || reader.plan.transfers.contains_key(&source.id)
        || source.projection.fields.is_empty()
    {
        return None;
    }
    check_settings(binding).ok()?;
    let layout = Layout::new(source, binding, &reader.policy.limits)?;
    let projected = match binding.adapter {
        Adapter::Ndjson => Cow::Owned(source_of_lines(source).ok()?),
        _ => Cow::Borrowed(source),
    };
    let formats = Formats::from_binding(source, binding).ok()?;
    let identity = binding_identity(binding).ok()?;
    Some((layout, projected, formats, identity.into()))
}

/// Read the sources of a run that can be read by column, on up to `threads` threads. Each
/// is read as though it were the only one. `hashing` goes on with the fingerprints of large
/// files after this is done.
pub(super) fn read(
    reader: &SourceReader<'_>,
    threads: usize,
    sizes: Sizes,
    hashing: &Hashing,
) -> BTreeMap<String, Load> {
    let bindings = reader
        .recipe
        .sources
        .iter()
        .map(|s| reader.bindings.get(&s.id));
    // A database elsewhere is read only once, and reading by column may take a second try.
    if !bindings
        .into_iter()
        .all(|binding| binding.is_some_and(|b| !is_remote(b)))
    {
        return BTreeMap::new();
    }
    let groups = groups(reader);
    let total: u64 = groups.iter().flat_map(|group| &group.sizes).sum();
    let limits = &reader.policy.limits;
    if groups.is_empty() || total > limits.input_bytes as u64 || limits.field_bytes < SHORT {
        return BTreeMap::new();
    }
    let worth = usize::try_from(total / sizes.thread).unwrap_or(usize::MAX);
    let threads = threads.min(worth.saturating_add(1));
    // Several files are hashed at once, so a large run reads many at a time. Every thread
    // still gets several turns, so that all are done at about the same time.
    let turns = total / (8 * threads.max(1) as u64);
    let sizes = Sizes {
        together: turns.clamp(sizes.together, 4 * sizes.together),
        ..sizes
    };
    // What a JSON reader looks for in the documents of each group. Nothing in other files.
    let wanted = groups.iter().map(|group| match &group.layout {
        Layout::Json => {
            let projected = group.projected.iter();
            projected.map(|source| Wanted::new(source)).collect()
        }
        _ => Some(Vec::new()),
    });
    let wanted: Vec<Option<Vec<Wanted<'_>>>> = wanted.collect();
    let jobs: Vec<Vec<Job>> = groups.iter().map(|group| group.jobs(sizes)).collect();
    let splits = threads > 1;
    // Threads that read several large files at a time have one each.
    let large = jobs.iter().flatten().filter(|job| job.shared).count();
    let readers = threads.div_ceil(large.max(1));
    let files = groups.iter().filter(|group| !group.shares_every_file());
    let files = files.flat_map(|group| group.jobs(sizes));
    let buffers = Buffers::new(files.filter(|job| !(job.shared && splits)));
    let expanded = AtomicUsize::new(0);
    let all = groups.iter().zip(&wanted).zip(&jobs);
    let readings = all.filter_map(|((group, wanted), jobs)| {
        Some(Reading {
            reader,
            group,
            wanted: wanted.as_ref()?,
            jobs,
            started: Instant::now(),
            sizes,
            splits,
            readers,
            hashing,
            buffers: &buffers,
            idle: Mutex::default(),
            pieces: Mutex::default(),
            held: AtomicUsize::new(0),
            expanded: &expanded,
        })
    });
    let mut readings: Vec<Reading<'_, '_>> = readings.collect();
    // What takes a thread longest comes first, and the small jobs at the end let all threads
    // finish at about the same time. One thread has to expand a workbook.
    readings.sort_by_key(|reading| {
        let largest = reading.jobs.iter().map(|job| job.bytes).max();
        (!reading.group.is_sheet(), Reverse(largest))
    });
    let done = Mutex::new(BTreeMap::new());
    crate::parallel::crew(threads, |crew| {
        for reading in &readings {
            reading.begin(crew, &done);
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    for group in groups.iter().filter(|group| group.shares_bytes()) {
        let ids = group.sources.iter().map(|(source, _)| &source.id);
        if !ids.clone().all(|id| done.contains_key(id)) {
            ids.for_each(|id| drop(done.remove(id)));
        }
    }
    done
}

type Loads = Mutex<BTreeMap<String, Load>>;

/// Consecutive files that one task reads, or one file that is shared out.
struct Job {
    files: std::ops::Range<usize>,
    /// Their size together.
    bytes: u64,
    shared: bool,
}

/// Room for the bytes of files. The threads of a run pass it on to each other, because new
/// memory costs more than the bytes that are read into it.
struct Buffers {
    held: Mutex<HeldBuffers>,
    /// The most that the files of a job take.
    size: usize,
}

struct HeldBuffers {
    free: Vec<Vec<u8>>,
    /// How many jobs still have to take one.
    jobs: usize,
}

impl Buffers {
    /// Room for each of `jobs`.
    fn new(jobs: impl Iterator<Item = Job>) -> Self {
        let sizes = jobs.map(|job| {
            let bytes = usize::try_from(job.bytes).unwrap_or(0);
            bytes + job.files.len() * scan::PADDING
        });
        let (jobs, size) = sizes.fold((0, 0), |(jobs, most), size| (jobs + 1, most.max(size)));
        let free = Vec::new();
        Self {
            held: Mutex::new(HeldBuffers { free, jobs }),
            size,
        }
    }

    fn take(&self) -> Vec<u8> {
        let mut held = lock(&self.held);
        held.jobs = held.jobs.saturating_sub(1);
        let own = held.free.pop();
        held.drop_unneeded();
        drop(held);
        own.unwrap_or_else(|| Vec::with_capacity(self.size))
    }

    fn give(&self, buffer: Vec<u8>) {
        let mut held = lock(&self.held);
        held.free.push(buffer);
        held.drop_unneeded();
    }
}

impl HeldBuffers {
    /// The columns that are made last go where the last files were.
    fn drop_unneeded(&mut self) {
        self.free.truncate(self.jobs);
    }
}

/// Reads the files of a group.
enum Reader<'a> {
    Json(JsonReader<'a>),
    Csv(CsvReader<'a>),
    /// One is made for each workbook, from what it says itself.
    Sheet(&'a XlsxSettings),
    Arrays(ArrayReader<'a>),
    /// One is made for each table, from what the database says itself.
    Tables,
}

impl Reader<'_> {
    /// Read a whole file: the first `len` bytes of `text`, which zeros follow.
    fn document(&mut self, text: &[u8], len: usize, file: usize) -> Read<()> {
        match self {
            Self::Json(reader) => reader.document(text, len, file),
            Self::Csv(reader) => reader.document(text, len, file),
            Self::Sheet(_) | Self::Arrays(_) | Self::Tables => {
                unreachable!("such files are shared out")
            }
        }
    }

    /// Take the records read so far, a part for each source, and go on with none.
    fn parts(&mut self) -> Vec<Part> {
        match self {
            Self::Json(reader) => reader.parts(),
            Self::Csv(reader) => reader.parts(),
            Self::Sheet(_) | Self::Arrays(_) | Self::Tables => {
                unreachable!("such files are shared out")
            }
        }
    }
}

/// One group while it is being read.
struct Reading<'a, 'r> {
    reader: &'a SourceReader<'r>,
    group: &'a Group<'r>,
    wanted: &'a [Wanted<'a>],
    jobs: &'a [Job],
    sizes: Sizes,
    started: Instant,
    /// Whether several threads read one large file.
    splits: bool,
    /// How many of them read its bytes.
    readers: usize,
    hashing: &'a Hashing,
    buffers: &'a Buffers,
    /// Readers that know how the files are written, for the next task that reads some.
    idle: Mutex<Vec<Reader<'a>>>,
    /// Buffers for pieces of a sheet that nothing uses.
    pieces: Mutex<Vec<Piece>>,
    /// The bytes that everything read so far takes.
    held: AtomicUsize,
    /// What all workbooks of the run expand to.
    expanded: &'a AtomicUsize,
}

/// What reading some files gave: a part for each source, and what was read of each file.
struct Done {
    parts: Vec<Vec<Part>>,
    files: Vec<ReadOf>,
}

struct ReadOf {
    size: usize,
    fingerprint: Fingerprint,
    access_us: u64,
    parse_us: u64,
    /// Only of a workbook.
    workbook: Option<Workbook>,
}

/// What a workbook says beside its values.
struct Workbook {
    /// What the cells that each field is read from have in common.
    columns: Vec<SheetColumn>,
    /// The bytes that its parts expand to.
    expanded: usize,
    /// Whether the results of its formulas may be old.
    recalculates: bool,
    /// Those of its sheet, if it has any.
    formulas: Option<Arc<Formulas>>,
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a, 'r> Reading<'a, 'r> {
    fn begin(&'a self, crew: &Crew<'a>, done: &'a Loads) {
        let gather = Gather::new(self.jobs.len(), move |crew, read: Vec<Read<Done>>| {
            if let Ok(read) = read.into_iter().collect::<Read<Vec<Done>>>() {
                self.join(crew, read, done);
            }
        });
        for (at, job) in self.jobs.iter().enumerate() {
            let gather = Arc::clone(&gather);
            let files = job.files.clone();
            crew.add(move |crew| {
                match self.group.shares_every_file() || job.shared && self.splits() {
                    true => self.large(crew, files.start, move |crew, read| {
                        gather.put(crew, at, read);
                    }),
                    false => gather.put(crew, at, self.files(job)),
                }
            });
        }
    }

    /// Whether several threads can read one file of this group.
    fn splits(&self) -> bool {
        self.splits && self.wanted.iter().all(Wanted::has_array)
    }

    fn new_reader(&self) -> Reader<'a> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let (group, limits) = (self.group, &policy.limits);
        let ((source, _), formats) = (group.sources[0], &group.formats[0]);
        match &group.layout {
            Layout::Json => {
                let lines = group.adapter == Adapter::Ndjson;
                let formats = &group.formats;
                Reader::Json(JsonReader::new(self.wanted, formats, limits, lines))
            }
            Layout::Csv(dialect) => {
                Reader::Csv(CsvReader::new(source, dialect, formats, limits, cancel))
            }
            Layout::Sheet(settings) => Reader::Sheet(settings),
            Layout::Arrays => Reader::Arrays(ArrayReader {
                source,
                formats,
                limits,
                cancel,
            }),
            Layout::Tables => Reader::Tables,
        }
    }

    /// Read a file into `text` from `start` on, and zeros after it. Gives its size.
    fn text(&self, file: usize, text: &mut Vec<u8>, start: usize) -> Read<usize> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        match self.group.files[file] {
            SourceFile::Path(path) => {
                let read = read_into(path, policy, scan::PADDING, cancel, (text, start));
                read.map_err(|_| GiveUp)
            }
            SourceFile::Document(document) => {
                super::check_cancel(cancel).map_err(|_| GiveUp)?;
                let bytes = document.bytes();
                let end = start + bytes.len();
                text.resize(text.len().max(end + scan::PADDING), 0);
                text[start..end].copy_from_slice(bytes);
                text[end..end + scan::PADDING].fill(0);
                Ok(bytes.len())
            }
        }
    }

    /// Read a large file, with zeros after it. Gives its size too.
    fn large_text(&self, file: usize) -> Read<(Bytes, usize)> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        if let SourceFile::Path(path) = self.group.files[file] {
            let read = read_large(path, policy, scan::PADDING, cancel, self.readers);
            let (text, len) = read.map_err(|_| GiveUp)?;
            return Ok((text.into(), len));
        }
        let mut text = Vec::new();
        let len = self.text(file, &mut text, 0)?;
        Ok((text.into(), len))
    }

    /// The fingerprint of a file that is not one of a path.
    fn known_fingerprint(&self, file: usize) -> Option<Fingerprint> {
        let document = self.group.files[file].document()?;
        Some(Fingerprint::known(document.fingerprint()))
    }

    /// Read some files on this thread.
    fn files(&self, job: &Job) -> Read<Done> {
        let files = job.files.clone();
        let accessed = Instant::now();
        let count = files.len();
        let mut text = self.buffers.take();
        // Where each file is in it.
        let mut places = Vec::with_capacity(count);
        let mut start = 0;
        for file in files.clone() {
            let end = start + self.text(file, &mut text, start)?;
            places.push(start..end);
            start = end + scan::PADDING;
        }
        let texts = places.iter().map(|place| &text[place.clone()]);
        let texts: Vec<&[u8]> = texts.collect();
        let fingerprints = self.fingerprints(files.clone(), &texts);
        let access_us = micros(accessed) / count as u64;
        let parsing = Instant::now();
        let idle = lock(&self.idle).pop();
        let mut reader = idle.unwrap_or_else(|| self.new_reader());
        for (file, place) in files.zip(&places) {
            let padded = &text[place.start..place.end + scan::PADDING];
            reader.document(padded, place.len(), file)?;
        }
        let parts = reader.parts();
        let parse_us = micros(parsing) / count as u64;
        lock(&self.idle).push(reader);
        self.buffers.give(text);
        let files = places.iter().zip(fingerprints);
        let files = files.map(|(place, fingerprint)| ReadOf {
            size: place.len(),
            fingerprint,
            access_us,
            parse_us,
            workbook: None,
        });
        Ok(Done {
            files: files.collect(),
            parts: vec![self.hold(parts)?],
        })
    }

    fn fingerprints(&self, files: std::ops::Range<usize>, texts: &[&[u8]]) -> Vec<Fingerprint> {
        let known = files.map(|file| self.known_fingerprint(file));
        if let Some(known) = known.collect::<Option<Vec<_>>>() {
            return known;
        }
        let digests = digest::sha256_each(texts);
        let digests = digests.iter().map(|digest| crate::validation::hex(digest));
        digests.map(Fingerprint::known).collect()
    }

    /// Count what a task read toward the most that a run may hold.
    fn hold(&self, parts: Vec<Part>) -> Read<Vec<Part>> {
        self.hold_bytes(parts.iter().map(Part::held_bytes).sum())?;
        Ok(parts)
    }

    fn hold_bytes(&self, bytes: usize) -> Read<()> {
        self.held.fetch_add(bytes, Ordering::Relaxed);
        self.has_room()
    }

    /// Give up when what was read so far takes more than a run may hold. A task that asks
    /// before it reads then adds nothing to that.
    fn has_room(&self) -> Read<()> {
        match self.held.load(Ordering::Relaxed) <= self.reader.policy.limits.retained_bytes {
            true => Ok(()),
            false => Err(GiveUp),
        }
    }
}

#[cfg(test)]
mod tests;
