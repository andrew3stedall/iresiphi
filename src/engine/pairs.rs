//! Find, for each record on one side of a relationship, the records on the other
//! side that match it.
use super::{
    batches::LINE_CHUNK,
    calculated_keys::{self, CalculatedKeys},
    check,
    engine_join::EngineJoin,
    evidence_budget,
    lookups::{Candidates, DerivedKey},
    qualify::qualified,
    temporal,
};
use crate::admission::RunControl;
use crate::model::*;
use crate::parallel;
use crate::scalar::MatchKey;
use datafusion::execution::memory_pool::{MemoryConsumer, MemoryReservation};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicBool;

/// Left records below which matching them on several threads is not worth it.
pub(super) const PARALLEL_LEFT: usize = 8192;

/// The records of both sides of one relationship.
pub(super) struct Sides<'a> {
    pub(super) rel: &'a Relationship,
    pub(super) left: &'a [Row],
    pub(super) right: &'a [Row],
    /// Keys of the left side that are read through an earlier lookup or calculated, by
    /// name.
    pub(super) derived: BTreeMap<&'a str, DerivedKey<'a>>,
    /// Keys of the right side that are calculated, by name.
    pub(super) calculated: CalculatedKeys<'a>,
    /// Whether the right side is the members of a population.
    pub(super) derived_target: bool,
}

impl Sides<'_> {
    /// Key component `name` of left record `i`.
    pub(super) fn key_value(&self, i: usize, name: &str) -> &Value {
        self.derived
            .get(name)
            .map(|key| key.value(i))
            .or_else(|| self.left[i].fields.get(name))
            .unwrap_or(&Value::Null)
    }

    /// Key component `name` of right record `i`.
    pub(super) fn target_value(&self, i: usize, name: &str) -> &Value {
        target_value(self.right, &self.calculated, i, name)
    }

    /// Memory that the calculated keys of both sides hold.
    fn calculated_bytes(&self) -> usize {
        let left = self.derived.values().filter_map(|key| match key {
            DerivedKey::Calculated(values) => Some(values),
            DerivedKey::Bridged(_) => None,
        });
        calculated_keys::bytes(left.chain(self.calculated.values()))
    }
}

/// Key component `name` of record `i` of `right`.
fn target_value<'v>(
    right: &'v [Row],
    calculated: &'v CalculatedKeys<'_>,
    i: usize,
    name: &str,
) -> &'v Value {
    let values = calculated.get(name).map(|values| &values[i]);
    values
        .or_else(|| right[i].fields.get(name))
        .unwrap_or(&Value::Null)
}

/// What matching one relationship found.
pub(super) struct Pairs {
    /// For each left record, the positions of the right records that match it.
    pub(super) found: Vec<Candidates>,
    /// For each left record, how many right records have an equal key. The other
    /// conditions of the relationship then decide which of them match.
    pub(super) equal_keys: Vec<usize>,
}

/// The right records of each key, by position in source order.
struct KeyIndex<'a> {
    by_key: HashMap<MatchKey<'a>, Candidates, ahash::RandomState>,
    /// Most records that share one key.
    largest: usize,
}

impl<'a> KeyIndex<'a> {
    fn build(
        right: &'a [Row],
        calculated: &'a CalculatedKeys<'_>,
        keys: &[Key],
        cancel: &AtomicBool,
    ) -> Result<Self> {
        // Room for a key per record, so that the map never has to grow: each time it
        // does, every key is hashed and moved again.
        let mut by_key = HashMap::<_, Candidates, _>::with_capacity_and_hasher(
            right.len(),
            ahash::RandomState::new(),
        );
        for (i, row) in right.iter().enumerate() {
            if i % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let key = if calculated.is_empty() {
                crate::scalar::match_key(row, names(keys))?
            } else {
                let values = names(keys).map(|name| target_value(right, calculated, i, name));
                crate::scalar::match_values(values)?
            };
            if let Some(k) = key {
                by_key.entry(k).or_default().push(i);
            }
        }
        // Where many records share a key, most of that room is empty.
        by_key.shrink_to_fit();
        let largest = by_key.values().map(|rows| rows.len()).max().unwrap_or(0);
        Ok(Self { by_key, largest })
    }

    /// The right records whose key equals that of left record `i`, if any.
    fn equal<'b>(&'b self, sides: &'b Sides<'_>, i: usize) -> Result<Option<&'b Candidates>> {
        let keys = names(&sides.rel.from_keys);
        let key = if sides.derived.is_empty() {
            crate::scalar::match_key(&sides.left[i], keys)?
        } else {
            crate::scalar::match_values(keys.map(|name| sides.key_value(i, name)))?
        };
        Ok(key.and_then(|key| self.by_key.get(&key)))
    }

    /// Memory the index holds.
    fn bytes(&self) -> usize {
        let entry = std::mem::size_of::<(MatchKey<'_>, Candidates)>() + 2;
        let heap = self.by_key.iter().map(|(key, rows)| {
            let spilled = if rows.spilled() {
                rows.capacity().saturating_mul(std::mem::size_of::<usize>())
            } else {
                0
            };
            key.allocated_bytes().saturating_add(spilled)
        });
        self.by_key
            .capacity()
            .saturating_mul(entry)
            .saturating_add(heap.sum::<usize>())
    }
}

