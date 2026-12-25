//! Check a source that was read by column: every record has an identity of its own, and
//! all are within the limits. What the records count toward the limits is what they count
//! when they are read one by one.
use super::super::{
    budgets::Used, collector::Keep, key_records::key_fields, targets::target_key_fields,
};
use super::{GiveUp, Loads, Read, ReadOf, Reading, lock};
use crate::columns::keys::{Buckets, has_repeated, key_words};
use crate::columns::ordered::ascending;
use crate::columns::{NOWHERE, Table, Vector};
use crate::model::*;
use crate::parallel::Crew;
use std::ops::Range;
use std::sync::Arc;

/// About how many records one thread checks at a time.
const CHECKED_ROWS: usize = 64 << 10;
/// Keys are spread over two to this power buckets, which are then compared one by one.
const BUCKET_BITS: u32 = 6;

/// What one thread found of some records.
struct Measured {
    /// Their size as records held whole.
    whole: u128,
    /// The size of their key records.
    keys: usize,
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
        done: &'a Loads,
    ) {
        let (source, binding) = self.group.sources[at];
        let limits = &self.reader.policy.limits;
        // The position of a record has to fit in 32 bits, with one to spare for none.
        if table.len() > self.reader.row_limit(source) || table.len() >= NOWHERE as usize {
            return;
        }
        let keep = self.reader.keep(source, binding);
        let kept = match keep {
            Keep::Keys => key_fields(self.reader.recipe, source),
            _ => target_key_fields(self.reader.recipe, source),
        };
        let positions = |names: &[String]| -> Option<Vec<usize>> {
            names.iter().map(|name| table.position(name)).collect()
        };
        let (Some(kept), Some(identity)) = (positions(&kept), positions(&source.identity)) else {
            return;
        };
        // Whole batches, so that each is measured by one thread.
        let batch = limits.batch_rows.max(1);
        let step = CHECKED_ROWS.div_ceil(batch).saturating_mul(batch);
        let runs: Vec<_> = (0..table.len()).step_by(step).collect();
        let columns = table.columns();
        let key = identity
            .iter()
            .map(|&at| Vector::of(Arc::clone(&columns[at])));
        let key: Arc<Vec<_>> = Arc::new(key.collect());
        let (checked, own) = (Arc::clone(&table), Arc::clone(&key));
        let rows_from = move |from: usize| from..from.saturating_add(step).min(checked.len());
        let (checked, rows_of) = (Arc::clone(&table), rows_from.clone());
        let measure = move |from: usize| -> Read<Measured> {
            let rows = rows_of(from);
            super::super::check_cancel(self.reader.cancel).map_err(|_| GiveUp)?;
            let whole = whole_size(&checked, rows.clone(), limits)?;
            let keys = match keep {
                Keep::Records => 0,
                _ => checked.key_size(&kept, rows.clone()),
            };
            if own.iter().any(|part| part.has_null(rows.clone())) {
                return Err(GiveUp);
            }
            let ascending = ascending(&own, rows.clone());
            Ok(Measured {
                whole,
                keys,
                ascending,
                identities: (ascending == 0).then(|| buckets(&own, rows)),
            })
        };
        crew.each(runs, measure, move |crew, measured| {
            let Ok(measured) = measured.into_iter().collect::<Read<Vec<Measured>>>() else {
                return;
            };
            let whole: u128 = measured.iter().map(|one| one.whole).sum();
            let keys: usize = measured.iter().map(|one| one.keys).sum();
            let Some(used) = self.used(at, keep, (whole, keys), &table, &files) else {
                return;
            };
            let finish = move || {
                if let Ok(load) = self.load(at, table, &files, used) {
                    lock(done).insert(source.id.clone(), load);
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
                let own = || buckets(&key, rows_from(nth * step));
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

    /// What the source counts toward the limits that all sources share. None when it should
    /// not be held by column.
    fn used(
        &self,
        at: usize,
        keep: Keep,
        (whole, keys): (u128, usize),
        table: &Table,
        files: &[ReadOf],
    ) -> Option<Used> {
        let limits = &self.reader.policy.limits;
        let target = limits.target_bytes;
        let (retained, peak) = match keep {
            Keep::Keys => (keys, keys),
            Keep::RecordsOrKeys if whole > target as u128 => {
                // More than the run would hold of it when its records go to a file.
                if target == 0 || table.held_bytes() > target.saturating_add(keys) {
                    return None;
                }
                (keys, keys.max(target))
            }
            _ => {
                let whole = usize::try_from(whole).ok()?;
                (whole, whole)
            }
        };
        let id = self.group.sources[at].0.id.as_str();
        let own = files.iter().zip(&self.group.owners);
        let own = own.filter(|(_, owner)| owner.is_none_or(|owner| owner == id));
        let workbooks = files.iter().filter_map(|file| file.workbook.as_ref());
        (retained <= limits.retained_bytes).then(|| Used {
            input: own.map(|(file, _)| file.size).sum(),
            expanded: workbooks.map(|workbook| workbook.expanded).sum(),
            retained,
            peak,
            held: table.held_bytes().saturating_sub(retained),
        })
    }
}

/// The words of the keys of `rows`.
fn buckets(key: &[Vector], rows: Range<usize>) -> Buckets {
    Buckets::new(&key_words(key, rows).0, BUCKET_BITS)
}

/// The size of `rows` as records held whole, when each batch of them is within the limit.
fn whole_size(table: &Table, rows: Range<usize>, limits: &Limits) -> Read<u128> {
    let mut sum = 0;
    let batch = limits.batch_rows.max(1);
    for from in rows.clone().step_by(batch) {
        let size = table.whole_size(from..from.saturating_add(batch).min(rows.end));
        if size > limits.batch_bytes as u128 {
            return Err(GiveUp);
        }
        sum += size;
    }
    Ok(sum)
}
