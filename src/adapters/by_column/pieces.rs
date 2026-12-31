//! The pieces of a source that several threads read at the same time, as though they had been
//! read one after another: what is wrong first in the source is what is wrong with it, and
//! what comes after that does not count. So it never matters which thread was faster.
use super::super::{loading::Panic, values::ValueFailures};
use super::lock;
use crate::columns::Part;
use crate::model::*;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Mutex;

/// Why nothing after a place in a file can be read, once it is known how many elements the
/// file has before the piece that this was found in.
pub(super) type Stop = Box<dyn FnOnce(u64) -> Box<Error> + Send>;

/// What reading a piece of a file found, beside its records.
#[derive(Default)]
pub(super) struct Scanned {
    /// How many of its records can be used: those without a value that failed, up to where
    /// reading stopped.
    pub(super) usable: usize,
    /// The values that failed, by the position of the record in the piece.
    pub(super) failures: ValueFailures<usize>,
    pub(super) stop: Option<Stop>,
    /// How a library panicked that decoded the piece, with a `stop` that says so.
    pub(super) panic: Option<Panic>,
}

impl Scanned {
    /// What is found in a file that cannot be read from the start.
    pub(super) fn nothing(error: Box<Error>) -> Self {
        Self {
            stop: Some(Box::new(|_| error)),
            ..Self::default()
        }
    }
}

/// What is wrong with a file.
pub(super) struct Failure {
    /// How many of the records that were read of it can be used.
    pub(super) usable: usize,
    /// The values that failed, by the position of the record in the file.
    pub(super) failures: ValueFailures<usize>,
    /// Why the rest of it cannot be read, which is worse than a value that failed.
    pub(super) stop: Option<Box<Error>>,
    /// How a library panicked that decoded it, with a `stop` that says so. Only when the turn
    /// of the file comes is it known whether that counts.
    pub(super) panic: Option<Panic>,
}

impl Failure {
    /// Why nothing can be read of a file.
    pub(super) fn of(error: Box<Error>) -> Self {
        Self {
            usable: 0,
            failures: ValueFailures::default(),
            stop: Some(error),
            panic: None,
        }
    }

    /// What is wrong with a file that was read in one piece, if anything is.
    pub(super) fn of_whole(scanned: Scanned) -> Option<Self> {
        let wrong = scanned.stop.is_some() || scanned.failures.count() > 0;
        wrong.then(|| Self {
            usable: scanned.usable,
            failures: scanned.failures,
            stop: scanned.stop.map(|stop| stop(0)),
            panic: scanned.panic,
        })
    }
}

/// Put the pieces of a file together, up to the first that stopped: their parts, and what is
/// wrong. None when a piece before that was not read.
pub(super) fn in_order(
    pieces: Vec<Option<(Part, Scanned)>>,
) -> Option<(Vec<Part>, Option<Failure>)> {
    let mut parts = Vec::with_capacity(pieces.len());
    let mut all = Failure {
        usable: 0,
        failures: ValueFailures::default(),
        stop: None,
        panic: None,
    };
    let (mut rows, mut elements) = (0, 0);
    for piece in pieces {
        let (part, scanned) = piece?;
        all.usable += scanned.usable;
        all.failures.append(scanned.failures, rows);
        all.stop = scanned.stop.map(|stop| stop(elements));
        all.panic = scanned.panic;
        rows += part.files.iter().map(|file| file.rows).sum::<usize>();
        let own = part.files.iter().map(|file| u64::from(file.elements));
        elements += own.sum::<u64>();
        parts.push(part);
        if all.stop.is_some() {
            break;
        }
    }
    let failed = all.stop.is_some() || all.failures.count() > 0;
    Some((parts, failed.then_some(all)))
}

/// Where a piece is in a source: its file, and which piece of that it is.
pub(super) type Place = (usize, usize);

/// What the threads that read a source know of each other's pieces, so that none reads what
/// cannot count anymore.
pub(super) struct Progress(Mutex<Known>);

struct Known {
    /// The size of each file, and how much all files of the run may have together.
    sizes: Vec<usize>,
    most_input: usize,
    /// The input that is counted before that of this source.
    before: usize,
    /// The first file that is beyond that limit even without its own bytes.
    beyond: usize,
    /// The first place after which nothing counts, because something is wrong there.
    wrong: Option<Place>,
    /// The least memory that the records of each piece take in the table of the source.
    held: BTreeMap<Place, usize>,
    most_held: usize,
    /// The memory that all pieces take now.
    now: usize,
}

impl Progress {
    /// `before` is the input that is counted before the files with these `sizes`.
    pub(super) fn new(sizes: Vec<usize>, before: usize, limits: &Limits) -> Self {
        let mut known = Known {
            sizes,
            most_input: limits.input_bytes,
            before,
            beyond: 0,
            wrong: None,
            held: BTreeMap::new(),
            most_held: limits.retained_bytes,
            now: 0,
        };
        known.count_input();
        Self(Mutex::new(known))
    }

    /// Whether the piece at `place` can still count.
    pub(super) fn needs(&self, place: Place) -> bool {
        let known = lock(&self.0);
        let has_room = || {
            known.now <= known.most_held
                || known
                    .held
                    .range(..place)
                    .map(|(_, held)| held)
                    .sum::<usize>()
                    <= known.most_held
        };
        place.0 < known.beyond && known.wrong.is_none_or(|wrong| place <= wrong) && has_room()
    }

    /// Note the records of a piece.
    pub(super) fn read(&self, place: Place, parts: &[Part]) {
        let held = parts.iter().map(Part::held_bytes).sum::<usize>();
        let mut known = lock(&self.0);
        known.now = known.now.saturating_add(held);
        if known.now <= known.most_held {
            return;
        }
        drop(known);
        // Finding the least takes time, which is only worth it when there may be no room.
        let least = parts.iter().map(Part::least_held).sum();
        lock(&self.0).held.insert(place, least);
    }

    /// Forget these pieces of a file, which are read again.
    pub(super) fn again(&self, file: usize, pieces: Range<usize>) {
        let is_other = |place: &Place| place.0 != file || !pieces.contains(&place.1);
        lock(&self.0).held.retain(|place, _| is_other(place));
    }

    /// Note what else was found in a piece.
    pub(super) fn found(&self, (file, piece): Place, scanned: &Scanned) {
        if scanned.stop.is_some() {
            self.wrong((file, piece));
        } else if scanned.failures.count() > 0 {
            // The rest of the file can still have something worse.
            self.wrong((file, usize::MAX));
        }
    }

    /// Note that nothing after `place` counts.
    pub(super) fn wrong(&self, place: Place) {
        let mut known = lock(&self.0);
        known.wrong = Some(known.wrong.map_or(place, |wrong| wrong.min(place)));
    }

    /// Note the size of a file that could not be known before it was read.
    pub(super) fn size(&self, file: usize, size: usize) {
        let mut known = lock(&self.0);
        known.sizes[file] = size;
        known.count_input();
    }

    /// The size of each file, as far as it is known.
    pub(super) fn sizes(&self) -> Vec<usize> {
        lock(&self.0).sizes.clone()
    }
}

impl Known {
    fn count_input(&mut self) {
        let mut before = self.before;
        let within = self.sizes.iter().take_while(|size| {
            let fits = before <= self.most_input;
            before = before.saturating_add(**size);
            fits
        });
        self.beyond = within.count();
    }
}
