//! Match the records of every relationship, decide how each lookup resolved, and
//! read values through the ones that did.
use super::{
    agreement::{candidates_agree_for_rel, read_fields_by_relationship},
    batches::LINE_CHUNK,
    check,
    pairs::{PairFinder, Pairs, Sides},
    populations::{DERIVED_PERIOD, with_periods},
    progress::Progress,
    reading::pushed_eligibility_note,
    records::{Records, View},
    relationship,
    status::RowStatus,
};
use crate::admission::RunControl;
use crate::cancel::RunPhase;
use crate::model::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) type Candidates = smallvec::SmallVec<[usize; 2]>;

/// A dotted key borrows the terminal field from the upstream match. Only
/// the target positions vary per anchor, even for a multi-hop path.
pub(super) struct Bridge<'a> {
    pub(super) targets: Cow<'a, [Row]>,
    pub(super) field: &'a str,
    pub(super) positions: Vec<usize>,
}

impl Bridge<'_> {
    pub(super) fn value(&self, i: usize) -> &Value {
        self.targets
            .get(self.positions[i])
            .and_then(|row| row.fields.get(self.field))
            .unwrap_or(&Value::Null)
    }
}

/// What every relationship matched, by relationship.
#[derive(Default)]
pub(super) struct Matches {
    /// For each record the relationship starts from, the positions of the records
    /// that match it.
    pub(super) candidates: BTreeMap<String, Vec<Candidates>>,
    /// How each of those lookups resolved.
    pub(super) outcomes: BTreeMap<String, Vec<Outcome>>,
    /// Detail records claimed by more than one parent.
    pub(super) shared_detail: BTreeMap<String, BTreeSet<usize>>,
    /// Whether any lookup resolved through several agreeing records.
    pub(super) has_agreements: bool,
}

/// Status of one anchor's to-one lookup, decided after counting every qualified
/// candidate. Only `matched` selects a value.
#[derive(Clone, Debug)]
pub(super) struct Outcome {
    pub(super) status: RowStatus,
    pub(super) reason: Option<String>,
    /// Unresolved because a key component comes from an unresolved earlier lookup.
    pub(super) inherited: bool,
    /// Matched through more than one qualified candidate that agreed on every
    /// field the recipe reads from the relationship.
    pub(super) agreed_duplicates: bool,
}

impl Outcome {
    pub(super) fn new(rel: &Relationship, status: RowStatus, detail: Option<String>) -> Self {
        Self {
            status,
            reason: detail.map(|d| format!("{} {status}: {d}", rel.id)),
            inherited: false,
            agreed_duplicates: false,
        }
    }
}

/// The relationships in an order where each comes after those its keys are read
/// through, and otherwise by name.
pub(super) fn matching_order(recipe: &Recipe) -> Result<Vec<&Relationship>> {
    let mut ordered: Vec<&Relationship> = vec![];
    let mut pending: Vec<_> = recipe.relationships.iter().collect();
    pending.sort_by_key(|r| &r.id);
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|rel| {
            let ready = key_names(rel)
                .flat_map(|k| crate::validation::key_path(recipe, &rel.from, k).0)
                .all(|id| ordered.iter().any(|r| r.id == id));
            if ready {
                ordered.push(rel);
            }
            !ready
        });
        if pending.len() == before {
            return Err(Error::new(
                "DEPENDENCY_CYCLE",
                Phase::Validation,
                "relationship key dependencies",
            ));
        }
    }
    Ok(ordered)
}

/// The fields of the left side that `rel` matches on, dates apart.
fn key_names(rel: &Relationship) -> impl Iterator<Item = &String> {
    let ranges = rel.range_keys.iter().map(|key| &key.value);
    rel.from_keys.iter().chain(ranges)
}

/// For each relationship, the lookups that each of its keys is read through. A key of
/// the record itself is read through none and is left out.
pub(super) fn key_paths(recipe: &Recipe) -> BTreeMap<&str, Vec<Vec<&Relationship>>> {
    let paths = |rel: &Relationship| {
        key_names(rel)
            .map(|key| crate::validation::key_path(recipe, &rel.from, key).0)
            .filter(|path| !path.is_empty())
            .map(|path| path.iter().map(|id| relationship(recipe, id)).collect())
            .collect()
    };
    recipe
        .relationships
        .iter()
        .map(|rel| (rel.id.as_str(), paths(rel)))
        .collect()
}

