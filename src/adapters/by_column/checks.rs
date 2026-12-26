//! Check a source that was read by column: every record has an identity of its own, and
//! all are within the limits.
use super::super::{budgets::FileUse, loading::Outcome};
use super::{GiveUp, Outcomes, Read, ReadOf, Reading, lock};
use crate::columns::keys::{Buckets, has_repeated, key_words};
use crate::columns::ordered::ascending;
use crate::columns::{NOWHERE, Table, Vector};
use crate::parallel::Crew;
use std::ops::Range;
use std::sync::Arc;

/// About how many records one thread checks at a time.
const CHECKED_ROWS: usize = 64 << 10;
/// Keys are spread over two to this power buckets, which are then compared one by one.
const BUCKET_BITS: u32 = 6;

/// What one thread found of some records.
struct Measured {
    /// What [`ascending`] says of their identities.
    ascending: u32,
    /// The words of their identities, when these are not in ascending order.
    identities: Option<Buckets>,
}

impl<'a, 'r> Reading<'a, 'r> {
    /// Check the records of source `at`, and add it to `done` when nothing is wrong.
    pub(super) fn check(
        &'a self,
        crew: &Crew<'a>,
        at: usize,
        table: Arc<Table>,
        files: Arc<Vec<ReadOf>>,
        done: &'a Outcomes,
    ) {
        let source = self.group.sources[at].0;
        // The position of a record has to fit in 32 bits, with one to spare for none.
        if table.len() > self.reader.row_limit(source) || table.len() >= NOWHERE as usize {
            return;
        }
        let identity = source.identity.iter().map(|name| table.position(name));
        let Some(identity) = identity.collect::<Option<Vec<usize>>>() else {
            return;
        };
        let runs: Vec<_> = (0..table.len()).step_by(CHECKED_ROWS).collect();
        let columns = table.columns();
        let key = identity
            .iter()
            .map(|&at| Vector::of(Arc::clone(&columns[at])));
        let key: Arc<Vec<_>> = Arc::new(key.collect());
        let (count, own) = (table.len(), Arc::clone(&key));
        let rows_of = move |from: usize| from..from.saturating_add(CHECKED_ROWS).min(count);
        let measure = move |from: usize| -> Read<Measured> {
            let rows = rows_of(from);
            super::super::check_cancel(self.reader.cancel).map_err(|_| GiveUp)?;
            if own.iter().any(|part| part.has_null(rows.clone())) {
                return Err(GiveUp);
            }
            let ascending = ascending(&own, rows.clone());
            Ok(Measured {
                ascending,
                identities: (ascending == 0).then(|| buckets(&own, rows)),
            })
        };
        crew.each(runs, measure, move |crew, measured| {
            let Ok(measured) = measured.into_iter().collect::<Read<Vec<Measured>>>() else {
                return;
            };
            let held = table.held_bytes();
            if held > self.reader.policy.limits.retained_bytes {
                return;
            }
            let finish = move || {
                if let Ok(load) = self.load(at, table, &files) {
                    let files = self.uses(at, &files);
                    let outcome = Outcome { files, held, load };
                    lock(done).insert(source.id.clone(), outcome);
                }
            };
            if measured
                .iter()
                .fold(u32::MAX, |all, one| all & one.ascending)
                != 0
            {
                return finish();
            }
            // Records out of order can be anywhere, so the words of all are needed.
            let words = move |(nth, one): (usize, Measured)| {
                let own = || buckets(&key, rows_of(nth * CHECKED_ROWS));
                one.identities.unwrap_or_else(own)
            };
            let measured = measured.into_iter().enumerate().collect();
            crew.each(measured, words, move |crew, identities| {
                let compare = move |buckets: Range<usize>| {
                    let mut buckets = buckets;
                    buckets.any(|bucket| has_repeated(&identities, bucket))
                };
                const TASK: usize = 8;
                let buckets = (0..1 << BUCKET_BITS).step_by(TASK).map(|at| at..at + TASK);
                crew.each(buckets.collect(), compare, move |_, repeated| {
                    // Two keys can have the same word, which only the other reader tells
                    // apart from two records with the same key.
                    if !repeated.contains(&true) {
                        finish();
                    }
                });
            });
        });
    }

    /// What each file of source `at` takes of the budgets that all files of the run share.
    fn uses(&self, at: usize, files: &[ReadOf]) -> Vec<FileUse> {
        let id = self.group.sources[at].0.id.as_str();
        let uses = files.iter().zip(&self.group.owners).map(|(file, owner)| {
            // What several sources read counts for one of them.
            let own = owner.is_none_or(|owner| owner == id);
            let workbook = file.workbook.as_ref();
            FileUse {
                input: if own { file.size } else { 0 },
                expanded: workbook.map_or(0, |workbook| workbook.expanded),
            }
        });
        uses.collect()
    }
}

/// The words of the keys of `rows`.
fn buckets(key: &[Vector], rows: Range<usize>) -> Buckets {
    Buckets::new(&key_words(key, rows).0, BUCKET_BITS)
}
