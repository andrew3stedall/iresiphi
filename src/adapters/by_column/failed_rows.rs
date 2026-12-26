//! Which records of a document failed, and because of which field. A record counts once, for
//! the first of its fields that failed. A field that stands around records can fail for all of
//! them, and is only known after them.
use super::super::values::ValueFailures;
use crate::model::Error;
use std::collections::BTreeSet;

/// The records that failed because of the same field.
struct Failed {
    order: u32,
    first: Box<Error>,
    codes: BTreeSet<String>,
    count: usize,
    /// The first of these records, and what each has there. Where all records of a range
    /// failed, only those among the first of the range are listed, because no others can be
    /// among the first that failed.
    samples: Vec<(usize, serde_json::Value)>,
}

/// Records that failed, by position, for each field in turn.
#[derive(Default)]
pub(super) struct FailedRows(Vec<Failed>);

/// What is said of the records that failed.
pub(super) enum Verdict {
    Values(ValueFailures<usize>),
    /// Something is wrong with more than a value.
    Refused(Box<Error>),
}

impl FailedRows {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Note that record `row` failed because of the field that is at `order` among those of a
    /// record. The records come one after another.
    pub(super) fn add(&mut self, row: usize, order: u32, mut error: Box<Error>) {
        let at = self.0.partition_point(|failed| failed.order < order);
        let known = self.0.get(at).is_some_and(|failed| failed.order == order);
        let found = error.found.take().unwrap_or_default();
        if !known {
            let codes = BTreeSet::from([error.code.clone()]);
            let failed = Failed {
                order,
                first: error,
                codes,
                count: 1,
                samples: vec![(row, found)],
            };
            return self.0.insert(at, failed);
        }
        let failed = &mut self.0[at];
        failed.count += 1;
        if !failed.codes.contains(&error.code) {
            failed.codes.insert(error.code);
        }
        if failed.samples.len() < Error::SAMPLE_CAP {
            failed.samples.push((row, found));
        }
    }

    /// Note that a field at `order` failed for all records of `rows`, which are all that this
    /// has. It is what counts for those that did not fail because of a field before it.
    pub(super) fn all(&mut self, rows: std::ops::Range<usize>, order: u32, mut error: Box<Error>) {
        self.0.retain(|failed| failed.order < order);
        let count = rows.len() - self.0.iter().map(|failed| failed.count).sum::<usize>();
        if count == 0 {
            return;
        }
        let found = error.found.take().unwrap_or_default();
        let has_failed = |row: &usize| {
            let mut samples = self.0.iter().flat_map(|failed| &failed.samples);
            samples.any(|(failed, _)| failed == row)
        };
        let samples = rows.take(Error::SAMPLE_CAP).filter(|row| !has_failed(row));
        let samples = samples.map(|row| (row, found.clone())).collect();
        self.0.push(Failed {
            order,
            codes: BTreeSet::from([error.code.clone()]),
            first: error,
            count,
            samples,
        });
    }

    /// Add those of records that come after `before` others.
    pub(super) fn append(&mut self, later: Self, before: usize) {
        for mut failed in later.0 {
            for (row, _) in &mut failed.samples {
                *row += before;
            }
            match self.0.binary_search_by_key(&failed.order, |own| own.order) {
                Err(at) => self.0.insert(at, failed),
                Ok(at) => {
                    let own = &mut self.0[at];
                    if own.samples.is_empty() {
                        own.first = failed.first;
                    }
                    own.count += failed.count;
                    own.codes.extend(failed.codes);
                    own.samples.extend(failed.samples);
                    own.samples.truncate(Error::SAMPLE_CAP);
                }
            }
        }
    }

    /// How many records failed.
    pub(super) fn count(&self) -> usize {
        self.0.iter().map(|failed| failed.count).sum()
    }

    /// What to say of them all. None when none failed.
    pub(super) fn verdict(self) -> Option<Verdict> {
        let place = |failed: &Failed| failed.samples.first().map_or(usize::MAX, |(row, _)| *row);
        let is_of_value = |failed: &&Failed| ValueFailures::<usize>::is_of_value(&failed.first);
        let refused = self.0.iter().filter(|failed| !is_of_value(failed));
        if let Some(refused) = refused.min_by_key(|failed| place(failed)) {
            return Some(Verdict::Refused(refused.first.clone()));
        }
        let first = self.0.iter().min_by_key(|failed| place(failed))?;
        let first = (*first.first).clone();
        let count = self.count();
        let codes = self
            .0
            .iter()
            .flat_map(|failed| failed.codes.iter().cloned());
        let codes = codes.collect();
        let mut samples: Vec<_> = self.0.into_iter().flat_map(|f| f.samples).collect();
        samples.sort_by_key(|(row, _)| *row);
        samples.truncate(Error::SAMPLE_CAP);
        let failures = ValueFailures::known(first, codes, count, samples);
        Some(Verdict::Values(failures))
    }
}
