//! Date validity joins with many target versions per equality key.
//! Inputs can arrive in any order. We sort dates within each bucket and put the
//! qualified target positions back in source order for cardinality and evidence.

use super::{Candidates, LINE_CHUNK, Row, check, date_key, qualified};
use crate::model::{Relationship, Result, Validity, Value};
use datafusion::execution::memory_pool::MemoryReservation;
use std::sync::atomic::AtomicBool;

pub(super) const MIN_HISTORY: usize = 16;

type Probe<'a> = (usize, &'a str, usize);
type Event<'a> = (&'a str, usize, bool);

pub(super) struct Matches {
    pub pairs: Vec<Candidates>,
    pub key_counts: Vec<usize>,
    pub count: usize,
}

impl Matches {
    /// Reserve space before giving a row a heap-backed candidate list.
    fn set(
        &mut self,
        row: usize,
        candidates: &[usize],
        remaining: usize,
        reservation: &MemoryReservation,
    ) -> bool {
        if candidates.len() > remaining - self.count {
            return false;
        }
        if candidates.len() > self.pairs[row].inline_size()
            && reservation
                .try_grow(std::mem::size_of_val(candidates))
                .is_err()
        {
            return false;
        }
        let mut positions = Candidates::with_capacity(candidates.len());
        positions.extend_from_slice(candidates);
        self.pairs[row] = positions;
        self.count += candidates.len();
        true
    }
}

/// None leaves the relationship to the existing join. The caller releases the
/// reservation before falling back, including when the pair limit is exceeded.
/// The existing join then reports errors in source order.
pub(super) fn sweep<'a>(
    (rel, validity): (&Relationship, &Validity),
    (left, right): (&[Row], &[Row]),
    lookup: impl Fn(usize) -> Result<Option<&'a Candidates>>,
    (largest_bucket, remaining): (usize, usize),
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Result<Option<Matches>> {
    // Probe slots, result headers, and a single bucket's event and active
    // buffers. The scratch buffers are reused across buckets.
    let row_bytes = size_of::<Probe>() + size_of::<Candidates>() + size_of::<usize>();
    let target_bytes = 2 * size_of::<Event>() + 3 * size_of::<usize>();
    let bytes = left
        .len()
        .saturating_mul(row_bytes)
        .saturating_add(largest_bucket.saturating_mul(target_bytes));
    if reservation.try_grow(bytes).is_err() {
        return Ok(None);
    }

    let mut found = Matches {
        pairs: vec![Candidates::new(); left.len()],
        key_counts: vec![0; left.len()],
        count: 0,
    };
    let mut probes = Vec::with_capacity(left.len());
    for (i, row) in left.iter().enumerate() {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let Some(bucket) = lookup(i)? else { continue };
        found.key_counts[i] = bucket.len();
        if bucket.len() >= MIN_HISTORY {
            // Each target belongs to one bucket, so its first position names it.
            probes.push((bucket[0], date_key(row, &validity.date)?, i));
        } else {
            let mut hits = smallvec::SmallVec::<[usize; MIN_HISTORY]>::new();
            for &position in bucket {
                if qualified(rel, row, &right[position])? {
                    hits.push(position);
                }
            }
            if !found.set(i, &hits, remaining, reservation) {
                return Ok(None);
            }
        }
    }

    probes.sort_unstable();
    check(cancel)?;
    let mut events = Vec::with_capacity(largest_bucket.saturating_mul(2));
    let mut active = Vec::with_capacity(largest_bucket);
    let mut active_slots = vec![0; largest_bucket];
    let mut ordered = Vec::with_capacity(largest_bucket);
    for group in probes.chunk_by(|a, b| a.0 == b.0) {
        let (_, first_date, first_row) = group[0];
        let (_, last_date, _) = group[group.len() - 1];
        let bucket = lookup(first_row)?.expect("probe already found its bucket");
        events.clear();
        for (slot, &position) in bucket.iter().enumerate() {
            if slot % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let target = &right[position];
            let start = date_key(target, &validity.valid_from)?;
            if start > last_date {
                continue;
            }
            let end = match target.fields.get(&validity.valid_to) {
                Some(Value::Null) => None,
                _ => Some(date_key(target, &validity.valid_to)?),
            };
            if end.is_some_and(|end| end <= first_date) {
                continue;
            }
            events.push((start, slot, true));
            if let Some(end) = end.filter(|end| *end <= last_date) {
                events.push((end, slot, false));
            }
        }
        events.sort_unstable_by_key(|event| event.0);
        check(cancel)?;
        active.clear();
        ordered.clear();
        let mut next = 0;
        for (ordinal, &(_, date, row)) in group.iter().enumerate() {
            if ordinal % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let before = next;
            while let Some(&(_, slot, starts)) = events.get(next).filter(|e| e.0 <= date) {
                if next % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                if starts {
                    active_slots[slot] = active.len();
                    active.push(slot);
                } else {
                    let index = active_slots[slot];
                    active.swap_remove(index);
                    if let Some(&moved) = active.get(index) {
                        active_slots[moved] = index;
                    }
                }
                next += 1;
            }
            // Validity is start <= date < end. Applying all events through this
            // date handles equal boundaries before any candidate is emitted.
            if next != before {
                ordered.clear();
                ordered.extend(active.iter().map(|&slot| bucket[slot]));
                ordered.sort_unstable();
            }
            if !found.set(row, &ordered, remaining, reservation) {
                return Ok(None);
            }
        }
    }
    Ok(Some(found))
}
