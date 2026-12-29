//! Checks over whole sources and whole outputs.
use super::{
    check, key, key_values, lookups::Matches, progress::Progress, qualify::range_interval_valid,
    records::Records,
};
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Check the intervals of every relationship that matches on dates or ranges.
pub(super) fn check_every_interval(
    records: Records<'_>,
    policy: &Policy,
    progress: &mut Progress,
) -> Result<()> {
    let validating = Instant::now();
    let relationships = &records.recipe.relationships;
    let mut checked = 0;
    for rel in relationships
        .iter()
        .filter(|r| r.validity.is_some() || !r.range_keys.is_empty())
    {
        let targets = records.every(&rel.to);
        check_intervals(rel, &targets, policy)?;
        checked += targets.len();
    }
    let ranged = relationships.iter().any(|r| !r.range_keys.is_empty());
    let what = if ranged {
        "every validity and range interval of every qualified lookup target"
    } else {
        "every validity interval of every date-qualified lookup target"
    };
    progress.pass(
        "data.rate_validity",
        format!("full: {what}; {checked} interval records"),
    );
    progress.time("data_validation", validating);
    Ok(())
}

/// Every validity interval and range interval of a lookup target must be
/// non-empty and non-inverted (or have a null open bound), whether or not any
/// line selects it.
fn check_intervals(rel: &Relationship, rows: &HeldView<'_>, policy: &Policy) -> Result<()> {
    if let Some(v) = &rel.validity {
        let bad: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| match row.value(&v.valid_from) {
                ValueRef::Date(start) => match row.value(&v.valid_to) {
                    ValueRef::Null => false,
                    ValueRef::Date(end) => end <= start,
                    _ => true,
                },
                ValueRef::Timestamp(start) => match row.value(&v.valid_to) {
                    ValueRef::Null => false,
                    ValueRef::Timestamp(end) => !matches!(
                        crate::dates::compare_timestamps(start, end),
                        Ok(std::cmp::Ordering::Less)
                    ),
                    _ => true,
                },
                _ => true,
            })
            .map(|(i, _)| i)
            .collect();
        if !bad.is_empty() {
            let values = bad
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| key_values(rows.at(i), &[v.valid_from.clone(), v.valid_to.clone()]))
                .collect();
            return Err(Error::new(
                "INVALID_INTERVAL",
                Phase::Data,
                format!(
                    "{} {} records have an empty or inverted validity interval; valid_from must be before valid_to, or valid_to null for an open upper bound",
                    bad.len(),
                    rel.to
                ),
            )
            .with_subject(format!("source:{}", rel.to))
            .with_check("data.rate_validity")
            .with_affected(bad.len(), bad.iter().map(|&i| rows.at(i).reference()))
            .with_values(policy.diagnostic_values, values));
        }
    }
    for rk in &rel.range_keys {
        let mut bad = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if !range_interval_valid(rk, row)? {
                bad.push(i);
            }
        }
        if !bad.is_empty() {
            let values = bad
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| key_values(rows.at(i), &[rk.lower.clone(), rk.upper.clone()]))
                .collect();
            let rule = match rk.bounds {
                RangeBounds::Inclusive => format!("{} <= {}", rk.lower, rk.upper),
                RangeBounds::HalfOpen | RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
                    format!("{} < {}", rk.lower, rk.upper)
                }
            };
            return Err(Error::new(
                "INVALID_INTERVAL",
                Phase::Data,
                format!(
                    "{} {} records have an empty or inverted range interval; {rule}, or null for an open bound",
                    bad.len(),
                    rel.to
                ),
            )
            .with_subject(format!("source:{}", rel.to))
            .with_check("data.rate_validity")
            .with_affected(bad.len(), bad.iter().map(|&i| rows.at(i).reference()))
            .with_values(policy.diagnostic_values, values));
        }
    }
    Ok(())
}

