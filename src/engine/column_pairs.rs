//! Match the two sides of a relationship by the values of whole columns. This finds what
//! the search by one record after another in `pairs.rs` finds, in less time and memory.
//!
//! Keys that have small numbers are found by these. When the keys of one side come in an
//! order that the other side about follows, as in files written from the same report, each
//! record goes on from where the one before it found its key. For everything else
//! `key_partitions.rs` divides both sides into parts that match each other.
//!
//! It does the common part of that work. Ranges and anything that could fail or need the
//! disk are left to `pairs.rs`, which then says what is wrong.
use super::{
    calculated_keys::KeyValues,
    check,
    key_index::KeyIndex,
    key_links::{KeyLinks, Search},
    key_partitions::{self, Keyed, MATCHED_ROWS},
    lookups::DerivedKey,
    matched::{MatchLists, PartLists},
    pairs::{Pairs, Sides},
    temporal,
};
use crate::admission::{MemoryReservation, RunControl};
use crate::columns::numbering::{Numbering, go_on, is_quick};
use crate::columns::ordered::{Ordered, ascending};
use crate::columns::{Building, Cell, Cells, NOWHERE, Vector, part_of};
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use crate::parallel;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Records that say together how well a side follows the order of the other: so many in
/// each of so many places.
const FOLLOWING: [usize; 2] = [128, 8];

/// The records of one side by their keys, when these have small numbers. That of a right
/// side can be used for several relationships.
pub(super) struct ColumnIndex {
    /// The numbers of each part of the keys.
    parts: Vec<Numbering>,
    /// The first record of each key, at the place that these numbers give.
    first: Vec<u32>,
    links: Arc<KeyLinks>,
    /// What an index that is kept for a later relationship takes.
    _reservation: Option<MemoryReservation>,
}

impl ColumnIndex {
    /// Finds the records here that have the keys of the left side of `compared`.
    fn search<'s>(&'s self, compared: &'s Compared) -> Search<'s> {
        let parts = self.parts.iter().zip(&compared.left);
        let numbers = parts.map(|(part, values)| part.numbers(values, compared.records[0]));
        let numbers: Vec<_> = numbers.collect();
        let firsts = move |asked: Range<usize>| {
            let mut places = vec![0; asked.len()];
            for numbers in &numbers {
                numbers.add(asked.clone(), &mut places);
            }
            for place in &mut places {
                *place = self.first.get(*place as usize).copied().unwrap_or(NOWHERE);
            }
            places
        };
        Search::new(firsts, Arc::clone(&self.links))
    }
}

/// The values of field `name` of every record.
fn field_vector(records: &HeldView<'_>, name: &str) -> Option<Vector> {
    let of = |rows: &HeldRows, name: &str| match rows {
        HeldRows::Columns(_) => rows.vector(name),
        _ => vector_of(rows.iter().map(|record| record.value(name))),
    };
    match records {
        HeldView::Members(members) => members.vector(name, of),
        _ => of(records.rows(), name),
    }
}

fn vector_of<'a>(values: impl Iterator<Item = ValueRef<'a>>) -> Option<Vector> {
    let mut building = Building::default();
    for value in values {
        building.push(Cell::of(value)?)?;
    }
    Some(Vector::of(Arc::new(building.finish())))
}

fn key_vector(values: &KeyValues) -> Option<Vector> {
    match values {
        KeyValues::Each(values) => vector_of(values.iter().map(ValueRef::from)),
        KeyValues::Columns(values, _) => Some(values.clone()),
    }
}

/// What both sides are matched by: a column for each key, and the dates of a validity.
struct Compared {
    left: Vec<Vector>,
    right: Vec<Vector>,
    /// The date of the left side, and the first and the last date of the right side.
    dates: Option<[Vector; 3]>,
    records: [usize; 2],
}

impl Compared {
    /// None when a side has values that columns do not hold.
    fn new(sides: &Sides<'_>) -> Option<Self> {
        let rel = sides.rel;
        let left = |name: &str| match sides.derived.get(name) {
            None => field_vector(sides.left, name),
            Some(DerivedKey::Calculated(values)) => key_vector(values),
            Some(DerivedKey::Bridged(bridge)) => {
                Some(field_vector(&bridge.targets, bridge.field)?.pick(&bridge.positions))
            }
        };
        let right = |name: &str| match sides.calculated.get(name) {
            None => field_vector(sides.right, name),
            Some(values) => key_vector(values),
        };
        let keys = rel.from_keys.iter().zip(&rel.to_keys);
        let keys: Option<Vec<_>> = keys
            .map(|(from, to)| Some((left(&from.name)?, right(&to.name)?)))
            .collect();
        let (left_keys, right_keys) = keys?.into_iter().unzip();
        let dates = match &rel.validity {
            None => None,
            Some(validity) => {
                let of = |records, name| {
                    let read = field_vector(records, name)?;
                    let missing = || (0..read.column.len()).all(|at| read.column.is_null(at));
                    let dates = matches!(read.column.cells, Cells::Date(_)) || missing();
                    dates.then_some(read)
                };
                Some([
                    of(sides.left, &validity.date)?,
                    of(sides.right, &validity.valid_from)?,
                    of(sides.right, &validity.valid_to)?,
                ])
            }
        };
        Some(Self {
            left: left_keys,
            right: right_keys,
            dates,
            records: [sides.left.len(), sides.right.len()],
        })
    }

