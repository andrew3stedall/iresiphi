//! Find, for each record on one side of a relationship, the records on the other
//! side that match it.
use super::{
    LINE_CHUNK,
    calculated_keys::CalculatedKeys,
    check,
    column_pairs::{self, Compared, Step, parts},
    evidence_budget,
    key_links::Search,
    key_partitions::MATCHED_ROWS,
    lookups::DerivedKey,
    matched::MatchLists,
    qualify::qualified,
    temporal,
};
use crate::admission::RunControl;
use crate::columns::{NOWHERE, part_of};
use crate::held::HeldView;
use crate::model::*;
use crate::parallel;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Left records below which matching them on several threads is not worth it.
pub(super) const PARALLEL_LEFT: usize = 8192;

/// The records of both sides of one relationship.
pub(super) struct Sides<'a> {
    pub(super) rel: &'a Relationship,
    pub(super) left: &'a HeldView<'a>,
    pub(super) right: &'a HeldView<'a>,
    /// Keys of the left side that are read through an earlier lookup or calculated, by
    /// name.
    pub(super) derived: BTreeMap<&'a str, DerivedKey<'a>>,
    /// Keys of the right side that are calculated, by name.
    pub(super) calculated: CalculatedKeys<'a>,
}

impl<'a> Sides<'a> {
    pub(super) fn new(
        rel: &'a Relationship,
        (left, right): (&'a HeldView<'a>, &'a HeldView<'a>),
        derived: BTreeMap<&'a str, DerivedKey<'a>>,
        calculated: CalculatedKeys<'a>,
    ) -> Self {
        Self {
            rel,
            left,
            right,
            derived,
            calculated,
        }
    }

    /// Key component `name` of left record `i`.
    pub(super) fn key_value(&self, i: usize, name: &str) -> ValueRef<'_> {
        match self.derived.get(name) {
            Some(key) => key.value(i),
            None => self.left.at(i).value(name),
        }
    }
}

/// What matching one relationship found.
pub(super) struct Pairs {
    /// For each left record, the positions of the right records that match it.
    pub(super) found: MatchLists,
    /// For each left record, how many right records have an equal key. The other
    /// conditions of the relationship then decide which of them match. It can be empty
    /// when there are none, and all of them do.
    pub(super) equal_keys: Vec<u32>,
    /// The right records that no left record matches, in order. Only known when it is
    /// certain that no right record matches several.
    pub(super) missed: Option<Vec<u32>>,
}

/// Matches the relationships of a run one after another.
pub(super) struct PairFinder {
    /// Pairs of the whole run so far, which may not exceed `limits.candidate_pairs`.
    total: usize,
    /// Most threads that build and scan a search.
    threads: usize,
}

impl PairFinder {
    pub(super) fn new() -> Self {
        Self {
            total: 0,
            threads: parallel::workers(),
        }
    }

    /// Match both sides of `sides.rel`.
    ///
    /// Equality-only and short-history dated lookups run directly by column. Ranges,
    /// timestamp validity, long histories, and error reporting reuse the same column
    /// [`Search`] within the run's memory budget.
    pub(super) fn find(
        &mut self,
        sides: &Sides<'_>,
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
        if sides.left.len() == 0 || sides.right.len() == 0 {
            return Ok(Pairs {
                found: MatchLists::Single(Arc::new(vec![NOWHERE; sides.left.len()])),
                equal_keys: if has_dates_or_ranges(sides.rel) {
                    vec![0; sides.left.len()]
                } else {
                    Vec::new()
                },
                missed: None,
            });
        }
        let compared = Compared::new(sides).ok_or_else(|| {
            Error::new(
                "INTERNAL_ERROR",
                Phase::Execution,
                "invalid key value in relationship",
            )
        })?;
        let finding = column_pairs::Finding {
            remaining: policy.limits.candidate_pairs.saturating_sub(self.total),
            threads: self.threads,
            cancel,
        };
        match column_pairs::match_sides(&compared, sides, &finding)? {
            Step::Done(found) => {
                self.total += found.count;
                Ok(found.pairs)
            }
            Step::OverBudget => Err(index_over_budget(sides, policy)),
            Step::Qualify(search) => self.qualify_through(sides, search, policy, cancel),
        }
    }