/// Records of one source that share a non-null key of one uniqueness check.
pub(super) struct ClashGroup {
    /// Names the group in evidence. Groups are numbered once per run, from 1.
    pub(super) number: usize,
    pub(super) check_id: String,
    pub(super) keys: Vec<String>,
    /// Positions of the records, in source read order (`len >= 2`).
    pub(super) members: Vec<usize>,
}

/// The clashing groups of one source.
pub(super) struct Clashes {
    /// For each record, the groups it is in, in check declaration order.
    pub(super) per_row: Vec<Vec<Arc<ClashGroup>>>,
    /// Every group, in number order.
    pub(super) groups: Vec<Arc<ClashGroup>>,
}

/// The clashes of each source that declares a uniqueness check.
pub(super) type Uniqueness = BTreeMap<String, Clashes>;

/// Check every declared business-key uniqueness rule on every source. Records
/// sharing a non-null key tuple are collected into clashing groups and reported
/// as warnings without failing the run; records with any null key component do
/// not clash. Groups are numbered by source and check in declaration order, then by
/// their first record.
pub(super) fn check_uniqueness(
    declared: &Recipe,
    sources: &BTreeMap<String, HeldRows>,
    policy: &Policy,
    cancel: &AtomicBool,
    progress: &mut Progress,
    diagnostics: &mut Vec<Error>,
) -> Result<Uniqueness> {
    let mut uniqueness = Uniqueness::new();
    let mut total_checks = 0usize;
    let mut checked_rows = 0usize;
    let mut clashing_records = 0usize;
    let mut numbered = 0usize;
    for source in declared.sources.iter().filter(|s| !s.unique.is_empty()) {
        let rows = &sources[&source.id];
        checked_rows += rows.len();
        let mut per_row: Vec<Vec<Arc<ClashGroup>>> = vec![vec![]; rows.len()];
        let mut source_groups = vec![];
        let mut source_clashed = vec![false; rows.len()];
        for u in &source.unique {
            total_checks += 1;
            let mut groups: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                if i % 1024 == 0 {
                    check(cancel)?;
                }
                if let Some(k) = key(row, &u.keys)? {
                    groups.entry(k).or_default().push(i);
                }
            }
            let mut affected_flags = vec![false; rows.len()];
            // A hash map gives its groups in any order.
            let mut clashing: Vec<Vec<usize>> = groups
                .into_values()
                .filter(|members| members.len() > 1)
                .collect();
            clashing.sort_unstable_by_key(|members| members[0]);
            for members in clashing {
                numbered += 1;
                let group = Arc::new(ClashGroup {
                    number: numbered,
                    check_id: u.id.clone(),
                    keys: u.keys.clone(),
                    members,
                });
                for &idx in &group.members {
                    affected_flags[idx] = true;
                    source_clashed[idx] = true;
                    per_row[idx].push(group.clone());
                }
                source_groups.push(group);
            }
            let affected: Vec<usize> = affected_flags
                .iter()
                .enumerate()
                .filter_map(|(i, &hit)| hit.then_some(i))
                .collect();
            if !affected.is_empty() {
                let sample_values: Vec<serde_json::Value> = affected
                    .iter()
                    .take(Error::SAMPLE_CAP)
                    .map(|&i| key_values(rows.at(i), &u.keys))
                    .collect();
                diagnostics.push(
                    Error::new(
                        "DUPLICATE_BUSINESS_KEY",
                        Phase::Source,
                        format!(
                            "{} {} records share duplicate values for declared unique key {} ({}); each affected anchor line is marked duplicate",
                            affected.len(),
                            source.id,
                            u.id,
                            u.keys.join(", ")
                        ),
                    )
                    .warning()
                    .with_subject(format!("source:{}/unique:{}", source.id, u.id))
                    .with_check("source.uniqueness")
                    .with_affected(affected.len(), affected.iter().map(|&i| rows.at(i).reference()))
                    .with_values(policy.diagnostic_values, sample_values),
                );
            }
        }
        clashing_records += source_clashed.into_iter().filter(|&b| b).count();
        uniqueness.insert(
            source.id.clone(),
            Clashes {
                per_row,
                groups: source_groups,
            },
        );
    }
    if total_checks > 0 {
        progress.pass(
            "source.uniqueness",
            format!(
                "full: {total_checks} declared uniqueness checks across {checked_rows} source records; {clashing_records} records in clashing groups"
            ),
        );
    }
    Ok(uniqueness)
}