/// The records a relationship looks in, and the keys it finds them by.
type Target<'a> = (&'a str, Vec<&'a str>);

/// For records of which no key is calculated.
static NONE_CALCULATED: CalculatedKeys<'static> = BTreeMap::new();

/// An index, and the memory reserved for it.
struct HeldIndex<'a> {
    index: KeyIndex<'a>,
    reservation: MemoryReservation,
}

impl<'a> HeldIndex<'a> {
    /// Build the index. Nothing is reserved for it yet.
    fn build(
        right: &'a [Row],
        calculated: &'a CalculatedKeys<'_>,
        keys: &[Key],
        cancel: &RunControl<'_>,
    ) -> Result<Self> {
        Ok(Self {
            index: KeyIndex::build(right, calculated, keys, cancel)?,
            reservation: MemoryConsumer::new("local relationship index")
                .register(&cancel.memory_pool()),
        })
    }
}

/// Matches the relationships of a run one after another. Those that look in the same
/// records by the same keys share one index.
pub(super) struct PairFinder<'a> {
    /// Pairs of the whole run so far, which may not exceed `limits.candidate_pairs`.
    total: usize,
    /// How many relationships have yet to look in each target.
    waiting: BTreeMap<Target<'a>, usize>,
    /// Indexes that a later relationship will use. They give way to a relationship
    /// that needs their memory, and are then built again.
    kept: BTreeMap<Target<'a>, HeldIndex<'a>>,
}

impl<'a> PairFinder<'a> {
    /// `order` is every relationship that [`PairFinder::find`] will be given.
    pub(super) fn new(order: &[&'a Relationship]) -> Self {
        let mut waiting = BTreeMap::new();
        // A period adds a key that only its own relationship looks by.
        for rel in order.iter().filter(|rel| rel.period.is_none()) {
            *waiting.entry(target(rel)).or_default() += 1;
        }
        Self {
            total: 0,
            waiting,
            kept: BTreeMap::new(),
        }
    }

    /// Match both sides of `declared`, which `sides.rel` is or extends. `lasting` is
    /// the right side when it outlives this call; only its index can be shared.
    ///
    /// Every way of matching gives the same pairs. Long histories of dated records are
    /// swept in date order. Otherwise an index of the right side finds them, when it
    /// and the pairs fit in the run's memory budget. When they may not, the index only
    /// counts the pairs and DataFusion joins them.
    pub(super) fn find(
        &mut self,
        recipe: &Recipe,
        declared: &'a Relationship,
        sides: &Sides<'_>,
        lasting: Option<&'a [Row]>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<Pairs> {
        let Some(right) = lasting else {
            let index =
                HeldIndex::build(sides.right, &sides.calculated, &sides.rel.to_keys, cancel)?;
            return Ok(self.through(index, recipe, sides, policy, cancel)?.0);
        };
        let target = target(declared);
        let index = match self.kept.remove(&target) {
            Some(kept) => kept,
            None => HeldIndex::build(right, &NONE_CALCULATED, &declared.to_keys, cancel)?,
        };
        let (pairs, index) = self.through(index, recipe, sides, policy, cancel)?;
        let waiting = self.waiting.entry(target.clone()).or_default();
        *waiting = waiting.saturating_sub(1);
        if let Some(index) = index.filter(|_| *waiting > 0) {
            self.kept.insert(target, index);
        }
        Ok(pairs)
    }

    /// Match through an index, and give the index back if it fits in memory.
    fn through<'i>(
        &mut self,
        held: HeldIndex<'i>,
        recipe: &Recipe,
        sides: &Sides<'_>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<(Pairs, Option<HeldIndex<'i>>)> {
        let HeldIndex { index, reservation } = &held;
        let Sides { rel, left, .. } = *sides;
        let bytes = index.bytes().saturating_add(sides.calculated_bytes());
        let remaining = policy.limits.candidate_pairs.saturating_sub(self.total);
        let long_history = index.largest >= temporal::MIN_HISTORY
            && left.len() >= temporal::MIN_HISTORY
            && (rel.range_keys.is_empty() || !sides.derived_target);
        if let Some(validity) = rel.validity.as_ref().filter(|_| long_history)
            && temporal::reaches_long_history(
                left.len(),
                |i| Ok(index.equal(sides, i)?.map(|rows| rows.len())),
                cancel,
            )?
        {
            loop {
                if reservation.try_resize(bytes).is_ok() {
                    let swept = temporal::sweep(
                        (rel, validity),
                        (left, sides.right),
                        |i| index.equal(sides, i),
                        temporal::Budget {
                            remaining,
                            reservation,
                            pair_limit_error: &|| over_pair_limit(rel, policy),
                        },
                        cancel,
                    )?;
                    if let Some(swept) = swept {
                        self.total += swept.count;
                        check(cancel)?;
                        reservation.resize(bytes);
                        let pairs = Pairs {
                            found: swept.pairs,
                            equal_keys: swept.key_counts,
                        };
                        return Ok((pairs, Some(held)));
                    }
                }
                reservation.free();
                if self.kept.is_empty() {
                    break;
                }
                self.kept.clear();
            }
        }
        // The engine can work with smaller reservations than the most this may need.
        let most = left.len().saturating_mul(index.largest);
        let pair_bytes = remaining
            .min(most)
            .saturating_mul(4 * std::mem::size_of::<usize>());
        let result_bytes = left
            .len()
            .saturating_mul(std::mem::size_of::<Candidates>())
            .saturating_add(pair_bytes);
        let needed = bytes.saturating_add(result_bytes).max(1);
        let mut keep = reservation.try_resize(needed).is_ok();
        if !keep {
            self.kept.clear();
            keep = reservation.try_resize(needed).is_ok();
        }
        if keep && most <= remaining && left.len() > PARALLEL_LEFT {
            let pairs = scan_in_parallel(sides, index, &mut self.total, cancel)?;
            check(cancel)?;
            reservation.resize(bytes);
            return Ok((pairs, Some(held)));
        }
        let (found, equal_keys) = scan(sides, index, keep, &mut self.total, policy, cancel)?;
        if let Some(found) = found {
            check(cancel)?;
            reservation.resize(bytes);
            return Ok((Pairs { found, equal_keys }, Some(held)));
        }
        // The join needs the memory more than a later relationship does.
        drop(held);
        let found = EngineJoin::new(policy, cancel)?.pairs(recipe, sides, cancel)?;
        Ok((Pairs { found, equal_keys }, None))
    }
}

