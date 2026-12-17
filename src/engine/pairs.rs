//! Find, for each record on one side of a relationship, the records on the other
//! side that match it.
use super::{
    batches::LINE_CHUNK,
    calculated_keys::{self, CalculatedKeys},
    check,
    engine_join::EngineJoin,
    evidence_budget,
    key_index::KeyIndex,
    lookups::DerivedKey,
    matched::MatchLists,
    qualify::qualified,
    temporal,
};
use crate::admission::RunControl;
use crate::held::{Fields, HeldView, Values};
use crate::model::*;
use crate::parallel;
use datafusion::execution::memory_pool::{MemoryConsumer, MemoryReservation};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

/// Left records below which matching them on several threads is not worth it.
pub(super) const PARALLEL_LEFT: usize = 8192;

/// The records of both sides of one relationship.
pub(super) struct Sides<'a> {
    pub(super) rel: &'a Relationship,
    pub(super) left: &'a HeldView<'a>,
    pub(super) right: &'a HeldView<'a>,
    /// The keys of each side that its records hold.
    left_fields: Fields<'a>,
    right_fields: Fields<'a>,
    /// Keys of the left side that are read through an earlier lookup or calculated, by
    /// name.
    pub(super) derived: BTreeMap<&'a str, DerivedKey<'a>>,
    /// Keys of the right side that are calculated, by name.
    pub(super) calculated: CalculatedKeys<'a>,
    /// Whether the right side is the members of a population.
    pub(super) derived_target: bool,
}

impl<'a> Sides<'a> {
    pub(super) fn new(
        rel: &'a Relationship,
        (left, right): (&'a HeldView<'a>, &'a HeldView<'a>),
        derived: BTreeMap<&'a str, DerivedKey<'a>>,
        calculated: CalculatedKeys<'a>,
        derived_target: bool,
    ) -> Self {
        Self {
            rel,
            left,
            right,
            left_fields: left.fields(names(&rel.from_keys)),
            right_fields: right.fields(names(&rel.to_keys)),
            derived,
            calculated,
            derived_target,
        }
    }

    /// Key component `name` of left record `i`.
    pub(super) fn key_value(&self, i: usize, name: &str) -> ValueRef<'_> {
        match self.derived.get(name) {
            Some(key) => key.value(i),
            None => self.left.at(i).value(name),
        }
    }

    /// Key component `name` of right record `i`.
    pub(super) fn target_value(&self, i: usize, name: &str) -> ValueRef<'_> {
        match self.calculated.get(name) {
            Some(values) => (&values[i]).into(),
            None => self.right.at(i).value(name),
        }
    }

    /// The key of left record `i`.
    pub(super) fn left_key(&self, i: usize) -> Values<'_> {
        let mut key = self.left.at(i).values(&self.left_fields);
        if !self.derived.is_empty() {
            for (value, name) in key.iter_mut().zip(names(&self.rel.from_keys)) {
                if let Some(derived) = self.derived.get(name) {
                    *value = derived.value(i);
                }
            }
        }
        key
    }

    /// The key of right record `i`.
    pub(super) fn right_key(&self, i: usize) -> Values<'_> {
        let mut key = self.right.at(i).values(&self.right_fields);
        if !self.calculated.is_empty() {
            for (value, name) in key.iter_mut().zip(names(&self.rel.to_keys)) {
                if let Some(calculated) = self.calculated.get(name) {
                    *value = (&calculated[i]).into();
                }
            }
        }
        key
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

/// What matching one relationship found.
pub(super) struct Pairs {
    /// For each left record, the positions of the right records that match it.
    pub(super) found: MatchLists,
    /// For each left record, how many right records have an equal key. The other
    /// conditions of the relationship then decide which of them match.
    pub(super) equal_keys: Vec<u32>,
}

/// The records a relationship looks in, and the keys it finds them by.
type Target<'a> = (&'a str, Vec<&'a str>);

/// An index, and the memory reserved for it.
struct HeldIndex {
    index: KeyIndex,
    reservation: MemoryReservation,
}

