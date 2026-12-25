//! What rows say of how they came out. Few of them say anything: the others matched and
//! have no reason, so only those that do are held.
use super::super::{
    reasons::{Causes, text_bytes},
    status::RowStatus,
};
use crate::columns::{Building, Cell, Vector};
use crate::model::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// The status of a row, its `_reason`, and what a summary of it makes its own reason from.
#[derive(Clone, PartialEq)]
pub(in crate::engine) struct Note {
    pub(in crate::engine) status: RowStatus,
    pub(in crate::engine) reason: Value,
    pub(in crate::engine) causes: Causes,
}

static MATCHED: Note = Note {
    status: RowStatus::Matched,
    reason: Value::Null,
    causes: Vec::new(),
};

impl Note {
    /// Whether this says nothing that a row without a note does not.
    pub(in crate::engine) fn is_plain(&self) -> bool {
        self.status == RowStatus::Matched && self.reason == Value::Null && self.causes.is_empty()
    }

    /// Bytes of the texts of its causes.
    pub(in crate::engine) fn cause_bytes(&self) -> usize {
        text_bytes(&self.causes)
    }
}

/// The notes of some rows, in row order. Rows can share one.
#[derive(Clone, Default)]
pub(in crate::engine) struct Notes(Vec<(u32, Arc<Note>)>);

impl Notes {
    pub(in crate::engine) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(in crate::engine) fn len(&self) -> usize {
        self.0.len()
    }

    /// Add the note of a row that comes after all that have one.
    pub(in crate::engine) fn push(&mut self, row: usize, note: Arc<Note>) {
        if !note.is_plain() {
            self.0.push((row as u32, note));
        }
    }

    pub(in crate::engine) fn iter(&self) -> impl Iterator<Item = (usize, &Arc<Note>)> {
        self.0.iter().map(|(row, note)| (*row as usize, note))
    }

    /// The notes of the rows from `first` to `end`.
    pub(in crate::engine) fn between(
        &self,
        first: usize,
        end: usize,
    ) -> impl Iterator<Item = (usize, &Arc<Note>)> + Clone {
        let place = |row: usize| self.0.partition_point(|(at, _)| (*at as usize) < row);
        let notes = self.0[place(first)..place(end)].iter();
        notes.map(|(row, note)| (*row as usize, note))
    }

    /// The notes of the rows at `rows`, counted from the first of them.
    pub(in crate::engine) fn slice(&self, rows: std::ops::Range<usize>) -> Self {
        let notes = self.between(rows.start, rows.end);
        let notes = notes.map(|(row, note)| ((row - rows.start) as u32, Arc::clone(note)));
        Self(notes.collect())
    }

    pub(in crate::engine) fn of(&self, row: usize) -> &Note {
        match self.0.binary_search_by_key(&(row as u32), |(row, _)| *row) {
            Ok(at) => &self.0[at].1,
            Err(_) => &MATCHED,
        }
    }

    /// For each of `rows` rows whether it has a note: 1 more than the place of the note among
    /// these, or 0.
    pub(in crate::engine) fn places(&self, rows: usize) -> Vec<u32> {
        let mut places = vec![0; rows];
        for ((row, _), place) in self.0.iter().zip(1..) {
            places[*row as usize] = place;
        }
        places
    }

    /// The notes of some of the rows, which are in order.
    pub(in crate::engine) fn pick(&self, rows: &[u32]) -> Self {
        let mut picked = Self::default();
        for (row, note) in &self.0 {
            if let Ok(at) = rows.binary_search(row) {
                picked.0.push((at as u32, Arc::clone(note)));
            }
        }
        picked
    }

    /// Add the notes of rows that come after `before` others.
    pub(in crate::engine) fn append(&mut self, later: Self, before: usize) {
        let later = later.0.into_iter();
        self.0
            .extend(later.map(|(row, note)| (before as u32 + row, note)));
    }

    /// The `_status` and the `_reason` of each of `rows` rows.
    pub(in crate::engine) fn columns(&self, rows: usize) -> (Vector, Vector) {
        let mut statuses = Building::default();
        let mut reasons = Building::default();
        let mut add = |note: &Note| {
            let status = Cell::String(note.status.as_str());
            let reason = Cell::of(&note.reason).unwrap_or(Cell::Null);
            statuses.push(status).expect("a status is a short text");
            reasons.push(reason).expect("a reason is a text");
        };
        add(&MATCHED);
        if self.is_empty() {
            let one = |building: Building| {
                let mut one = Vector::of(Arc::new(building.finish()));
                one.at = crate::columns::At::One(0);
                one
            };
            return (one(statuses), one(reasons));
        }
        let mut places: HashMap<*const Note, u32, ahash::RandomState> = HashMap::default();
        let mut positions = vec![0; rows];
        for (row, note) in &self.0 {
            let next = places.len() as u32 + 1;
            let place = *places.entry(Arc::as_ptr(note)).or_insert_with(|| {
                add(note);
                next
            });
            positions[*row as usize] = place;
        }
        let positions = Arc::new(positions);
        let each = |building: Building| {
            Vector::through(Arc::new(building.finish()), Arc::clone(&positions))
        };
        (each(statuses), each(reasons))
    }
}
