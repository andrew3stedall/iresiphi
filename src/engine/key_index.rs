//! Finds the right records of a relationship by their key. The index holds positions
//! and hashes only: a key is compared where its record holds it.
//!
//! Large tables are split into independent hash shards so several threads can hash
//! keys and fill the hash tables without locking per key while preserving source order.
//!
//! What a build allocates for the records is reserved first, so a build that the run's
//! memory limit cannot hold stops before it takes the memory.
use super::{batches::LINE_CHUNK, check, pairs::Sides};
use crate::admission::MemoryReservation;
use crate::model::*;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Right-side records below which building on several threads is not worth it.
const PARALLEL_BUILD: usize = 8192;
/// Top hash bits selecting a shard; disjoint from the bits used by [`tag`].
const SHARD_BITS: u32 = 5;
const SHARDS: usize = 1 << SHARD_BITS;
const SHARD_SHIFT: u32 = 64 - SHARD_BITS;

/// The positions of the right records of each key, in source order.
pub(super) struct KeyIndex {
    hashing: ahash::RandomState,
    shard_mask: usize,
    shards: Vec<Shard>,
    /// Most records that share one key.
    pub(super) largest: usize,
}

/// What building an index came to.
pub(super) enum Built {
    Index(KeyIndex),
    /// The memory pool cannot hold what the build needs.
    Unfit,
}

/// Why a build stopped early.
enum Stop {
    Unfit,
    Failed(Box<Error>),
}

impl From<Error> for Stop {
    fn from(err: Error) -> Self {
        Self::Failed(Box::new(err))
    }
}

type Building<T> = std::result::Result<T, Stop>;

/// An empty vector with room for `capacity` items, reserved before it is allocated.
fn counted_vec<T>(reservation: &MemoryReservation, capacity: usize) -> Building<Vec<T>> {
    reserve_items::<T>(reservation, capacity)?;
    Ok(Vec::with_capacity(capacity))
}

/// Push to a vector of [`counted_vec`]. A full one doubles, reserving the added room
/// first.
fn counted_push<T>(reservation: &MemoryReservation, items: &mut Vec<T>, item: T) -> Building<()> {
    if items.len() == items.capacity() {
        let added = items.capacity().max(4);
        reserve_items::<T>(reservation, added)?;
        items.reserve_exact(added);
    }
    items.push(item);
    Ok(())
}

fn reserve_items<T>(reservation: &MemoryReservation, count: usize) -> Building<()> {
    reservation
        .try_grow(count.saturating_mul(size_of::<T>()))
        .map_err(|_| Stop::Unfit)
}

/// Drop a vector of [`counted_vec`] and give its memory back.
fn release<T>(reservation: &MemoryReservation, items: Vec<T>) {
    let bytes = items.capacity() * size_of::<T>();
    drop(items);
    reservation.shrink(bytes);
}

struct Shard {
    /// Open addressing over the keys, with at most two in three slots taken.
    slots: Vec<Slot>,
    /// For each key, where its positions start, and the end of the last.
    starts: Vec<u32>,
    /// Positions of the right records, those of one key together.
    positions: Vec<u32>,
    /// Most records that share one key in this shard.
    largest: usize,
}

impl Shard {
    fn empty() -> Self {
        Self {
            slots: Vec::new(),
            starts: Vec::new(),
            positions: Vec::new(),
            largest: 0,
        }
    }

    fn keys(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }
}

/// Slots of a table with room for the keys of `records` records.
fn slot_count(records: usize) -> usize {
    (records + records / 2 + 1).next_power_of_two()
}

/// One key of the index, or [`EMPTY`].
#[derive(Clone, Copy)]
struct Slot {
    /// Hash bits below the shard selector, so that few different keys are compared.
    tag: u32,
    key: u32,
}

const EMPTY: Slot = Slot {
    tag: 0,
    key: u32::MAX,
};

