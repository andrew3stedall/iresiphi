//! Read each PDF of a run once, for all sources that read it, from the text that the file
//! itself has. `document.rs` opens a file and gives the words of its pages, and `records.rs` makes
//! the words, lines or blocks that a source reads of them.
//!
//! For tables, `rules.rs` takes the lines that a page draws, `area.rs` keeps the part of the page
//! that the binding names, `grid.rs` makes cells of the lines, `tables.rs` puts the words in them
//! and names the columns, and `table_records.rs` makes the records that a source reads. For tables
//! without lines, `aligned.rs` makes the cells: `headings.rs` finds the names of the columns,
//! `gutters.rs` the space between them, and `text_rows.rs` the lines of each row.
//!
//! `containers.rs` checks a file before it is opened, and `contents.rs` that it has all its pages.
//! `effort.rs` says how much of a damaged file is read for that. `weigh.rs` checks a page before it
//! is drawn, with `reach.rs` for the fonts and colors that it can use, and `images.rs` for those in
//! its content. These unpack streams with `unpacked.rs`.
//! `frame.rs` says where a page shows its content, `glyphs.rs` goes through the drawing of a page,
//! `fonts.rs` says how tall its text is, and `words.rs` puts the glyphs together. `look.rs` goes
//! through a file for `inspect` in place of a run.
//!
//! Several threads take some pages each. The words of a page go to every source before the next
//! page is read, so that no thread holds more than those of one page.
mod aligned;
mod area;
mod containers;
mod contents;
mod document;
mod effort;
mod fonts;
mod frame;
mod glyphs;
mod grid;
mod gutters;
mod headings;
mod images;
mod look;
mod reach;
mod records;
mod rules;
mod table_records;
mod tables;
mod text_rows;
mod unpacked;
mod weigh;
mod words;

#[cfg(test)]
pub(super) use document::counted;
pub(in super::super) use look::{RowSeen, look};

use super::super::{
    check_cancel, err,
    loading::Panic,
    micros,
    pdf_settings::{PdfMode, pdf_fields, pdf_settings},
    snapshots::pdf_keys,
};
use super::large_files::Opened;
use super::one_by_one::OneByOne;
use super::pieces::{self, Failure, Scanned};
use super::takes::{Take, boxed};
use super::{Done, GiveUp, Outcomes, Read, ReadOf, Reading, of_one};
use crate::columns::{Part, splits_few};
use crate::fingerprints::Fingerprint;
use crate::model::*;
use crate::parallel::{Crew, Gather};
use document::Document;
use records::{Records, Wanted};
use std::collections::BTreeMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;
use table_records::Tally;

/// How many pages a thread reads at a time. It finds the fonts of the file for them once.
const PAGES: usize = 8;

/// A source that reads a file, which is the one at a position in its own list.
struct Asking<'a, 'r> {
    reading: &'a Reading<'a, 'r>,
    file: usize,
    gather: Arc<Gather<'a, Read<Done>>>,
}

/// Read the files of `readings`, which are in the order of the recipe, each file once.
pub(super) fn begin<'a, 'r: 'a>(
    crew: &Crew<'a>,
    readings: impl Iterator<Item = &'a Reading<'a, 'r>>,
    done: &'a Outcomes,
) {
    let mut known = BTreeMap::new();
    let mut files: Vec<Vec<Asking<'a, 'r>>> = Vec::new();
    for reading in readings {
        let gather = reading.gather(done);
        let (_, binding) = reading.group.sources[0];
        for (file, key) in pdf_keys(binding).into_iter().enumerate() {
            let at = *known.entry(key).or_insert(files.len());
            if at == files.len() {
                files.push(Vec::new());
            }
            files[at].push(Asking {
                reading,
                file,
                gather: Arc::clone(&gather),
            });
        }
    }
    for asking in files {
        crew.add(move |crew| read(crew, asking));
    }
}