fn target(rel: &Relationship) -> Target<'_> {
    (&rel.to, names(&rel.to_keys).collect())
}

fn names(keys: &[Key]) -> impl ExactSizeIterator<Item = &str> + Clone {
    keys.iter().map(|key| key.name.as_str())
}

fn over_pair_limit(rel: &Relationship, policy: &Policy) -> Error {
    evidence_budget(format!(
        "qualified lookup candidates exceed limits.candidate_pairs ({}); candidate evidence would be incomplete",
        policy.limits.candidate_pairs
    ))
    .with_subject(format!("relationship:{}", rel.id))
}

/// Match through the index on worker threads. The caller has established that the
/// pairs cannot exceed the limit.
fn scan_in_parallel(
    sides: &Sides<'_>,
    index: &KeyIndex<'_>,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<Pairs> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = Vec::with_capacity(left.len());
    let mut equal_keys = Vec::with_capacity(left.len());
    parallel::ordered(
        parallel::workers(),
        |chunk: std::ops::Range<usize>| {
            check(cancel)?;
            chunk
                .map(|i| {
                    let mut pairs = Candidates::new();
                    let equal = index.equal(sides, i)?;
                    for &candidate in equal.into_iter().flatten() {
                        if qualified(rel, &left[i], &right[candidate])? {
                            pairs.push(candidate);
                        }
                    }
                    Ok((pairs, equal.map_or(0, |rows| rows.len())))
                })
                .collect::<Result<Vec<_>>>()
        },
        |submit| {
            (0..left.len())
                .step_by(LINE_CHUNK)
                .try_for_each(|i| submit(i..(i + LINE_CHUNK).min(left.len())))
        },
        |chunk| {
            for (pairs, equal) in chunk? {
                *total += pairs.len();
                found.push(pairs);
                equal_keys.push(equal);
            }
            Ok(())
        },
    )?;
    Ok(Pairs { found, equal_keys })
}

/// Match through the index, counting every pair against the limit. Without `keep`
/// the pairs are only counted.
fn scan(
    sides: &Sides<'_>,
    index: &KeyIndex<'_>,
    keep: bool,
    total: &mut usize,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(Option<Vec<Candidates>>, Vec<usize>)> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = keep.then(|| vec![Candidates::new(); left.len()]);
    let mut equal_keys = vec![0usize; left.len()];
    for (l, row) in left.iter().enumerate() {
        if l % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let Some(equal) = index.equal(sides, l)? else {
            continue;
        };
        equal_keys[l] = equal.len();
        for &candidate in equal {
            if !qualified(rel, row, &right[candidate])? {
                continue;
            }
            *total += 1;
            if *total > policy.limits.candidate_pairs {
                return Err(over_pair_limit(rel, policy));
            }
            if let Some(found) = &mut found {
                found[l].push(candidate);
            }
        }
    }
    Ok((found, equal_keys))
}