    /// The keys of both sides.
    fn sides(&self) -> [Keyed<'_>; 2] {
        let [left, right] = self.records;
        [(&self.left, left), (&self.right, right)]
    }

    /// The same without dates, and with each side in the place of the other.
    fn turned(&self) -> Self {
        let [left, right] = self.records;
        Self {
            left: self.right.clone(),
            right: self.left.clone(),
            dates: None,
            records: [right, left],
        }
    }

    /// Whether right record `right`, whose key left record `left` has, is valid on its
    /// date. None when that cannot be said.
    #[inline]
    fn valid(&self, left: usize, right: usize) -> Option<bool> {
        let Some([date, from, to]) = &self.dates else {
            return Some(true);
        };
        let (Some(date), Some(from)) = (date.day(left), from.day(right)) else {
            return None;
        };
        let before_end = match to.day(right) {
            None => true,
            Some(to) if from < to => date < to,
            Some(_) => return None,
        };
        Some(from <= date && before_end)
    }
}

/// Split `0..count` into about as many parts as keep `threads` threads busy. Each starts
/// after a multiple of [`MATCHED_ROWS`].
fn parts(count: usize, threads: usize) -> impl Iterator<Item = Range<usize>> {
    let size = match threads {
        1 => count.max(1),
        _ => part_of(MATCHED_ROWS),
    };
    (0..count)
        .step_by(size)
        .map(move |from| from..count.min(from + size))
}

/// Finds the right records of `compared` by the order that their keys come in.
fn ordered_search(ordered: Ordered, compared: &Compared) -> Search<'_> {
    let held = (&*compared.right, compared.records[1]);
    let firsts = move |asked| ordered.find(held, &compared.left, asked).0;
    // Keys in order are all different.
    Search::new(firsts, Arc::default())
}

/// Memory for the index of `records` records of a right side: what the index of `pairs.rs`
/// might need, so that a run ends the same way with either. None when there is less.
fn reserve_index(records: usize, cancel: &RunControl<'_>) -> Option<MemoryReservation> {
    let reservation = cancel.memory_pool().reserve("local relationship index");
    let most = KeyIndex::most_build_bytes(records);
    reservation.try_resize(most).is_ok().then_some(reservation)
}

/// The order that the keys of the right side of `compared` come in, if the left side follows
/// it so well that finding its keys by it takes less than an index does.
fn in_order(compared: &Compared, threads: usize, cancel: &AtomicBool) -> Result<Option<Ordered>> {
    let (key, [asked, records]) = (&compared.right, compared.records);
    if asked == 0 || records == 0 {
        return Ok(None);
    }
    // Most sides that are in no order, or not in that of the other one, show it at once.
    let mut found = ascending(key, 0..records.min(100));
    let Some(first) = Ordered::new(found) else {
        return Ok(None);
    };
    if key.iter().any(|part| part.has_null(0..records)) || !is_followed(first, compared) {
        return Ok(None);
    }
    parallel::ordered(
        threads,
        |part: Range<usize>| check(cancel).map(|()| ascending(key, part)),
        |submit| parts(records, threads).try_for_each(submit),
        |part| {
            found &= part?;
            Ok(())
        },
    )?;
    let ordered = Ordered::new(found);
    // Another part of the key may be the one that is in order.
    Ok(ordered.filter(|ordered| *ordered == first || is_followed(*ordered, compared)))
}

/// Whether the left side about follows the order of the right side, as some of its records
/// say. No key of the right side has a null.
fn is_followed(ordered: Ordered, compared: &Compared) -> bool {
    let [asked, records] = compared.records;
    let [run, runs] = FOLLOWING;
    let starts = (0..asked).step_by((asked / runs).max(run));
    // Finding the first of a run may take twice as many steps as halving all records does.
    let to_start = 2 * (records.ilog2() as usize + 1);
    // Among many records, few that ask may each take as long.
    let each = 4.max(records / 2 / asked);
    let of_run = |from: usize| from..asked.min(from + run);
    let mut left: usize = starts
        .clone()
        .map(|from| to_start + each * of_run(from).len())
        .sum();
    for from in starts {
        let steps = ordered
            .find((&compared.right, records), &compared.left, of_run(from))
            .1;
        match left.checked_sub(steps) {
            Some(rest) => left = rest,
            None => return false,
        }
    }
    true
}

/// The right side of `compared` by its keys, when all that there can be are not many more
/// than the records, and no record's text has to be looked up for its number.
fn index_numbers(compared: &Compared) -> Option<ColumnIndex> {
    let [left, records] = compared.records;
    let is_quick = |parts: &[Vector], records| parts.iter().all(|part| is_quick(part, records));
    if !is_quick(&compared.left, left) || !is_quick(&compared.right, records) {
        return None;
    }
    let most = records.saturating_mul(4).clamp(1 << 12, NOWHERE as usize);
    let mut size = 1;
    let mut parts = Vec::with_capacity(compared.right.len());
    let mut places = vec![0; records];
    for values in &compared.right {
        let (numbering, numbers) = Numbering::new(values, records, most / size)?;
        let count = numbering.count();
        for (place, number) in places.iter_mut().zip(numbers) {
            *place = go_on(*place, count as u32, number);
        }
        size *= count;
        parts.push(numbering);
    }
    let mut first = vec![NOWHERE; size];
    let links = KeyLinks::default();
    // From the last on, so that each is followed by the records after it.
    for (record, place) in places.into_iter().enumerate().rev() {
        if let Some(first) = first.get_mut(place as usize) {
            let after = std::mem::replace(first, record as u32);
            links.link(records, record as u32, after);
        }
    }
    Some(ColumnIndex {
        parts,
        first,
        links: Arc::new(links),
        _reservation: None,
    })
}

