//! Finds the right records of a relationship by their key. The index holds positions
//! and hashes only: a key is compared where its record holds it.
//!
//! Large tables are split into independent hash shards so several threads can hash
//! keys and fill the hash tables without locking per key while preserving source order.
use super::{batches::LINE_CHUNK, check, pairs::Sides};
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
    /// Index the right side of `sides` by its keys. A record with a null key is left
    /// out, because nothing matches it.
    pub(super) fn build(sides: &Sides<'_>, cancel: &AtomicBool) -> Result<Self> {
        Self::build_with_threads(sides, crate::parallel::workers(), cancel)
    }

    fn build_with_threads(sides: &Sides<'_>, threads: usize, cancel: &AtomicBool) -> Result<Self> {
        let records = sides.right.len();
        let hashing = ahash::RandomState::new();
        if threads < 2 || records < PARALLEL_BUILD {
            let shard = build_single(sides, &hashing, cancel)?;
            return Ok(Self {
                hashing,
                shard_mask: 0,
                largest: shard.largest,
                shards: vec![shard],
            });
        }
        build_sharded(sides, hashing, threads, cancel)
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
    hashing: &ahash::RandomState,
    cancel: &AtomicBool,
) -> Result<Shard> {
    let records = sides.right.len();
    if records == 0 {
        return Ok(Shard::empty());
    }
    let mut slots = vec![EMPTY; (records + records / 2 + 1).next_power_of_two()];
    // The first record of each key, and how many have it.
    let mut keys: Vec<(u32, u32)> = Vec::new();
    // The key of each record.
    let mut key_of = vec![EMPTY.key; records];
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
                keys.push((i as u32, 1));
                key
            }
        };
    }
    let mut starts = Vec::with_capacity(keys.len() + 1);
    let mut end = 0;
    starts.push(0);
    for &(_, count) in &keys {
        end += count;
        starts.push(end);
    }
    let largest = keys.iter().map(|(_, count)| *count).max().unwrap_or(0) as usize;
    // Where the next position of each key goes.
    let mut next: Vec<u32> = starts[..keys.len()].to_vec();
    drop(keys);
    let mut positions = vec![0; end as usize];
    for (i, &key) in key_of
        .iter()
        .enumerate()
        .filter(|(_, key)| **key != EMPTY.key)
    {
        let next = &mut next[key as usize];
        positions[*next as usize] = i as u32;
        *next += 1;
    }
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
/// later chunks can stop instead of outrunning an earlier error.
fn hash_range(
    sides: &Sides<'_>,
    hashing: &ahash::RandomState,
    range: std::ops::Range<usize>,
    failed_at: &AtomicUsize,
    cancel: &AtomicBool,
) -> Result<ShardBuckets> {
    let per_bucket = range.len() / SHARDS + 16;
    let mut buckets: ShardBuckets = std::array::from_fn(|_| Vec::with_capacity(per_bucket));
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
                return Err(err);
            }
        };
        buckets[(hash >> SHARD_SHIFT) as usize].push((i as u32, hash));
    }
    Ok(buckets)
}

