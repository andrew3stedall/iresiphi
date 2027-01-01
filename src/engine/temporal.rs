//! Date validity joins with many target versions per equality key.
//! Inputs can arrive in any order. We sort dates within each bucket and put the
//! qualified target positions back in source order for cardinality and evidence.

use super::{
    LINE_CHUNK, check,
    key_links::KeyLinks,
    matched::MatchLists,
    qualify::{TemporalKey, qualified, ranges_qualified, temporal_key, temporal_value},
};
use crate::admission::MemoryReservation;
use crate::columns::NOWHERE;
use crate::model::{Error, Result, Validity, ValueRef};
use std::sync::atomic::AtomicBool;

pub(super) const MIN_HISTORY: usize = 16;

struct Probe<'a> {
    bucket: usize,
    date: TemporalKey<'a>,
    row: usize,
}

struct Boundary<'a> {
    date: TemporalKey<'a>,
    slot: usize,
    starts: bool,
}

/// Check reached buckets in source order and stop at the first long history.
pub(super) fn reaches_long_history(
    firsts: &[u32],
    links: &KeyLinks,
    cancel: &AtomicBool,
) -> Result<bool> {
    for (i, &first) in firsts.iter().enumerate() {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        if first != NOWHERE && links.count(first) as usize >= MIN_HISTORY {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) struct Budget<'a> {
    pub remaining: usize,
    pub reservation: &'a MemoryReservation,
    pub pair_limit_error: &'a dyn Fn() -> Error,
}

/// What the sweep found, for each left row.
pub(super) struct Swept {
    pub pairs: MatchLists,
    pub key_counts: Vec<u32>,
    pub count: usize,
}

/// The pairs of a left row and a right row found so far, in no order.
#[derive(Default)]
struct Sweeping(Vec<(u32, u32)>);

impl Sweeping {
    /// Add the matches of a left row. Every pair is reserved twice: here, and in the
    /// lists that are made of them. False when the memory is refused.
    fn add(&mut self, row: usize, candidates: &[u32], budget: &Budget<'_>) -> Result<bool> {
        let Self(pairs) = self;
        if candidates.len() > budget.remaining - pairs.len() {
            return Err((budget.pair_limit_error)());
        }
        let needed = pairs.len() + candidates.len();
        if needed > pairs.capacity() {
            let capacity = needed.max(2 * pairs.capacity());
            let more = capacity - pairs.capacity();
            let bytes = more * (size_of::<(u32, u32)>() + size_of::<u32>());
            if budget.reservation.try_grow(bytes).is_err() {
                return Ok(false);
            }
            pairs.reserve_exact(capacity - pairs.len());
        }
        pairs.extend(candidates.iter().map(|&position| (row as u32, position)));
        Ok(true)
    }
}

/// The dates and numeric fields have already passed source and interval
/// validation. Return the qualified pair limit error as soon as the count
/// exceeds it. None signals that the reservation was refused and the caller
/// can release it and try the existing join.
pub(super) fn sweep(
    sides: &super::pairs::Sides<'_>,
    validity: &Validity,
    (firsts, links): (&[u32], &KeyLinks),
    budget: Budget<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Swept>> {
    let (rel, left, right) = (sides.rel, sides.left, sides.right);
    let row_bytes = size_of::<Probe>() + MatchLists::RECORD_BYTES + size_of::<u32>();
    if budget
        .reservation
        .try_grow(left.len().saturating_mul(row_bytes))
        .is_err()
    {
        return Ok(None);
    }

    let mut found = Sweeping::default();
    let mut key_counts = vec![0; left.len()];
    let mut probes = Vec::with_capacity(left.len());
    let mut largest_probed = 0;
    for i in 0..left.len() {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let first = firsts[i];
        if first == NOWHERE {
            continue;
        }
        let count = links.count(first) as usize;
        key_counts[i] = count as u32;
        let value = |name: &str| sides.key_value(i, name);
        let date = value(&validity.date.name);
        if date == ValueRef::Null {
            continue;
        }
        if count >= MIN_HISTORY {
            // Each target belongs to one bucket, so its first position names it.
            probes.push(Probe {
                bucket: first as usize,
                date: temporal_value(date, &validity.date.name)?,
                row: i,
            });
            largest_probed = largest_probed.max(count);
        } else {
            let mut hits = smallvec::SmallVec::<[u32; MIN_HISTORY]>::new();
            let mut position = first;
            while position != NOWHERE {
                if qualified(rel, &value, right.at(position as usize))? {
                    hits.push(position);
                }
                position = links.next(position);
            }
            if !found.add(i, &hits, &budget)? {
                return Ok(None);
            }
        }
    }

    // Reserve the reusable event buffers for one reached bucket at a time.
    let has_ranges = !rel.range_keys.is_empty();
    let target_bytes = 2 * size_of::<Boundary>()
        + (3 + usize::from(has_ranges)) * size_of::<usize>()
        + size_of::<u32>();
    if budget
        .reservation
        .try_grow(largest_probed.saturating_mul(target_bytes))
        .is_err()
    {
        return Ok(None);
    }
    probes.sort_unstable_by_key(|probe| (probe.bucket, probe.date, probe.row));
    check(cancel)?;
    let mut bucket = Vec::with_capacity(largest_probed);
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
        bucket.clear();
        let mut position = group[0].bucket as u32;
        while position != NOWHERE {
            bucket.push(position);
            position = links.next(position);
        }
        events.clear();
        for (slot, &position) in bucket.iter().enumerate() {
            if slot % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let target = right.at(position as usize);
            let start = temporal_key(target, &validity.valid_from)?;
            if start > last_date {
                continue;
            }
            let end = match target.value(&validity.valid_to) {
                ValueRef::Null => None,
                _ => Some(temporal_key(target, &validity.valid_to)?),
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
                ordered.extend(active.iter().map(|&slot| bucket[slot]));
                ordered.sort_unstable();
            }
            let candidates = if has_ranges {
                filtered.clear();
                for (i, &position) in ordered.iter().enumerate() {
                    if i % LINE_CHUNK == 0 {
                        check(cancel)?;
                    }
                    if ranges_qualified(
                        rel,
                        &|name| sides.key_value(probe.row, name),
                        right.at(position as usize),
                    )? {
                        filtered.push(position);
                    }
                }
                &filtered
            } else {
                &ordered
            };
            if !found.add(probe.row, candidates, &budget)? {
                return Ok(None);
            }
        }
    }
    let Sweeping(pairs) = found;
    Ok(Some(Swept {
        count: pairs.len(),
        pairs: MatchLists::from_pairs(left.len(), pairs),
        key_counts,
    }))
}