/// The matches of some left records that follow each other.
struct Found {
    lists: PartLists,
    /// How many right records have the key of each. Only counted when dates decide too.
    equal_keys: Vec<u32>,
    pairs: usize,
    most: usize,
}

/// The matches of the left records `part`, which `search` finds. None when they are more than
/// `most`, or when their dates have to be looked at one by one.
fn matches(
    compared: &Compared,
    search: &Search<'_>,
    part: Range<usize>,
    most: usize,
) -> Option<Found> {
    let firsts = search.firsts(part.clone());
    if compared.dates.is_none() && search.links.is_empty() {
        // Any key has one match or none.
        return Some(Found {
            pairs: firsts.iter().filter(|&&at| at != NOWHERE).count(),
            lists: PartLists::Single(firsts),
            equal_keys: Vec::new(),
            most,
        });
    }
    let mut found = Found {
        lists: PartLists::Single(Vec::with_capacity(part.len())),
        equal_keys: Vec::new(),
        pairs: 0,
        most,
    };
    for (left, first) in part.zip(firsts) {
        found.push(compared, &search.links, left, first)?;
    }
    Some(found)
}

impl Found {
    /// Add the matches of record `left`, whose key `first` is the first to have.
    #[inline]
    fn push(
        &mut self,
        compared: &Compared,
        links: &KeyLinks,
        left: usize,
        first: u32,
    ) -> Option<()> {
        if compared.dates.is_some() {
            self.equal_keys.push(match first {
                NOWHERE => 0,
                first => links.count(first),
            });
        }
        let mut list = smallvec::SmallVec::<[u32; 8]>::new();
        let mut right = first;
        while right != NOWHERE {
            if compared.valid(left, right as usize)? {
                list.push(right);
                if list.len() > self.most {
                    return None;
                }
            }
            right = links.next(right);
        }
        self.pairs += list.len();
        self.lists.push(&list);
        (self.pairs <= self.most).then_some(())
    }
}

/// What [`find`] found.
pub(super) struct ByColumn {
    pub(super) pairs: Pairs,
    /// How many pairs there are.
    pub(super) count: usize,
    /// The index of the right side, if it was used.
    pub(super) index: Option<Arc<ColumnIndex>>,
}

/// What [`find`] needs to know beside the two sides.
pub(super) struct Finding<'a> {
    /// How many pairs the run may still find.
    pub(super) remaining: usize,
    pub(super) threads: usize,
    /// Whether a later relationship needs the index of the right side.
    pub(super) shared: bool,
    pub(super) cancel: &'a RunControl<'a>,
}

/// The matches of `sides`, and the index of the right side. `kept` is that index when an
/// earlier relationship made it. None when `pairs.rs` has to find them.
pub(super) fn find(
    sides: &Sides<'_>,
    kept: Option<Arc<ColumnIndex>>,
    how: &Finding<'_>,
) -> Result<Option<ByColumn>> {
    let by_column = |side: &HeldView<'_>| side.rows().columns().is_some() && side.len() > 0;
    if !(by_column(sides.left) || by_column(sides.right))
        || !sides.rel.range_keys.is_empty()
        || sides.rel.from_keys.is_empty()
    {
        return Ok(None);
    }
    let Some(compared) = Compared::new(sides) else {
        return Ok(None);
    };
    let threads = if sides.left.len().max(sides.right.len()) > part_of(MATCHED_ROWS) {
        how.threads
    } else {
        1
    };
    let Some(index) = kept else {
        // Whichever way is taken, a run then ends the same.
        let Some(reservation) = reserve_index(sides.right.len(), how.cancel) else {
            return Ok(None);
        };
        let found = matched(&compared, None, threads, how)?;
        return Ok(found.map(|(mut found, index)| {
            found.index = index.map(|index| {
                Arc::new(ColumnIndex {
                    _reservation: Some(reservation),
                    ..index
                })
            });
            found
        }));
    };
    let found = matched(&compared, Some(&index), threads, how)?;
    Ok(found.map(|(mut found, _)| {
        found.index = Some(index);
        found
    }))
}