    /// Match through `search` using `temporal::sweep` for long histories or direct
    /// qualification scan otherwise, enforcing `limits.engine_bytes` and
    /// `limits.candidate_pairs`.
    fn qualify_through(
        &mut self,
        sides: &Sides<'_>,
        search: Search<'_>,
        policy: &Policy,
        cancel: &RunControl<'_>,
    ) -> Result<Pairs> {
        let Sides { rel, left, .. } = *sides;
        let largest = search.links.largest();
        let remaining = policy.limits.candidate_pairs.saturating_sub(self.total);
        let long_history = largest >= temporal::MIN_HISTORY && left.len() >= temporal::MIN_HISTORY;
        if let Some(validity) = rel.validity.as_ref().filter(|_| long_history) {
            let firsts_bytes = left.len().saturating_mul(size_of::<u32>());
            if search
                .memory
                .try_resize(search.bytes.saturating_add(firsts_bytes))
                .is_ok()
            {
                let firsts = all_firsts(&search, left.len(), self.threads, cancel)?;
                if temporal::reaches_long_history(&firsts, &search.links, cancel)? {
                    let swept = temporal::sweep(
                        sides,
                        validity,
                        (&firsts, &search.links),
                        temporal::Budget {
                            remaining,
                            reservation: &search.memory,
                            pair_limit_error: &|| over_pair_limit(rel, policy),
                        },
                        cancel,
                    )?;
                    if let Some(swept) = swept {
                        self.total += swept.count;
                        check(cancel)?;
                        return Ok(Pairs {
                            found: swept.pairs,
                            equal_keys: swept.key_counts,
                            missed: None,
                        });
                    }
                }
            }
            search.memory.resize(search.bytes);
        }
        let most = left.len().saturating_mul(largest);
        let pair_bytes = remaining
            .min(most)
            // A list that grows is held twice while it moves to twice the space.
            .saturating_mul(3 * size_of::<u32>());
        let result_bytes = left
            .len()
            .saturating_mul(MatchLists::RECORD_BYTES + size_of::<u32>())
            .saturating_add(pair_bytes);
        let needed = search.bytes.saturating_add(result_bytes).max(1);
        if search.memory.try_resize(needed).is_err() {
            return Err(Error::new(
                "RESOURCE_LIMIT",
                Phase::Lookup,
                format!(
                    "relationship {} needs more than limits.engine_bytes ({}) for its index and matches",
                    rel.id, policy.limits.engine_bytes
                ),
            )
            .with_subject(format!("relationship:{}", rel.id))
            .with_loosening("Raise limits.engine_bytes explicitly."));
        }
        if most <= remaining && left.len() > PARALLEL_LEFT {
            let pairs = scan_in_parallel(sides, &search, self.threads, &mut self.total, cancel)?;
            check(cancel)?;
            return Ok(pairs);
        }
        let (found, equal_keys) = scan(sides, &search, &mut self.total, policy, cancel)?;
        check(cancel)?;
        Ok(Pairs {
            found,
            equal_keys,
            missed: None,
        })
    }
}

fn has_dates_or_ranges(rel: &Relationship) -> bool {
    rel.validity.is_some() || !rel.range_keys.is_empty()
}

