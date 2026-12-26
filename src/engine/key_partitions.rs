//! Find the records of one side of a relationship that have the keys of the other, when the
//! two come in no common order. In one large table, nearly every record would wait for
//! memory. So the records of both sides are first divided by their keys into partitions, so
//! small that the caches which each core of a processor has for itself hold one, and then
//! each partition is matched by itself.
use super::check;
use super::key_links::{KeyLinks, Search};
use super::matched::PartLists;
use crate::admission::{MemoryReservation, RunControl};
use crate::columns::keys::{key_words, same_key};
use crate::columns::packed::{Packing, Word};
use crate::columns::{NOWHERE, Vector, part_of};
use crate::model::Result;
use crate::parallel;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};

/// About how many records one thread matches at a time.
pub(super) const MATCHED_ROWS: usize = 16 << 10;
/// About how many of the records that are looked for make a partition.
const PARTITION_ROWS: usize = 4 << 10;
/// Two to this power is how many partitions there are at most. The records could not be
/// written to more places at a time without leaving those caches.
const MOST_BITS: u32 = 10;

/// The keys of a side, by a column for each part, and how many records it has.
pub(super) type Keyed<'k> = (&'k [Vector], usize);

/// The side whose records ask for others.
const ASKED: usize = 0;
/// The side in which these are looked for.
const HELD: usize = 1;

/// Whether so many records are looked for that dividing them takes less than one table.
pub(super) fn are_many(held: usize) -> bool {
    partition_bits(held) > 1
}

/// Two to this power partitions are good for so many records that are looked for.
fn partition_bits(held: usize) -> u32 {
    let partitions = held / part_of(PARTITION_ROWS);
    partitions.next_power_of_two().ilog2().min(MOST_BITS)
}

/// The value of `$with`, where `$join` is the [`Join`] of `$sides` by whichever numbers their
/// keys have.
macro_rules! with_join {
    ($sides:expr, $threads:expr, |$join:ident| $with:expr) => {{
        let sides: [Keyed<'_>; 2] = $sides;
        let records = sides.map(|(_, records)| records);
        let packing = Packing::new(sides.map(|(key, _)| key), $threads);
        let is_same = |_: (usize, u32), _: u32| true;
        match packing {
            Some(packing) if packing.is_short() => {
                let keys = move |side: usize, part| packing.keys::<u64>(side, part);
                let $join = Join::new(records, keys, is_same, true);
                $with
            }
            Some(packing) => {
                let keys = move |side: usize, part| packing.keys::<[u64; 2]>(side, part);
                let $join = Join::new(records, keys, is_same, true);
                $with
            }
            None => {
                // Different keys can have the same word.
                let is_same = move |(side, record): (usize, u32), held: u32| {
                    let held = (sides[HELD].0, held as usize);
                    same_key((sides[side].0, record as usize), held)
                };
                let keys = move |side: usize, part| key_words(sides[side].0, part);
                let $join = Join::new(records, keys, is_same, false);
                $with
            }
        }
    }};
}

/// What finds the records of the second side that have the key of one of the first. Each range
/// that it is asked for has to start after a multiple of [`MATCHED_ROWS`]. None when there is
/// not the memory for it.
pub(super) fn search<'k>(
    sides: [Keyed<'k>; 2],
    threads: usize,
    cancel: &RunControl<'_>,
) -> Result<Option<Search<'k>>> {
    with_join!(sides, threads, |join| join.search(threads, cancel))
}

