//! Find, for each record on one side of a relationship, the records on the other
//! side that match it.
use super::{
    batches::LINE_CHUNK,
    check,
    engine_join::EngineJoin,
    evidence_budget,
    lookups::{Bridge, Candidates},
    qualify::qualified,
    temporal,
};
use crate::admission::RunControl;
use crate::model::*;
use crate::parallel;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

/// Left records below which matching them on several threads is not worth it.
const PARALLEL_LEFT: usize = 8192;

/// The records of both sides of one relationship.
pub(super) struct Sides<'a> {
    pub(super) rel: &'a Relationship,
    pub(super) left: &'a [Row],
    pub(super) right: &'a [Row],
    /// Keys of the left side that are read through an earlier lookup, by name.
    pub(super) bridges: BTreeMap<&'a str, Bridge<'a>>,
}

impl Sides<'_> {
    /// Key component `name` of left record `i`.
    pub(super) fn key_value(&self, i: usize, name: &str) -> &Value {
        self.bridges
            .get(name)
            .map(|b| b.value(i))
            .or_else(|| self.left[i].fields.get(name))
            .unwrap_or(&Value::Null)
    }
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
    sides: &'a Sides<'a>,
    by_key: std::collections::HashMap<crate::scalar::MatchKey<'a>, Candidates, ahash::RandomState>,
    /// Most records that share one key.
    largest: usize,
}

impl<'a> KeyIndex<'a> {
    fn build(sides: &'a Sides<'a>, cancel: &AtomicBool) -> Result<Self> {
        let mut by_key =
            std::collections::HashMap::<_, Candidates, _>::with_hasher(ahash::RandomState::new());
        for (i, row) in sides.right.iter().enumerate() {
            if i % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            if let Some(k) = crate::scalar::match_key(row, &sides.rel.to_keys)? {
                by_key.entry(k).or_default().push(i);
            }
        }
        let largest = by_key.values().map(|rows| rows.len()).max().unwrap_or(0);
        Ok(Self {
            sides,
            by_key,
            largest,
        })
    }

    /// The right records whose key equals that of left record `i`, if any.
    fn equal(&self, i: usize) -> Result<Option<&Candidates>> {
        let sides = self.sides;
        let keys = &sides.rel.from_keys;
        let key = if sides.bridges.is_empty() {
            crate::scalar::match_key(&sides.left[i], keys)?
        } else {
            crate::scalar::match_values(keys.iter().map(|name| sides.key_value(i, name)))?
        };
        Ok(key.and_then(|key| self.by_key.get(&key)))
    }

    /// Memory the index holds.
    fn bytes(&self) -> usize {
        let entry = std::mem::size_of::<(crate::scalar::MatchKey<'_>, Candidates)>() + 2;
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

/// Match both sides of a relationship. `total` counts the pairs of the whole run,
/// which may not exceed `limits.candidate_pairs`.
///
/// Every way of matching gives the same pairs. Long histories of dated records are
/// swept in date order. Otherwise an index of the right side finds them, when it
/// and the pairs fit in the run's memory budget, and the engine joins them when
/// not.
pub(super) fn find_pairs(
    recipe: &Recipe,
    sides: &Sides<'_>,
    derived_target: bool,
    engine: &EngineJoin,
    total: &mut usize,
    policy: &Policy,
    cancel: &RunControl<'_>,
) -> Result<Pairs> {
    let Sides { rel, left, .. } = *sides;
    let index = KeyIndex::build(sides, cancel)?;
    let reservation =
        datafusion::execution::memory_pool::MemoryConsumer::new("local relationship index")
            .register(&cancel.memory_pool());
    let remaining = policy.limits.candidate_pairs.saturating_sub(*total);
    let long_history = index.largest >= temporal::MIN_HISTORY
        && left.len() >= temporal::MIN_HISTORY
        && (rel.range_keys.is_empty() || !derived_target);
    if let Some(validity) = rel.validity.as_ref().filter(|_| long_history)
        && temporal::reaches_long_history(
            left.len(),
            |i| index.equal(i).map(|bucket| bucket.map(|rows| rows.len())),
            cancel,
        )?
        && reservation.try_grow(index.bytes()).is_ok()
    {
        let swept = temporal::sweep(
            (rel, validity),
            (left, sides.right),
            |i| index.equal(i),
            temporal::Budget {
                remaining,
                reservation: &reservation,
                pair_limit_error: &|| over_pair_limit(rel, policy),
            },
            cancel,
        )?;
        if let Some(swept) = swept {
            *total += swept.count;
            check(cancel)?;
            return Ok(Pairs {
                found: swept.pairs,
                equal_keys: swept.key_counts,
            });
        }
        reservation.free();
    }
    // Reuse pairs from the ordered scan for large joins without range keys
    // when the upper bound fits the pool. The engine join can make smaller
    // reservations when it does not fit.
    let most = left.len().saturating_mul(index.largest);
    let keep = rel.range_keys.is_empty() && left.len().max(sides.right.len()) >= LINE_CHUNK && {
        let pair_bytes = remaining
            .min(most)
            .saturating_mul(4 * std::mem::size_of::<usize>());
        let result_bytes = left
            .len()
            .saturating_mul(std::mem::size_of::<Candidates>())
            .saturating_add(pair_bytes);
        reservation
            .try_grow(index.bytes().saturating_add(result_bytes).max(1))
            .is_ok()
    };
    if keep && most <= remaining && left.len() > PARALLEL_LEFT {
        let pairs = scan_in_parallel(sides, &index, total, cancel)?;
        check(cancel)?;
        return Ok(pairs);
    }
    let (found, equal_keys) = scan(sides, &index, keep, total, policy, cancel)?;
    drop(index);
    let found = match found {
        Some(found) => {
            check(cancel)?;
            found
        }
        None => engine.pairs(recipe, sides, cancel)?,
    };
    Ok(Pairs { found, equal_keys })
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
                    let equal = index.equal(i)?;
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
        let Some(equal) = index.equal(l)? else {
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