/// [`find`] by the columns of both sides. Gives the index of the right side as well when it
/// made one.
fn matched(
    compared: &Compared,
    kept: Option<&ColumnIndex>,
    threads: usize,
    how: &Finding<'_>,
) -> Result<Option<(ByColumn, Option<ColumnIndex>)>> {
    if let Some(kept) = kept {
        let found = find_through(compared, &kept.search(compared), threads, how)?;
        return Ok(found.map(|found| (found, None)));
    }
    let [left, right] = compared.records;
    let turned = compared.dates.is_none().then(|| compared.turned());
    // Looking in the side with fewer records takes less.
    let mut smaller = turned.as_ref().filter(|_| left < right);
    // Only an index of the right side can be used again.
    let own = smaller.filter(|_| !how.shared);
    let indexed = own.unwrap_or(compared);
    if let Some(index) = index_numbers(indexed) {
        let search = index.search(indexed);
        let Some(turned) = own else {
            let found = find_through(compared, &search, threads, how)?;
            drop(search);
            return Ok(found.map(|found| (found, Some(index))));
        };
        if let Some(found) = find_turned(turned, &search, threads, how)? {
            return Ok(Some((found, None)));
        }
        smaller = None;
    } else {
        if let Some(turned) = &turned
            && let Some(ordered) = in_order(turned, threads, how.cancel)?
            && let Some(found) =
                find_turned(turned, &ordered_search(ordered, turned), threads, how)?
        {
            return Ok(Some((found, None)));
        }
        if let Some(ordered) = in_order(compared, threads, how.cancel)? {
            let search = ordered_search(ordered, compared);
            let found = find_through(compared, &search, threads, how)?;
            return Ok(found.map(|found| (found, None)));
        }
    }
    if let Some(turned) = smaller {
        let found = if key_partitions::are_many(left) {
            find_divided(turned, threads, how)?
        } else if let Some(search) = key_partitions::search(turned.sides(), 1, how.cancel)? {
            find_turned(turned, &search, threads, how)?
        } else {
            None
        };
        if let Some(found) = found {
            return Ok(Some((found, None)));
        }
    }
    let Some(search) = key_partitions::search(compared.sides(), threads, how.cancel)? else {
        return Ok(None);
    };
    let found = find_through(compared, &search, threads, how)?;
    Ok(found.map(|found| (found, None)))
}

/// [`find`] by looking for the right records with the key of each left one.
fn find_through(
    compared: &Compared,
    search: &Search<'_>,
    threads: usize,
    how: &Finding<'_>,
) -> Result<Option<ByColumn>> {
    let largest = search.links.largest();
    if compared.dates.is_some() && largest >= temporal::MIN_HISTORY {
        // Every version of a long history would be compared with every record.
        return Ok(None);
    }
    let left = compared.records[0];
    let Some(_reserved) = reserve_results(left, largest, how) else {
        return Ok(None);
    };
    let (flag, remaining): (&AtomicBool, _) = (how.cancel, how.remaining);
    let mut all = Vec::new();
    let mut count = 0;
    let mut whole = true;
    parallel::ordered(
        threads,
        |part: Range<usize>| -> Result<Option<Found>> {
            check(flag)?;
            Ok(matches(compared, search, part, remaining))
        },
        |submit| parts(left, threads).try_for_each(submit),
        |found| {
            match found? {
                Some(found) if whole && found.pairs <= remaining - count => {
                    count += found.pairs;
                    all.push(found);
                }
                _ => {
                    whole = false;
                    all.clear();
                }
            }
            Ok(())
        },
    )?;
    if !whole {
        return Ok(None);
    }
    let equal_keys = match compared.dates {
        Some(_) => all
            .iter_mut()
            .flat_map(|found| std::mem::take(&mut found.equal_keys))
            .collect(),
        None => Vec::new(),
    };
    let lists = all.into_iter().map(|found| found.lists).collect();
    let found = MatchLists::join(lists, left);
    Ok(Some(ByColumn {
        pairs: Pairs {
            found,
            equal_keys,
            missed: None,
        },
        count,
        index: None,
    }))
}

/// Memory for the matches of `left` records of which each may have `largest`: what the
/// search in `pairs.rs` sets aside for them. None when there is less.
fn reserve_results(left: usize, largest: usize, how: &Finding<'_>) -> Option<MemoryReservation> {
    let most = left.saturating_mul(largest).min(how.remaining);
    let bytes = left
        .saturating_mul(MatchLists::RECORD_BYTES + size_of::<u32>())
        .saturating_add(most.saturating_mul(3 * size_of::<u32>()));
    let pool = how.cancel.memory_pool();
    let reservation = pool.reserve("local relationship matches");
    reservation.try_resize(bytes).is_ok().then_some(reservation)
}

/// [`find`] by looking for the left records with the key of each right one. `turned` has the
/// sides in the place of each other. None when this could not be done, and also when the
/// other way might not have the memory that it needs.
fn find_turned(
    turned: &Compared,
    search: &Search<'_>,
    threads: usize,
    how: &Finding<'_>,
) -> Result<Option<ByColumn>> {
    let [right, left] = turned.records;
    let flag: &AtomicBool = how.cancel;
    let mut found = Turned::with_capacity(right);
    parallel::ordered(
        threads,
        |part: Range<usize>| {
            check(flag)?;
            Ok(Turned::of(part.start, &search.firsts(part)))
        },
        |submit| parts(right, threads).try_for_each(submit),
        |part: Result<Turned>| {
            found.add(&part?);
            Ok(())
        },
    )?;
    let Turned {
        matched,
        lefts,
        missed,
    } = found;
    // For each left record how many right ones it is the first for.
    let mut counts = vec![0u32; left];
    for &left in &lefts {
        counts[left as usize] += 1;
    }
    let largest = counts.iter().copied().max().unwrap_or(0) as usize;
    // The right records that no left one has the key of may all have the same key, which the
    // other way takes into account.
    let Some(_reserved) = reserve_results(left, largest.max(missed.len()).max(1), how) else {
        return Ok(None);
    };
    // Left records with the same key have the same matches.
    let repeated = !search.links.is_empty();
    let mut same_as: Vec<u32> = Vec::new();
    if repeated {
        same_as.extend(0..left as u32);
        for record in 0..left {
            let next = search.links.next(record as u32);
            if next != NOWHERE {
                same_as[next as usize] = same_as[record];
                counts[next as usize] = counts[record];
            }
        }
    }
    let count: usize = counts.iter().map(|&count| count as usize).sum();
    if count > how.remaining {
        return Ok(None);
    }
    let same_as = repeated.then_some(&*same_as);
    let pairs = Pairs {
        found: lists_of((matched, &lefts), &counts, same_as),
        equal_keys: Vec::new(),
        missed: (!repeated).then_some(missed),
    };
    Ok(Some(ByColumn {
        pairs,
        count,
        index: None,
    }))
}