impl HeldIndex {
    /// Build the index. Nothing is reserved for it yet.
    fn build(sides: &Sides<'_>, cancel: &RunControl<'_>) -> Result<Self> {
        Ok(Self {
            index: KeyIndex::build(sides, cancel)?,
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
    kept: BTreeMap<Target<'a>, HeldIndex>,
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

    /// Match both sides of `declared`, which `sides.rel` is or extends. Only with
    /// `lasting`, when a later relationship finds the same right side with the same keys,
    /// can the index be shared.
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
        lasting: bool,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<Pairs> {
        // The index and the matches hold positions as 32-bit numbers.
        for (source, side) in [(&sides.rel.to, sides.right), (&sides.rel.from, sides.left)] {
            if u32::try_from(side.len()).is_err() {
                return Err(Error::new(
                    "RESOURCE_LIMIT",
                    Phase::Lookup,
                    format!("{source} has more records than a lookup can match"),
                ));
            }
        }
        if !lasting {
            let index = HeldIndex::build(sides, cancel)?;
            return Ok(self.through(index, recipe, sides, policy, cancel)?.0);
        }
        let target = target(declared);
        let index = match self.kept.remove(&target) {
            Some(kept) => kept,
            None => HeldIndex::build(sides, cancel)?,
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
    fn through(
        &mut self,
        held: HeldIndex,
        recipe: &Recipe,
        sides: &Sides<'_>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<(Pairs, Option<HeldIndex>)> {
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
            // A list that grows is held twice while it moves to twice the space.
            .saturating_mul(3 * size_of::<u32>());
        let result_bytes = left
            .len()
            .saturating_mul(MatchLists::RECORD_BYTES + size_of::<u32>())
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
    index: &KeyIndex,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<Pairs> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = MatchLists::with_capacity(left.len());
    let mut equal_keys = Vec::with_capacity(left.len());
    parallel::ordered(
        parallel::workers(),
        |chunk: std::ops::Range<usize>| {
            check(cancel)?;
            let mut lists = MatchLists::with_capacity(chunk.len());
            let mut equal_keys = Vec::with_capacity(chunk.len());
            let mut list = Vec::new();
            for i in chunk {
                list.clear();
                let equal = index.equal(sides, i)?.unwrap_or_default();
                for &candidate in equal {
                    if qualified(rel, left.at(i), right.at(candidate as usize))? {
                        list.push(candidate);
                    }
                }
                lists.push(&list);
                equal_keys.push(equal.len() as u32);
            }
            Ok((lists, equal_keys))
        },
        |submit| {
            (0..left.len())
                .step_by(LINE_CHUNK)
                .try_for_each(|i| submit(i..(i + LINE_CHUNK).min(left.len())))
        },
        |chunk| {
            let (lists, equal): (MatchLists, Vec<u32>) = chunk?;
            for list in lists.iter() {
                *total += list.len();
                found.push(list);
            }
            equal_keys.extend(equal);
            Ok(())
        },
    )?;
    Ok(Pairs { found, equal_keys })
}

/// Match through the index, counting every pair against the limit. Without `keep`
/// the pairs are only counted.
fn scan(
    sides: &Sides<'_>,
    index: &KeyIndex,
    keep: bool,
    total: &mut usize,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(Option<MatchLists>, Vec<u32>)> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = keep.then(|| MatchLists::with_capacity(left.len()));
    let mut equal_keys = Vec::with_capacity(left.len());
    let mut list = Vec::new();
    for (l, row) in left.iter().enumerate() {
        if l % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let equal = index.equal(sides, l)?.unwrap_or_default();
        equal_keys.push(equal.len() as u32);
        list.clear();
        for &candidate in equal {
            if !qualified(rel, row, right.at(candidate as usize))? {
                continue;
            }
            *total += 1;
            if *total > policy.limits.candidate_pairs {
                return Err(over_pair_limit(rel, policy));
            }
            if keep {
                list.push(candidate);
            }
        }
        if let Some(found) = &mut found {
            found.push(&list);
        }
    }
    Ok((found, equal_keys))
}