/// The records of the first side that have the key of each one of the second, of which there
/// are many. None when there is not the memory for it.
pub(super) fn matched(
    sides: [Keyed<'_>; 2],
    threads: usize,
    cancel: &RunControl<'_>,
) -> Result<Option<Matched>> {
    with_join!(sides, threads, |join| join.matched(threads, cancel))
}

/// Two sides whose keys have numbers.
struct Join<K, S> {
    records: [usize; 2],
    /// The number of the key of each of some records of a side, and which of them have no
    /// key. The second is empty when all have one.
    keys: K,
    /// Whether a record of a side has the key of one that is looked for, when both keys have
    /// the same number.
    is_same: S,
    /// Whether that is always so.
    is_exact: bool,
}

impl<K, S, W> Join<K, S>
where
    K: Fn(usize, Range<usize>) -> (Vec<W>, Vec<bool>) + Sync,
    S: Fn((usize, u32), u32) -> bool + Sync,
    W: Word,
{
    fn new(records: [usize; 2], keys: K, is_same: S, is_exact: bool) -> Self {
        Self {
            records,
            keys,
            is_same,
            is_exact,
        }
    }

    fn search<'k>(self, threads: usize, cancel: &RunControl<'_>) -> Result<Option<Search<'k>>>
    where
        Self: 'k,
        W: 'k,
    {
        let held = self.records[HELD];
        let links = Arc::new(KeyLinks::default());
        let link = |own: Entry, after: Entry| links.link(held, own.record, after.record);
        let memory = are_many(held).then(|| self.reserve(cancel)).flatten();
        let Some(memory) = memory else {
            // One table is good enough for few records, and takes less than dividing them.
            let slots = (2 * held)
                .next_power_of_two()
                .saturating_mul(size_of::<u32>());
            let build_bytes = held
                .saturating_mul(size_of::<W>() + size_of::<u32>() + size_of::<u64>())
                .saturating_add(slots)
                .max(1);
            let memory = cancel.memory_pool().reserve("local relationship index");
            if memory.try_resize(build_bytes).is_err() {
                return Ok(None);
            }
            let divided = self.divide(HELD, 0..held, 0);
            let table = self.table(&[divided], 0, link);
            let links_bytes = if links.is_empty() {
                0
            } else {
                held.saturating_mul(size_of::<u64>())
            };
            let bytes = held
                .saturating_mul(size_of::<W>() + size_of::<u32>())
                .saturating_add(slots)
                .saturating_add(links_bytes)
                .max(1);
            memory.resize(bytes);
            let firsts = move |range: Range<usize>| {
                let (keys, missing) = (self.keys)(ASKED, range.clone());
                let record = |nth: usize| (range.start + nth) as u32;
                let mut firsts = vec![0; keys.len()];
                let is_same = |nth, held| (self.is_same)((ASKED, record(nth)), held);
                table.find(&keys, is_same, &mut firsts);
                if !self.is_exact {
                    table.check(&keys, is_same, &mut firsts);
                }
                for first in &mut firsts {
                    *first = table.records[*first as usize];
                }
                for (first, missing) in firsts.iter_mut().zip(missing) {
                    *first = if missing { NOWHERE } else { *first };
                }
                firsts
            };
            return Ok(Some(Search::new(firsts, links, memory, bytes)));
        };
        let ([asked, _], found) =
            self.each_partition(threads, cancel, |[asked, held], partition| {
                let table = self.table(held, partition, link);
                let mut firsts = self.find(asked, partition, &table);
                for first in &mut firsts {
                    *first = table.records[*first as usize];
                }
                firsts
            })?;
        let links_bytes = if links.is_empty() {
            0
        } else {
            held.saturating_mul(size_of::<u64>())
        };
        let bytes = self.records[ASKED]
            .saturating_mul(2 * size_of::<u32>())
            .saturating_add(links_bytes)
            .max(1);
        memory.resize(bytes);
        let size = part_of(MATCHED_ROWS);
        let firsts = move |range: Range<usize>| {
            debug_assert!(range.start.is_multiple_of(size));
            let mut firsts = vec![NOWHERE; range.len()];
            for part in &asked[range.start / size..range.end.div_ceil(size)] {
                let own = &mut firsts[part.first - range.start..][..part.count];
                part.each(&found, |place, found, at| own[place] = found[at]);
            }
            firsts
        };
        Ok(Some(Search::new(firsts, links, memory, bytes)))
    }

    fn matched(self, threads: usize, cancel: &RunControl<'_>) -> Result<Option<Matched>> {
        let Some(memory) = self.reserve(cancel) else {
            return Ok(None);
        };
        let (sides, partitions) =
            self.each_partition(threads, cancel, |[asked, held], partition| {
                let count = count_in(held, partition);
                // For each record that is looked for, the next one with its key.
                let mut next = Vec::new();
                let table = self.table(held, partition, |own, after| {
                    next.resize(count, NOWHERE);
                    next[own.at as usize] = after.at;
                });
                let found = self.find(asked, partition, &table);
                let asked = asked.iter().map(|part| part.placed.in_partition(partition));
                Lists::new(found, asked, count, &next)
            })?;
        Ok(Some(Matched {
            sides,
            partitions,
            _memory: memory,
        }))
    }

    /// Memory to divide both sides. None when there is less.
    fn reserve(&self, cancel: &RunControl<'_>) -> Option<MemoryReservation> {
        let count = self.records.iter().sum::<usize>();
        let bytes = count.saturating_mul(size_of::<W>() + 2 * size_of::<u32>());
        let memory = cancel.memory_pool().reserve("divided relationship keys");
        memory.try_resize(bytes).is_ok().then_some(memory)
    }

    fn divide(&self, side: usize, part: Range<usize>, bits: u32) -> Divided<W> {
        let (keys, missing) = (self.keys)(side, part.clone());
        Divided::new(part.start, &keys, &missing, bits)
    }

    /// Divide the records of both sides, and do `work` with every partition of them. Gives
    /// where the records are, and the results.
    fn each_partition<T: Send>(
        &self,
        threads: usize,
        cancel: &RunControl<'_>,
        work: impl Fn(&[Vec<Divided<W>>; 2], usize) -> T + Sync,
    ) -> Result<([Vec<Placed>; 2], Vec<T>)> {
        let size = part_of(MATCHED_ROWS);
        let bits = partition_bits(self.records[HELD]);
        let mut parts = Vec::new();
        for side in [ASKED, HELD] {
            let records = self.records[side];
            let starts = (0..records).step_by(size);
            parts.extend(starts.map(|from| (side, from..records.min(from + size))));
        }
        let asked = self.records[ASKED].div_ceil(size);
        let flag: &AtomicBool = cancel;
        let done = Mutex::new(None);
        let (to, work) = (&done, &work);
        // The same threads do both steps.
        parallel::crew(threads, |crew| {
            crew.each(
                parts,
                move |(side, part)| match flag.load(Relaxed) {
                    true => Divided::new(0, &[], &[], bits),
                    false => self.divide(side, part, bits),
                },
                move |crew, mut sides| {
                    let held = sides.split_off(asked);
                    let sides = Arc::new([sides, held]);
                    let own = Arc::clone(&sides);
                    crew.each(
                        (0..1 << bits).collect(),
                        move |partition| match flag.load(Relaxed) {
                            true => None,
                            false => Some(work(&own, partition)),
                        },
                        move |_, found: Vec<Option<T>>| {
                            let mut to = to.lock().unwrap_or_else(PoisonError::into_inner);
                            *to = Some((sides, found));
                        },
                    );
                },
            );
        });
        check(flag)?;
        let done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
        let (sides, found) = done.expect("the last task leaves the results");
        let found: Vec<T> = found
            .into_iter()
            .map(|item| item.expect("uncancelled partition finished"))
            .collect();
        let sides = Arc::into_inner(sides).expect("no task is left that needs them");
        Ok((sides.map(Placed::all), found))
    }

    /// The table of the records that are looked for in a partition. `link` is told which one
    /// is the next with the key of another.
    fn table(
        &self,
        held: &[Divided<W>],
        partition: usize,
        link: impl FnMut(Entry, Entry),
    ) -> Table<W> {
        let count = count_in(held, partition);
        let mut keys = Vec::with_capacity(count + 1);
        let mut records = Vec::with_capacity(count);
        for part in held {
            keys.extend_from_slice(&part.keys[part.placed.range(partition)]);
            records.extend_from_slice(part.placed.in_partition(partition));
        }
        let is_same = |record, held| (self.is_same)((HELD, record), held);
        Table::new(keys, records, is_same, link)
    }

    /// The entry of `table` that each record that asks in a partition finds.
    fn find(&self, asked: &[Divided<W>], partition: usize, table: &Table<W>) -> Vec<u32> {
        let mut all = vec![0; count_in(asked, partition)];
        let mut rest = &mut *all;
        for part in asked {
            let keys = &part.keys[part.placed.range(partition)];
            let records = part.placed.in_partition(partition);
            let (own, after) = rest.split_at_mut(keys.len());
            let is_same = |nth: usize, held| (self.is_same)((ASKED, records[nth]), held);
            table.find(keys, is_same, own);
            if !self.is_exact {
                table.check(keys, is_same, own);
            }
            rest = after;
        }
        all
    }
}