/// [`find_turned`] for a left side with many records, which `key_partitions.rs` divides.
fn find_divided(turned: &Compared, threads: usize, how: &Finding<'_>) -> Result<Option<ByColumn>> {
    let left = turned.records[1];
    let Some(matched) = key_partitions::matched(turned.sides(), threads, how.cancel)? else {
        return Ok(None);
    };
    let (count, missed) = (matched.count(), matched.missed());
    // As in `find_turned`.
    let largest = matched.largest().max(missed).max(1);
    let Some(_reserved) = reserve_results(left, largest, how) else {
        return Ok(None);
    };
    if count > how.remaining {
        return Ok(None);
    }
    enum Part {
        Lists(PartLists),
        Missed(Vec<u32>),
    }
    let flag: &AtomicBool = how.cancel;
    let [rights, lefts] = matched.parts();
    let has_missed = !matched.is_repeated();
    let mut lists = Vec::with_capacity(lefts);
    let mut all_missed = Vec::with_capacity(if has_missed { missed } else { 0 });
    parallel::ordered(
        threads,
        |(is_left, part): (bool, usize)| {
            check(flag)?;
            Ok(match is_left {
                true => Part::Lists(matched.lists_of(part)),
                false => Part::Missed(matched.missed_of(part)),
            })
        },
        |submit| {
            (0..lefts).try_for_each(|part| submit((true, part)))?;
            let rights = if has_missed { rights } else { 0 };
            (0..rights).try_for_each(|part| submit((false, part)))
        },
        |part: Result<Part>| {
            match part? {
                Part::Lists(part) => lists.push(part),
                Part::Missed(part) => all_missed.extend(part),
            }
            Ok(())
        },
    )?;
    let pairs = Pairs {
        found: MatchLists::join(lists, left),
        equal_keys: Vec::new(),
        missed: has_missed.then_some(all_missed),
    };
    Ok(Some(ByColumn {
        pairs,
        count,
        index: None,
    }))
}

/// What right records found when each looked for the first left record with its key.
struct Turned {
    /// Those that found one, in order.
    matched: Vec<u32>,
    /// Which one each of them found.
    lefts: Vec<u32>,
    /// Those that found none, in order.
    missed: Vec<u32>,
}

impl Turned {
    fn with_capacity(records: usize) -> Self {
        Self {
            matched: Vec::with_capacity(records),
            lefts: Vec::with_capacity(records),
            missed: Vec::with_capacity(records),
        }
    }

    /// `firsts` has the left record that each right one from `start` on found.
    fn of(start: usize, firsts: &[u32]) -> Self {
        let [mut matched, mut lefts, mut missed] = [(); 3].map(|()| vec![0; firsts.len()]);
        let mut count = 0;
        // Every record is written to both lists, and stays in one.
        for (nth, &left) in firsts.iter().enumerate() {
            let right = (start + nth) as u32;
            matched[count] = right;
            lefts[count] = left;
            missed[nth - count] = right;
            count += usize::from(left != NOWHERE);
        }
        matched.truncate(count);
        lefts.truncate(count);
        missed.truncate(firsts.len() - count);
        Self {
            matched,
            lefts,
            missed,
        }
    }

    /// Add what the records after these found.
    fn add(&mut self, later: &Self) {
        self.matched.extend_from_slice(&later.matched);
        self.lefts.extend_from_slice(&later.lefts);
        self.missed.extend_from_slice(&later.missed);
    }
}

/// The matches of the left records, of which each has as many as `counts` says. Each of the
/// right records `matched` matches one of `lefts`, the first with its key. The others that it
/// matches are the same as that one, according to `same_as`.
fn lists_of(
    (matched, lefts): (Vec<u32>, &[u32]),
    counts: &[u32],
    same_as: Option<&[u32]>,
) -> MatchLists {
    let pairs = matched.iter().zip(lefts);
    if counts.iter().all(|&count| count < 2) {
        let mut single = vec![NOWHERE; counts.len()];
        for (&right, &left) in pairs {
            single[left as usize] = right;
        }
        for (left, &first) in same_as.into_iter().flatten().enumerate() {
            single[left] = single[first as usize];
        }
        return MatchLists::Single(Arc::new(single));
    }
    let mut end = 0;
    let mut starts = Vec::with_capacity(counts.len() + 1);
    starts.push(0);
    starts.extend(counts.iter().map(|&count| {
        end += count as usize;
        end
    }));
    if same_as.is_none() && lefts.is_sorted() {
        let positions = Arc::new(matched);
        return MatchLists::Many { starts, positions };
    }
    let mut positions = vec![0; end];
    let mut next = starts.clone();
    for (&right, &left) in pairs {
        let at = &mut next[left as usize];
        positions[*at] = right;
        *at += 1;
    }
    for (left, &first) in same_as.into_iter().flatten().enumerate() {
        if left != first as usize {
            let own = starts[first as usize]..starts[first as usize + 1];
            positions.copy_within(own, starts[left]);
        }
    }
    let positions = Arc::new(positions);
    MatchLists::Many { starts, positions }
}