/// Read one file for all sources that ask for it.
fn read<'a, 'r: 'a>(crew: &Crew<'a>, asking: Vec<Asking<'a, 'r>>) {
    let counts = |one: &Asking<'_, '_>| one.reading.progress.needs((one.file, 0));
    let (asking, others): (Vec<_>, Vec<_>) = asking.into_iter().partition(counts);
    for one in others {
        one.gather.put(crew, one.file, Err(GiveUp));
    }
    let Some(first) = asking.first() else {
        return;
    };
    let accessed = Instant::now();
    let opened = match check_cancel(first.reading.reader.cancel) {
        Ok(()) => first.reading.open(first.file),
        Err(error) => Err((0, boxed(error))),
    };
    let size = match &opened {
        Ok(opened) => opened.len,
        Err((size, _)) => *size,
    };
    let Opened {
        text,
        len,
        fingerprint,
        object_version,
    } = match opened {
        Ok(opened) => opened,
        Err((_, error)) => {
            for one in asking {
                one.refuse(crew, ReadOf::unread(size), Failure::of(error.clone()));
            }
            return;
        }
    };
    let found = Found {
        size,
        fingerprint,
        object_version,
        access_us: micros(accessed),
        parsing: Instant::now(),
    };
    let mut sources = Vec::with_capacity(asking.len());
    for one in asking {
        match one.wanted() {
            Ok(wanted) => sources.push((one, wanted)),
            Err(error) => one.refuse(crew, found.read(), Failure::of(boxed(error))),
        }
    }
    let Some((first, _)) = sources.first() else {
        return;
    };
    let (cancel, splits) = (first.reading.reader.cancel, first.reading.splits);
    let limits = &first.reading.reader.policy.limits;
    let document = match caught(|| Document::open(text.slice(..len), limits, cancel)) {
        Ok(document) => document,
        Err((error, mut panic)) => {
            for (one, _) in sources {
                let failure = Failure {
                    panic: panic.take(),
                    ..Failure::of(error.clone())
                };
                one.refuse(crew, found.read(), failure);
            }
            return;
        }
    };
    let (sources, others): (Vec<_>, Vec<_>) = sources
        .into_iter()
        .partition(|(_, wanted)| wanted.settings.last_page() <= document.pages());
    for (one, wanted) in others {
        let message = format!(
            "the binding names page {}, and the file has {}",
            wanted.settings.last_page(),
            document.pages()
        );
        one.refuse(crew, found.read(), Failure::of(boxed(invalid(&message))));
    }
    if sources.is_empty() {
        return;
    }
    let file = File {
        document,
        sources,
        found,
    };
    file.share_out(crew, splits);
}

impl Asking<'_, '_> {
    /// What the source reads of the file.
    fn wanted(&self) -> Result<Wanted> {
        let group = self.reading.group;
        let (source, binding) = group.sources[0];
        let settings = pdf_settings(binding)?;
        Ok(Wanted {
            fields: pdf_fields(source, binding, &settings)?,
            settings,
            file: self.file,
            most: group.most[0],
            longest: self.reading.reader.policy.limits.field_bytes,
        })
    }
}

impl<'a> Asking<'a, '_> {
    /// Say that nothing can be read of the file.
    fn refuse(&self, crew: &Crew<'a>, read: ReadOf, failure: Failure) {
        self.reading.progress.wrong((self.file, 0));
        let done = Done {
            parts: Vec::new(),
            files: vec![read],
            failures: of_one(Some(failure)),
        };
        self.gather.put(crew, self.file, Ok(done));
    }
}

/// What is known of a file beside its pages.
struct Found {
    size: usize,
    fingerprint: Fingerprint,
    object_version: Option<serde_json::Value>,
    access_us: u64,
    parsing: Instant,
}

impl Found {
    fn read(&self) -> ReadOf {
        ReadOf {
            size: self.size,
            fingerprint: self.fingerprint.clone(),
            access_us: self.access_us,
            parse_us: micros(self.parsing),
            object_version: self.object_version.clone(),
            ..ReadOf::unread(0)
        }
    }
}

/// An open file, and the sources that read it.
struct File<'a, 'r> {
    document: Document,
    sources: Vec<(Asking<'a, 'r>, Wanted)>,
    found: Found,
}

/// What each source has of some pages.
type OfPages = Vec<Option<(Part, Scanned, Tally)>>;