/// Population and identity invariants of one output, asserted after execution:
/// every selected anchor line appears exactly once, in both the output (or its
/// group members) and the evidence, and a line-grain output without a final
/// filter keeps every eligible line.
pub(super) fn check_population(
    output: &Output,
    anchor_records: usize,
    selected: usize,
    repeated: usize,
    eligible: usize,
    evidence_rows: usize,
    output_lines: usize,
) -> Result<()> {
    let kept_all = output.filter.is_some() || !output.aggregates.is_empty() || selected == eligible;
    if repeated == 0
        && evidence_rows == selected
        && output_lines == selected
        && eligible <= anchor_records
        && kept_all
    {
        return Ok(());
    }
    Err(Error::new(
        "POPULATION_INVARIANT",
        Phase::Execution,
        format!(
            "output {} broke its population: {anchor_records} anchor records, {eligible} eligible, {selected} selected, {output_lines} output lines, {evidence_rows} evidence records, {repeated} repeated",
            output.id
        ),
    )
    .with_subject(format!("output:{}", output.id))
    .with_check("output.population"))
}

/// Keep those of `all` that `others` has as well. Both are in order.
fn keep_common(all: &mut Vec<u32>, others: &[u32]) {
    // A bit for each number up to the last. Comparing the numbers of both lists would be
    // slower when they come in no pattern, because the processor could not guess the results.
    let last = others.last().map_or(0, |last| *last as usize);
    let mut bits = vec![0u64; last / 64 + 1];
    for other in others {
        bits[*other as usize / 64] |= 1 << (other % 64);
    }
    let mut kept = 0;
    for at in 0..all.len() {
        let own = all[at];
        let word = bits.get(own as usize / 64).copied().unwrap_or(0);
        all[kept] = own;
        kept += (word >> (own % 64) & 1) as usize;
    }
    all.truncate(kept);
}

/// Report missing parents for each relationship selected by a detail output.
/// For sources without an explicitly selected parent, report records with no parent anywhere.
pub(super) fn orphan_details(records: Records<'_>, matches: &Matches) -> Vec<Error> {
    let recipe = records.recipe;
    let mut selected: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for output in &recipe.outputs {
        if let Some(id) = output.detail_relationship.as_deref() {
            selected.entry(&output.anchor).or_default().insert(id);
        }
    }
    // Those that no relationship so far attaches.
    let mut all_orphans: BTreeMap<(&str, Option<&str>), Vec<u32>> = BTreeMap::new();
    for rel in &recipe.relationships {
        if rel.cardinality != Cardinality::OneToMany {
            continue;
        }
        let missed = &matches.missed_detail[&rel.id];
        let named = if let Some(parents) = selected.get(rel.to.as_str()) {
            if parents.contains(rel.id.as_str()) {
                Some(rel.id.as_str())
            } else if recipe.population(&rel.from).is_some() {
                None // Keep reporting activity that matches no population member.
            } else {
                continue;
            }
        } else {
            None
        };
        all_orphans
            .entry((rel.to.as_str(), named))
            .and_modify(|orphans| keep_common(orphans, missed))
            .or_insert_with(|| missed.clone());
    }
    all_orphans
        .into_iter()
        .filter_map(|((detail, relationship), orphans)| {
            let details = records.every(detail);
            if orphans.is_empty() {
                return None;
            }
            // Finer records of a population's activity that match no member.
            let activity = recipe.relationships.iter().any(|r| {
                r.to == detail
                    && r.cardinality == Cardinality::OneToMany
                    && relationship.is_none_or(|id| id == r.id)
                    && recipe.population(&r.from).is_some()
            });
            let (code, phase, check, message) = if let Some(id) = relationship.filter(|_| !activity) {
                (
                    "ORPHAN_DETAIL",
                    Phase::Source,
                    "detail.parent",
                    format!("{} {detail} detail records have no parent through {id}", orphans.len()),
                )
            } else if activity {
                (
                    "POPULATION_UNMATCHED",
                    Phase::Population,
                    "population.coverage",
                    format!(
                        "{} {detail} records match no member of the explicit population; they are counted here and never widen it",
                        orphans.len()
                    ),
                )
            } else {
                (
                    "ORPHAN_DETAIL",
                    Phase::Source,
                    "detail.parent",
                    format!(
                        "{} {detail} detail records have no parent line; they are not output lines",
                        orphans.len()
                    ),
                )
            };
            let samples: Vec<_> = orphans
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| details.at(i as usize).reference())
                .collect();
            let mut diagnostic = Error::new(code, phase, message)
                .warning()
                .with_subject(relationship.map_or_else(
                    || format!("source:{detail}"),
                    |id| format!("relationship:{id}"),
                ))
                .with_check(check)
                .with_affected(orphans.len(), &samples);
            diagnostic.context = Some(
                serde_json::json!({"severity":"warning","source":detail,"count":orphans.len(),"samples":samples,"truncated":orphans.len() > Error::SAMPLE_CAP})
                    .to_string(),
            );
            Some(diagnostic)
        })
        .collect()
}

