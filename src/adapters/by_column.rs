//! Read whole sources into columns, on all threads of a run.
//!
//! All files are read here, and what is wrong with one is found and said here. What large files
//! mostly are, which is valid and written in a usual way, is read many records at a time. When
//! there is anything else in a part of a file, the same records are read one after another into
//! the same columns, which tells what is wrong with which. So it never matters to what comes
//! out how a file was read.
mod arrays;
mod cell_finder;
mod cells;
mod checks;
mod csv;
mod failed_rows;
mod joining;
mod json;
mod large_files;
mod one_by_one;
mod pages;
#[cfg(feature = "pdf")]
mod pdf;
mod pieces;
mod scan;
mod shared_texts;
mod sheet;
mod tables;
mod takes;
mod workbook;
mod xml_text;

#[cfg(feature = "pdf")]
pub(super) use pdf::{DocumentsSeen, RowSeen, look as look_at_pdf};

use super::{
    bindings::{binding_identity, check_settings},
    budgets::{FileUse, file_sizes, limit, no_room},
    csv_settings::CsvDialect,
    encodings::encoding_of,
    files::{cloud_uri, read_into, read_large},
    formats::Formats,
    json::mark_length,
    loading::{Outcome, SourceReader},
    micros,
    ndjson::source_of_lines,
    schemas::UnreadNames,
    snapshots::{document_keys, nested_owners, pdf_keys},
    sqlite, tag_source,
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
use json::{JsonReader, Rules, Task, Wanted};
use pieces::{Failure, Progress};
use sheet::Piece;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use takes::boxed;

/// This way of reading has no case for something in a file, or something is wrong with it, so
/// another way has to read it. Where there is no other, nothing in the file can count anymore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GiveUp;
type Read<T> = std::result::Result<T, GiveUp>;

/// What a reader says itself when something is wrong.
type Checked<T> = std::result::Result<T, Box<Error>>;

impl From<Box<Error>> for GiveUp {
    #[cold]
    fn from(_: Box<Error>) -> Self {
        Self
    }
}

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
    /// So small that a few records are split over several threads.
    #[cfg(test)]
    pub(super) const SMALL: Self = Self {
        thread: 1,
        whole: 600,
        together: 600,
        part: 90,
        sample: 60,
    };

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
    /// Whether another source checks a document, so that the only one here checks no more of
    /// it than it reads.
    skips: Vec<bool>,
    /// The most records that each source may have.
    most: Vec<usize>,
    /// Each source as the reader of the document sees it.
    projected: Vec<Cow<'a, Source>>,
    formats: Vec<Formats>,
    identities: Vec<Arc<str>>,
    layout: Layout,
}

/// What the bindings of a group say about how its files are written.
enum Layout {
    /// What is wrong with the binding is said once the first file is read.
    Json(Option<Box<Unfit>>),
    /// What is wrong with the binding is said of the first file that is read as it says.
    Csv(Result<CsvDialect>, Box<Result<Formats>>),
    /// What is wrong with the binding is said once the first file is read.
    Sheet(Result<XlsxSettings>),
    /// The file itself says it.
    Arrays,
    /// The file is a database, and says it too.
    Tables,
    /// The text on its pages has the same columns in every file.
    Pdf,
}

/// Why a source cannot read JSON as it is bound.
enum Unfit {
    /// It reads something that such files do not have.
    Projection(Error),
    /// The binding does not say how values are written.
    Formats(Error),
}

impl Layout {
    /// None for a table of a database server.
    fn new(source: &Source, binding: &Binding) -> Option<Self> {
        match binding.adapter {
            Adapter::Json | Adapter::Ndjson => Some(Self::Json(None)),
            Adapter::Csv => {
                let formats = Formats::from_binding(source, binding);
                Some(Self::Csv(
                    CsvDialect::from_binding(binding),
                    Box::new(formats),
                ))
            }
            Adapter::Xlsx => Some(Self::Sheet(xlsx_settings(source, binding))),
            Adapter::Parquet | Adapter::Arrow => Some(Self::Arrays),
            Adapter::Sqlite => Some(Self::Tables),
            Adapter::Pdf => Some(Self::Pdf),
            Adapter::Postgres | Adapter::Snowflake => None,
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
            Layout::Sheet(_) | Layout::Arrays | Layout::Tables | Layout::Pdf => true,
            // Its text needs room of its own. With a wrong binding, that is what is found
            // first.
            Layout::Csv(dialect, _) => !dialect.as_ref().is_ok_and(|own| !own.converted),
            Layout::Json(unfit) => unfit.is_some(),
        }
    }