/// How many records `parts` have in a partition.
fn count_in<W>(parts: &[Divided<W>], partition: usize) -> usize {
    let counts = parts.iter().map(|part| part.placed.range(partition).len());
    counts.sum()
}

/// Some records of a side with the numbers of their keys.
struct Divided<W> {
    keys: Vec<W>,
    placed: Placed,
}

/// Where some records of a side are that follow each other: those of each partition together,
/// and otherwise in their order.
struct Placed {
    /// The first of them, and how many there are.
    first: usize,
    count: usize,
    records: Vec<u32>,
    /// Where each partition starts, and the end of the last.
    starts: Vec<u32>,
    /// How many records of the side come before these in each partition.
    before: Vec<u32>,
}

impl<W: Word> Divided<W> {
    /// Divide the records from `first` on, which have these `keys`, into two to the power of
    /// `bits` partitions. Those whose key is `missing` are in none.
    fn new(first: usize, keys: &[W], missing: &[bool], bits: u32) -> Self {
        let partitions = 1 << bits;
        let partition = |key: &W| (key.spread() >> 1 >> (63 - bits)) as u16;
        let mut places: Vec<u16> = keys.iter().map(partition).collect();
        for (place, missing) in places.iter_mut().zip(missing) {
            // After all partitions.
            *place = if *missing { partitions as u16 } else { *place };
        }
        // Each start stands one place later than in the end, because writing the records of
        // a partition moves its start to its end, which is the start of the next one.
        let mut starts = vec![0; partitions + 3];
        for place in &places {
            starts[usize::from(*place) + 2] += 1;
        }
        let mut end = 0;
        for start in &mut starts {
            end += *start;
            *start = end;
        }
        let mut own = vec![W::default(); keys.len()];
        let mut records = vec![0; keys.len()];
        for ((place, key), record) in places.iter().zip(keys).zip(first as u32..) {
            let start = &mut starts[usize::from(*place) + 1];
            let at = *start as usize;
            *start += 1;
            own[at] = *key;
            records[at] = record;
        }
        starts.truncate(partitions + 1);
        Self {
            keys: own,
            placed: Placed {
                first,
                count: keys.len(),
                records,
                starts,
                before: Vec::new(),
            },
        }
    }
}