#[cfg(test)]
mod tests {
    use super::super::pairs::by_record;
    use super::*;
    use crate::columns::{FilePlaces, Places, Steps, Table};
    use crate::held::ColumnRows;
    use std::collections::BTreeMap;

    /// Numbers that look random and are the same in every run.
    struct Random(u64);

    impl Random {
        fn below(&mut self, most: usize) -> usize {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            ((self.0 >> 33) % most as u64) as usize
        }
    }

    /// The `number`th value of a kind, some of which are the same.
    fn value(kind: usize, number: usize) -> Value {
        match kind {
            0 => Value::Int64 {
                value: (number as i64 - 3).to_string().into(),
            },
            1 => Value::String {
                value: format!("record {number}").into(),
            },
            2 => Value::String {
                value: "ab\u{fc}"[..number % 3].into(),
            },
            3 => Value::Decimal {
                value: ["1.5", "1.50", "-2", "0.00", "0"][number % 5].into(),
            },
            4 => Value::Int64 {
                value: (number as i64 * 1_000_003).to_string().into(),
            },
            6 => Value::Boolean {
                value: number.is_multiple_of(2),
            },
            7 => Value::Timestamp {
                value: format!("2026-01-{:02}T00:00:00Z", number % 28 + 1).into(),
            },
            _ => Value::Date {
                value: format!("2026-01-{:02}", number % 28 + 1).into(),
            },
        }
    }

    /// `count` records with the fields `k0`, `k1` and so on, each of one of `kinds`, and
    /// the dates of a validity.
    fn records(random: &mut Random, count: usize, kinds: &[usize], keys: usize) -> HeldRows {
        let mut names: Vec<String> = (0..kinds.len()).map(|nth| format!("k{nth}")).collect();
        names.extend(["on", "since", "until"].map(String::from));
        let mut columns: Vec<_> = names.iter().map(|_| Building::default()).collect();
        for _ in 0..count {
            for (nth, column) in columns.iter_mut().enumerate() {
                let value = match kinds.get(nth) {
                    Some(_) if random.below(12) == 0 => Value::Null,
                    Some(&kind) => value(kind, random.below(keys)),
                    None if nth == kinds.len() + 2 && random.below(4) == 0 => Value::Null,
                    None if nth == kinds.len() + 1 => value(5, random.below(9)),
                    None => value(5, 9 + random.below(18)),
                };
                column.push(Cell::of(&value).unwrap()).unwrap();
            }
        }
        held(names, columns, count)
    }

    /// The records of a source with these columns.
    fn held(names: Vec<String>, columns: Vec<Building>, count: usize) -> HeldRows {
        let reference = SourceReference {
            source: "s".into(),
            binding: "s".into(),
            fingerprint: "f".into(),
            location: String::new(),
        };
        let read = FilePlaces {
            file: 0,
            rows: count,
            elements: count as u32,
            ..FilePlaces::default()
        };
        let steps = Steps {
            before: vec!["/".into()],
            first: 0,
        };
        let places = Places::new(steps, vec![reference], vec![vec![read]]);
        let columns = columns.into_iter().map(Building::finish).collect();
        let table = Table::new(Arc::new(names), columns, count, places);
        HeldRows::Columns(ColumnRows::new(Arc::new(table), 0))
    }

    fn relationship(keys: usize, dated: bool) -> Relationship {
        let names: Vec<String> = (0..keys).map(|nth| format!("k{nth}")).collect();
        let mut rel = serde_json::json!({
            "id": "r", "from": "a", "to": "b", "from_keys": names, "to_keys": names,
            "cardinality": "one_to_many",
        });
        if dated {
            rel["validity"] =
                serde_json::json!({"date": "on", "valid_from": "since", "valid_to": "until"});
        }
        serde_json::from_value(rel).unwrap()
    }

    fn policy(candidate_pairs: usize) -> Policy {
        let policy = serde_json::json!({"allowed_read_roots": [], "allowed_output_roots": []});
        let mut policy: Policy = serde_json::from_value(policy).unwrap();
        policy.limits.candidate_pairs = candidate_pairs;
        policy
    }