    /// Consecutive files each, so that what the jobs read comes in the order of the source.
    fn jobs(&self, sizes: Sizes) -> Vec<Job> {
        let mut jobs: Vec<Job> = Vec::new();
        for (at, &size) in self.sizes.iter().enumerate() {
            let remote = cloud_uri(self.files[at]).is_some();
            let shared = remote || self.shares_every_file() || size > sizes.whole;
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

    /// Whether the bytes of the PDF at a position count for this group, and not for the one of
    /// an earlier source. Those of other files are looked at once a source is counted.
    fn counts_bytes(&self, file: usize) -> bool {
        let is_own = |owner| owner == self.sources[0].0.id;
        !self.is_pdf() || self.owners[file].is_none_or(is_own)
    }

    fn is_pdf(&self) -> bool {
        matches!(self.layout, Layout::Pdf)
    }

    /// Whether several sources read a file of the group as one document.
    fn shares_document(&self) -> bool {
        self.adapter.reads_json() && self.shares_bytes()
    }

    /// Whether what is wrong can only be said once each source is read by itself.
    fn is_joint(&self) -> bool {
        self.adapter.reads_json() && self.sources.len() > 1
    }

    /// The same files for each source by itself, except for those in `done`.
    fn apart(self, done: &BTreeMap<String, Outcome>) -> Vec<Self> {
        let parts = self.projected.into_iter().zip(self.formats);
        let parts = parts.zip(self.identities).zip(self.most);
        let sources = self.sources.into_iter().zip(parts);
        let sources = sources.filter(|((source, _), _)| !done.contains_key(&source.id));
        let alone = sources.map(|(source, (((projected, formats), identity), most))| {
            let is_other = |owner: &Option<&str>| owner.is_some_and(|owner| owner != source.0.id);
            Self {
                adapter: self.adapter,
                files: self.files.clone(),
                sizes: self.sizes.clone(),
                owners: self.owners.clone(),
                skips: self.owners.iter().map(is_other).collect(),
                sources: vec![source],
                most: vec![most],
                projected: vec![projected],
                formats: vec![formats],
                identities: vec![identity],
                layout: Layout::Json(None),
            }
        });
        alone.collect()
    }
}

/// The sources of a run that read files, by the files they read. Adds those that cannot be read
/// at all to `done`.
fn groups<'a>(reader: &SourceReader<'a>, done: &mut BTreeMap<String, Outcome>) -> Vec<Group<'a>> {
    let owners = nested_owners(reader.recipe, reader.bindings);
    // Each PDF is read once, and counts for the first source that reads it.
    let mut pdf_owners = BTreeMap::new();
    let mut groups: Vec<Group<'a>> = Vec::new();
    for source in &reader.recipe.sources {
        let binding = &reader.bindings[&source.id];
        let Some(mut layout) = Layout::new(source, binding) else {
            continue;
        };
        let identity = match check_settings(binding).and_then(|()| binding_identity(binding)) {
            Ok(identity) => identity.into(),
            Err(error) => {
                let error = tag_source(error, &source.id);
                done.insert(source.id.clone(), Outcome::failed(error));
                continue;
            }
        };
        let (projected, formats) = written(source, binding, &mut layout);
        let files: Vec<_> = binding.path.iter().collect();
        // Two sources can say that the same CSV file is written in two ways.
        let same = |group: &&mut Group<'_>| {
            let names = group.files.iter().map(|file| file.name());
            // What is wrong with a binding is only wrong for one of them.
            let fits = |layout: &Layout| matches!(layout, Layout::Json(None) | Layout::Tables);
            fits(&layout)
                && fits(&group.layout)
                && group.adapter == binding.adapter
                && names.eq(files.iter().map(|file| file.name()))
        };
        let group = match groups.iter_mut().find(same) {
            Some(group) => group,
            None => {
                // One that cannot be looked at cannot be opened either.
                let sizes = file_sizes(binding).map(Option::unwrap_or_default);
                let sizes: Vec<_> = sizes.collect();
                let owners = document_keys(binding).map(|key| owners.get(&key));
                let owner = |of_document: Option<&&'a Source>| match binding.adapter {
                    // A database is read for the first of its sources.
                    Adapter::Sqlite => Some(source.id.as_str()),
                    _ => Some(of_document?.id.as_str()),
                };
                let owners: Vec<_> = match binding.adapter {
                    Adapter::Pdf => {
                        let keys = pdf_keys(binding).into_iter();
                        let own = || source.id.as_str();
                        keys.map(|key| Some(*pdf_owners.entry(key).or_insert_with(own)))
                            .collect()
                    }
                    _ => owners.map(owner).collect(),
                };
                groups.push(Group {
                    adapter: binding.adapter,
                    skips: vec![false; owners.len()],
                    owners,
                    files,
                    sizes,
                    sources: Vec::new(),
                    most: Vec::new(),
                    projected: Vec::new(),
                    formats: Vec::new(),
                    identities: Vec::new(),
                    layout,
                });
                groups.last_mut().expect("a group was just added")
            }
        };
        group.sources.push((source, binding));
        group.most.push(reader.row_limit(source));
        group.projected.push(projected);
        group.formats.push(formats);
        group.identities.push(identity);
    }
    for group in &mut groups {
        if let [(source, _)] = group.sources[..]
            && group.adapter.reads_json()
        {
            let owners = group.owners.iter();
            let skips = owners.map(|owner| owner.is_some_and(|owner| owner != source.id));
            group.skips = skips.collect();
        }
    }
    groups
}

