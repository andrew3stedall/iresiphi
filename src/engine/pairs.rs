//! Find, for each record on one side of a relationship, the records on the other
//! side that match it.
use super::{
    batches::LINE_CHUNK,
    calculated_keys::{self, CalculatedKeys},
    check, engine_join, evidence_budget,
    key_index::{Built, KeyIndex},
    lookups::DerivedKey,
    matched::MatchLists,
    qualify::qualified,
    temporal,
};
use crate::admission::{MemoryReservation, RunControl};
use crate::held::{Fields, HeldView, Values};
use crate::model::*;
use crate::parallel;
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
    /// Build the index, reserving its memory on the way. Gives none when the run's pool
    /// cannot hold what the build needs, and then holds nothing in the pool.
    fn build(sides: &Sides<'_>, cancel: &RunControl<'_>) -> Result<Option<Self>> {
        let reservation = cancel.memory_pool().reserve("local relationship index");
        Ok(match KeyIndex::build(sides, &reservation, cancel)? {
            Built::Index(index) => Some(Self { index, reservation }),
            Built::Unfit => None,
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
    /// swept in date order. Otherwise an index of the right side finds them, when
    /// building it and the pairs fit in the run's memory budget. When they may not, the
    /// disk-backed sort-merge join finds them within `limits.engine_bytes`. Only a
    /// relationship with dates or ranges whose index cannot be built fails.
    pub(super) fn find(
        &mut self,
        _recipe: &Recipe,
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
            return Ok(self.matched(None, sides, policy, cancel)?.0);
        }
        let target = target(declared);
        let kept = self.kept.remove(&target);
        let (pairs, index) = self.matched(kept, sides, policy, cancel)?;
        let waiting = self.waiting.entry(target.clone()).or_default();
        *waiting = waiting.saturating_sub(1);
        if let Some(index) = index.filter(|_| *waiting > 0) {
            self.kept.insert(target, index);
        }
        Ok(pairs)
    }

    /// Match through `kept`, or else through a new index. When there is no memory to
    /// build one, the disk join matches instead, unless dates or ranges have to be
    /// checked: their errors are found in source order, which needs the index.
    fn matched(
        &mut self,
        kept: Option<HeldIndex>,
        sides: &Sides<'_>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<(Pairs, Option<HeldIndex>)> {
        let mut index = match kept {
            Some(kept) => Some(kept),
            None => HeldIndex::build(sides, cancel)?,
        };
        if index.is_none() {
            self.kept.clear();
            index = HeldIndex::build(sides, cancel)?;
        }
        match index {
            Some(index) => self.through(index, sides, policy, cancel),
            None if sides.rel.validity.is_none() && sides.rel.range_keys.is_empty() => {
                Ok((self.join(sides, policy, cancel)?, None))
            }
            None => Err(index_over_budget(sides, policy)),
        }
    }

    /// Match with the disk join, which needs no index.
    fn join(
        &mut self,
        sides: &Sides<'_>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<Pairs> {
        let remaining = policy.limits.candidate_pairs.saturating_sub(self.total);
        let (found, equal_keys, count) = engine_join::join(sides, remaining, policy, cancel)?;
        self.total += count;
        Ok(Pairs { found, equal_keys })
    }

    /// Match through an index, and give the index back if it fits in memory.
    fn through(
        &mut self,
        held: HeldIndex,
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
        if keep {
            let (found, equal_keys) = scan(sides, index, true, &mut self.total, policy, cancel)?;
            check(cancel)?;
            reservation.resize(bytes);
            return Ok((
                Pairs {
                    found: found.expect("keep is true"),
                    equal_keys,
                },
                Some(held),
            ));
        }
        // Check fallible date and range predicates in source order, as the
        // in-memory path does. The merge visits the same candidates in key order.
        if rel.validity.is_some() || !rel.range_keys.is_empty() {
            let mut checked = self.total;
            scan(sides, index, false, &mut checked, policy, cancel)?;
        }
        // The join needs the memory more than a later relationship does.
        drop(held);
        Ok((self.join(sides, policy, cancel)?, None))
    }
}

fn target(rel: &Relationship) -> Target<'_> {
    (&rel.to, names(&rel.to_keys).collect())
}

fn names(keys: &[Key]) -> impl ExactSizeIterator<Item = &str> + Clone {
    keys.iter().map(|key| key.name.as_str())
}

pub(super) fn over_pair_limit(rel: &Relationship, policy: &Policy) -> Error {
    evidence_budget(format!(
        "qualified lookup candidates exceed limits.candidate_pairs ({}); candidate evidence would be incomplete",
        policy.limits.candidate_pairs
    ))
    .with_subject(format!("relationship:{}", rel.id))
}