    /// What both searches find, that by column first.
    fn both(sides: &Sides<'_>, threads: usize, most: usize) -> [Option<(Vec<Vec<u32>>, usize)>; 2] {
        let policy = policy(most);
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let how = Finding {
            remaining: most,
            threads,
            shared: false,
            cancel: &control,
        };
        let lists = |found: &MatchLists| found.iter().map(<[u32]>::to_vec).collect::<Vec<_>>();
        let first = find(sides, None, &how).unwrap();
        // An index of the right side finds the same, and can be used again.
        let shared = Finding {
            shared: true,
            ..how
        };
        let other = find(sides, None, &shared).unwrap();
        assert_eq!(first.is_some(), other.is_some());
        if let (Some(first), Some(other)) = (&first, other) {
            let again = find(sides, other.index, &how).unwrap().unwrap();
            for other in [&other.pairs, &again.pairs] {
                assert_eq!(lists(&other.found), lists(&first.pairs.found));
                assert_eq!(other.equal_keys, first.pairs.equal_keys);
            }
            if let Some(missed) = &first.pairs.missed {
                let matched: Vec<usize> = first.pairs.found.positions().collect();
                let mut all: Vec<_> = missed.iter().map(|&at| at as usize).collect();
                all.extend(&matched);
                all.sort_unstable();
                assert!(missed.is_sorted() && all.into_iter().eq(0..sides.right.len()));
            }
        }
        let other = by_record(sides, &policy).ok();
        if let (Some(first), Some(other)) = (&first, &other) {
            let single = |pairs: &Pairs| matches!(pairs.found, MatchLists::Single(_));
            assert_eq!(single(&first.pairs), single(other));
            let counted = &first.pairs.equal_keys;
            if counted.is_empty() {
                for (matched, equal) in other.found.iter().zip(&other.equal_keys) {
                    assert_eq!(matched.len(), *equal as usize);
                }
            } else {
                assert_eq!(*counted, other.equal_keys);
            }
        }
        [
            first.map(|first| (lists(&first.pairs.found), first.count)),
            other.map(|other| (lists(&other.found), other.found.total())),
        ]
    }

    #[test]
    fn both_searches_find_the_same() {
        let mut random = Random(5);
        let mut found = 0;
        for round in 0..400 {
            // Several parts, and threads, for a few large ones.
            let sizes = match round % 100 {
                99 => [40_000; 2],
                nth if nth % 5 == 0 => [1, 60],
                nth if nth % 5 == 1 => [60, 2],
                _ => [60; 2],
            };
            let counts = sizes.map(|size| random.below(size) + 1);
            let kinds = (0..random.below(3) + 1).map(|_| [0, 1, 2, 3, 4, 6, 7][random.below(7)]);
            let kinds: Vec<usize> = kinds.collect();
            let rel = relationship(kinds.len(), random.below(3) == 0);
            let keys = counts[1] * (random.below(3) + 1);
            let [left, right] =
                counts.map(|count| HeldView::Owned(records(&mut random, count, &kinds, keys)));
            let none = (BTreeMap::new(), BTreeMap::new());
            let sides = Sides::new(&rel, (&left, &right), none.0, none.1, false);
            let [by_column, by_record] = both(&sides, 3, 4_000_000);
            if let Some(by_column) = by_column {
                found += 1;
                assert_eq!(Some(by_column), by_record, "round {round}, {kinds:?}");
            }
        }
        // The rest have a long history, or more pairs than are allowed.
        assert!(found > 300, "{found}");
    }

    /// Records with the fields `k0`, `k1` and so on, of which the values of one for all
    /// `numbers` are what `kind` makes of them. A number of -1 stands for a missing value.
    fn numbered(kind: usize, numbers: &[i64]) -> HeldRows {
        let text = |text: String| Value::String { value: text.into() };
        let integer = |n: i64| Value::Int64 {
            value: n.to_string().into(),
        };
        let parts = |n: i64| match kind {
            0 => vec![integer(n * 1_000_003)],
            1 => vec![text("the same".into()), text(format!("record {n}"))],
            2 => vec![integer(n / 10), text(format!("line {}", n % 10))],
            3 => vec![integer(n % 2), text(format!("a longer text for {n:09}"))],
            _ => vec![integer(n)],
        };
        let mut columns: Vec<_> = parts(0).iter().map(|_| Building::default()).collect();
        for &number in numbers {
            for (column, value) in columns.iter_mut().zip(parts(number)) {
                let cell = match number {
                    -1 => Cell::Null,
                    _ => Cell::of(&value).unwrap(),
                };
                column.push(cell).unwrap();
            }
        }
        let names = (0..columns.len()).map(|nth| format!("k{nth}")).collect();
        held(names, columns, numbers.len())
    }