fn build_shard(
    sides: &Sides<'_>,
    buckets: Vec<Vec<(u32, u64)>>,
    cancel: &AtomicBool,
) -> Result<Shard> {
    let records: usize = buckets.iter().map(Vec::len).sum();
    if records == 0 {
        return Ok(Shard::empty());
    }
    let mut slots = vec![EMPTY; (records + records / 2 + 1).next_power_of_two()];
    let mut keys: Vec<(u32, u32)> = Vec::new();
    let mut key_of = Vec::with_capacity(records);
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
                    keys.push((row, 1));
                    key
                }
            };
            key_of.push(key);
        }
    }
    let mut starts = Vec::with_capacity(keys.len() + 1);
    let mut end = 0u32;
    starts.push(0);
    for &(_, count) in &keys {
        end += count;
        starts.push(end);
    }
    let largest = keys.iter().map(|(_, count)| *count).max().unwrap_or(0) as usize;
    let mut next: Vec<u32> = starts[..keys.len()].to_vec();
    drop(keys);
    let mut positions = vec![0; end as usize];
    let mut idx = 0usize;
    for bucket in buckets {
        for (row, _) in bucket {
            let key = key_of[idx] as usize;
            idx += 1;
            let slot = &mut next[key];
            positions[*slot as usize] = row;
            *slot += 1;
        }
    }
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
    cancel: &AtomicBool,
) -> Result<KeyIndex> {
    let records = sides.right.len();
    if records == 0 {
        return Ok(KeyIndex {
            hashing,
            shard_mask: 0,
            shards: vec![Shard::empty()],
            largest: 0,
        });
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
                hash_range(sides, hashing_ref, range, failed_ref, cancel)
            }) {
                Some(handle) => handles.push(Some(handle)),
                None => {
                    handles.push(None);
                    unspawned.push(c);
                }
            }
        }
        let mut results: Vec<Option<Result<ShardBuckets>>> = (0..chunks).map(|_| None).collect();
        results[0] = Some(hash_range(
            sides,
            &hashing,
            chunk_range(0),
            &failed_at,
            cancel,
        ));
        for c in unspawned {
            results[c] = Some(hash_range(
                sides,
                &hashing,
                chunk_range(c),
                &failed_at,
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
        let mut per_chunk = Vec::with_capacity(chunks);
        for res in results {
            per_chunk.push(res.expect("every chunk ran")?);
        }
        Ok(per_chunk)
    })?;

    let mut shard_inputs: Vec<(usize, Vec<Vec<(u32, u64)>>)> = (0..SHARDS)
        .map(|s| (s, Vec::with_capacity(chunks)))
        .collect();
    for buckets in per_chunk {
        for (shard, bucket) in buckets.into_iter().enumerate() {
            if !bucket.is_empty() {
                shard_inputs[shard].1.push(bucket);
            }
        }
    }
    // Start the largest shards first so skewed keys do not tail after small shards.
    shard_inputs
        .sort_by_key(|(_, buckets)| std::cmp::Reverse(buckets.iter().map(Vec::len).sum::<usize>()));
    let queue = Mutex::new(shard_inputs.into_iter());
    let stop = AtomicBool::new(false);
    let worker = || -> Result<Vec<(usize, Shard)>> {
        let mut built = Vec::new();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Err(err) = check(cancel) {
                stop.store(true, Ordering::Relaxed);
                return Err(err);
            }
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((shard_id, buckets)) = next else {
                break;
            };
            match build_shard(sides, buckets, cancel) {
                Ok(shard) => built.push((shard_id, shard)),
                Err(err) => {
                    stop.store(true, Ordering::Relaxed);
                    return Err(err);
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

    let mut shards: Vec<Shard> = (0..SHARDS).map(|_| Shard::empty()).collect();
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
    use crate::held::{HeldRows, HeldView, KeyTable};
    use std::collections::BTreeMap;
    use std::sync::Arc;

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
            let index = KeyIndex::build(&sides, &cancel).unwrap();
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
            let baseline = KeyIndex::build_with_threads(&sides, 1, &cancel).unwrap();
            assert_eq!(baseline.shards.len(), 1);
            for threads in [4, 6] {
                let index = KeyIndex::build_with_threads(&sides, threads, &cancel).unwrap();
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
        let index = build_sharded(&sides, ahash::RandomState::new(), 4, &cancel).unwrap();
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
        let single_err = KeyIndex::build_with_threads(&sides, 1, &cancel)
            .err()
            .expect("single-threaded build fails on bad decimal");
        let parallel_err = KeyIndex::build_with_threads(&sides, 4, &cancel)
            .err()
            .expect("parallel build fails on bad decimal");
        assert_eq!(parallel_err.code, single_err.code);
        assert_eq!(parallel_err.message, single_err.message);

        let cancelled = KeyIndex::build_with_threads(&sides, 4, &AtomicBool::new(true))
            .err()
            .expect("cancelled build fails");
        assert_eq!(cancelled.code, "CANCELLED");
    }
}