impl KeyIndex {
    /// Index the right side of `sides` by its keys, on up to `threads` threads. A record
    /// with a null key is left out, because nothing matches it.
    ///
    /// `reservation` starts empty and grows before each allocation. It ends at
    /// [`KeyIndex::bytes`]. After any other outcome the caller frees it.
    pub(super) fn build(
        sides: &Sides<'_>,
        threads: usize,
        reservation: &MemoryReservation,
        cancel: &AtomicBool,
    ) -> Result<Built> {
        let hashing = ahash::RandomState::new();
        let built = if threads < 2 || sides.right.len() < PARALLEL_BUILD {
            build_single(sides, hashing, reservation, cancel)
        } else {
            build_sharded(sides, hashing, threads, reservation, cancel)
        };
        match built {
            Ok(index) => Ok(Built::Index(index)),
            Err(Stop::Unfit) => Ok(Built::Unfit),
            Err(Stop::Failed(err)) => Err(*err),
        }
    }

    /// The index of `sides`, for a test in which memory does not matter.
    #[cfg(test)]
    pub(super) fn build_unlimited(sides: &Sides<'_>, cancel: &AtomicBool) -> Self {
        let pool = std::sync::Arc::new(crate::admission::MemoryPool::new(usize::MAX));
        match Self::build(
            sides,
            crate::parallel::workers(),
            &pool.reserve("test index"),
            cancel,
        )
        .unwrap()
        {
            Built::Index(index) => index,
            Built::Unfit => panic!("an unlimited pool holds every index"),
        }
    }

    /// The right records whose key equals that of left record `i`, if any. `sides` has
    /// the right side and the right keys that the index was built from.
    pub(super) fn equal(&self, sides: &Sides<'_>, i: usize) -> Result<Option<&[u32]>> {
        let left = sides.left_key(i);
        let Some(hash) = crate::scalar::key_hash(&self.hashing, &left)? else {
            return Ok(None);
        };
        let shard = &self.shards[shard_of(hash, self.shard_mask)];
        if shard.slots.is_empty() {
            return Ok(None);
        }
        let (_, found) = probe(&shard.slots, hash, |key| {
            let first = shard.positions[shard.starts[key] as usize];
            crate::scalar::same_key(&left, &sides.right_key(first as usize))
        })?;
        Ok(found.map(|key| {
            let range = shard.starts[key] as usize..shard.starts[key + 1] as usize;
            &shard.positions[range]
        }))
    }

    /// Most memory that building an index of `records` records on one thread reserves at
    /// any moment, whatever their keys. The shard and the slots are held throughout, and
    /// so are `key_of` and, once made, `starts` and `next`. Beside those, [`places`]
    /// holds `keys` and later `positions`, never both. `keys` has room for at most as many
    /// items as the next power of two, of eight bytes each, and `positions` for one of
    /// four bytes per record, so counting `keys` covers both. Each is largest when every
    /// record has a key of its own, and that is what this counts.
    pub(super) fn most_build_bytes(records: usize) -> usize {
        let numbers = |count: usize| count.saturating_mul(size_of::<u32>());
        // A vector of `counted_push` has room for four items, and then doubles.
        let keys = records.next_power_of_two().max(4);
        size_of::<Shard>()
            .saturating_add(slot_count(records).saturating_mul(size_of::<Slot>()))
            .saturating_add(keys.saturating_mul(size_of::<(u32, u32)>()))
            .saturating_add(numbers(records))
            .saturating_add(numbers(records + 1))
            .saturating_add(numbers(records))
    }

    /// Whether it was built on several threads.
    pub(super) fn is_sharded(&self) -> bool {
        self.shards.len() > 1
    }

    /// Memory the index would hold if one thread had built it of the same `records`
    /// records.
    pub(super) fn bytes_in_one_shard(&self, records: usize) -> usize {
        let keys: usize = self.shards.iter().map(Shard::keys).sum();
        let positions: usize = self.shards.iter().map(|s| s.positions.len()).sum();
        size_of::<Shard>()
            + slot_count(records) * size_of::<Slot>()
            + (keys + 1 + positions) * size_of::<u32>()
    }

    /// Memory the index holds.
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.shards.as_slice())
            + self
                .shards
                .iter()
                .map(|shard| {
                    std::mem::size_of_val(shard.slots.as_slice())
                        + std::mem::size_of_val(shard.starts.as_slice())
                        + std::mem::size_of_val(shard.positions.as_slice())
                })
                .sum::<usize>()
    }
}