/// A source as the reader of its files sees it, and how its values are written. Notes in
/// `layout` why JSON cannot be read as it is bound.
fn written<'a>(
    source: &'a Source,
    binding: &Binding,
    layout: &mut Layout,
) -> (Cow<'a, Source>, Formats) {
    let formats = match layout {
        Layout::Json(unfit) => match fit(source, binding) {
            Ok(read) => return read,
            Err(error) => {
                *unfit = Some(Box::new(error));
                Formats::default()
            }
        },
        // It has formats of its own.
        Layout::Csv(..) => Formats::default(),
        // What is wrong with them is said once the first file is open.
        Layout::Arrays | Layout::Tables | Layout::Sheet(_) | Layout::Pdf => {
            Formats::from_binding(source, binding).unwrap_or_default()
        }
    };
    (Cow::Borrowed(source), formats)
}

/// A source as the reader of JSON sees it, and how its values are written.
fn fit<'a>(
    source: &'a Source,
    binding: &Binding,
) -> std::result::Result<(Cow<'a, Source>, Formats), Unfit> {
    let projected = match binding.adapter {
        Adapter::Ndjson => Cow::Owned(source_of_lines(source).map_err(Unfit::Projection)?),
        _ => Cow::Borrowed(source),
    };
    let checked = projected.projection.check_json_projection();
    checked.map_err(Unfit::Projection)?;
    let formats = Formats::from_binding(&projected, binding).map_err(Unfit::Formats)?;
    Ok((projected, formats))
}

/// Read the sources of a run that read files, on up to `threads` threads. Each is read as though
/// it were the only one. `hashing` goes on with the fingerprints of large
/// files after this is done.
pub(super) fn read(
    reader: &SourceReader<'_>,
    threads: usize,
    sizes: Sizes,
    hashing: &Hashing,
) -> BTreeMap<String, Outcome> {
    // The caller says which one is missing.
    let sources = &reader.recipe.sources;
    if !sources.iter().all(|s| reader.bindings.contains_key(&s.id)) {
        return BTreeMap::new();
    }
    let mut done = BTreeMap::new();
    let mut together = groups(reader, &mut done);
    // What is wrong with a document that several sources read is not the same for each.
    while !together.is_empty() {
        done = read_groups(reader, threads, sizes, hashing, &together, done);
        let joint = together.into_iter().filter(Group::is_joint);
        together = joint.flat_map(|group| group.apart(&done)).collect();
    }
    done
}