    #[test]
    fn sides_in_the_same_order_match_by_it() {
        let mut random = Random(21);
        let policy = policy(4_000_000);
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let how = |threads| Finding {
            remaining: 4_000_000,
            threads,
            shared: false,
            cancel: &control,
        };
        let mut by_order = [0; 2];
        for round in 0..500 {
            // Several parts, and threads, for a few large ones.
            let size = if round % 100 == 99 { 40_000 } else { 60 };
            let kind = round % 5;
            // The keys of one side, or of both, are all different. The other side repeats
            // some, has keys that this one lacks, and records without a key.
            let unique = random.below(3);
            let is_shuffled = random.below(6) == 0;
            let gaps = [random.below(4) + 1, random.below(4) + 1];
            let mut side = |nth: usize| -> Vec<i64> {
                let is_unique = unique == nth || unique == 2;
                let count = random.below(size) + 1;
                let mut last = random.below(9) as i64;
                let mut all: Vec<i64> = (0..count)
                    .map(|_| {
                        last += (random.below(gaps[nth]) + usize::from(is_unique)) as i64;
                        match !is_unique && random.below(15) == 0 {
                            true => -1,
                            false => last,
                        }
                    })
                    .collect();
                if !is_unique && is_shuffled {
                    (1..count).for_each(|at| all.swap(at, random.below(at + 1)));
                }
                all
            };
            let numbers = [side(0), side(1)];
            let [left, right] = [0, 1].map(|nth| HeldView::Owned(numbered(kind, &numbers[nth])));
            let keys = if matches!(kind, 0 | 4) { 1 } else { 2 };
            let rel = relationship(keys, false);
            let sides = Sides::new(
                &rel,
                (&left, &right),
                BTreeMap::new(),
                BTreeMap::new(),
                false,
            );
            let [by_column, by_record] = both(&sides, 3, 4_000_000);
            assert!(by_column.is_some(), "round {round}");
            assert_eq!(by_column, by_record, "round {round}");

            let compared = Compared::new(&sides).unwrap();
            for (nth, compared) in [compared.turned(), compared].into_iter().enumerate() {
                let is_unique = unique == nth || unique == 2;
                let ordered = in_order(&compared, 3, &cancel).unwrap();
                // One in order that the other follows. Of a few records others may be too.
                assert!(
                    ordered.is_some() || !is_unique || is_shuffled,
                    "round {round}"
                );
                by_order[nth] += usize::from(ordered.is_some());
            }
            // The same without a look at the order.
            let compared = Compared::new(&sides).unwrap();
            let search = key_partitions::search(compared.sides(), 3, &control);
            let search = search.unwrap().unwrap();
            let again = find_through(&compared, &search, 3, &how(3))
                .unwrap()
                .unwrap();
            let lists: Vec<_> = again.pairs.found.iter().map(<[u32]>::to_vec).collect();
            assert_eq!(Some((lists, again.count)), by_record, "round {round}");
        }
        assert!(by_order.iter().all(|&count| count > 200), "{by_order:?}");
    }

    #[test]
    fn a_side_without_records_matches_nothing() {
        let rel = relationship(1, false);
        for counts in [[0, 50], [50, 0]] {
            let [left, right] =
                counts.map(|count| HeldView::Owned(numbered(0, &Vec::from_iter(0..count))));
            let none = (BTreeMap::new(), BTreeMap::new());
            let sides = Sides::new(&rel, (&left, &right), none.0, none.1, false);
            let [by_column, by_record] = both(&sides, 3, 100);
            assert_eq!(by_column.unwrap(), (vec![vec![]; counts[0] as usize], 0));
            assert!(by_record.is_some());
        }
    }

    #[test]
    fn keys_read_through_a_lookup_and_calculated_ones_match_too() {
        let mut random = Random(8);
        for round in 0..60 {
            let kinds = [0, 1];
            let (left, right, middle) = (50, 40, 30);
            let left = HeldView::Owned(records(&mut random, left, &kinds, 45));
            let right = HeldView::Owned(records(&mut random, right, &kinds, 45));
            let targets = HeldView::Owned(records(&mut random, middle, &kinds, 45));
            let through = (0..left.len()).map(|_| match random.below(5) {
                0 => NOWHERE,
                _ => random.below(middle) as u32,
            });
            let bridge = super::super::lookups::Bridge {
                positions: Arc::new(through.collect()),
                targets,
                field: "k0",
            };
            let derived = BTreeMap::from([("k0", DerivedKey::Bridged(bridge))]);
            let mut calculate = |count| (0..count).map(|_| value(1, random.below(9))).collect();
            let (own, other): (Vec<Value>, Vec<Value>) =
                (calculate(left.len()), calculate(right.len()));
            let mut derived = derived;
            let mut calculated = BTreeMap::new();
            if round % 2 == 0 {
                derived.insert("k1", DerivedKey::Calculated(KeyValues::Each(own)));
                calculated.insert("k1", KeyValues::Each(other));
            }
            let rel = relationship(1 + round % 2, false);
            let sides = Sides::new(&rel, (&left, &right), derived, calculated, false);
            let [by_column, by_record] = both(&sides, 1, 1_000_000);
            assert_eq!(by_column.unwrap(), by_record.unwrap());
        }
    }

    #[test]
    fn too_many_pairs_and_wrong_dates_are_left_to_the_other_search() {
        let mut random = Random(3);
        let same = [2];
        let [left, right] =
            [40, 40].map(|count| HeldView::Owned(records(&mut random, count, &same, 1)));
        let rel = relationship(1, false);
        let sides = |rel| {
            Sides::new(
                rel,
                (&left, &right),
                BTreeMap::new(),
                BTreeMap::new(),
                false,
            )
        };
        let [all, expected] = both(&sides(&rel), 1, 1600);
        assert_eq!(all, expected);
        let count = all.unwrap().1;
        assert!(both(&sides(&rel), 1, count)[0].is_some());
        let [fewer, error] = both(&sides(&rel), 1, count - 1);
        assert!(fewer.is_none() && error.is_none());

        // A history whose end is before its start.
        let mut rel = relationship(1, true);
        rel.validity.as_mut().unwrap().valid_from = "until".into();
        rel.validity.as_mut().unwrap().valid_to = "since".into();
        let few = HeldView::Owned(records(&mut random, 9, &same, 1));
        let sides = Sides::new(&rel, (&left, &few), BTreeMap::new(), BTreeMap::new(), false);
        let [found, error] = both(&sides, 1, 1600);
        assert!(found.is_none() && error.is_none());
    }
}