fn tag(hash: u64) -> u32 {
    (hash >> (SHARD_SHIFT - 32)) as u32
}

fn shard_of(hash: u64, mask: usize) -> usize {
    ((hash >> SHARD_SHIFT) as usize) & mask
}

fn build_single(
    sides: &Sides<'_>,
    hashing: ahash::RandomState,
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Building<KeyIndex> {
    let mut shards = counted_vec(reservation, 1)?;
    shards.push(build_whole(sides, &hashing, reservation, cancel)?);
    Ok(KeyIndex {
        hashing,
        shard_mask: 0,
        largest: shards[0].largest,
        shards,
    })
}

/// Where the positions of the records of each key go.
struct Places {
    /// As in [`Shard`].
    starts: Vec<u32>,
    /// Where the next position of each key goes.
    next: Vec<u32>,
    /// Room for every position.
    positions: Vec<u32>,
    /// Most records that share one key.
    largest: usize,
}

/// Lay out the positions of `keys`, which are the first record of each key and how many
/// have it.
fn places(keys: Vec<(u32, u32)>, reservation: &MemoryReservation) -> Building<Places> {
    let mut starts = counted_vec(reservation, keys.len() + 1)?;
    let mut end = 0;
    starts.push(0);
    for &(_, count) in &keys {
        end += count;
        starts.push(end);
    }
    let largest = keys.iter().map(|(_, count)| *count).max().unwrap_or(0) as usize;
    let mut next: Vec<u32> = counted_vec(reservation, keys.len())?;
    next.extend_from_slice(&starts[..keys.len()]);
    release(reservation, keys);
    let mut positions = counted_vec(reservation, end as usize)?;
    positions.resize(end as usize, 0);
    Ok(Places {
        starts,
        next,
        positions,
        largest,
    })
}

/// Index every record in one shard.
fn build_whole(
    sides: &Sides<'_>,
    hashing: &ahash::RandomState,
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Building<Shard> {
    let records = sides.right.len();
    if records == 0 {
        return Ok(Shard::empty());
    }
    let slot_count = slot_count(records);
    let mut slots = counted_vec(reservation, slot_count)?;
    slots.resize(slot_count, EMPTY);
    // The first record of each key, and how many have it.
    let mut keys: Vec<(u32, u32)> = counted_vec(reservation, 0)?;
    // The key of each record.
    let mut key_of = counted_vec(reservation, records)?;
    key_of.resize(records, EMPTY.key);
    for (i, key_of) in key_of.iter_mut().enumerate() {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let right = sides.right_key(i);
        let Some(hash) = crate::scalar::key_hash(hashing, &right)? else {
            continue;
        };
        let (at, found) = probe(&slots, hash, |key| {
            crate::scalar::same_key(&right, &sides.right_key(keys[key].0 as usize))
        })?;
        *key_of = match found {
            Some(key) => {
                keys[key].1 += 1;
                key as u32
            }
            None => {
                let key = keys.len() as u32;
                slots[at] = Slot {
                    tag: tag(hash),
                    key,
                };
                counted_push(reservation, &mut keys, (i as u32, 1))?;
                key
            }
        };
    }
    let Places {
        starts,
        mut next,
        mut positions,
        largest,
    } = places(keys, reservation)?;
    for (i, &key) in key_of
        .iter()
        .enumerate()
        .filter(|(_, key)| **key != EMPTY.key)
    {
        let next = &mut next[key as usize];
        positions[*next as usize] = i as u32;
        *next += 1;
    }
    release(reservation, next);
    release(reservation, key_of);
    Ok(Shard {
        slots,
        starts,
        positions,
        largest,
    })
}

type ShardBuckets = [Vec<(u32, u64)>; SHARDS];

/// Hash every right record in `range` and partition non-null entries into shard
/// buckets in source order. Records the earliest failing index in `failed_at` so
/// later chunks can stop instead of outrunning an earlier error. A chunk without memory
/// to go on fails at the record it reached.
fn hash_range(
    sides: &Sides<'_>,
    hashing: &ahash::RandomState,
    range: std::ops::Range<usize>,
    failed_at: &AtomicUsize,
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Building<ShardBuckets> {
    let per_bucket = range.len() / SHARDS + 16;
    let mut buckets = ShardBuckets::default();
    for bucket in &mut buckets {
        *bucket = counted_vec(reservation, per_bucket).inspect_err(|_| {
            failed_at.fetch_min(range.start, Ordering::Relaxed);
        })?;
    }
    for i in range {
        if i % LINE_CHUNK == 0 {
            if i >= failed_at.load(Ordering::Relaxed) {
                return Ok(buckets);
            }
            check(cancel)?;
        }
        let right = sides.right_key(i);
        let hash = match crate::scalar::key_hash(hashing, &right) {
            Ok(Some(hash)) => hash,
            Ok(None) => continue,
            Err(err) => {
                failed_at.fetch_min(i, Ordering::Relaxed);
                return Err(err.into());
            }
        };
        let bucket = &mut buckets[(hash >> SHARD_SHIFT) as usize];
        counted_push(reservation, bucket, (i as u32, hash)).inspect_err(|_| {
            failed_at.fetch_min(i, Ordering::Relaxed);
        })?;
    }
    Ok(buckets)
}

fn build_shard(
    sides: &Sides<'_>,
    buckets: Vec<Vec<(u32, u64)>>,
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Building<Shard> {
    let records: usize = buckets.iter().map(Vec::len).sum();
    if records == 0 {
        return Ok(Shard::empty());
    }
    let slot_count = slot_count(records);
    let mut slots = counted_vec(reservation, slot_count)?;
    slots.resize(slot_count, EMPTY);
    let mut keys: Vec<(u32, u32)> = counted_vec(reservation, 0)?;
    let mut key_of = counted_vec(reservation, records)?;
    let mut seen = 0usize;
    for bucket in &buckets {
        for &(row, hash) in bucket {
            if seen % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            seen += 1;
            let mut right = None;
            let (at, found) = probe(&slots, hash, |key| {
                let right = right.get_or_insert_with(|| sides.right_key(row as usize));
                crate::scalar::same_key(right, &sides.right_key(keys[key].0 as usize))
            })?;
            let key = match found {
                Some(key) => {
                    keys[key].1 += 1;
                    key as u32
                }
                None => {
                    let key = keys.len() as u32;
                    slots[at] = Slot {
                        tag: tag(hash),
                        key,
                    };
                    counted_push(reservation, &mut keys, (row, 1))?;
                    key
                }
            };
            key_of.push(key);
        }
    }
    let Places {
        starts,
        mut next,
        mut positions,
        largest,
    } = places(keys, reservation)?;
    let mut idx = 0usize;
    for bucket in buckets {
        for &(row, _) in &bucket {
            let key = key_of[idx] as usize;
            idx += 1;
            let slot = &mut next[key];
            positions[*slot as usize] = row;
            *slot += 1;
        }
        release(reservation, bucket);
    }
    release(reservation, next);
    release(reservation, key_of);
    Ok(Shard {
        slots,
        starts,
        positions,
        largest,
    })
}

fn build_sharded(
    sides: &Sides<'_>,
    hashing: ahash::RandomState,
    threads: usize,
    reservation: &MemoryReservation,
    cancel: &AtomicBool,
) -> Building<KeyIndex> {
    let records = sides.right.len();
    if records == 0 {
        return build_single(sides, hashing, reservation, cancel);
    }
    let chunks = threads.min(records).max(1);
    let chunk_size = records.div_ceil(chunks);
    let chunk_range = |c: usize| (c * chunk_size).min(records)..((c + 1) * chunk_size).min(records);
    let failed_at = AtomicUsize::new(usize::MAX);
    let per_chunk = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(chunks);
        let mut unspawned = Vec::new();
        handles.push(None);
        for c in 1..chunks {
            let range = chunk_range(c);
            let hashing_ref = &hashing;
            let failed_ref = &failed_at;
            match crate::parallel::spawn(scope, move || {
                hash_range(sides, hashing_ref, range, failed_ref, reservation, cancel)
            }) {
                Some(handle) => handles.push(Some(handle)),
                None => {
                    handles.push(None);
                    unspawned.push(c);
                }
            }
        }
        let mut results: Vec<Option<Building<ShardBuckets>>> = (0..chunks).map(|_| None).collect();
        results[0] = Some(hash_range(
            sides,
            &hashing,
            chunk_range(0),
            &failed_at,
            reservation,
            cancel,
        ));
        for c in unspawned {
            results[c] = Some(hash_range(
                sides,
                &hashing,
                chunk_range(c),
                &failed_at,
                reservation,
                cancel,
            ));
        }
        for (c, handle) in handles.into_iter().enumerate() {
            if let Some(handle) = handle {
                let res = match handle.join() {
                    Ok(res) => res,
                    Err(panic) => std::panic::resume_unwind(panic),
                };
                results[c] = Some(res);
            }
        }
        // The first chunk that stopped decides, as every chunk before it is complete.
        let mut per_chunk = Vec::with_capacity(chunks);
        for res in results {
            per_chunk.push(res.expect("every chunk ran")?);
        }
        Ok::<_, Stop>(per_chunk)
    })?;

    let mut shard_inputs: Vec<(usize, Vec<Vec<(u32, u64)>>)> = (0..SHARDS)
        .map(|s| (s, Vec::with_capacity(chunks)))
        .collect();
    for buckets in per_chunk {
        for (shard, bucket) in buckets.into_iter().enumerate() {
            if bucket.is_empty() {
                release(reservation, bucket);
            } else {
                shard_inputs[shard].1.push(bucket);
            }
        }
    }
    // Start the largest shards first so skewed keys do not tail after small shards.
    shard_inputs
        .sort_by_key(|(_, buckets)| std::cmp::Reverse(buckets.iter().map(Vec::len).sum::<usize>()));
    let queue = Mutex::new(shard_inputs.into_iter());
    let stop = AtomicBool::new(false);
    let worker = || -> Building<Vec<(usize, Shard)>> {
        let mut built = Vec::new();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Err(err) = check(cancel) {
                stop.store(true, Ordering::Relaxed);
                return Err(err.into());
            }
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((shard_id, buckets)) = next else {
                break;
            };
            match build_shard(sides, buckets, reservation, cancel) {
                Ok(shard) => built.push((shard_id, shard)),
                Err(stopped) => {
                    stop.store(true, Ordering::Relaxed);
                    return Err(stopped);
                }
            }
        }
        Ok(built)
    };

    let worker_results = std::thread::scope(|scope| {
        let handles: Vec<_> = (1..threads)
            .filter_map(|_| crate::parallel::spawn(scope, worker))
            .collect();
        let mut all = Vec::with_capacity(handles.len() + 1);
        all.push(worker());
        for handle in handles {
            let res = match handle.join() {
                Ok(res) => res,
                Err(panic) => std::panic::resume_unwind(panic),
            };
            all.push(res);
        }
        all
    });

    let mut shards: Vec<Shard> = counted_vec(reservation, SHARDS)?;
    shards.resize_with(SHARDS, Shard::empty);
    for res in worker_results {
        for (shard_id, shard) in res? {
            shards[shard_id] = shard;
        }
    }
    let largest = shards.iter().map(|s| s.largest).max().unwrap_or(0);
    Ok(KeyIndex {
        hashing,
        shard_mask: SHARDS - 1,
        shards,
        largest,
    })
}

/// Look for a key of this hash that `same` accepts. Gives the slot where the search
/// ended, which is empty when there is none, and the key.
fn probe(
    slots: &[Slot],
    hash: u64,
    mut same: impl FnMut(usize) -> Result<bool>,
) -> Result<(usize, Option<usize>)> {
    let mask = slots.len() - 1;
    let mut at = hash as usize & mask;
    loop {
        let slot = slots[at];
        if slot.key == EMPTY.key {
            return Ok((at, None));
        }
        if slot.tag == tag(hash) && same(slot.key as usize)? {
            return Ok((at, Some(slot.key as usize)));
        }
        at = (at + 1) & mask;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::MemoryPool;
    use crate::held::{HeldRows, HeldView, KeyTable};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn unlimited() -> MemoryReservation {
        Arc::new(MemoryPool::new(usize::MAX)).reserve("test index")
    }

    fn index(built: Result<Built>) -> KeyIndex {
        match built.unwrap() {
            Built::Index(index) => index,
            Built::Unfit => panic!("the pool should hold the index"),
        }
    }

    /// Records with three keys of few values each, so that many share a key. Some have
    /// a null key, and equal decimals are written in different ways.
    fn rows(count: usize, names: [&str; 3]) -> Vec<Row> {
        let row = |i: usize| {
            let code = if i % 11 == 0 {
                Value::Null
            } else {
                let value = format!("code {}", i % 5).into();
                Value::String { value }
            };
            let amount = Value::Decimal {
                value: ["1.5", "1.50", "01.5", "2", "-0.0", "0"][i % 6].into(),
            };
            let number = Value::Int64 {
                value: (i % 7).to_string().into(),
            };
            Row {
                fields: names
                    .map(String::from)
                    .into_iter()
                    .zip([code, amount, number])
                    .collect(),
                raw: Default::default(),
                reference: SourceReference {
                    source: "s".into(),
                    binding: "b".into(),
                    fingerprint: "f".into(),
                    location: format!("record:{i}"),
                },
            }
        };
        (0..count).map(row).collect()
    }

    fn packed(rows: &[Row]) -> HeldRows {
        let mut table = KeyTable::new(Arc::new(rows[0].fields.keys().cloned().collect()));
        for row in rows {
            let mut encoded = Vec::new();
            crate::spill::encode_key(&mut encoded, row, table.names());
            table.push(&encoded, &row.reference).unwrap();
        }
        HeldRows::Keys(table)
    }

    #[test]
    fn the_index_finds_every_record_with_an_equal_key_in_source_order() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["code", "amount", "number"], "to_keys": ["to_code", "price", "line"],
        }))
        .unwrap();
        let left = rows(300, ["code", "amount", "number"]);
        let right = rows(2000, ["to_code", "price", "line"]);
        let key = |row: &Row, names: &[Key]| {
            let values = names.iter().map(|key| &row.fields[key.name.as_str()]);
            crate::scalar::canonical_key(values).unwrap()
        };
        let mut expected: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (i, row) in right.iter().enumerate() {
            if let Some(key) = key(row, &rel.to_keys) {
                expected.entry(key).or_default().push(i as u32);
            }
        }
        let cancel = AtomicBool::new(false);
        let whole = (
            HeldRows::Whole(left.clone()),
            HeldRows::Whole(right.clone()),
        );
        for (a, b) in [&whole, &(packed(&left), packed(&right))] {
            let (a, b) = (HeldView::Borrowed(a), HeldView::Borrowed(b));
            let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
            let index = KeyIndex::build_unlimited(&sides, &cancel);
            let largest = expected.values().map(Vec::len).max().unwrap();
            assert_eq!(index.largest, largest);
            for (i, row) in left.iter().enumerate() {
                let wanted = key(row, &rel.from_keys).and_then(|key| expected.get(&key));
                let found = index.equal(&sides, i).unwrap();
                assert_eq!(found, wanted.map(Vec::as_slice), "record {i}");
            }
        }
    }

    #[test]
    fn parallel_sharded_build_matches_single_threaded_across_thread_counts_and_packed_tables() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["code", "amount", "number"], "to_keys": ["to_code", "price", "line"],
        }))
        .unwrap();
        let left = rows(200, ["code", "amount", "number"]);
        let right = rows(PARALLEL_BUILD + 500, ["to_code", "price", "line"]);
        let cancel = AtomicBool::new(false);
        let whole = (
            HeldRows::Whole(left.clone()),
            HeldRows::Whole(right.clone()),
        );
        let packed_pair = (packed(&left), packed(&right));
        for (a, b) in [&whole, &packed_pair] {
            let (a, b) = (HeldView::Borrowed(a), HeldView::Borrowed(b));
            let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
            let baseline = index(KeyIndex::build(&sides, 1, &unlimited(), &cancel));
            assert_eq!(baseline.shards.len(), 1);
            for threads in [4, 6] {
                let index = index(KeyIndex::build(&sides, threads, &unlimited(), &cancel));
                assert_eq!(index.shards.len(), SHARDS);
                assert_eq!(index.largest, baseline.largest);
                assert!(index.bytes() > 0);
                for i in 0..left.len() {
                    assert_eq!(
                        index.equal(&sides, i).unwrap(),
                        baseline.equal(&sides, i).unwrap(),
                        "threads={threads} record={i}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_build_reserves_what_it_allocates_and_stops_when_the_pool_is_too_small() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["number"], "to_keys": ["line"],
        }))
        .unwrap();
        let records = PARALLEL_BUILD + 500;
        let left = HeldRows::Whole(rows(1, ["code", "amount", "number"]));
        let right = HeldRows::Whole(rows(records, ["to_code", "price", "line"]));
        let (a, b) = (HeldView::Borrowed(&left), HeldView::Borrowed(&right));
        let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
        let cancel = AtomicBool::new(false);
        for (threads, transient) in [(1, 4 * records), (4, 16 * records)] {
            let pool = Arc::new(MemoryPool::new(1 << 30));
            let reservation = pool.reserve("test index");
            let built = index(KeyIndex::build(&sides, threads, &reservation, &cancel));
            assert!(pool.peak_reserved() >= transient, "threads={threads}");
            assert!(pool.peak_reserved() > built.bytes(), "threads={threads}");
            // Everything but the finished index was given back.
            assert_eq!(pool.limit() - pool.available(), built.bytes());

            for limit in [0, transient - 1, built.bytes()] {
                let pool = Arc::new(MemoryPool::new(limit));
                let reservation = pool.reserve("test index");
                let built = KeyIndex::build(&sides, threads, &reservation, &cancel).unwrap();
                assert!(matches!(built, Built::Unfit), "threads={threads} {limit}");
                assert!(pool.peak_reserved() <= limit);
            }
        }
    }

    #[test]
    fn no_build_on_one_thread_reserves_more_than_the_most_it_may() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["code"], "to_keys": ["code"],
        }))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let long = "long key ".repeat(500);
        type KeyOf<'a> = &'a dyn Fn(usize) -> Option<String>;
        let shapes: [(&str, KeyOf); 6] = [
            ("unique", &|i| Some(i.to_string())),
            ("repeated", &|i| Some((i / 20).to_string())),
            ("twice", &|i| Some((i / 2).to_string())),
            ("one", &|_| Some("same".into())),
            ("long", &|i| Some(format!("{long}{i}"))),
            ("null", &|_| None),
        ];
        // Around the powers of two at which the slots and the keys double.
        for records in [0, 1, 2, 4, 5, 341, 342, 512, 513, 1023, 1024, 1025, 1366] {
            let most = KeyIndex::most_build_bytes(records);
            for (name, key) in shapes {
                let mut right = rows(records, ["code", "amount", "number"]);
                for (i, row) in right.iter_mut().enumerate() {
                    let value = key(i).map_or(Value::Null, |value| Value::String {
                        value: value.into(),
                    });
                    row.fields.insert("code".into(), value);
                }
                let left = HeldRows::Whole(vec![]);
                let right = HeldRows::Whole(right);
                let (a, b) = (HeldView::Borrowed(&left), HeldView::Borrowed(&right));
                let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
                let pool = Arc::new(MemoryPool::new(usize::MAX));
                let reservation = pool.reserve("test index");
                index(KeyIndex::build(&sides, 1, &reservation, &cancel));
                let peak = pool.peak_reserved();
                assert!(peak <= most, "{records} {name}: {peak} of {most}");
                if records > 0 && matches!(name, "unique" | "long") {
                    assert_eq!(peak, most, "{records} {name}");
                }
            }
        }
    }

    #[test]
    fn a_sharded_index_knows_what_it_would_hold_in_one_shard() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["code", "number"], "to_keys": ["to_code", "line"],
        }))
        .unwrap();
        let records = PARALLEL_BUILD + 500;
        let left = HeldRows::Whole(rows(1, ["code", "amount", "number"]));
        let right = HeldRows::Whole(rows(records, ["to_code", "price", "line"]));
        let (a, b) = (HeldView::Borrowed(&left), HeldView::Borrowed(&right));
        let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
        let cancel = AtomicBool::new(false);
        let build = |threads| index(KeyIndex::build(&sides, threads, &unlimited(), &cancel));
        let (whole, sharded) = (build(1), build(4));
        assert!(!whole.is_sharded() && sharded.is_sharded());
        assert_eq!(sharded.bytes_in_one_shard(records), whole.bytes());
    }

    #[test]
    fn skewed_all_same_key_populates_one_shard_and_leaves_others_empty() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["k"], "to_keys": ["k"],
        }))
        .unwrap();
        let make = |n: usize| {
            (0..n)
                .map(|i| Row {
                    fields: [(
                        "k".to_string(),
                        Value::String {
                            value: "only".into(),
                        },
                    )]
                    .into_iter()
                    .collect(),
                    raw: Default::default(),
                    reference: SourceReference {
                        source: "s".into(),
                        binding: "b".into(),
                        fingerprint: "f".into(),
                        location: format!("record:{i}"),
                    },
                })
                .collect::<Vec<_>>()
        };
        let left = HeldRows::Whole(make(3));
        let right = HeldRows::Whole(make(500));
        let (a, b) = (HeldView::Borrowed(&left), HeldView::Borrowed(&right));
        let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);
        let cancel = AtomicBool::new(false);
        let index = build_sharded(&sides, ahash::RandomState::new(), 4, &unlimited(), &cancel)
            .ok()
            .expect("an unlimited pool holds the index");
        assert_eq!(index.largest, 500);
        let expected: Vec<u32> = (0..500).collect();
        assert_eq!(index.equal(&sides, 0).unwrap(), Some(expected.as_slice()));
        let non_empty = index.shards.iter().filter(|s| !s.slots.is_empty()).count();
        assert_eq!(non_empty, 1);
    }

    #[test]
    fn parallel_build_returns_earliest_error_and_respects_cancellation() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["k"], "to_keys": ["k"],
        }))
        .unwrap();
        let mut right = (0..PARALLEL_BUILD + 200)
            .map(|i| Row {
                fields: [(
                    "k".to_string(),
                    Value::Decimal {
                        value: "1.0".into(),
                    },
                )]
                .into_iter()
                .collect(),
                raw: Default::default(),
                reference: SourceReference {
                    source: "s".into(),
                    binding: "b".into(),
                    fingerprint: "f".into(),
                    location: format!("record:{i}"),
                },
            })
            .collect::<Vec<_>>();
        // Earliest invalid decimal sits in chunk 0, and a later one in the last chunk.
        right[7].fields.insert(
            "k".into(),
            Value::Decimal {
                value: "bad_early".into(),
            },
        );
        let last = right.len() - 3;
        right[last].fields.insert(
            "k".into(),
            Value::Decimal {
                value: "bad_late".into(),
            },
        );
        let left_rows = HeldRows::Whole(vec![right[0].clone()]);
        let right_rows = HeldRows::Whole(right);
        let (a, b) = (
            HeldView::Borrowed(&left_rows),
            HeldView::Borrowed(&right_rows),
        );
        let sides = Sides::new(&rel, (&a, &b), BTreeMap::new(), BTreeMap::new(), false);

        let cancel = AtomicBool::new(false);
        let single_err = KeyIndex::build(&sides, 1, &unlimited(), &cancel)
            .err()
            .expect("single-threaded build fails on bad decimal");
        let parallel_err = KeyIndex::build(&sides, 4, &unlimited(), &cancel)
            .err()
            .expect("parallel build fails on bad decimal");
        assert_eq!(parallel_err.code, single_err.code);
        assert_eq!(parallel_err.message, single_err.message);

        let cancelled = KeyIndex::build(&sides, 4, &unlimited(), &AtomicBool::new(true))
            .err()
            .expect("cancelled build fails");
        assert_eq!(cancelled.code, "CANCELLED");
    }
}
