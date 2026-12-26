//! Read whole sources into columns, on all threads of a run.
//!
//! CSV, JSON, NDJSON, Parquet and Arrow files are only read here, and what is wrong with one
//! is found and said here.
//!
//! For databases and workbooks this is the fast way to read a large source, and not the only one.
//! It reads what large files mostly are: valid, within every limit, each record with an
//! identity of its own. For anything else it gives a source up without saying why. The source
//! is then read record by record into the same columns, which finds what is wrong and says
//! so. So a source that is read here has exactly the records, and counts exactly toward the
//! limits, as the other reader has and counts them.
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
mod pieces;
mod scan;
mod shared_texts;
mod sheet;
mod tables;
mod takes;
mod workbook;
mod xml_text;

use super::{
    bindings::{binding_identity, check_settings},
    budgets::{FileUse, file_sizes, limit, no_room},
    csv_settings::CsvDialect,
    encodings::encoding_of,
    files::{cloud_uri, read_into, read_large},
    formats::Formats,
    loading::{Outcome, SourceReader},
    micros,
    ndjson::source_of_lines,
    snapshots::{document_keys, nested_owners},
    tag_source,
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

/// Another reader has to read the source: this one has no case for something in it, or
/// something is wrong with it. Where there is no other reader, a file was not read because it
/// cannot count anymore.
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
    Sheet(XlsxSettings),
    /// The file itself says it.
    Arrays,
    /// The file is a database, and says it too.
    Tables,
}

/// Why a source cannot read JSON as it is bound.
enum Unfit {
    /// It reads something that such files do not have.
    Projection(Error),
    /// The binding does not say how values are written.
    Formats(Error),
}

impl Layout {
    /// None when this reader has no case for it.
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
            Adapter::Xlsx => {
                let settings = xlsx_settings(source, binding).ok()?;
                Some(Self::Sheet(settings))
            }
            Adapter::Parquet | Adapter::Arrow => Some(Self::Arrays),
            Adapter::Sqlite => Some(Self::Tables),
            _ => None,
        }
    }
}