impl Placed {
    /// Those of all `parts` of a side, one after another.
    fn all<W>(parts: Vec<Divided<W>>) -> Vec<Self> {
        let mut before: Vec<u32> = Vec::new();
        let own = |part: Divided<W>| {
            let mut placed = part.placed;
            before.resize(placed.starts.len() - 1, 0);
            placed.before.clone_from(&before);
            for (before, own) in before.iter_mut().zip(placed.starts.windows(2)) {
                *before += own[1] - own[0];
            }
            placed
        };
        parts.into_iter().map(own).collect()
    }

    fn range(&self, partition: usize) -> Range<usize> {
        self.starts[partition] as usize..self.starts[partition + 1] as usize
    }

    /// The records that are in a partition.
    fn in_partition(&self, partition: usize) -> &[u32] {
        &self.records[self.range(partition)]
    }

    /// Do `with` for each record that is in a partition: with its place among these records,
    /// with the one of `all` that is about its partition, and with its place in that.
    #[inline(always)]
    fn each<T>(&self, all: &[T], mut with: impl FnMut(usize, &T, usize)) {
        for (partition, of) in all.iter().enumerate() {
            let own = self.in_partition(partition).iter();
            for (record, at) in own.zip(self.before[partition] as usize..) {
                with(*record as usize - self.first, of, at);
            }
        }
    }
}

/// One of the records that are looked for in a partition: which one of them, and which one of
/// the side.
#[derive(Clone, Copy)]
struct Entry {
    at: u32,
    record: u32,
}

/// The first record of each key in a partition.
struct Table<W> {
    /// Which of the entries below has a key first, at the place that the key gives or after
    /// it. A free place has the last entry, which stands for none.
    slots: Vec<u32>,
    keys: Vec<W>,
    /// [`NOWHERE`] for the last one.
    records: Vec<u32>,
}