/// Match every relationship in `order`. A lookup that did not resolve is a warning
/// and gives null values, unless it is strict: then the run fails.
pub(super) fn match_relationships<'a>(
    records: Records<'a>,
    order: Vec<&'a Relationship>,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
    diagnostics: &mut Vec<Error>,
) -> Result<Matches> {
    let mut matcher = Matcher {
        records,
        policy,
        cancel,
        read_fields: read_fields_by_relationship(records.recipe),
        matches: Matches::default(),
        pairs: PairFinder::new(&order),
        ambiguous: 0,
        unmatched: 0,
        agreed: 0,
        diagnostics,
    };
    for rel in order {
        check(cancel)?;
        progress.nodes.push(format!("relationship:{}", rel.id));
        matcher.relationship(rel)?;
    }
    let Matcher {
        matches,
        ambiguous,
        unmatched,
        agreed,
        ..
    } = matcher;
    let pushed = pushed_eligibility_note(progress);
    progress.pass(
        "data.relationships",
        format!("full: declared cardinality of every lookup over every anchor record; no strict lookup was violated{pushed}"),
    );
    let agreeing = if agreed == 0 {
        String::new()
    } else {
        format!("; {agreed} resolved through agreeing duplicate candidates")
    };
    progress.pass(
        "lookup.cardinality",
        format!("full: qualified candidates counted before selection for every anchor record; {ambiguous} anchor records quarantined as ambiguous{agreeing}"),
    );
    progress.pass(
        "lookup.coverage",
        format!("full: every anchor record of every lookup; {unmatched} anchor records unmatched{pushed}"),
    );
    Ok(matches)
}

/// Matches relationships one after another, so that a key of one can be read
/// through those before it.
struct Matcher<'a, 'd> {
    records: Records<'a>,
    policy: &'a Policy,
    cancel: &'a RunControl<'a>,
    /// The fields the recipe reads through each relationship.
    read_fields: BTreeMap<String, BTreeSet<String>>,
    matches: Matches,
    pairs: PairFinder<'a>,
    /// Lookups that found too many records, none, or several that agree.
    ambiguous: usize,
    unmatched: usize,
    agreed: usize,
    diagnostics: &'d mut Vec<Error>,
}

