//! Date validity joins with many target versions per equality key.
//! Inputs can arrive in any order. We sort dates within each bucket and put the
//! qualified target positions back in source order for cardinality and evidence.

use super::{
    LINE_CHUNK, check,
    lookups::Candidates,
    qualify::{date_key, qualified, ranges_qualified},
};
use crate::held::HeldRows;
use crate::model::{Error, Relationship, Result, Validity, ValueRef};
use datafusion::execution::memory_pool::MemoryReservation;
use std::sync::atomic::AtomicBool;

pub(super) const MIN_HISTORY: usize = 16;

struct Probe<'a> {
    bucket: usize,
    date: &'a str,
    row: usize,
}

struct Boundary<'a> {
    date: &'a str,
    slot: usize,
    starts: bool,
}

/// Check reached buckets in source order and stop at the first long history.
pub(super) fn reaches_long_history(
    rows: usize,
    lookup: impl Fn(usize) -> Result<Option<usize>>,
    cancel: &AtomicBool,
) -> Result<bool> {
    for i in 0..rows {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        if matches!(lookup(i), Ok(Some(len)) if len >= MIN_HISTORY) {
            return Ok(true);
        }
    }
    // The full join still reports key errors in source order.
    Ok(false)
}

pub(super) struct Budget<'a> {
    pub remaining: usize,
    pub reservation: &'a MemoryReservation,
    pub pair_limit_error: &'a dyn Fn() -> Error,
}

/// What the sweep found, for each left row.
pub(super) struct Swept {
    pub pairs: Vec<Candidates>,
    pub key_counts: Vec<usize>,
    pub count: usize,
}

impl Swept {
    /// Reserve space before giving a row a heap-backed candidate list.
    fn set(&mut self, row: usize, candidates: &[usize], budget: &Budget<'_>) -> Result<bool> {
        if candidates.len() > budget.remaining - self.count {
            return Err((budget.pair_limit_error)());
        }
        if candidates.len() > self.pairs[row].inline_size()
            && budget
                .reservation
                .try_grow(std::mem::size_of_val(candidates))
                .is_err()
        {
            return Ok(false);
        }
        let mut positions = Candidates::with_capacity(candidates.len());
        positions.extend_from_slice(candidates);
        self.pairs[row] = positions;
        self.count += candidates.len();
        Ok(true)
    }
}

/// The dates and numeric fields have already passed source and interval
/// validation. Return the qualified pair limit error as soon as the count
/// exceeds it. None signals that the reservation was refused and the caller
/// can release it and try the existing join.
pub(super) fn sweep<'a>(
    (rel, validity): (&Relationship, &Validity),
    (left, right): (&HeldRows, &HeldRows),
    lookup: impl Fn(usize) -> Result<Option<&'a [u32]>>,
    budget: Budget<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Swept>> {
    let row_bytes = size_of::<Probe>() + size_of::<Candidates>() + size_of::<usize>();
    if budget
        .reservation
        .try_grow(left.len().saturating_mul(row_bytes))
        .is_err()
    {
        return Ok(None);
    }

    let mut found = Swept {
        pairs: vec![Candidates::new(); left.len()],
        key_counts: vec![0; left.len()],
        count: 0,
    };
    let mut probes = Vec::with_capacity(left.len());
    let mut largest_probed = 0;
    for (i, row) in left.iter().enumerate() {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let Some(bucket) = lookup(i)? else { continue };
        found.key_counts[i] = bucket.len();
        if bucket.len() >= MIN_HISTORY {
            // Each target belongs to one bucket, so its first position names it.
            probes.push(Probe {
                bucket: bucket[0] as usize,
                date: date_key(row, &validity.date)?,
                row: i,
            });
            largest_probed = largest_probed.max(bucket.len());
        } else {
            let mut hits = smallvec::SmallVec::<[usize; MIN_HISTORY]>::new();
            for position in bucket.iter().map(|&position| position as usize) {
                if qualified(rel, row, right.at(position))? {
                    hits.push(position);
                }
            }
            if !found.set(i, &hits, &budget)? {
                return Ok(None);
            }
        }
    }

    // Reserve the reusable event buffers for one reached bucket at a time.
    let has_ranges = !rel.range_keys.is_empty();
    let target_bytes =
        2 * size_of::<Boundary>() + (3 + usize::from(has_ranges)) * size_of::<usize>();
    if budget
        .reservation
        .try_grow(largest_probed.saturating_mul(target_bytes))
        .is_err()
    {
        return Ok(None);
    }
    probes.sort_unstable_by_key(|probe| (probe.bucket, probe.date, probe.row));
    check(cancel)?;
    let mut events = Vec::with_capacity(largest_probed.saturating_mul(2));
    let mut active = Vec::with_capacity(largest_probed);
    // active_slots maps a bucket slot to its current index in the active list
    // so expiring an interval only moves the last item.
    let mut active_slots = vec![0; largest_probed];
    let mut ordered = Vec::with_capacity(largest_probed);
    let mut filtered = Vec::with_capacity(if has_ranges { largest_probed } else { 0 });
    for group in probes.chunk_by(|a, b| a.bucket == b.bucket) {
        let first_date = group[0].date;
        let last_date = group[group.len() - 1].date;
        let bucket = lookup(group[0].row)?.expect("probe already found its bucket");
        events.clear();
        for (slot, &position) in bucket.iter().enumerate() {
            if slot % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let target = right.at(position as usize);
            let start = date_key(target, &validity.valid_from)?;
            if start > last_date {
                continue;
            }
            let end = match target.value(&validity.valid_to) {
                ValueRef::Null => None,
                _ => Some(date_key(target, &validity.valid_to)?),
            };
            if end.is_some_and(|end| end <= first_date) {
                continue;
            }
            events.push(Boundary {
                date: start,
                slot,
                starts: true,
            });
            if let Some(end) = end.filter(|end| *end <= last_date) {
                events.push(Boundary {
                    date: end,
                    slot,
                    starts: false,
                });
            }
        }
        events.sort_unstable_by_key(|event| event.date);
        check(cancel)?;
        active.clear();
        ordered.clear();
        let mut next = 0;
        for (ordinal, probe) in group.iter().enumerate() {
            if ordinal % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let before = next;
            while let Some(event) = events.get(next).filter(|e| e.date <= probe.date) {
                if next % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                let slot = event.slot;
                if event.starts {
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
                ordered.extend(active.iter().map(|&slot| bucket[slot] as usize));
                ordered.sort_unstable();
            }
            let candidates = if has_ranges {
                filtered.clear();
                for (i, &position) in ordered.iter().enumerate() {
                    if i % LINE_CHUNK == 0 {
                        check(cancel)?;
                    }
                    if ranges_qualified(rel, left.at(probe.row), right.at(position))? {
                        filtered.push(position);
                    }
                }
                &filtered
            } else {
                &ordered
            };
            if !found.set(probe.row, candidates, &budget)? {
                return Ok(None);
            }
        }
    }
    Ok(Some(found))
}