/// So many keys are looked for together.
const TOGETHER: usize = 512;

impl<W: Word> Table<W> {
    /// The `records` with these `keys`, in order. `is_same` says whether two with the same
    /// number have the same key, and `link` is told of each record what the next one with
    /// its key is.
    fn new(
        mut keys: Vec<W>,
        mut records: Vec<u32>,
        is_same: impl Fn(u32, u32) -> bool,
        mut link: impl FnMut(Entry, Entry),
    ) -> Self {
        let none = keys.len() as u32;
        let size = (2 * keys.len()).next_power_of_two();
        let mut slots = vec![none; size];
        // From the last on, so that each is followed by the records after it.
        for (at, (key, &record)) in keys.iter().zip(&records).enumerate().rev() {
            let own = Entry {
                at: at as u32,
                record,
            };
            let mut place = key.spread() as usize & (size - 1);
            loop {
                let at = slots[place];
                if at == none {
                    break;
                }
                let record = records[at as usize];
                if keys[at as usize] == *key && is_same(own.record, record) {
                    link(own, Entry { at, record });
                    break;
                }
                place = (place + 1) & (size - 1);
            }
            slots[place] = own.at;
        }
        keys.push(W::default());
        records.push(NOWHERE);
        Self {
            slots,
            keys,
            records,
        }
    }

    /// The last entry, which stands for none.
    fn none(&self) -> u32 {
        self.records.len() as u32 - 1
    }

    /// The first place where `key` may be.
    #[inline(always)]
    fn place(&self, key: W) -> usize {
        key.spread() as usize & (self.slots.len() - 1)
    }

    /// Set each of `found` to the first entry with the same one of `keys`, or to the last
    /// entry when none has it. `is_same` says whether the record that asks for one of `keys`
    /// has the key of another record when the numbers of both are the same. When they may
    /// not be, [`Table::check`] has to follow.
    fn find(&self, keys: &[W], is_same: impl Fn(usize, u32) -> bool, found: &mut [u32]) {
        let none = self.none();
        let parts = keys.chunks(TOGETHER).zip(found.chunks_mut(TOGETHER));
        for (nth, (keys, found)) in (0..).step_by(TOGETHER).zip(parts) {
            // Whether a key is there at all is as hard to guess as a coin toss. The processor
            // would guess at every condition, so these loops have none.
            for (found, key) in found.iter_mut().zip(keys) {
                *found = self.slots[self.place(*key)];
            }
            let mut others = [0; TOGETHER];
            let mut count = 0;
            for (nth, (found, key)) in found.iter().zip(keys).enumerate() {
                let is_other = self.keys[*found as usize] != *key;
                others[count] = nth as u32;
                count += usize::from(is_other & (*found != none));
            }
            // A free place says that no record has the key. The others have one of another
            // key where they looked first.
            for at in others[..count].iter().map(|at| *at as usize) {
                found[at] = self.find_after(keys[at], |record| is_same(nth + at, record));
            }
        }
    }

    /// Look on for each of `keys` when the entry that was `found` for it only has the same
    /// number.
    fn check(&self, keys: &[W], is_same: impl Fn(usize, u32) -> bool, found: &mut [u32]) {
        for (nth, (found, key)) in found.iter_mut().zip(keys).enumerate() {
            let at = *found as usize;
            if *found != self.none() && !is_same(nth, self.records[at]) {
                *found = self.find_after(*key, |record| is_same(nth, record));
            }
        }
    }

    /// The first entry that has `key` at a place after the first where it may be, or the last
    /// one of all if none has.
    #[inline]
    fn find_after(&self, key: W, is_same: impl Fn(u32) -> bool) -> u32 {
        let none = self.none();
        let mut place = self.place(key);
        loop {
            place = (place + 1) & (self.slots.len() - 1);
            let at = self.slots[place];
            let has_key = || self.keys[at as usize] == key && is_same(self.records[at as usize]);
            if at == none || has_key() {
                return at;
            }
        }
    }
}

/// What the records that ask in a partition found.
struct Lists {
    /// Which entry each of them found. One more than there are when it found none.
    found: Vec<u32>,
    /// For each entry, where the records that found it start below, and how many they are.
    lists: Vec<(u32, u32)>,
    records: Vec<u32>,
    /// How many found one.
    matched: usize,
    /// Whether two entries have the same key.
    is_repeated: bool,
}