impl<'a, 'r: 'a> File<'a, 'r> {
    /// Read all pages, on several threads when the file `splits`.
    fn share_out(self, crew: &Crew<'a>, splits: bool) {
        let (pages, together) = (self.document.pages(), if splits_few() { 1 } else { PAGES });
        // A source needs its columns also when a file has no page.
        let runs = (0..pages.max(1)).step_by(together).enumerate();
        let runs = runs.map(|(nth, from)| (nth, from..(from + together).min(pages)));
        if !splits || pages <= together {
            let read = runs.map(|(nth, pages)| self.pages(nth, pages)).collect();
            return self.done(crew, read);
        }
        let file = Arc::new(self);
        let shared = Arc::clone(&file);
        // The pages come before other files, which would all be open at the same time otherwise.
        crew.each_next(
            runs.collect(),
            move |(nth, pages)| shared.pages(nth, pages),
            move |crew, read| file.done(crew, read),
        );
    }

    /// Read some pages, which are piece `nth` of the file.
    fn pages(&self, nth: usize, pages: Range<usize>) -> OfPages {
        let sources = self.sources.iter().map(|(one, wanted)| {
            let group = one.reading.group;
            let fields = group.sources[0].0.projection.fields.iter();
            let takes = fields.map(|(name, field)| Take::new(name, field, &group.formats[0]));
            let place = (one.file, nth);
            let records = OneByOne::new(takes.collect(), place, &one.reading.progress);
            Records::new(wanted, records)
        });
        let mut sources: Vec<_> = sources.collect();
        let reader = self.sources[0].0.reading.reader;
        let (limits, cancel) = (&reader.policy.limits, reader.cancel);
        let mut kept = self.document.kept();
        for page in pages {
            let mut open: Vec<_> = sources.iter_mut().filter_map(Records::open).collect();
            if open.is_empty() {
                break;
            }
            open.retain(|source| source.reads(page));
            if open.is_empty() {
                continue;
            }
            let takes_rules = open.iter().any(|source| source.reads_tables());
            let seen = caught(|| {
                check_cancel(cancel)?;
                self.document
                    .page(page, &mut kept, takes_rules, limits, cancel)
            });
            match seen {
                Ok(seen) => {
                    for source in open {
                        source.page(page, &seen, limits, cancel);
                    }
                }
                Err((error, mut panic)) => {
                    for source in &mut open {
                        source.stop(error.clone(), panic.take());
                    }
                }
            }
        }
        sources.into_iter().map(Records::finish).collect()
    }

    /// Give each source what it has of the file, from what was read of all its pages.
    fn done(&self, crew: &Crew<'a>, read: Vec<OfPages>) {
        let mut pieces: Vec<Vec<_>> = self.sources.iter().map(|_| Vec::new()).collect();
        for of_pages in read {
            for (pieces, piece) in pieces.iter_mut().zip(of_pages) {
                pieces.push(piece);
            }
        }
        for ((one, wanted), pieces) in self.sources.iter().zip(pieces) {
            let mut tally = Tally::default();
            let is_whole = pieces.iter().all(Option::is_some);
            let pieces = pieces.into_iter().map(|piece| {
                let (part, scanned, found) = piece?;
                tally.append(found);
                Some((part, scanned))
            });
            let pieces = pieces.collect();
            let done = pieces::in_order(pieces).map(|(parts, mut failure)| {
                let mut read = self.found.read();
                if wanted.settings.mode == PdfMode::Table {
                    read.unread_columns = vec![tally.unread()];
                    read.tables = Some(tally.counts());
                    // Only when all pages were read is it known what the file does not have.
                    let stopped = failure
                        .as_ref()
                        .is_some_and(|failure| failure.stop.is_some());
                    if is_whole
                        && !stopped
                        && !tally.has_enough()
                        && let Err(error) = tally.check(wanted.settings.tables.as_ref())
                    {
                        one.reading.progress.wrong((one.file, usize::MAX));
                        let usable = failure.map_or(0, |failure| failure.usable);
                        failure = Some(Failure {
                            usable,
                            ..Failure::of(boxed(error))
                        });
                    }
                }
                Done {
                    parts: parts.into_iter().map(|part| vec![part]).collect(),
                    files: vec![read],
                    failures: of_one(failure),
                }
            });
            one.gather.put(crew, one.file, done.ok_or(GiveUp));
        }
    }
}

/// What `read` gives, or what is wrong. The library takes for granted that some parts of a file
/// are as they should be. When it panics, that counts for the first source that needs the file,
/// as that is the one whose turn comes first.
fn caught<T>(
    read: impl FnOnce() -> Result<T>,
) -> std::result::Result<T, (Box<Error>, Option<Panic>)> {
    match catch_unwind(AssertUnwindSafe(read)) {
        Ok(read) => read.map_err(|error| (boxed(error), None)),
        Err(panic) => Err((boxed(invalid("the PDF cannot be read")), Some(panic))),
    }
}

fn invalid(message: &str) -> Error {
    err("INVALID_PDF", message)
}

fn unsupported(message: &str) -> Error {
    err("UNSUPPORTED_OPERATION", message)
}