impl<'a> Matcher<'a, '_> {
    fn relationship(&mut self, declared: &'a Relationship) -> Result<()> {
        let records = self.records;
        // A population's members are built for this relationship only.
        let targets = records.every(&declared.to);
        // A period-derived key joins on one more component: the member's period
        // against the calendar period of the target's date.
        let (extended, period_rows);
        let (rel, right): (&Relationship, &[Row]) = match &declared.period {
            Some(pm) => {
                extended = Relationship {
                    from_keys: [declared.from_keys.clone(), vec![pm.key.clone()]].concat(),
                    to_keys: [declared.to_keys.clone(), vec![DERIVED_PERIOD.into()]].concat(),
                    ..declared.clone()
                };
                period_rows = with_periods(&targets, &pm.date);
                (&extended, &period_rows)
            }
            None => (declared, &targets),
        };
        let lasting = match targets {
            Cow::Borrowed(rows) if declared.period.is_none() => Some(rows),
            _ => None,
        };
        let mut left = records.every(&rel.from);
        let Bridges {
            mut by_key,
            mut blocked,
        } = read_bridges(records, &self.matches, rel, left.len(), self.cancel)?;
        // Range evaluation also needs dotted fields in the row itself.
        if !by_key.is_empty() && !rel.range_keys.is_empty() {
            left = Cow::Owned(with_bridged_fields(rel, &left, &by_key));
            by_key.clear();
        }
        let sides = Sides {
            rel,
            left: &left,
            right,
            bridges: by_key,
            derived_target: records.populations.get(&rel.to).is_some(),
        };
        self.cancel.entered(RunPhase::Join);
        check(self.cancel)?;
        let pairs = self.pairs.find(
            records.recipe,
            declared,
            &sides,
            lasting,
            self.policy,
            self.cancel,
        )?;
        let claims = Claims::count(&sides, &pairs.found);
        if rel.strict && !claims.violating.is_empty() {
            return Err(self.violation(&sides, &claims.violating));
        }
        let agreed = candidates_agree_for_rel(
            records,
            rel,
            right,
            &pairs.found,
            &claims.shared,
            self.read_fields.get(&rel.id).unwrap_or(&BTreeSet::new()),
            self.policy,
            self.cancel,
        )?;
        let outcomes: Vec<Outcome> = (0..sides.left.len())
            .map(|l| {
                let blocked = blocked.get_mut(l).and_then(Option::take);
                outcome(&sides, &pairs, l, claims.shared[l], agreed[l], blocked)
            })
            .collect();
        if rel.cardinality != Cardinality::OneToMany {
            self.warn_about_lookups(&sides, &outcomes);
        } else if !claims.violating.is_empty() {
            self.warn_about_shared_detail(&sides, &claims.violating);
            self.matches
                .shared_detail
                .insert(rel.id.clone(), claims.shared_targets());
        }
        self.matches.candidates.insert(rel.id.clone(), pairs.found);
        self.matches.outcomes.insert(rel.id.clone(), outcomes);
        Ok(())
    }

    /// The failure of a strict lookup whose cardinality the data does not keep.
    fn violation(&self, sides: &Sides<'_>, violating: &[usize]) -> Error {
        let rel = sides.rel;
        let message = format!(
            "{} {} records violate the declared {:?} cardinality of strict lookup {}",
            violating.len(),
            rel.from,
            rel.cardinality,
            rel.id
        );
        self.about(sides, violating, "CARDINALITY_VIOLATION", message)
            .with_check("data.relationships")
    }

    /// Warn once for each way the lookups of one relationship went wrong.
    fn warn_about_lookups(&mut self, sides: &Sides<'_>, outcomes: &[Outcome]) {
        let Relationship { id, from, .. } = sides.rel;
        let which = |wanted: &dyn Fn(&Outcome) -> bool| -> Vec<usize> {
            (0..outcomes.len())
                .filter(|&l| !outcomes[l].inherited && wanted(&outcomes[l]))
                .collect()
        };
        let ambiguous = which(&|o| o.status == RowStatus::Ambiguous);
        let unmatched = which(&|o| o.status == RowStatus::Unmatched);
        self.ambiguous += ambiguous.len();
        self.unmatched += unmatched.len();
        for (affected, code, status, check, what) in [
            (
                ambiguous,
                "LOOKUP_AMBIGUOUS",
                RowStatus::Ambiguous,
                "lookup.cardinality",
                "more than one qualified candidate",
            ),
            (
                unmatched,
                "LOOKUP_UNMATCHED",
                RowStatus::Unmatched,
                "lookup.coverage",
                "no qualified candidate",
            ),
        ] {
            if !affected.is_empty() {
                let message = format!(
                    "{} {from} records have {what} in {id}; each is kept with null dependent values and status {status}",
                    affected.len(),
                );
                let warning = self.about(sides, &affected, code, message);
                self.diagnostics.push(warning.warning().with_check(check));
            }
        }
        let agreed = which(&|o| o.agreed_duplicates);
        if !agreed.is_empty() {
            self.matches.has_agreements = true;
            self.agreed += agreed.len();
            let message = format!(
                "{} {from} records have multiple qualified candidates in {id} that agree on all read fields; each resolved with status matched",
                agreed.len(),
            );
            let warning = self.about(sides, &agreed, "LOOKUP_DUPLICATE_CANDIDATES", message);
            self.diagnostics
                .push(warning.warning().with_check("lookup.cardinality"));
        }
    }

    fn warn_about_shared_detail(&mut self, sides: &Sides<'_>, violating: &[usize]) {
        let message = format!(
            "{} {} records share detail records through {}; shared detail has no single parent",
            violating.len(),
            sides.rel.from,
            sides.rel.id
        );
        let warning = self.about(sides, violating, "DETAIL_MULTIPLE_PARENTS", message);
        self.diagnostics
            .push(warning.warning().with_check("detail.parent"));
    }

    /// A diagnostic about the left records `affected`, with their key values where
    /// the policy shows values.
    fn about(&self, sides: &Sides<'_>, affected: &[usize], code: &str, message: String) -> Error {
        let keys = |&l: &usize| {
            let pairs = key_names(sides.rel).map(|name| {
                (
                    name.clone(),
                    crate::adapters::plain_value(sides.key_value(l, name)),
                )
            });
            serde_json::Value::Object(pairs.collect())
        };
        Error::new(code, Phase::Lookup, message)
            .with_subject(format!("relationship:{}", sides.rel.id))
            .with_affected(
                affected.len(),
                affected.iter().map(|&l| &sides.left[l].reference),
            )
            .with_values(
                self.policy.diagnostic_values,
                affected.iter().take(Error::SAMPLE_CAP).map(keys).collect(),
            )
    }
}