impl Lists {
    /// `found` is what each of the records `asked` found among `entries` entries. `next` has
    /// the next one with the same key for each of these, or nothing when all are different.
    fn new<'a>(
        found: Vec<u32>,
        asked: impl Iterator<Item = &'a [u32]>,
        entries: usize,
        next: &[u32],
    ) -> Self {
        // One more list is that of the records that found nothing.
        let mut lists = vec![(0, 0); entries + 1];
        for found in &found {
            lists[*found as usize].1 += 1;
        }
        let mut start = 0;
        for list in &mut lists {
            let count = std::mem::take(&mut list.1);
            list.0 = start;
            start += count;
        }
        let mut records = vec![0; found.len()];
        for (found, record) in found.iter().zip(asked.flatten()) {
            let (start, count) = &mut lists[*found as usize];
            records[(*start + *count) as usize] = *record;
            *count += 1;
        }
        let matched = lists.pop().map_or(0, |(start, _)| start as usize);
        for (at, next) in next.iter().enumerate() {
            if *next != NOWHERE {
                lists[*next as usize] = lists[at];
            }
        }
        Self {
            found,
            lists,
            records,
            matched,
            is_repeated: !next.is_empty(),
        }
    }
}

/// The records of the first side that have the key of each one of the second.
pub(super) struct Matched {
    sides: [Vec<Placed>; 2],
    partitions: Vec<Lists>,
    _memory: MemoryReservation,
}

impl Matched {
    /// How many pairs of records have the same key.
    pub(super) fn count(&self) -> usize {
        let lists = self.partitions.iter().flat_map(|of| &of.lists);
        lists.map(|(_, count)| *count as usize).sum()
    }

    /// Most records of the first side that have the key of one of the second.
    pub(super) fn largest(&self) -> usize {
        let lists = self.partitions.iter().flat_map(|of| &of.lists);
        lists.map(|(_, count)| *count as usize).max().unwrap_or(0)
    }

    /// How many records of the first side have the key of none of the second.
    pub(super) fn missed(&self) -> usize {
        let all: usize = self.sides[ASKED].iter().map(|part| part.count).sum();
        let matched: usize = self.partitions.iter().map(|of| of.matched).sum();
        all - matched
    }

    /// Whether two records of the second side have the same key.
    pub(super) fn is_repeated(&self) -> bool {
        self.partitions.iter().any(|of| of.is_repeated)
    }

    /// How many parts each side has.
    pub(super) fn parts(&self) -> [usize; 2] {
        self.sides.each_ref().map(Vec::len)
    }

    /// For each record in a part of the second side, those of the first with its key.
    pub(super) fn lists_of(&self, part: usize) -> PartLists {
        let part = &self.sides[HELD][part];
        let mut counts = vec![0; part.count];
        part.each(&self.partitions, |place, of, at| {
            counts[place] = of.lists[at].1;
        });
        if counts.iter().all(|count| *count < 2) {
            let mut single = vec![NOWHERE; part.count];
            part.each(&self.partitions, |place, of, at| {
                let (start, count) = of.lists[at];
                if count > 0 {
                    single[place] = of.records[start as usize];
                }
            });
            return PartLists::Single(single);
        }
        let mut end = 0;
        let mut starts = Vec::with_capacity(part.count);
        for count in &counts {
            starts.push(end);
            end += *count as usize;
        }
        let mut all = vec![0; end];
        part.each(&self.partitions, |place, of, at| {
            let (start, count) = of.lists[at];
            let records = &of.records[start as usize..][..count as usize];
            for (to, record) in all[starts[place]..].iter_mut().zip(records) {
                *to = *record;
            }
        });
        PartLists::Many(counts, all)
    }

    /// The records in a part of the first side that have the key of none of the second.
    pub(super) fn missed_of(&self, part: usize) -> Vec<u32> {
        let part = &self.sides[ASKED][part];
        let mut is_missed = vec![true; part.count];
        part.each(&self.partitions, |place, of, at| {
            is_missed[place] = of.found[at] as usize == of.lists.len();
        });
        // Every record is written, and the next one over it if it is not missed.
        let mut missed = vec![0; part.count];
        let mut count = 0;
        for (record, is_missed) in (part.first as u32..).zip(is_missed) {
            missed[count] = record;
            count += usize::from(is_missed);
        }
        missed.truncate(count);
        missed
    }
}

