//! Hand the pages of a file to a source one after another, however the threads that draw them
//! take turns. What was drawn too early waits here, and a thread that is far ahead waits itself,
//! so that only a few pages are held.
use super::super::super::loading::Panic;
use super::super::lock;
use super::super::pieces::Failure;
use super::document::Seen;
use super::records::{Records, Wanted};
use super::table_records::Tally;
use super::tables::Found;
use crate::columns::Part;
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// How many pieces of a file can wait for the one whose turn it is.
const AHEAD: usize = 32;

/// What a page shows, and the tables that were found on it by itself.
pub(super) struct Sheet {
    seen: Arc<Seen>,
    found: Result<Found>,
}

impl Sheet {
    pub(super) fn new(seen: &Arc<Seen>, found: Result<Found>) -> Self {
        Self {
            seen: Arc::clone(seen),
            found,
        }
    }
}

/// The pages of a piece by their position, or why one cannot be read.
type Sheets = Vec<(
    usize,
    std::result::Result<Sheet, (Box<Error>, Option<Panic>)>,
)>;

/// A source that needs the pages of a file one after another.
pub(super) struct InOrder<'a> {
    wanted: Arc<Wanted>,
    state: Mutex<State<'a>>,
    changed: Condvar,
}

struct State<'a> {
    /// The piece whose turn it is, and those after it that are there.
    next: usize,
    waiting: BTreeMap<usize, Sheets>,
    /// None once they were taken, or when a thread failed with them.
    records: Option<Records<'a>>,
    is_open: bool,
}

/// The pages of one piece, which are given on when this ends.
pub(super) struct Turn<'o, 'a> {
    order: &'o InOrder<'a>,
    nth: usize,
    pub(super) sheets: Sheets,
    is_done: bool,
}

impl<'a> InOrder<'a> {
    pub(super) fn new(wanted: &Arc<Wanted>, records: Records<'a>) -> Self {
        Self {
            wanted: Arc::clone(wanted),
            state: Mutex::new(State {
                next: 0,
                waiting: BTreeMap::new(),
                records: Some(records),
                is_open: true,
            }),
            changed: Condvar::new(),
        }
    }

    /// Start on a piece. The pieces are started in their order, so the one whose turn it is never
    /// waits here.
    pub(super) fn turn(&self, nth: usize) -> Turn<'_, 'a> {
        let state = lock(&self.state);
        let is_early = |state: &mut State<'_>| state.is_open && nth > state.next + AHEAD;
        let state = self.changed.wait_while(state, is_early);
        drop(state.unwrap_or_else(PoisonError::into_inner));
        Turn {
            order: self,
            nth,
            sheets: Vec::new(),
            is_done: false,
        }
    }

    /// What the source has of the file, once all pieces ended.
    pub(super) fn finish(&self) -> Option<(Vec<Part>, Option<Failure>, Tally)> {
        let records = lock(&self.state).records.take();
        records?.finish_file()
    }
}

impl Turn<'_, '_> {
    pub(super) fn wanted(&self) -> &Wanted {
        &self.order.wanted
    }

    /// Whether the source still needs pages.
    pub(super) fn is_open(&self) -> bool {
        let is_stopped = self.sheets.last().is_some_and(|(_, sheet)| match sheet {
            Ok(sheet) => sheet.found.is_err(),
            Err(_) => true,
        });
        !is_stopped && lock(&self.order.state).is_open
    }

    /// Give the pages of the piece on, and those of later ones that waited for it.
    pub(super) fn end(mut self, limits: &Limits, cancel: &AtomicBool) {
        self.is_done = true;
        let sheets = std::mem::take(&mut self.sheets);
        let mut state = lock(&self.order.state);
        state.waiting.insert(self.nth, sheets);
        let State {
            next,
            waiting,
            records,
            is_open,
        } = &mut *state;
        while let Some(sheets) = waiting.remove(next) {
            *next += 1;
            let Some(records) = records.as_mut().filter(|_| *is_open) else {
                continue;
            };
            for (page, sheet) in sheets {
                match sheet {
                    Ok(Sheet { seen, found }) => records.tables(page, &seen, found, limits, cancel),
                    Err((error, panic)) => records.stop(error, panic),
                }
                *is_open = records.needs_more();
                if !*is_open {
                    break;
                }
            }
        }
        drop(state);
        self.order.changed.notify_all();
    }
}

impl Drop for Turn<'_, '_> {
    /// When a thread panics with a piece, no other one may wait for it.
    fn drop(&mut self) {
        if !self.is_done {
            lock(&self.order.state).is_open = false;
            self.order.changed.notify_all();
        }
    }
}