/// The keys of a relationship that are read through earlier lookups.
struct Bridges<'a> {
    by_key: BTreeMap<&'a str, Bridge<'a>>,
    /// For each left record, the earlier lookup that did not resolve, as the
    /// outcome of this one. Empty when they all did.
    blocked: Vec<Option<Outcome>>,
}

/// Follow the dotted keys of `rel` from each of its `count` left records.
fn read_bridges<'a>(
    records: Records<'a>,
    matches: &Matches,
    rel: &'a Relationship,
    count: usize,
    cancel: &AtomicBool,
) -> Result<Bridges<'a>> {
    let mut by_key = BTreeMap::new();
    let mut blocked: Vec<Option<Outcome>> = Vec::new();
    // In the order they are declared, so the first that did not resolve is named.
    for name in key_names(rel).map(String::as_str) {
        let (path, field) = crate::validation::key_path(records.recipe, &rel.from, name);
        if path.is_empty() || by_key.contains_key(name) {
            continue;
        }
        let lookups: Vec<_> = path
            .iter()
            .map(|&id| (&matches.outcomes[id], &matches.candidates[id], id))
            .collect();
        let mut positions = Vec::with_capacity(count);
        for i in 0..count {
            if i % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let mut position = i;
            for &(outcomes, candidates, dependency) in &lookups {
                let outcome = &outcomes[position];
                if outcome.status != RowStatus::Matched {
                    blocked.resize(count, None);
                    blocked[i].get_or_insert_with(|| Outcome {
                        status: outcome.status,
                        reason: Some(format!(
                            "{} {}: requires {dependency} ({})",
                            rel.id,
                            outcome.status,
                            outcome.reason.as_deref().unwrap_or(outcome.status.as_str())
                        )),
                        inherited: true,
                        agreed_duplicates: false,
                    });
                    position = usize::MAX;
                    break;
                }
                position = candidates[position][0];
            }
            positions.push(position);
        }
        let last = path.last().expect("non-empty path");
        let reached = relationship(records.recipe, last);
        by_key.insert(
            name,
            Bridge {
                targets: records.every(&reached.to),
                field,
                positions,
            },
        );
    }
    Ok(Bridges { by_key, blocked })
}

/// The left records with only the fields `rel` reads, the bridged ones included.
fn with_bridged_fields(
    rel: &Relationship,
    left: &[Row],
    bridges: &BTreeMap<&str, Bridge<'_>>,
) -> Vec<Row> {
    let mut names: BTreeSet<String> = key_names(rel).cloned().collect();
    names.extend(rel.validity.as_ref().map(|v| v.date.clone()));
    let names: crate::record::FieldNames = Arc::new(names.into_iter().collect());
    let value = |i: usize, row: &Row, name: &String| {
        let bridged = bridges.get(name.as_str()).map(|b| b.value(i));
        let value = bridged.or_else(|| row.fields.get(name));
        value.cloned().unwrap_or(Value::Null)
    };
    left.iter()
        .enumerate()
        .map(|(i, row)| Row {
            fields: crate::record::FieldMap::from_values(
                names.clone(),
                names.iter().map(|name| value(i, row, name)).collect(),
            ),
            raw: crate::record::FieldMap::new(),
            reference: row.reference.clone(),
        })
        .collect()
}