impl Group<'_> {
    fn is_sheet(&self) -> bool {
        matches!(self.layout, Layout::Sheet(_))
    }

    /// Whether no other reader reads such files, so that this one says what is wrong.
    fn has_one_reader(&self) -> bool {
        has_one_reader(self.adapter)
    }

    /// Whether each file is shared out by itself, however small it is.
    fn shares_every_file(&self) -> bool {
        match &self.layout {
            Layout::Sheet(_) | Layout::Arrays | Layout::Tables => true,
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

/// Whether files of an adapter are only read here.
pub(super) fn has_one_reader(adapter: Adapter) -> bool {
    matches!(adapter, Adapter::Csv | Adapter::Parquet | Adapter::Arrow) || adapter.reads_json()
}

/// The sources of a run that may be read by column, by the files they read. Adds those that
/// cannot be read at all to `done`.
fn groups<'a>(reader: &SourceReader<'a>, done: &mut BTreeMap<String, Outcome>) -> Vec<Group<'a>> {
    let owners = nested_owners(reader.recipe, reader.bindings);
    let mut groups: Vec<Group<'a>> = Vec::new();
    for source in &reader.recipe.sources {
        let binding = &reader.bindings[&source.id];
        let only = has_one_reader(binding.adapter);
        if only && let Err(error) = check_settings(binding) {
            let error = tag_source(error, &source.id);
            done.insert(source.id.clone(), Outcome::failed(error));
            continue;
        }
        let Some((layout, projected, formats, identity)) = readable(reader, source, binding) else {
            continue;
        };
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
                let sizes: Vec<_> = file_sizes(binding).collect();
                let most = reader.policy.limits.file_bytes as u64;
                if !only && sizes.iter().any(|size| size.is_none_or(|size| size > most)) {
                    continue;
                }
                // One that cannot be looked at cannot be opened either.
                let sizes = sizes.into_iter().map(Option::unwrap_or_default);
                let sizes: Vec<_> = sizes.collect();
                let owners = document_keys(binding).map(|key| owners.get(&key));
                let owner = |of_document: Option<&&'a Source>| match binding.adapter {
                    // A database is read for the first of its sources.
                    Adapter::Sqlite => Some(source.id.as_str()),
                    _ => Some(of_document?.id.as_str()),
                };
                let owners: Vec<_> = owners.map(owner).collect();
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
    // Sources that read a database all see the same bytes of it, so either all of them are
    // read here or none is.
    let whole = |group: &Group<'_>| {
        let documents: Vec<_> = document_keys(group.sources[0].1).collect();
        let reads = |source: &&Source| {
            let mut own = document_keys(&reader.bindings[&source.id]);
            own.any(|document| documents.contains(&document))
        };
        let readers = reader.recipe.sources.iter().filter(reads).count();
        group.has_one_reader() || !group.shares_bytes() || readers == group.sources.len()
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
    let remote_sqlite = binding.adapter == Adapter::Sqlite
        && binding.path.iter().any(|file| cloud_uri(file).is_some());
    if remote_sqlite
        || reader.plan.pushed.contains_key(&source.id)
        || reader.plan.transfers.contains_key(&source.id)
        || source.projection.fields.is_empty() && !has_one_reader(binding.adapter)
    {
        return None;
    }
    check_settings(binding).ok()?;
    let mut layout = Layout::new(source, binding)?;
    let mut projected = Cow::Borrowed(source);
    let mut formats = Formats::default();
    match &mut layout {
        // It has formats of its own.
        Layout::Csv(..) => {}
        // What is wrong with them is said once the first file is open.
        Layout::Arrays => formats = Formats::from_binding(source, binding).unwrap_or_default(),
        Layout::Json(unfit) => match fit(source, binding) {
            Ok(read) => (projected, formats) = read,
            Err(error) => *unfit = Some(Box::new(error)),
        },
        _ => formats = Formats::from_binding(source, binding).ok()?,
    }
    let identity = binding_identity(binding).ok()?;
    Some((layout, projected, formats, identity.into()))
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

/// Read the sources of a run that can be read by column, on up to `threads` threads. Each
/// is read as though it were the only one. `hashing` goes on with the fingerprints of large
/// files after this is done.
pub(super) fn read(
    reader: &SourceReader<'_>,
    threads: usize,
    sizes: Sizes,
    hashing: &Hashing,
) -> BTreeMap<String, Outcome> {
    // What to say of one that is missing is up to the other reader.
    let sources = &reader.recipe.sources;
    if !sources.iter().all(|s| reader.bindings.contains_key(&s.id)) {
        return BTreeMap::new();
    }
    let mut done = BTreeMap::new();
    let mut groups = groups(reader, &mut done);
    let total: u64 = groups.iter().flat_map(|group| &group.sizes).sum();
    let limits = &reader.policy.limits;
    if total > limits.input_bytes as u64 || limits.field_bytes < SHORT {
        groups.retain(Group::has_one_reader);
    }
    // What is wrong with a document that several sources read is not the same for each.
    let mut together = groups;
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
    let threads = if remote {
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
    let expanded = AtomicUsize::new(0);
    let mut before = 0;
    let all = groups.iter().zip(&wanted).zip(&jobs);
    let readings = all.map(|((group, wanted), jobs)| {
        let sizes_of_files: Vec<_> = group.sizes.iter().map(|size| *size as usize).collect();
        let own = sizes_of_files.iter().sum::<usize>();
        let progress = Progress::new(sizes_of_files, before, limits);
        // Where the bytes count for one of several sources, others can be counted first.
        if group.has_one_reader() && !group.shares_bytes() {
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
            progress,
        }
    });
    let mut readings: Vec<Reading<'_, '_>> = readings.collect();
    // What takes a thread longest comes first, and the small jobs at the end let all threads
    // finish at about the same time. One thread has to expand a workbook.
    readings.sort_by_key(|reading| {
        let largest = reading.jobs.iter().map(|job| job.bytes).max();
        (!reading.group.is_sheet(), Reverse(largest))
    });
    let done = Mutex::new(done);
    crate::parallel::crew(threads, |crew| {
        for reading in &readings {
            reading.begin(crew, &done);
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    let shared = groups.iter().filter(|group| group.shares_bytes());
    for group in shared.filter(|group| !group.has_one_reader()) {
        let ids = group.sources.iter().map(|(source, _)| &source.id);
        if !ids.clone().all(|id| done.contains_key(id)) {
            ids.for_each(|id| drop(done.remove(id)));
        }
    }
    done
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
    /// wrong with it when no other reader could say it.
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
    /// Which pieces still count, for a group with one reader.
    progress: Progress,
}

/// What reading some files gave: a part for each source, and what was read of each file.
struct Done {
    parts: Vec<Vec<Part>>,
    files: Vec<ReadOf>,
    /// What is wrong with the last of the files.
    failure: Option<Failure>,
}

struct ReadOf {
    /// How many bytes were read.
    size: usize,
    fingerprint: Fingerprint,
    access_us: u64,
    parse_us: u64,
    /// Only of a workbook.
    workbook: Option<Workbook>,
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
            object_version: None,
        }
    }
}

/// What a workbook says beside its values.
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
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a, 'r> Reading<'a, 'r> {
    fn begin(&'a self, crew: &Crew<'a>, done: &'a Outcomes) {
        let gather = Gather::new(self.jobs.len(), move |crew, read: Vec<Read<Done>>| {
            let mut all = Vec::with_capacity(read.len());
            for one in read {
                let is_wrong = one.as_ref().is_ok_and(|one| one.failure.is_some());
                if self.group.is_joint() && (one.is_err() || is_wrong) {
                    // Each of the sources is read by itself then.
                    return;
                }
                let Ok(one) = one else {
                    if self.group.has_one_reader() {
                        self.no_room(done);
                    }
                    return;
                };
                all.push(one);
                if all.last().is_some_and(|one| one.failure.is_some()) {
                    break;
                }
            }
            self.join(crew, all, done);
        });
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
            Layout::Sheet(settings) => Reader::Sheet(settings),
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
            let read = read_large(path, policy, scan::PADDING, cancel, self.readers);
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
        let only = self.group.has_one_reader();
        let place = (job.files.start, 0);
        if only && !self.progress.needs(place) {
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
                Err(error) if only => {
                    failure = Some(Failure::of(error));
                    break;
                }
                Err(error) => return Err(error.into()),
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
        let mut read = 0;
        for (file, place) in opened.zip(&places) {
            let padded = &text[place.start..place.end + scan::PADDING];
            read += 1;
            let found = match self.check_mark(texts[read - 1]) {
                Ok(()) => reader.document(padded, place.len(), file)?,
                Err(error) => Some(Failure::of(error)),
            };
            if found.is_some() {
                failure = found;
                break;
            }
        }
        let parts = reader.parts();
        let parse_us = micros(parsing) / count;
        let files = places.iter().zip(fingerprints).take(read);
        let files = files.map(|(place, fingerprint)| ReadOf {
            size: place.len(),
            fingerprint,
            access_us,
            parse_us,
            workbook: None,
            object_version: None,
        });
        let mut files: Vec<_> = files.collect();
        if unopened && read == places.len() {
            files.push(ReadOf::unread(0));
        }
        let parts = match only {
            true => {
                self.progress.read(place, &parts);
                parts
            }
            false => self.hold(parts)?,
        };
        match failure {
            Some(_) => self.progress.wrong(place),
            None => lock(&self.idle).push(reader),
        }
        Ok(Done {
            files,
            parts: vec![parts],
            failure,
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
        let sizes = self.progress.sizes();
        for (source, _) in &self.group.sources {
            let outcome = Outcome {
                files: sizes.iter().map(|size| FileUse::of_input(*size)).collect(),
                held: usize::MAX,
                load: Err(tag_source(no_room(), &source.id)),
                panic: None,
            };
            lock(done).insert(source.id.clone(), outcome);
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