#[cfg(test)]
mod tests {
    use super::super::matched::MatchLists;
    use super::*;
    use crate::columns::{Building, Cell};
    use crate::model::Policy;
    use std::collections::{HashMap, HashSet};

    /// The keys with these `numbers`, of which -1 stands for one that is missing.
    fn keys(kind: usize, numbers: &[i64]) -> Vec<Vector> {
        let parts = |n: i64| match kind {
            0 => vec![format!("{n}")],
            1 => vec![format!("record {n:08}"), "the same".into()],
            2 => vec![format!("a text of more bytes {n}"), format!("{}", n % 7)],
            _ => vec![],
        };
        let mut columns: Vec<_> = parts(0).iter().map(|_| Building::default()).collect();
        columns.push(Building::default());
        for &number in numbers {
            let texts = parts(number);
            let cells = texts.iter().map(|text| Cell::String(text));
            for (column, cell) in columns.iter_mut().zip(cells.chain([Cell::Int64(number)])) {
                let cell = if number == -1 { Cell::Null } else { cell };
                column.push(cell).unwrap();
            }
        }
        let columns = columns.into_iter().map(Building::finish);
        columns.map(|column| Vector::of(Arc::new(column))).collect()
    }

    #[test]
    fn each_record_finds_the_first_with_its_key_and_the_others() {
        let mut state = 3u64;
        let mut below = |most: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            (state >> 33) as usize % most
        };
        let size = part_of(MATCHED_ROWS);
        for round in 0..48 {
            let sizes = [[50_000, 20_000], [300, 200], [40_000, 30], [100, 30_000]];
            let [asked, held] = sizes[round % 4];
            // Some keys repeat, and some are only on one side.
            let most = [held, held * 4][round / 4 % 2];
            let mut side = |count: usize| -> Vec<i64> {
                let number = |_| match below(40) {
                    0 => -1,
                    _ => below(most) as i64,
                };
                (0..count).map(number).collect()
            };
            let numbers = [side(asked), side(held)];
            let mut expected: HashMap<i64, Vec<u32>> = HashMap::new();
            for (number, record) in numbers[1].iter().zip(0..) {
                expected.entry(*number).or_default().push(record);
            }
            expected.remove(&-1);
            let columns = [0, 1].map(|nth| keys(round % 5 % 4, &numbers[nth]));
            let sides = [(&*columns[0], asked), (&*columns[1], held)];
            // Without memory to divide the records, one table of all of them does.
            for engine_bytes in [100 << 20, 1_000_000] {
                let policy = serde_json::json!({
                    "allowed_read_roots": [], "allowed_output_roots": [],
                    "limits": {"engine_bytes": engine_bytes},
                });
                let policy: Policy = serde_json::from_value(policy).unwrap();
                let flag = AtomicBool::new(false);
                let control = RunControl::new(&flag, &policy);
                let search = search(sides, 3, &control).unwrap().unwrap();
                let starts = (0..asked).step_by(size);
                let parts = starts.map(|from| from..asked.min(from + size));
                let firsts: Vec<u32> = parts.flat_map(|part| search.firsts(part)).collect();
                assert_eq!(firsts, search.firsts(0..asked));
                for (number, mut found) in numbers[0].iter().zip(firsts) {
                    let expected = expected.get(number).map_or(&[][..], |all| all);
                    if found != NOWHERE {
                        assert_eq!(search.links.count(found) as usize, expected.len());
                    }
                    for record in expected {
                        assert_eq!(found, *record, "round {round}: {number}");
                        found = search.links.next(found);
                    }
                    assert_eq!(found, NOWHERE, "round {round}: {number}");
                }
                let largest = expected.values().map(Vec::len).max().unwrap_or(1);
                assert_eq!(search.links.largest(), largest);
            }
            // Without memory for even one table, search reports that it does not fit.
            let tiny: Policy = serde_json::from_value(serde_json::json!({
                "allowed_read_roots": [], "allowed_output_roots": [],
                "limits": {"engine_bytes": 1},
            }))
            .unwrap();
            let flag = AtomicBool::new(false);
            let control = RunControl::new(&flag, &tiny);
            assert!(search(sides, 3, &control).unwrap().is_none());
            if !are_many(held) {
                continue;
            }
            let policy = serde_json::json!({"allowed_read_roots": [], "allowed_output_roots": []});
            let policy: Policy = serde_json::from_value(policy).unwrap();
            let flag = AtomicBool::new(false);
            let control = RunControl::new(&flag, &policy);
            // Without repeated keys on the second side, too.
            let unique: Vec<i64> = (0..held as i64).map(|n| (n * 7919) % held as i64).collect();
            for held_numbers in [&numbers[1], &unique] {
                let held_columns = keys(round % 5 % 4, held_numbers);
                let sides = [sides[0], (&*held_columns, held)];
                let matched = matched(sides, 3, &control).unwrap().unwrap();
                let mut lists: HashMap<i64, Vec<u32>> = HashMap::new();
                for (number, record) in numbers[0].iter().zip(0..) {
                    lists.entry(*number).or_default().push(record);
                }
                lists.remove(&-1);
                let lists = held_numbers.iter().map(|number| lists.get(number));
                let lists: Vec<&[u32]> =
                    lists.map(|list| list.map_or(&[][..], |all| all)).collect();
                let [asked_parts, held_parts] = matched.parts();
                let found = (0..held_parts).map(|part| matched.lists_of(part)).collect();
                let found = MatchLists::join(found, held);
                assert!(found.iter().eq(lists.iter().copied()), "round {round}");
                assert_eq!(matched.count(), found.total());
                assert_eq!(
                    matched.largest(),
                    lists.iter().map(|list| list.len()).max().unwrap()
                );
                let known: HashSet<i64> = held_numbers.iter().copied().collect();
                let missed = numbers[0].iter().zip(0..);
                let missed = missed.filter(|(number, _)| **number == -1 || !known.contains(number));
                let missed: Vec<u32> = missed.map(|(_, record)| record).collect();
                assert_eq!(matched.missed(), missed.len());
                let parts = (0..asked_parts).flat_map(|part| matched.missed_of(part));
                assert!(parts.eq(missed), "round {round}");
                assert_eq!(matched.is_repeated(), !std::ptr::eq(held_numbers, &unique));
            }
        }
    }

    #[test]
    fn keys_with_hash_collisions_still_match() {
        // Every number takes the same place, however different it is.
        #[derive(Clone, Copy, PartialEq, Eq, Default)]
        struct Unlucky(u64);
        impl Word for Unlucky {
            fn set(&mut self, _: usize, bits: u64) {
                self.0 = bits;
            }
            fn spread(self) -> u64 {
                5
            }
        }
        let table = |count: u64| {
            let keys = (0..count).map(Unlucky).collect();
            let records = (0..count as u32).map(|at| at + 1000).collect();
            Table::new(keys, records, |_, _| true, |_, _| {})
        };
        let few = table(100);
        // Another key with the same number is passed over.
        let find = |is_same: &dyn Fn(usize, u32) -> bool| {
            let keys: Vec<Unlucky> = (0..2000).rev().map(Unlucky).collect();
            let mut found = vec![0; keys.len()];
            few.find(&keys, is_same, &mut found);
            few.check(&keys, is_same, &mut found);
            let records = found.into_iter().map(|at| few.records[at as usize]);
            records.rev().collect::<Vec<_>>()
        };
        let all = find(&|nth, record| nth + record as usize == 1999 + 1000);
        assert!(all[..100].iter().copied().eq(1000..1100));
        assert!(all[100..].iter().all(|record| *record == NOWHERE));
        let all = find(&|_, record| record % 2 == 0);
        for (nth, record) in all[..100].iter().enumerate() {
            let is_even = nth % 2 == 0;
            assert_eq!(*record, if is_even { nth as u32 + 1000 } else { NOWHERE });
        }
        // What stands after the last key is no key, though it looks like one.
        let mut found = [7];
        let none = table(0);
        none.find(&[Unlucky(0)], |_, _| true, &mut found);
        assert_eq!((found, &*none.records), ([0], &[NOWHERE][..]));
    }
}