/// Materialize the first matching right position for every left record.
fn all_firsts(
    search: &Search<'_>,
    left: usize,
    threads: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u32>> {
    let mut firsts = Vec::with_capacity(left);
    parallel::ordered(
        threads,
        |part: Range<usize>| {
            check(cancel)?;
            Ok(search.firsts(part))
        },
        |submit| parts(left, threads).try_for_each(submit),
        |chunk: Result<Vec<u32>>| {
            firsts.extend_from_slice(&chunk?);
            Ok(())
        },
    )?;
    Ok(firsts)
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

/// Match through `search` on worker threads. The caller has established that the
/// pairs cannot exceed the limit.
fn scan_in_parallel(
    sides: &Sides<'_>,
    search: &Search<'_>,
    threads: usize,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<Pairs> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = MatchLists::with_capacity(left.len());
    let mut equal_keys = Vec::with_capacity(left.len());
    parallel::ordered(
        threads,
        |chunk: Range<usize>| {
            check(cancel)?;
            let firsts = search.firsts(chunk.clone());
            let mut lists = MatchLists::with_capacity(chunk.len());
            let mut equal_keys = Vec::with_capacity(chunk.len());
            let mut list = Vec::new();
            for (i, first) in chunk.zip(firsts) {
                if i % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                list.clear();
                if first == NOWHERE {
                    equal_keys.push(0);
                    lists.push(&list);
                    continue;
                }
                equal_keys.push(search.links.count(first));
                let value = |name: &str| sides.key_value(i, name);
                let mut candidate = first;
                while candidate != NOWHERE {
                    if qualified(rel, &value, right.at(candidate as usize))? {
                        list.push(candidate);
                    }
                    candidate = search.links.next(candidate);
                }
                lists.push(&list);
            }
            Ok((lists, equal_keys))
        },
        |submit| parts(left.len(), threads).try_for_each(submit),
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
    Ok(Pairs {
        found,
        equal_keys,
        missed: None,
    })
}

/// Match through `search`, counting every pair against the limit in source order.
fn scan(
    sides: &Sides<'_>,
    search: &Search<'_>,
    total: &mut usize,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(MatchLists, Vec<u32>)> {
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut found = MatchLists::with_capacity(left.len());
    let mut equal_keys = Vec::with_capacity(left.len());
    let mut list = Vec::new();
    let step = part_of(MATCHED_ROWS);
    for start in (0..left.len()).step_by(step) {
        let end = (start + step).min(left.len());
        let firsts = search.firsts(start..end);
        for (l, first) in (start..end).zip(firsts) {
            if l % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            list.clear();
            if first == NOWHERE {
                equal_keys.push(0);
                found.push(&list);
                continue;
            }
            equal_keys.push(search.links.count(first));
            let value = |name: &str| sides.key_value(l, name);
            let mut candidate = first;
            while candidate != NOWHERE {
                if qualified(rel, &value, right.at(candidate as usize))? {
                    *total += 1;
                    if *total > policy.limits.candidate_pairs {
                        return Err(over_pair_limit(rel, policy));
                    }
                    list.push(candidate);
                }
                candidate = search.links.next(candidate);
            }
            found.push(&list);
        }
    }
    Ok((found, equal_keys))
}

/// Reference oracle for tests: maps right records by canonical key and checks
/// every candidate in source order.
#[cfg(test)]
pub(super) fn by_record(sides: &Sides<'_>, policy: &Policy) -> Result<Pairs> {
    use std::collections::HashMap;
    let Sides {
        rel, left, right, ..
    } = *sides;
    let mut buckets: HashMap<String, Vec<u32>> = HashMap::new();
    for r in 0..right.len() {
        let key: Vec<ValueRef<'_>> = rel
            .to_keys
            .iter()
            .map(|k| match sides.calculated.get(k.name.as_str()) {
                Some(values) => values.value(r),
                None => right.at(r).value(&k.name),
            })
            .collect();
        if let Some(canonical) = crate::scalar::canonical_key(key.iter().copied())? {
            buckets.entry(canonical).or_default().push(r as u32);
        }
    }
    let mut found = MatchLists::with_capacity(left.len());
    let mut equal_keys = Vec::with_capacity(left.len());
    let mut total = 0usize;
    let mut list = Vec::new();
    for l in 0..left.len() {
        let key: Vec<ValueRef<'_>> = rel
            .from_keys
            .iter()
            .map(|k| sides.key_value(l, &k.name))
            .collect();
        list.clear();
        if let Some(canonical) = crate::scalar::canonical_key(key.iter().copied())?
            && let Some(bucket) = buckets.get(&canonical)
        {
            equal_keys.push(bucket.len() as u32);
            for &candidate in bucket {
                if qualified(
                    rel,
                    &|name| sides.key_value(l, name),
                    right.at(candidate as usize),
                )? {
                    total += 1;
                    if total > policy.limits.candidate_pairs {
                        return Err(over_pair_limit(rel, policy));
                    }
                    list.push(candidate);
                }
            }
        } else {
            equal_keys.push(0);
        }
        found.push(&list);
    }
    Ok(Pairs {
        found,
        equal_keys,
        missed: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::calculated_keys::KeyValues;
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
                    field_locations: None,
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

    fn rel_json(id: &str, from: &str, to: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "from": from,
            "to": to,
            "from_keys": ["k"],
            "to_keys": ["k"],
            "cardinality": "many_to_one"
        })
    }

    fn match_vecs(lists: &MatchLists) -> Vec<Vec<u32>> {
        lists.iter().map(|s| s.to_vec()).collect()
    }

    const UNIQUE_RIGHT: usize = 20_000;

    fn unique_sides(validity: bool, test: impl FnOnce(&Relationship, &Sides<'_>, &AtomicBool)) {
        let mut rel = rel_json("r", "a", "b");
        if validity {
            rel["validity"] =
                serde_json::json!({"date": "dt", "valid_from": "start", "valid_to": "end"});
        }
        let rel: Relationship = serde_json::from_value(rel).unwrap();
        let left = HeldView::Owned(test_rows("a", 50, &[("k", "row"), ("dt", "2026-01-15")]));
        let right = HeldView::Owned(test_rows(
            "b",
            UNIQUE_RIGHT,
            &[("k", "row"), ("start", "2026-01-01"), ("end", "2026-02-01")],
        ));
        let sides = Sides::new(&rel, (&left, &right), BTreeMap::new(), BTreeMap::new());
        test(&rel, &sides, &AtomicBool::new(false));
    }

    #[test]
    fn building_an_index_counts_against_engine_bytes() {
        unique_sides(false, |_rel, sides, cancel| {
            let policy = test_policy(Limits::default().engine_bytes, 1_000_000);
            let control = RunControl::new(cancel, &policy);
            let pairs = PairFinder::new().find(sides, &policy, &control).unwrap();
            assert_eq!(pairs.found.total(), 50);
            let peak = control.memory_pool().peak_reserved();
            assert!(peak > 0, "{peak}");
        });
    }

    #[test]
    fn an_index_that_cannot_be_built_stops_with_resource_limit() {
        for validity in [false, true] {
            unique_sides(validity, |_rel, sides, cancel| {
                let limit = 1024;
                let policy = test_policy(limit, 1_000_000);
                let control = RunControl::new(cancel, &policy);
                let err = PairFinder::new()
                    .find(sides, &policy, &control)
                    .err()
                    .expect("an index that cannot be built must fail");
                assert_eq!(err.code, "RESOURCE_LIMIT");
                assert_eq!(err.phase, Phase::Lookup);
                assert_eq!(err.subject.as_deref(), Some("relationship:r"));
                assert_eq!(
                    err.loosens.as_deref(),
                    Some("Raise limits.engine_bytes explicitly.")
                );
            });
        }
    }

    #[test]
    fn scan_in_parallel_matches_single_threaded_scan() {
        let rel: Relationship = serde_json::from_value(rel_json("r", "a", "b")).unwrap();
        let left = HeldView::Owned(test_rows(
            "a",
            PARALLEL_LEFT + 123,
            &[("k", "null_every_7")],
        ));
        let right = HeldView::Owned(test_rows("b", 150, &[("k", "dec")]));
        let sides = Sides::new(&rel, (&left, &right), BTreeMap::new(), BTreeMap::new());
        let cancel = AtomicBool::new(false);
        let policy = test_policy(Limits::default().engine_bytes, 1_000_000);
        let control = RunControl::new(&cancel, &policy);
        let compared = Compared::new(&sides).unwrap();
        let search = super::super::key_partitions::search(compared.sides(), 4, &control)
            .unwrap()
            .unwrap();

        let mut total_parallel = 0;
        let par = scan_in_parallel(&sides, &search, 4, &mut total_parallel, &cancel).unwrap();

        let mut total_serial = 0;
        let (ser_found, ser_equal) =
            scan(&sides, &search, &mut total_serial, &policy, &cancel).unwrap();

        assert_eq!(total_parallel, total_serial);
        assert_eq!(match_vecs(&par.found), match_vecs(&ser_found));
        assert_eq!(par.equal_keys, ser_equal);
    }

    #[test]
    fn exceeding_candidate_pairs_stops_with_resource_limit() {
        let rel: Relationship = serde_json::from_value(rel_json("r", "a", "b")).unwrap();
        let left = HeldView::Owned(test_rows("a", 10, &[("k", "hot")]));
        let right = HeldView::Owned(test_rows("b", 5, &[("k", "hot")]));
        let sides = Sides::new(&rel, (&left, &right), BTreeMap::new(), BTreeMap::new());
        let cancel = AtomicBool::new(false);
        let policy = test_policy(Limits::default().engine_bytes, 3);
        let control = RunControl::new(&cancel, &policy);
        let mut finder = PairFinder::new();

        let err = finder
            .find(&sides, &policy, &control)
            .err()
            .expect("exceeding candidate_pairs must fail");
        assert_eq!(err.code, "RESOURCE_LIMIT");
        assert_eq!(err.subject.as_deref(), Some("relationship:r"));
    }

    #[test]
    fn sides_reads_derived_and_calculated_keys() {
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
                positions: std::sync::Arc::new(vec![1, crate::columns::NOWHERE, 0]),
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
        derived.insert("calc_l", DerivedKey::Calculated(KeyValues::Each(left_calc)));

        let mut calculated = CalculatedKeys::new();
        calculated.insert(
            "calc_r",
            KeyValues::Each(vec![
                Value::Int64 { value: "10".into() },
                Value::Decimal {
                    value: "123456789012345678901234567890.50".into(),
                },
            ]),
        );

        let sides = Sides::new(&rel, (&left, &right), derived, calculated);
        assert_eq!(sides.key_value(0, "bridged"), ValueRef::Decimal("1.50"));
        assert_eq!(sides.key_value(1, "bridged"), ValueRef::Null);
        assert_eq!(sides.key_value(2, "plain"), ValueRef::String("p_2"));
    }
}