/// What the checks of detail records and population activity covered.
pub(super) fn report_details(recipe: &Recipe, progress: &mut Progress) {
    progress.pass(
        "detail.parent",
        "full: every detail record checked for a parent line",
    );
    if !recipe.populations.is_empty() {
        progress.pass(
            "population.coverage",
            "full: every finer record of every population activity joined one member or was counted as unmatched; unmatched records never widen a population",
        );
    }
}

/// Allocation partitions are the quantity source's grain keys. Like any identity
/// they must be present and unique, whatever the source's declared identity.
pub(super) fn check_partitions(
    recipe: &Recipe,
    sources: &BTreeMap<String, HeldRows>,
) -> Result<()> {
    for output in &recipe.outputs {
        for a in &output.allocations {
            let rows = &sources[&a.quantity.source];
            let mut seen = std::collections::HashSet::new();
            let (mut nulls, mut repeated) = (vec![], vec![]);
            for row in rows.iter() {
                match key(row, &a.partition)? {
                    None => nulls.push(row.reference()),
                    Some(k) => {
                        if !seen.insert(k) {
                            repeated.push(row.reference());
                        }
                    }
                }
            }
            for (code, references, what) in [
                ("NULL_IDENTITY", nulls, "have a null partition key"),
                (
                    "DUPLICATE_IDENTITY",
                    repeated,
                    "repeat the partition keys of an earlier record",
                ),
            ] {
                if !references.is_empty() {
                    return Err(Error::new(
                        code,
                        Phase::Data,
                        format!(
                            "{} {} records {what} {:?} of allocation {}; each partition must be exactly one record",
                            references.len(),
                            a.quantity.source,
                            a.partition,
                            a.name
                        ),
                    )
                    .with_subject(format!("source:{}", a.quantity.source))
                    .with_check("data.identity")
                    .with_affected(references.len(), references));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::keep_common;

    #[test]
    fn only_what_both_lists_have_is_kept() {
        for (all, others, kept) in [
            (vec![], vec![1, 2], vec![]),
            (vec![1, 2], vec![], vec![]),
            (vec![0, 3, 4, 9], vec![1, 3, 5, 9, 12], vec![3, 9]),
            (vec![2, 7], vec![0, 1, 2], vec![2]),
            (vec![5, 6, 7], vec![5, 6, 7], vec![5, 6, 7]),
        ] {
            let mut common = all.clone();
            keep_common(&mut common, &others);
            assert_eq!(common, kept, "{all:?} {others:?}");
        }
    }
}