/// How often the right records of a relationship were matched, where each belongs
/// to at most one left record.
struct Claims {
    /// For each right record, the left records it matched. Empty for many-to-one,
    /// which shares its targets.
    uses: Vec<usize>,
    /// For each left record, whether another one also matched one of its records.
    shared: Vec<bool>,
    /// Left records for which the declared cardinality does not hold.
    violating: Vec<usize>,
}

impl Claims {
    fn count(sides: &Sides<'_>, found: &[Candidates]) -> Self {
        let cardinality = &sides.rel.cardinality;
        let exclusive = *cardinality != Cardinality::ManyToOne;
        let mut uses = Vec::new();
        if exclusive {
            uses.resize(sides.right.len(), 0usize);
            for &r in found.iter().flatten() {
                uses[r] += 1;
            }
        }
        let shared: Vec<bool> = found
            .iter()
            .map(|f| exclusive && f.iter().any(|&r| uses[r] > 1))
            .collect();
        let to_one = *cardinality != Cardinality::OneToMany;
        let violating = (0..found.len())
            .filter(|&l| shared[l] || (to_one && found[l].len() > 1))
            .collect();
        Self {
            uses,
            shared,
            violating,
        }
    }

    /// The right records that more than one left record matched.
    fn shared_targets(&self) -> BTreeSet<usize> {
        self.uses
            .iter()
            .enumerate()
            .filter_map(|(target, &count)| (count > 1).then_some(target))
            .collect()
    }
}

/// How the lookup of left record `l` resolved. Every qualified candidate has been
/// counted, so only a single one, or several that agree, selects a value.
fn outcome(
    sides: &Sides<'_>,
    pairs: &Pairs,
    l: usize,
    shared: bool,
    agreed: bool,
    blocked: Option<Outcome>,
) -> Outcome {
    let rel = sides.rel;
    let found = pairs.found[l].len();
    if rel.cardinality == Cardinality::OneToMany {
        return Outcome::new(
            rel,
            if found > 0 {
                RowStatus::Matched
            } else {
                RowStatus::Unmatched
            },
            None,
        );
    }
    if shared {
        let reason = "one_to_one target record is also matched by another anchor";
        return Outcome::new(rel, RowStatus::Ambiguous, Some(reason.into()));
    }
    match found {
        0 => blocked.unwrap_or_else(|| {
            let reason = why_unmatched(sides, l, pairs.equal_keys[l]);
            Outcome::new(rel, RowStatus::Unmatched, Some(reason))
        }),
        1 => Outcome::new(rel, RowStatus::Matched, None),
        n if agreed => Outcome {
            status: RowStatus::Matched,
            reason: Some(format!("{} matched: {n} agreeing candidates", rel.id)),
            inherited: false,
            agreed_duplicates: true,
        },
        n => Outcome::new(
            rel,
            RowStatus::Ambiguous,
            Some(format!("{n} qualified candidates")),
        ),
    }
}