fn index_over_budget(sides: &Sides<'_>, policy: &Policy) -> Error {
    let Relationship { id, to, .. } = sides.rel;
    Error::new(
        "RESOURCE_LIMIT",
        Phase::Lookup,
        format!(
            "relationship {id} needs more than limits.engine_bytes ({}) to index {} {to} records",
            policy.limits.engine_bytes,
            sides.right.len()
        ),
    )
    .with_subject(format!("relationship:{id}"))
    .with_loosening("Raise limits.engine_bytes explicitly.")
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::lookups::Bridge;
    use crate::held::HeldRows;

    fn test_policy(engine_bytes: usize, candidate_pairs: usize) -> Policy {
        let mut policy: Policy = serde_json::from_value(serde_json::json!({
            "allowed_read_roots": [],
            "allowed_output_roots": [],
        }))
        .unwrap();
        policy.limits.engine_bytes = engine_bytes;
        policy.limits.candidate_pairs = candidate_pairs;
        policy
    }

    fn test_rows(source: &str, count: usize, keys: &[(&str, &str)]) -> HeldRows {
        let rows = (0..count)
            .map(|i| {
                let fields = keys
                    .iter()
                    .map(|&(name, pattern)| {
                        let val = if pattern == "null_every_7" && i % 7 == 0 {
                            Value::Null
                        } else if pattern == "hot" {
                            Value::String {
                                value: "same".into(),
                            }
                        } else if pattern == "dec" {
                            Value::Decimal {
                                value: ["1.5", "1.50", "2.0"][i % 3].into(),
                            }
                        } else if pattern == "row" {
                            Value::String {
                                value: format!("row_{i}").into(),
                            }
                        } else if pattern.starts_with("2026-") {
                            Value::Date {
                                value: pattern.into(),
                            }
                        } else {
                            Value::String {
                                value: format!("{pattern}_{}", i % 19).into(),
                            }
                        };
                        (name.to_string(), val)
                    })
                    .collect();
                Row {
                    fields,
                    raw: Default::default(),
                    reference: SourceReference {
                        source: source.into(),
                        binding: "b".into(),
                        fingerprint: "f".into(),
                        location: format!("record:{i}"),
                    },
                }
            })
            .collect();
        HeldRows::Whole(rows)
    }

    fn test_recipe(relationships: serde_json::Value) -> Recipe {
        let source = |id: &str| {
            serde_json::json!({
                "id": id,
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": { "path": "id", "data_type": { "kind": "string" } },
                        "k": { "path": "k", "data_type": { "kind": "string" }, "nullable": true }
                    }
                }
            })
        };
        Recipe::from_json(
            &serde_json::json!({
                "format_version": "0.1",
                "name": "pairs-test",
                "sources": [source("a"), source("b"), source("c")],
                "relationships": relationships,
                "outputs": []
            })
            .to_string(),
        )
        .unwrap()
    }

    fn rel_json(id: &str, from: &str, to: &str, period: bool) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "id": id,
            "from": from,
            "to": to,
            "from_keys": ["k"],
            "to_keys": ["k"],
            "cardinality": "many_to_one"
        });
        if period {
            obj["period"] = serde_json::json!({
                "key": "month",
                "date": "dt",
                "calendar": "month"
            });
        }
        obj
    }

    fn match_vecs(lists: &MatchLists) -> Vec<Vec<u32>> {
        lists.iter().map(|s| s.to_vec()).collect()
    }

    #[test]
    fn shares_indexes_across_lasting_relationships_and_skips_period_ones() {
        let recipe = test_recipe(serde_json::json!([
            rel_json("r1", "a", "b", false),
            rel_json("r2", "c", "b", false),
        ]));
        let r3: Relationship = serde_json::from_value(rel_json("r3", "a", "b", true)).unwrap();
        let refs = [&recipe.relationships[0], &recipe.relationships[1], &r3];
        let mut finder = PairFinder::new(&refs);
        assert_eq!(finder.waiting.get(&("b", vec!["k"])), Some(&2));

        let left_a = HeldView::Owned(test_rows("a", 12, &[("k", "k")]));
        let left_c = HeldView::Owned(test_rows("c", 10, &[("k", "k")]));
        let right_b = HeldView::Owned(test_rows("b", 15, &[("k", "k")]));
        let policy = test_policy(Limits::default().engine_bytes, 100_000);
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);

        let sides1 = Sides::new(
            refs[0],
            (&left_a, &right_b),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let p1 = finder
            .find(&recipe, refs[0], &sides1, true, &policy, &control)
            .unwrap();
        assert_eq!(finder.kept.len(), 1);
        assert_eq!(finder.waiting[&("b", vec!["k"])], 1);

        let sides2 = Sides::new(
            refs[1],
            (&left_c, &right_b),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let _p2 = finder
            .find(&recipe, refs[1], &sides2, true, &policy, &control)
            .unwrap();
        assert!(finder.kept.is_empty());
        assert_eq!(finder.waiting[&("b", vec!["k"])], 0);

        let sides3 = Sides::new(
            refs[2],
            (&left_a, &right_b),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let p3 = finder
            .find(&recipe, refs[2], &sides3, false, &policy, &control)
            .unwrap();
        assert!(finder.kept.is_empty());
        assert_eq!(match_vecs(&p1.found).len(), 12);
        assert_eq!(match_vecs(&p3.found).len(), 12);
    }

    #[test]
    fn evicts_kept_index_and_falls_back_to_engine_join_under_tight_engine_bytes() {
        let recipe = test_recipe(serde_json::json!([
            rel_json("cached", "a", "c", false),
            rel_json("cached2", "a", "c", false),
            rel_json("dense", "a", "b", false)
        ]));
        let refs: Vec<&Relationship> = recipe.relationships.iter().collect();

        // Build a kept index on "c" first, then force eviction and EngineJoin fallback on "dense".
        let left_a = HeldView::Owned(test_rows("a", 300, &[("k", "hot")]));
        let right_b = HeldView::Owned(test_rows("b", 200, &[("k", "hot")]));
        let right_c = HeldView::Owned(test_rows("c", 500, &[("k", "k")]));

        let big_policy = test_policy(Limits::default().engine_bytes, 1_000_000);
        let cancel = AtomicBool::new(false);
        let big_control = RunControl::new(&cancel, &big_policy);
        let mut big_finder = PairFinder::new(&refs);
        let sides_dense = Sides::new(
            &refs[2],
            (&left_a, &right_b),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let expected = big_finder
            .find(
                &recipe,
                refs[2],
                &sides_dense,
                false,
                &big_policy,
                &big_control,
            )
            .unwrap();

        // Tight budget: enough for the disk-backed join on 300x200 rows, too small for keeping
        // 300*200*12 = 720 KiB of pair reservation in PairFinder::through.
        let tight_policy = test_policy(512 * 1024, 1_000_000);
        let tight_control = RunControl::new(&cancel, &tight_policy);
        let mut tight_finder = PairFinder::new(&refs);
        let sides_cached = Sides::new(
            &refs[0],
            (&left_a, &right_c),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        tight_finder
            .find(
                &recipe,
                refs[0],
                &sides_cached,
                true,
                &tight_policy,
                &tight_control,
            )
            .unwrap();
        assert_eq!(tight_finder.kept.len(), 1);

        let actual = tight_finder
            .find(
                &recipe,
                refs[2],
                &sides_dense,
                false,
                &tight_policy,
                &tight_control,
            )
            .unwrap();
        assert!(tight_finder.kept.is_empty());
        assert_eq!(match_vecs(&actual.found), match_vecs(&expected.found));
        assert_eq!(actual.equal_keys, expected.equal_keys);
    }

    const UNIQUE_RIGHT: usize = 20_000;

    /// Fifty records looked up by key in [`UNIQUE_RIGHT`] records of one key each.
    fn unique_sides(
        validity: bool,
        test: impl FnOnce(&Recipe, &Relationship, &Sides<'_>, &AtomicBool),
    ) {
        let mut rel = rel_json("r", "a", "b", false);
        if validity {
            rel["validity"] =
                serde_json::json!({"date": "dt", "valid_from": "start", "valid_to": "end"});
        }
        let recipe = test_recipe(serde_json::json!([rel_json("r", "a", "b", false)]));
        let rel: Relationship = serde_json::from_value(rel).unwrap();
        let left = HeldView::Owned(test_rows("a", 50, &[("k", "row"), ("dt", "2026-01-15")]));
        let right = HeldView::Owned(test_rows(
            "b",
            UNIQUE_RIGHT,
            &[("k", "row"), ("start", "2026-01-01"), ("end", "2026-02-01")],
        ));
        let sides = Sides::new(
            &rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        test(&recipe, &rel, &sides, &AtomicBool::new(false));
    }

    /// `limits.engine_bytes` that holds the finished index of `sides` and its matches,
    /// but not what building the index needs besides.
    fn finished_index_bytes(sides: &Sides<'_>, cancel: &AtomicBool) -> usize {
        KeyIndex::build_unlimited(sides, cancel).bytes()
            + sides.left.len() * (MatchLists::RECORD_BYTES + 4 * size_of::<u32>())
    }

    #[test]
    fn building_an_index_counts_against_engine_bytes() {
        unique_sides(false, |recipe, rel, sides, cancel| {
            let policy = test_policy(Limits::default().engine_bytes, 1_000_000);
            let control = RunControl::new(cancel, &policy);
            let pairs = PairFinder::new(&[rel])
                .find(recipe, rel, sides, false, &policy, &control)
                .unwrap();
            assert_eq!(pairs.equal_keys, [1; 50]);
            let peak = control.memory_pool().peak_reserved();
            // A build needs more than the finished index, whichever way it goes.
            assert!(peak > finished_index_bytes(sides, cancel), "{peak}");
            if parallel::workers() > 1 {
                assert!(peak >= 16 * UNIQUE_RIGHT, "{peak}");
            }
        });
    }

    #[test]
    fn an_index_that_cannot_be_built_gives_way_to_the_disk_join() {
        unique_sides(false, |recipe, rel, sides, cancel| {
            let policy = test_policy(finished_index_bytes(sides, cancel), 1_000_000);
            for lasting in [false, true] {
                let control = RunControl::new(cancel, &policy);
                let mut finder = PairFinder::new(&[rel]);
                let pairs = finder
                    .find(recipe, rel, sides, lasting, &policy, &control)
                    .unwrap();
                let expected: Vec<Vec<u32>> = (0..50).map(|i| vec![i]).collect();
                assert_eq!(match_vecs(&pairs.found), expected);
                assert_eq!(pairs.equal_keys, [1; 50]);
                assert_eq!(finder.total, 50);
                assert_eq!(finder.waiting[&("b", vec!["k"])], usize::from(!lasting));
                let pool = control.memory_pool();
                assert!(pool.spilled());
                assert!(pool.peak_reserved() <= pool.limit());
                assert_eq!(pool.available(), pool.limit());
            }
        });
    }

    #[test]
    fn an_index_with_validity_that_cannot_be_built_stops_with_resource_limit() {
        unique_sides(true, |recipe, rel, sides, cancel| {
            let limit = finished_index_bytes(sides, cancel);
            let policy = test_policy(limit, 1_000_000);
            let control = RunControl::new(cancel, &policy);
            let err = PairFinder::new(&[rel])
                .find(recipe, rel, sides, false, &policy, &control)
                .err()
                .expect("an index that cannot be built must fail");
            assert_eq!(err.code, "RESOURCE_LIMIT");
            assert_eq!(err.phase, Phase::Lookup);
            assert_eq!(err.subject.as_deref(), Some("relationship:r"));
            assert_eq!(
                err.message,
                format!(
                    "relationship r needs more than limits.engine_bytes ({limit}) \
                     to index 20000 b records"
                )
            );
            assert_eq!(
                err.loosens.as_deref(),
                Some("Raise limits.engine_bytes explicitly.")
            );
        });
    }

    #[test]
    fn a_kept_index_gives_way_to_one_that_needs_its_memory_to_be_built() {
        let recipe = test_recipe(serde_json::json!([
            rel_json("first", "a", "c", false),
            rel_json("later", "a", "c", false),
        ]));
        let refs: Vec<&Relationship> = recipe.relationships.iter().collect();
        unique_sides(true, |_, rel, sides, cancel| {
            let kept_right = HeldView::Owned(test_rows("c", 100_000, &[("k", "k")]));
            let kept_sides = Sides::new(
                refs[0],
                (sides.left, &kept_right),
                BTreeMap::new(),
                BTreeMap::new(),
                false,
            );
            let policy = test_policy(32 << 20, 1_000_000);
            let control = RunControl::new(cancel, &policy);
            let mut finder = PairFinder::new(&refs);
            finder
                .find(&recipe, refs[0], &kept_sides, true, &policy, &control)
                .unwrap();
            assert_eq!(finder.kept.len(), 1);
            // Leave too little beside the kept index to build another.
            let pool = control.memory_pool();
            let other = pool.reserve("another consumer");
            other
                .try_grow(pool.available() - finished_index_bytes(sides, cancel))
                .unwrap();
            let pairs = finder
                .find(&recipe, rel, sides, false, &policy, &control)
                .unwrap();
            assert_eq!(pairs.equal_keys, [1; 50]);
            assert!(finder.kept.is_empty());
        });
    }

    #[test]
    fn scan_in_parallel_matches_single_threaded_scan() {
        let recipe = test_recipe(serde_json::json!([rel_json("r", "a", "b", false)]));
        let rel = &recipe.relationships[0];
        let left = HeldView::Owned(test_rows(
            "a",
            PARALLEL_LEFT + 123,
            &[("k", "null_every_7")],
        ));
        let right = HeldView::Owned(test_rows("b", 150, &[("k", "dec")]));
        let sides = Sides::new(
            rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let cancel = AtomicBool::new(false);
        let index = KeyIndex::build_unlimited(&sides, &cancel);
        let policy = test_policy(Limits::default().engine_bytes, 1_000_000);

        let mut total_parallel = 0;
        let par = scan_in_parallel(&sides, &index, &mut total_parallel, &cancel).unwrap();

        let mut total_serial = 0;
        let (ser_found, ser_equal) =
            scan(&sides, &index, true, &mut total_serial, &policy, &cancel).unwrap();

        assert_eq!(total_parallel, total_serial);
        assert_eq!(match_vecs(&par.found), match_vecs(&ser_found.unwrap()));
        assert_eq!(par.equal_keys, ser_equal);
    }

    #[test]
    fn exceeding_candidate_pairs_stops_with_resource_limit() {
        let recipe = test_recipe(serde_json::json!([rel_json("r", "a", "b", false)]));
        let rel = &recipe.relationships[0];
        let left = HeldView::Owned(test_rows("a", 10, &[("k", "hot")]));
        let right = HeldView::Owned(test_rows("b", 5, &[("k", "hot")]));
        let sides = Sides::new(
            rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let cancel = AtomicBool::new(false);
        let policy = test_policy(Limits::default().engine_bytes, 3);
        let control = RunControl::new(&cancel, &policy);
        let mut finder = PairFinder::new(&[rel]);

        let err = finder
            .find(&recipe, rel, &sides, false, &policy, &control)
            .err()
            .expect("exceeding candidate_pairs must fail");
        assert_eq!(err.code, "RESOURCE_LIMIT");
        assert_eq!(err.subject.as_deref(), Some("relationship:r"));
    }

    #[test]
    fn sides_reads_derived_and_calculated_keys_and_measures_their_bytes() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r",
            "from": "a",
            "to": "b",
            "from_keys": ["plain", "bridged", "calc_l"],
            "to_keys": ["plain_r", "calc_r"],
            "cardinality": "many_to_one"
        }))
        .unwrap();
        let left = HeldView::Owned(test_rows("a", 3, &[("plain", "p")]));
        let right = HeldView::Owned(test_rows("b", 2, &[("plain_r", "r")]));
        let bridge_targets = HeldView::Owned(test_rows("t", 2, &[("upstream", "dec")]));
        let mut derived = BTreeMap::new();
        derived.insert(
            "bridged",
            DerivedKey::Bridged(Bridge {
                targets: bridge_targets,
                field: "upstream",
                positions: vec![1, usize::MAX, 0],
            }),
        );
        let left_calc = vec![
            Value::String {
                value: "left_0".into(),
            },
            Value::String {
                value: "longer heap string on the left side".into(),
            },
            Value::Null,
        ];
        derived.insert("calc_l", DerivedKey::Calculated(left_calc));

        let mut calculated = CalculatedKeys::new();
        calculated.insert(
            "calc_r",
            vec![
                Value::Int64 { value: "10".into() },
                Value::Decimal {
                    value: "123456789012345678901234567890.50".into(),
                },
            ],
        );

        let sides = Sides::new(&rel, (&left, &right), derived, calculated, false);
        assert_eq!(sides.key_value(0, "bridged"), ValueRef::Decimal("1.50"));
        assert_eq!(sides.key_value(1, "bridged"), ValueRef::Null);
        assert_eq!(sides.key_value(2, "plain"), ValueRef::String("p_2"));
        assert_eq!(sides.target_value(0, "calc_r"), ValueRef::Int64("10"));
        assert_eq!(sides.target_value(1, "plain_r"), ValueRef::String("r_1"));

        let lk = sides.left_key(0);
        assert_eq!(
            lk.as_slice(),
            [
                ValueRef::String("p_0"),
                ValueRef::Decimal("1.50"),
                ValueRef::String("left_0"),
            ]
        );
        let rk = sides.right_key(1);
        assert_eq!(
            rk.as_slice(),
            [
                ValueRef::String("r_1"),
                ValueRef::Decimal("123456789012345678901234567890.50"),
            ]
        );
        assert!(sides.calculated_bytes() > 5 * size_of::<Value>());
    }
}