/// Read `groups` of sources, and add what they come to to `done`.
fn read_groups(
    reader: &SourceReader<'_>,
    threads: usize,
    sizes: Sizes,
    hashing: &Hashing,
    groups: &[Group<'_>],
    done: BTreeMap<String, Outcome>,
) -> BTreeMap<String, Outcome> {
    let limits = &reader.policy.limits;
    let total: u64 = groups.iter().flat_map(|group| &group.sizes).sum();
    let worth = usize::try_from(total / sizes.thread).unwrap_or(usize::MAX);
    let remote = groups
        .iter()
        .any(|group| group.files.iter().any(|file| cloud_uri(file).is_some()));
    // A few bytes can draw many pages.
    let has_pdf = groups.iter().any(Group::is_pdf);
    let threads = if remote || has_pdf {
        threads
    } else {
        threads.min(worth.saturating_add(1))
    };
    // Several files are hashed at once, so a large run reads many at a time. Every thread
    // still gets several turns, so that all are done at about the same time.
    let turns = total / (8 * threads.max(1) as u64);
    let sizes = Sizes {
        together: turns.clamp(sizes.together, 4 * sizes.together),
        ..sizes
    };
    // What a JSON reader looks for in the documents of each group. Nothing in other files.
    let wanted = groups.iter().map(|group| match &group.layout {
        Layout::Json(None) => {
            let projected = group.projected.iter();
            projected.map(|source| Wanted::new(source)).collect()
        }
        _ => Vec::new(),
    });
    let wanted: Vec<Vec<Wanted<'_>>> = wanted.collect();
    let jobs: Vec<Vec<Job>> = groups.iter().map(|group| group.jobs(sizes)).collect();
    let splits = threads > 1;
    // Threads that read several large files at a time have one each.
    let large = jobs.iter().flatten().filter(|job| job.shared).count();
    let readers = threads.div_ceil(large.max(1));
    let (expanded, by_record) = (AtomicUsize::new(0), Mutex::default());
    let mut before = 0;
    let all = groups.iter().zip(&wanted).zip(&jobs);
    let readings = all.map(|((group, wanted), jobs)| {
        let sizes_of_files = group.sizes.iter().enumerate();
        let sizes_of_files = sizes_of_files.map(|(file, size)| match group.counts_bytes(file) {
            true => *size as usize,
            false => 0,
        });
        let sizes_of_files: Vec<_> = sizes_of_files.collect();
        let own = sizes_of_files.iter().sum::<usize>();
        let progress = Progress::new(sizes_of_files, before, limits);
        // Where the bytes count for one of several sources, others can be counted first.
        if group.is_pdf() || !group.shares_bytes() {
            before = before.saturating_add(own);
        }
        Reading {
            reader,
            group,
            wanted,
            jobs,
            started: Instant::now(),
            sizes,
            splits,
            readers,
            hashing,
            idle: Mutex::default(),
            pieces: Mutex::default(),
            held: AtomicUsize::new(0),
            expanded: &expanded,
            by_record: &by_record,
            progress,
        }
    });
    let mut readings: Vec<Reading<'_, '_>> = readings.collect();
    // What takes a thread longest comes first, and the small jobs at the end let all threads
    // finish at about the same time. One thread has to expand a workbook.
    readings.sort_by_key(|reading| {
        let largest = reading.jobs.iter().map(|job| job.bytes).max();
        // Those of PDF files stay in the order of the recipe.
        let largest = largest.filter(|_| !reading.group.is_pdf());
        (!reading.group.is_sheet(), Reverse(largest))
    });
    let done = Mutex::new(done);
    crate::parallel::crew(threads, |crew| {
        // Their pages take the longest for their size.
        #[cfg(feature = "pdf")]
        pdf::begin(crew, readings.iter().filter(|r| r.group.is_pdf()), &done);
        for reading in readings.iter().filter(|r| !r.group.is_pdf()) {
            reading.begin(crew, &done);
        }
    });
    done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

type Outcomes = Mutex<BTreeMap<String, Outcome>>;

/// Consecutive files that one task reads, or one file that is shared out.
struct Job {
    files: std::ops::Range<usize>,
    /// Their size together.
    bytes: u64,
    shared: bool,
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
    /// Read a whole file: the first `len` bytes of `text`, which zeros follow. Gives what is
    /// wrong with it.
    fn document(&mut self, text: &[u8], len: usize, file: usize) -> Read<Option<Failure>> {
        match self {
            Self::Json(reader) => Ok(reader.document(text, len, file)),
            Self::Csv(reader) => Ok(Failure::of_whole(reader.document(text, len, file))),
            Self::Sheet(_) | Self::Arrays(_) | Self::Tables => {
                unreachable!("such files are shared out")
            }
        }
    }

    /// Take the records read so far, a part for each source, and go on with none.
    fn parts(&mut self) -> Vec<Part> {
        match self {
            Self::Json(reader) => reader.parts(),
            Self::Csv(reader) => vec![reader.part()],
            Self::Sheet(_) | Self::Arrays(_) | Self::Tables => {
                unreachable!("such files are shared out")
            }
        }
    }

    fn unread_columns(&mut self) -> Vec<UnreadNames> {
        match self {
            Self::Csv(reader) => vec![reader.unread_columns()],
            Self::Json(reader) => reader.unread_columns(),
            _ => unreachable!("these files have their own reader"),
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
    /// Readers that know how the files are written, for the next task that reads some.
    idle: Mutex<Vec<Reader<'a>>>,
    /// Buffers for pieces of a sheet that nothing uses.
    pieces: Mutex<Vec<Piece>>,
    /// The bytes that everything read so far takes.
    held: AtomicUsize,
    /// What all workbooks of the run expand to.
    expanded: &'a AtomicUsize,
    /// Held while a workbook is read one record after another. That takes memory for all cells
    /// of its sheet, so the run does it with one at a time.
    by_record: &'a Mutex<()>,
    /// Which pieces still count.
    progress: Progress,
}

/// What reading some files gave: a part for each source, and what was read of each file.
struct Done {
    parts: Vec<Vec<Part>>,
    files: Vec<ReadOf>,
    /// What is wrong with the last of the files for each source at a position.
    failures: BTreeMap<usize, Failure>,
}

/// What is wrong with a file that one source reads, or that all read as one.
fn of_one(failure: Option<Failure>) -> BTreeMap<usize, Failure> {
    failure.map(|failure| (0, failure)).into_iter().collect()
}

struct ReadOf {
    /// How many bytes were read.
    size: usize,
    fingerprint: Fingerprint,
    access_us: u64,
    parse_us: u64,
    /// Only of a workbook.
    workbook: Option<Workbook>,
    /// How many records a database says each source has. Empty for other files.
    counts: Vec<usize>,
    unread_columns: Vec<UnreadNames>,
    /// Only of a PDF whose tables are read.
    tables: Option<super::TablesRead>,
    /// Only of a PDF whose labels are read.
    labels: Option<super::LabelsRead>,
    object_version: Option<serde_json::Value>,
}

impl ReadOf {
    /// What is known of a file that could not be read, of which so much counts as input.
    fn unread(size: usize) -> Self {
        Self {
            size,
            fingerprint: Fingerprint::known(""),
            access_us: 0,
            parse_us: 0,
            workbook: None,
            counts: Vec::new(),
            unread_columns: Vec::new(),
            tables: None,
            labels: None,
            object_version: None,
        }
    }
}

/// What a workbook says beside its values.
#[derive(Default)]
struct Workbook {
    /// The sheet that was read, which can have another name in each file.
    sheet: String,
    /// What the cells that each field is read from have in common.
    columns: Vec<SheetColumn>,
    /// The bytes that its parts expand to.
    expanded: usize,
    /// Whether the results of its formulas may be old.
    recalculates: bool,
    /// Those of its sheet, if it has any.
    formulas: Option<Arc<Formulas>>,
    unread_columns: UnreadNames,
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a, 'r> Reading<'a, 'r> {
    /// Takes what each job reads, and puts it together.
    fn gather(&'a self, done: &'a Outcomes) -> Arc<Gather<'a, Read<Done>>> {
        Gather::new(self.jobs.len(), move |crew, read: Vec<Read<Done>>| {
            let mut all = Vec::with_capacity(read.len());
            for one in read {
                let is_wrong = one.as_ref().is_ok_and(|one| !one.failures.is_empty());
                if self.group.is_joint() && (one.is_err() || is_wrong) {
                    // Each of the sources is read by itself then.
                    return;
                }
                let Ok(one) = one else {
                    return self.no_room(done);
                };
                all.push(one);
                if all.last().is_some_and(|one| !one.failures.is_empty()) {
                    break;
                }
            }
            self.join(crew, all, done);
        })
    }

    fn begin(&'a self, crew: &Crew<'a>, done: &'a Outcomes) {
        let gather = self.gather(done);
        for (at, job) in self.jobs.iter().enumerate() {
            let gather = Arc::clone(&gather);
            let files = job.files.clone();
            crew.add(move |crew| {
                let remote = cloud_uri(self.group.files[files.start]).is_some();
                match remote || self.group.shares_every_file() || job.shared && self.splits() {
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
        // Values are only compared with so low a limit when a document is read whole.
        let is_low = self.reader.policy.limits.field_bytes < SHORT;
        self.splits && !is_low && self.wanted.iter().all(Wanted::has_array)
    }

    fn new_reader(&self) -> Checked<Reader<'a>> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        let (group, limits) = (self.group, &policy.limits);
        let ((source, binding), formats) = (group.sources[0], &group.formats[0]);
        Ok(match &group.layout {
            Layout::Json(_) => Reader::Json(JsonReader::new(Task {
                wanted: self.wanted,
                formats: &group.formats,
                most: &group.most,
                skips: &group.skips,
                rules: self.rules(),
            })),
            Layout::Csv(dialect, formats) => {
                let dialect = dialect.as_ref().map_err(|error| boxed(error.clone()))?;
                Reader::Csv(CsvReader::new(source, dialect, formats, policy, cancel))
            }
            Layout::Sheet(settings) => {
                let settings = settings.as_ref();
                Reader::Sheet(settings.map_err(|error| boxed(error.clone()))?)
            }
            Layout::Arrays => Reader::Arrays(ArrayReader {
                source,
                formats,
                limits,
                cancel,
                // The length of a number is not compared with the limit there.
                takes_arrays: limits.field_bytes >= LONGEST_NUMBER
                    && Formats::from_binding(source, binding).is_ok(),
            }),
            Layout::Tables => Reader::Tables,
            Layout::Pdf => unreachable!("each of these files is read once for all sources"),
        })
    }

    /// How the JSON documents of the group are checked.
    fn rules(&self) -> Rules<'a> {
        Rules {
            limits: &self.reader.policy.limits,
            cancel: self.reader.cancel,
            by_line: self.group.adapter == Adapter::Ndjson,
        }
    }

    /// Read a file into `text` from `start` on, and zeros after it. Gives its size.
    fn text(&self, file: usize, text: &mut Vec<u8>, start: usize) -> Checked<usize> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        match self.group.files[file] {
            SourceFile::Path(path) => {
                let read = read_into(path, policy, scan::PADDING, cancel, (text, start));
                read.map_err(boxed)
            }
            SourceFile::Document(document) => {
                super::check_cancel(cancel).map_err(boxed)?;
                let bytes = document.bytes();
                let size = bytes.len();
                limit(size <= policy.limits.file_bytes, "encoded file bytes").map_err(boxed)?;
                let end = start + bytes.len();
                text.resize(text.len().max(end + scan::PADDING), 0);
                text[start..end].copy_from_slice(bytes);
                text[end..end + scan::PADDING].fill(0);
                Ok(bytes.len())
            }
        }
    }

    /// Read a large file, with zeros after it. Gives its size too.
    fn large_text(&self, file: usize) -> Checked<(Bytes, usize)> {
        let SourceReader { policy, cancel, .. } = *self.reader;
        if let SourceFile::Path(path) = self.group.files[file] {
            let read = || read_large(path, policy, scan::PADDING, cancel, self.readers);
            let read = match self.group.adapter {
                Adapter::Sqlite => sqlite::read_settled(path, &policy.allowed_read_roots, read),
                _ => read(),
            };
            let (text, len) = read.map_err(boxed)?;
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

    /// Read some files on this thread, up to the first with something wrong in it.
    fn files(&self, job: &Job) -> Read<Done> {
        let place = (job.files.start, 0);
        if !self.progress.needs(place) {
            return Err(GiveUp);
        }
        let accessed = Instant::now();
        let mut text = Vec::new();
        // Where each file is in it.
        let mut places = Vec::with_capacity(job.files.len());
        let mut start = 0;
        let mut failure = None;
        for file in job.files.clone() {
            match self.text(file, &mut text, start) {
                Ok(len) => places.push(start..start + len),
                Err(error) => {
                    failure = Some(Failure::of(error));
                    break;
                }
            }
            start = places.last().map_or(0, |place| place.end) + scan::PADDING;
        }
        let texts = places.iter().map(|place| &text[place.clone()]);
        let texts: Vec<&[u8]> = texts.collect();
        let opened = job.files.start..job.files.start + places.len();
        let fingerprints = self.fingerprints(opened.clone(), &texts);
        let count = job.files.len() as u64;
        let access_us = micros(accessed) / count;
        let parsing = Instant::now();
        let idle = lock(&self.idle).pop();
        let mut reader = match idle {
            Some(reader) => reader,
            None => self.new_reader()?,
        };
        let unopened = failure.is_some();
        let mut unread_columns = Vec::with_capacity(places.len());
        let mut read = 0;
        for (file, place) in opened.zip(&places) {
            let mark = match self.group.layout {
                Layout::Json(_) => mark_length(texts[read]),
                _ => 0,
            };
            let padded = &text[place.start + mark..place.end + scan::PADDING];
            read += 1;
            let found = match self.check_mark(texts[read - 1]) {
                Ok(()) => reader.document(padded, place.len() - mark, file)?,
                Err(error) => Some(Failure::of(error)),
            };
            unread_columns.push(reader.unread_columns());
            if found.is_some() {
                failure = found;
                break;
            }
        }
        let parts = reader.parts();
        let parse_us = micros(parsing) / count;
        let files = places.iter().zip(fingerprints).take(read);
        let files = files
            .zip(unread_columns)
            .map(|((place, fingerprint), unread_columns)| ReadOf {
                size: place.len(),
                fingerprint,
                access_us,
                parse_us,
                workbook: None,
                counts: Vec::new(),
                tables: None,
                labels: None,
                unread_columns,
                object_version: None,
            });
        let mut files: Vec<_> = files.collect();
        if unopened && read == places.len() {
            files.push(ReadOf::unread(0));
        }
        self.progress.read(place, &parts);
        match failure {
            Some(_) => self.progress.wrong(place),
            None => lock(&self.idle).push(reader),
        }
        Ok(Done {
            files,
            parts: vec![parts],
            failures: of_one(failure),
        })
    }

    /// Fail when the mark at the start of a text file says another encoding than its binding.
    fn check_mark(&self, text: &[u8]) -> Checked<()> {
        match self.group.adapter {
            Adapter::Csv => encoding_of(self.group.sources[0].1, text)
                .map_err(boxed)
                .map(drop),
            _ => Ok(()),
        }
    }

    /// Say that a source cannot be read whole, because the files before some of it are beyond
    /// a limit already.
    fn no_room(&self, done: &Outcomes) {
        for (source, _) in &self.group.sources {
            lock(done).insert(source.id.clone(), self.without_room(source));
        }
    }

    /// What a source comes to that takes more than a limit leaves room for.
    fn without_room(&self, source: &Source) -> Outcome {
        let sizes = self.progress.sizes();
        Outcome {
            files: sizes.iter().map(|size| FileUse::of_input(*size)).collect(),
            held: usize::MAX,
            load: Err(tag_source(no_room(), &source.id)),
            panic: None,
        }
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