/// Why left record `l` matched nothing, when `equal` records have its key.
fn why_unmatched(sides: &Sides<'_>, l: usize, equal: usize) -> String {
    let rel = sides.rel;
    if let Some(name) = rel
        .from_keys
        .iter()
        .find(|name| matches!(sides.key_value(l, name), Value::Null))
    {
        return format!("null key component {name}");
    }
    if let Some(key) = rel.range_keys.iter().find(|key| {
        matches!(
            sides.left[l].fields.get(&key.value),
            None | Some(Value::Null)
        )
    }) {
        return format!("null range key {}", key.value);
    }
    let ranges = rel
        .range_keys
        .iter()
        .map(|key| key.value.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    // Without an equality key, every target is compared on its range alone.
    let ranged_only = rel.from_keys.is_empty() && !ranges.is_empty();
    if equal == 0 {
        return if ranged_only {
            format!("no candidate matched range {ranges}")
        } else {
            "no candidate with an equal key".into()
        };
    }
    let candidates = if ranged_only {
        "no candidate".to_owned()
    } else {
        format!("{equal} key candidates, none")
    };
    match &rel.validity {
        None if ranges.is_empty() => "no candidate with an equal key".into(),
        None => format!("{candidates} matched range {ranges}"),
        Some(v) if ranges.is_empty() => format!("{candidates} valid on {}", v.date),
        Some(v) => format!(
            "{candidates} matched range {ranges} and valid on {}",
            v.date
        ),
    }
}

/// Parent lines of each detail record: every one-to-many relationship into the
/// detail source that matched it.
pub(super) fn detail_parents<'a>(
    records: Records<'a>,
    matches: &Matches,
    detail: &str,
) -> Vec<Vec<(&'a Relationship, usize)>> {
    let mut parents = vec![vec![]; records.sources[detail].len()];
    for rel in records
        .recipe
        .relationships
        .iter()
        .filter(|r| r.to == detail && r.cardinality == Cardinality::OneToMany)
    {
        for (parent, found) in matches.candidates[&rel.id].iter().enumerate() {
            for &child in found {
                parents[child].push((rel, parent));
            }
        }
    }
    parents
}

/// Collect any agreeing-duplicate outcomes on upstream dotted-key hops of `rel`
/// starting from `position`, so duplication on bridge keys stays visible on the
/// output line even when the line reads only the downstream relationship.
fn collect_upstream_agreed(
    recipe: &Recipe,
    matches: &Matches,
    rel: &Relationship,
    position: usize,
    reasons: &mut Vec<Outcome>,
) {
    for key in rel
        .from_keys
        .iter()
        .chain(rel.range_keys.iter().map(|rk| &rk.value))
    {
        let (path, _) = crate::validation::key_path(recipe, &rel.from, key);
        let mut source_row = position;
        for id in path {
            let outcome = &matches.outcomes[id][source_row];
            if outcome.agreed_duplicates {
                reasons.push(outcome.clone());
            }
            if outcome.status != RowStatus::Matched || matches.candidates[id][source_row].is_empty()
            {
                break;
            }
            if let Some(hop) = recipe.relationship(id) {
                collect_upstream_agreed(recipe, matches, hop, source_row, reasons);
            }
            source_row = matches.candidates[id][source_row][0];
        }
    }
}

/// Value of `source.field` reached from anchor record `row` along the named
/// to-one `path`. An unresolved lookup yields null and records its outcome.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_path(
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    (anchor, row): (&str, usize),
    reasons: &mut Vec<Outcome>,
    extra_hops: &mut Vec<(String, usize)>,
    (source, field, path): (&str, &str, &[String]),
) -> Result<Value> {
    let mut current = anchor;
    let mut position = row;
    for rel_id in path {
        let rel = recipe
            .relationship(rel_id)
            .ok_or_else(|| Error::new("UNKNOWN_PATH", Phase::Execution, rel_id.clone()))?;
        if rel.from != current {
            return Err(Error::new("INVALID_PATH", Phase::Execution, rel.id.clone()));
        }
        if current != anchor {
            extra_hops.push((rel.id.clone(), position));
        }
        let outcome = &matches.outcomes[&rel.id][position];
        if outcome.status != RowStatus::Matched || matches.candidates[&rel.id][position].is_empty()
        {
            reasons.push(outcome.clone());
            return Ok(Value::Null);
        }
        if outcome.agreed_duplicates {
            reasons.push(outcome.clone());
        }
        if matches.has_agreements {
            collect_upstream_agreed(recipe, matches, rel, position, reasons);
        }
        position = matches.candidates[&rel.id][position][0];
        current = &rel.to;
    }
    if current != source {
        return Err(Error::new(
            "INVALID_PATH",
            Phase::Execution,
            source.to_string(),
        ));
    }
    Ok(sources
        .row(current, position)
        .fields
        .get(field)
        .cloned()
        .unwrap_or(Value::Null))
}
