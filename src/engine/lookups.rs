//! Match the records of every relationship, decide how each lookup resolved, and
//! read values through the ones that did.
use super::{
    agreement::{candidates_agree_for_rel, read_fields_by_relationship},
    batches::LINE_CHUNK,
    calculated_keys::{KeyValues, calculate, searched_keys},
    check,
    matched::{MatchLists, Outcomes},
    pairs::{PairFinder, Pairs, Sides},
    populations::{DERIVED_PERIOD, derived_periods},
    progress::Progress,
    reading::pushed_eligibility_note,
    records::{Records, View},
    relationship,
    status::RowStatus,
};
use crate::admission::RunControl;
use crate::cancel::RunPhase;
use crate::columns::NOWHERE;
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use crate::validation::{key_path, key_reads, relationship_reads};
use smallvec::SmallVec;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A dotted key borrows the terminal field from the upstream match. Only
/// the target positions vary per anchor, even for a multi-hop path.
pub(super) struct Bridge<'a> {
    pub(super) targets: HeldView<'a>,
    pub(super) field: &'a str,
    /// [`NOWHERE`] where a lookup on the way did not resolve.
    pub(super) positions: Arc<Vec<u32>>,
}

/// A key of the starting side that is no field of its records.
pub(super) enum DerivedKey<'a> {
    Bridged(Bridge<'a>),
    Calculated(KeyValues),
}

impl DerivedKey<'_> {
    pub(super) fn value(&self, i: usize) -> ValueRef<'_> {
        match self {
            Self::Bridged(bridge) => bridge.value(i),
            Self::Calculated(values) => values.value(i),
        }
    }
}

impl Bridge<'_> {
    pub(super) fn value(&self, i: usize) -> ValueRef<'_> {
        match self.positions[i] {
            NOWHERE => ValueRef::Null,
            position => self.targets.at(position as usize).value(self.field),
        }
    }
}

/// What every relationship matched, by relationship.
#[derive(Default)]
pub(super) struct Matches {
    /// For each record the relationship starts from, the positions of the records
    /// that match it.
    pub(super) candidates: BTreeMap<String, MatchLists>,
    /// How each of those lookups resolved.
    pub(super) outcomes: BTreeMap<String, Outcomes>,
    /// Detail records claimed by more than one parent.
    pub(super) shared_detail: BTreeMap<String, BTreeSet<usize>>,
    /// Detail records that no parent claims through a one-to-many relationship, in order.
    pub(super) missed_detail: BTreeMap<String, Vec<u32>>,
    /// Whether any lookup resolved through several agreeing records.
    pub(super) has_agreements: bool,
}

/// Status of one anchor's to-one lookup, decided after counting every qualified
/// candidate. Only `matched` selects a value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Outcome {
    pub(super) status: RowStatus,
    pub(super) reason: Option<String>,
    /// Unresolved because a key component comes from an unresolved earlier lookup.
    pub(super) inherited: bool,
    /// Matched through more than one qualified candidate that agreed on every
    /// field the recipe reads from the relationship.
    pub(super) agreed_duplicates: bool,
    /// How the earlier lookups that the key read, and that did not resolve, ended.
    /// They carry none themselves. Empty for most records.
    pub(super) carried: Arc<[Outcome]>,
}

impl Outcome {
    pub(super) fn new(rel: &Relationship, status: RowStatus, detail: Option<String>) -> Self {
        Self {
            status,
            reason: detail.map(|d| format!("{} {status}: {d}", rel.id)),
            inherited: false,
            agreed_duplicates: false,
            carried: Arc::default(),
        }
    }

    /// This outcome alone, then those it carries.
    fn each(&self) -> impl Iterator<Item = Outcome> {
        let own = Self {
            carried: Arc::default(),
            ..self.clone()
        };
        std::iter::once(own).chain(self.carried.iter().cloned())
    }
}

/// An earlier lookup that did not resolve.
#[derive(Clone)]
struct Unresolved<'a> {
    outcome: Outcome,
    dependency: &'a str,
}

impl Unresolved<'_> {
    /// The outcome of a lookup of `rel` that found nothing because of this one.
    fn inherited(self, rel: &Relationship) -> Outcome {
        let Outcome { status, reason, .. } = self.outcome;
        let reason = reason.as_deref().unwrap_or(status.as_str());
        Outcome {
            status,
            reason: Some(format!(
                "{} {status}: requires {} ({reason})",
                rel.id, self.dependency
            )),
            inherited: true,
            agreed_duplicates: false,
            carried: Arc::default(),
        }
    }
}

/// What the key of one record met in the earlier lookups it read.
#[derive(Clone, Default)]
pub(super) struct KeyReads<'a> {
    /// The first that did not resolve.
    blocked: Option<Unresolved<'a>>,
    /// The outcome of every one that did not, and those that the lookups on the way
    /// carry, first read first and each once.
    carried: SmallVec<[Outcome; 1]>,
}

/// The reads of each record, `None` where every lookup resolved and carried nothing.
/// Empty when that holds for all of them.
pub(super) type EachReads<'a> = Vec<Option<Box<KeyReads<'a>>>>;

impl<'a> KeyReads<'a> {
    fn carry(&mut self, outcomes: impl Iterator<Item = Outcome>) {
        for outcome in outcomes {
            if !self.carried.contains(&outcome) {
                self.carried.push(outcome);
            }
        }
    }

    /// Read through the lookup `dependency`, which ended with `outcome`. Gives whether it
    /// found a record to go on from.
    fn pass(&mut self, outcome: &Outcome, dependency: &'a str) -> bool {
        if outcome.status == RowStatus::Matched {
            self.carry(outcome.carried.iter().cloned());
            return true;
        }
        self.carry(outcome.each());
        self.blocked = Some(Unresolved {
            outcome: outcome.clone(),
            dependency,
        });
        false
    }

    /// Add what was read after this.
    pub(super) fn add(&mut self, later: &Self) {
        if self.blocked.is_none() {
            self.blocked.clone_from(&later.blocked);
        }
        self.carry(later.carried.iter().cloned());
    }
}

/// Add the reads of one key to those of the keys before it.
fn add_reads<'a>(all: &mut EachReads<'a>, key: EachReads<'a>) {
    if all.is_empty() {
        *all = key;
        return;
    }
    for (all, key) in all.iter_mut().zip(key) {
        match (all, key) {
            (_, None) => {}
            (Some(all), Some(key)) => all.add(&key),
            (all, key) => *all = key,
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
            let ready = relationship_reads(recipe, rel)
                .into_iter()
                .flat_map(|(path, _)| path)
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
    rel.from_keys.iter().map(|key| &key.name).chain(ranges)
}

/// For each relationship, the lookups that each of its keys is read through. A key of
/// the record itself is read through none and is left out.
pub(super) fn key_paths(recipe: &Recipe) -> BTreeMap<&str, Vec<Vec<&Relationship>>> {
    let paths = |rel: &Relationship| {
        relationship_reads(recipe, rel)
            .into_iter()
            .map(|(path, _)| path)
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
        let extended;
        let rel: &Relationship = match &declared.period {
            Some(pm) => {
                extended = Relationship {
                    from_keys: [declared.from_keys.clone(), vec![pm.key.clone().into()]].concat(),
                    to_keys: [
                        declared.to_keys.clone(),
                        vec![DERIVED_PERIOD.to_owned().into()],
                    ]
                    .concat(),
                    ..declared.clone()
                };
                &extended
            }
            None => declared,
        };
        let right: &HeldView<'_> = &targets;
        let mut calculated = searched_keys(records.recipe, rel, right, self.cancel)?;
        if let Some(period) = &declared.period {
            let members = records
                .populations
                .get(&declared.from)
                .expect("validated period relationship");
            calculated.insert(
                DERIVED_PERIOD,
                derived_periods(right, period, &members.intervals, self.cancel)?,
            );
        }
        let lasting = targets.is_borrowed() && calculated.is_empty();
        let mut left = records.every(&rel.from);
        let DerivedKeys {
            mut by_key,
            mut reads,
        } = derive_keys(records, &self.matches, rel, &left, self.cancel)?;
        // Range evaluation also needs these keys in the row itself.
        if !by_key.is_empty() && !rel.range_keys.is_empty() {
            left = HeldView::Owned(HeldRows::Whole(with_derived_fields(rel, &left, &by_key)));
            by_key.clear();
        }
        let sides = Sides::new(
            rel,
            (&left, right),
            by_key,
            calculated,
            records.populations.get(&rel.to).is_some(),
        );
        self.cancel.entered(RunPhase::Join);
        check(self.cancel)?;
        let mut pairs = self.pairs.find(
            records.recipe,
            declared,
            &sides,
            lasting,
            self.policy,
            self.cancel,
        )?;
        let mut claims = Claims::count(&sides, &mut pairs);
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
        let to_one = rel.cardinality != Cardinality::OneToMany;
        let usual = Outcome::new(rel, RowStatus::Matched, None);
        let outcomes = if to_one || !reads.is_empty() {
            let records = sides.left.len();
            // Without these, a record with one match has the usual outcome.
            let asked: Box<dyn Iterator<Item = usize>> =
                match reads.is_empty() && claims.shared.is_empty() {
                    true => pairs.found.not_single(),
                    false => Box::new(0..records),
                };
            Outcomes::new(records, usual, asked, |l| {
                let reads = reads.get_mut(l).and_then(Option::take);
                let shared = claims.shared.get(l) == Some(&true);
                let found = pairs.found[l].len();
                if reads.is_none() && !shared && (found == 1 || found > 1 && !to_one) {
                    return None;
                }
                let agreed = agreed.get(l) == Some(&true);
                Some(outcome(&sides, &pairs, l, shared, agreed, reads))
            })
        } else {
            let unmatched = Outcome::new(rel, RowStatus::Unmatched, None);
            Outcomes::by_match(&pairs.found, usual, unmatched)
        };
        if rel.cardinality != Cardinality::OneToMany {
            self.warn_about_lookups(&sides, &outcomes);
        } else {
            if !claims.violating.is_empty() {
                self.warn_about_shared_detail(&sides, &claims.violating);
                self.matches
                    .shared_detail
                    .insert(rel.id.clone(), claims.shared_targets());
            }
            let missed = std::mem::take(&mut claims.missed);
            self.matches.missed_detail.insert(rel.id.clone(), missed);
        }
        pairs.found.shrink();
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
    fn warn_about_lookups(&mut self, sides: &Sides<'_>, outcomes: &Outcomes) {
        let Relationship { id, from, .. } = sides.rel;
        let which = |status| outcomes.which(|o| !o.inherited && o.status == status);
        let ambiguous = which(RowStatus::Ambiguous);
        let unmatched = which(RowStatus::Unmatched);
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
        let agreed = outcomes.which(|o| !o.inherited && o.agreed_duplicates);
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
                    crate::adapters::plain_value(&sides.key_value(l, name).to_value()),
                )
            });
            serde_json::Value::Object(pairs.collect())
        };
        Error::new(code, Phase::Lookup, message)
            .with_subject(format!("relationship:{}", sides.rel.id))
            .with_affected(
                affected.len(),
                affected.iter().map(|&l| sides.left.at(l).reference()),
            )
            .with_values(
                self.policy.diagnostic_values,
                affected.iter().take(Error::SAMPLE_CAP).map(keys).collect(),
            )
    }
}

/// The keys of a relationship that are read through earlier lookups or calculated.
struct DerivedKeys<'a> {
    by_key: BTreeMap<&'a str, DerivedKey<'a>>,
    /// For each left record, the earlier lookups its keys read that did not resolve.
    reads: EachReads<'a>,
}

/// Follow the keys of `rel` that are read through earlier lookups from each of its
/// `left` records, and calculate those that are calculated.
fn derive_keys<'a>(
    records: Records<'a>,
    matches: &Matches,
    rel: &'a Relationship,
    left: &HeldView<'_>,
    cancel: &AtomicBool,
) -> Result<DerivedKeys<'a>> {
    let recipe = records.recipe;
    let mut by_key = BTreeMap::new();
    let mut reads = EachReads::new();
    // In the order they are declared, so the first that did not resolve is named.
    for key in &rel.from_keys {
        if by_key.contains_key(key.name.as_str()) {
            continue;
        }
        // The fields this key reads through other lookups, each from every record.
        let mut bridges = Vec::new();
        for (path, field) in key_reads(recipe, &rel.from, key) {
            if !path.is_empty() {
                let (bridge, met) = follow(records, matches, (&path, field), left, cancel)?;
                bridges.push((path, field, bridge, met));
            }
        }
        let derived = match &key.calculation {
            Some(calculation) => {
                let read = |i: usize, name: &str, path: &[String]| {
                    if path.is_empty() {
                        return (left.at(i).value(name).to_value(), None);
                    }
                    let through = bridges
                        .iter()
                        .find(|(by, field, ..)| *field == name && by.iter().eq(path));
                    through.map_or((Value::Null, None), |(_, _, bridge, met)| {
                        let met = met.get(i).and_then(Option::as_deref);
                        (bridge.value(i).to_value(), met)
                    })
                };
                let (values, met) = calculate(recipe, rel, calculation, left, read, cancel)?;
                add_reads(&mut reads, met);
                DerivedKey::Calculated(KeyValues::Each(values))
            }
            None => match bridges.pop() {
                Some((_, _, bridge, met)) => {
                    add_reads(&mut reads, met);
                    DerivedKey::Bridged(bridge)
                }
                None => continue,
            },
        };
        by_key.insert(key.name.as_str(), derived);
    }
    for range in &rel.range_keys {
        let name = range.value.as_str();
        let (path, field) = key_path(recipe, &rel.from, name);
        if !path.is_empty() && !by_key.contains_key(name) {
            let (bridge, met) = follow(records, matches, (&path, field), left, cancel)?;
            add_reads(&mut reads, met);
            by_key.insert(name, DerivedKey::Bridged(bridge));
        }
    }
    Ok(DerivedKeys { by_key, reads })
}

/// Follow `path` from each of the `left` records to the record whose `field` is read,
/// and say what each met on the way.
fn follow<'a>(
    records: Records<'a>,
    matches: &Matches,
    (path, field): (&[&'a str], &'a str),
    left: &HeldView<'_>,
    cancel: &AtomicBool,
) -> Result<(Bridge<'a>, EachReads<'a>)> {
    let count = left.len();
    let last = path.last().expect("non-empty path");
    let reached = relationship(records.recipe, last);
    let bridge = |positions| Bridge {
        targets: records.every(&reached.to),
        field,
        positions,
    };
    // Where a lookup did not resolve, or carries one that did not.
    let odd =
        |outcome: &Outcome| outcome.status != RowStatus::Matched || !outcome.carried.is_empty();
    let lookups: Vec<_> = path
        .iter()
        .map(|&id| {
            let outcomes = &matches.outcomes[id];
            (outcomes, outcomes.odd(odd), &matches.candidates[id], id)
        })
        .collect();
    if let [(_, None, MatchLists::Single(found), _)] = lookups[..] {
        return Ok((bridge(Arc::clone(found)), EachReads::new()));
    }
    let mut reads = EachReads::new();
    if let [(outcomes, Some(odd), MatchLists::Single(found), dependency)] = &lookups[..] {
        let mut positions = found.to_vec();
        let odd = (0..count).filter(|&i| odd[i]);
        for (nth, i) in odd.enumerate() {
            if nth % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let mut met = KeyReads::default();
            if !met.pass(&outcomes[i], dependency) {
                positions[i] = NOWHERE;
            }
            if !met.carried.is_empty() {
                reads.resize(count, None);
                reads[i] = Some(Box::new(met));
            }
        }
        return Ok((bridge(Arc::new(positions)), reads));
    }
    let mut positions = Vec::with_capacity(count);
    for i in 0..count {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let mut position = i;
        let mut met = KeyReads::default();
        for (outcomes, odd, candidates, dependency) in &lookups {
            if odd.as_ref().is_some_and(|odd| odd[position])
                && !met.pass(&outcomes[position], dependency)
            {
                position = NOWHERE as usize;
                break;
            }
            position = candidates[position][0] as usize;
        }
        positions.push(position as u32);
        if !met.carried.is_empty() {
            reads.resize(count, None);
            reads[i] = Some(Box::new(met));
        }
    }
    Ok((bridge(Arc::new(positions)), reads))
}

/// The left records with only the keys and the date of `rel`, the derived ones included.
fn with_derived_fields(
    rel: &Relationship,
    left: &HeldView<'_>,
    derived: &BTreeMap<&str, DerivedKey<'_>>,
) -> Vec<Row> {
    let mut names: BTreeSet<String> = key_names(rel).cloned().collect();
    names.extend(rel.validity.as_ref().map(|v| v.date.clone()));
    let names: crate::record::FieldNames = Arc::new(names.into_iter().collect());
    let value = |i: usize, name: &String| {
        let derived = derived.get(name.as_str()).map(|key| key.value(i));
        derived.unwrap_or_else(|| left.at(i).value(name)).to_value()
    };
    left.iter()
        .enumerate()
        .map(|(i, row)| Row {
            fields: crate::record::FieldMap::from_values(
                names.clone(),
                names.iter().map(|name| value(i, name)).collect(),
            ),
            raw: crate::record::FieldMap::new(),
            reference: row.reference(),
        })
        .collect()
}

/// How often the right records of a relationship were matched, where each belongs
/// to at most one left record.
struct Claims {
    /// For each right record, how many left records it matched. Empty for many-to-one,
    /// which shares its targets, and when none matched several.
    uses: Vec<u32>,
    /// The right records that matched none, in order. Empty for many-to-one.
    missed: Vec<u32>,
    /// For each left record, whether another one also matched one of its records. Empty
    /// when no record is shared.
    shared: Vec<bool>,
    /// Left records for which the declared cardinality does not hold.
    violating: Vec<usize>,
}

impl Claims {
    fn count(sides: &Sides<'_>, pairs: &mut Pairs) -> Self {
        let cardinality = &sides.rel.cardinality;
        let mut uses = Vec::new();
        let mut repeated = false;
        let known = pairs.missed.is_some();
        let mut missed = pairs.missed.take().unwrap_or_default();
        let found = &pairs.found;
        if *cardinality == Cardinality::ManyToOne {
            missed = Vec::new();
        } else if !known {
            uses.resize(sides.right.len(), 0u32);
            for r in found.positions() {
                repeated |= uses[r] > 0;
                uses[r] += 1;
            }
            let unused = (0..).zip(&uses).filter(|(_, uses)| **uses == 0);
            missed.extend(unused.map(|(r, _)| r));
        }
        let mut shared = Vec::new();
        if repeated {
            let is_shared = |found: &[u32]| found.iter().any(|&r| uses[r as usize] > 1);
            shared.extend(found.iter().map(is_shared));
        }
        let to_one = *cardinality != Cardinality::OneToMany;
        let several = to_one && !matches!(found, MatchLists::Single(_));
        let mut violating = Vec::new();
        if repeated || several {
            violating.extend(
                (0..found.len())
                    .filter(|&l| shared.get(l) == Some(&true) || (to_one && found[l].len() > 1)),
            );
        }
        Self {
            uses,
            missed,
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
/// counted, so only a single one, or several that agree, selects a value. A key may
/// match although an earlier lookup it read did not resolve, by a fallback: the
/// outcome then carries that lookup's.
fn outcome(
    sides: &Sides<'_>,
    pairs: &Pairs,
    l: usize,
    shared: bool,
    agreed: bool,
    reads: Option<Box<KeyReads<'_>>>,
) -> Outcome {
    let KeyReads { blocked, carried } = reads.map(|reads| *reads).unwrap_or_default();
    let to_one = sides.rel.cardinality != Cardinality::OneToMany;
    if let Some(unresolved) = blocked
        && to_one
        && pairs.found[l].is_empty()
    {
        return unresolved.inherited(sides.rel);
    }
    let mut outcome = own_outcome(sides, pairs, l, shared, agreed);
    if !carried.is_empty() {
        outcome.carried = carried.into_iter().collect();
    }
    outcome
}

/// How the lookup of left record `l` resolved, whatever its key read.
fn own_outcome(sides: &Sides<'_>, pairs: &Pairs, l: usize, shared: bool, agreed: bool) -> Outcome {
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
        0 => {
            let equal = pairs.equal_keys.get(l).copied().unwrap_or(0);
            let reason = why_unmatched(sides, l, equal);
            Outcome::new(rel, RowStatus::Unmatched, Some(reason))
        }
        1 => Outcome::new(rel, RowStatus::Matched, None),
        n if agreed => Outcome {
            status: RowStatus::Matched,
            reason: Some(format!("{} matched: {n} agreeing candidates", rel.id)),
            inherited: false,
            agreed_duplicates: true,
            carried: Arc::default(),
        },
        n => Outcome::new(
            rel,
            RowStatus::Ambiguous,
            Some(format!("{n} qualified candidates")),
        ),
    }
}

/// Why left record `l` matched nothing, when `equal` records have its key.
fn why_unmatched(sides: &Sides<'_>, l: usize, equal: u32) -> String {
    let rel = sides.rel;
    if let Some(name) = rel
        .from_keys
        .iter()
        .map(|key| &key.name)
        .find(|name| sides.key_value(l, name) == ValueRef::Null)
    {
        return format!("null key component {name}");
    }
    let left = sides.left.at(l);
    let null_range = |key: &&RangeKey| left.value(&key.value) == ValueRef::Null;
    if let Some(key) = rel.range_keys.iter().find(null_range) {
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

/// Parent lines of each detail record, for every one-to-many relationship into the
/// detail source.
pub(super) fn detail_parents<'a>(
    records: Records<'a>,
    matches: &Matches,
    detail: &str,
) -> Vec<(&'a Relationship, MatchLists)> {
    let details = records.sources[detail].len();
    let relationships = records.recipe.relationships.iter();
    relationships
        .filter(|r| r.to == detail && r.cardinality == Cardinality::OneToMany)
        .map(|rel| {
            let found = matches.candidates[&rel.id].iter().enumerate();
            let pairs = found.flat_map(|(parent, children)| {
                children.iter().map(move |&child| (child, parent as u32))
            });
            (rel, MatchLists::from_pairs(details, pairs.collect()))
        })
        .collect()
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
    for (path, _) in relationship_reads(recipe, rel) {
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
            source_row = matches.candidates[id][source_row][0] as usize;
        }
    }
}

/// Value of `source.field` reached from anchor record `row` along the named
/// to-one `path`. An unresolved lookup yields null and records its outcome. Those that
/// a lookup carries are recorded after its own, whether or not it resolved.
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
            reasons.extend(outcome.each());
            return Ok(Value::Null);
        }
        if outcome.agreed_duplicates {
            reasons.push(outcome.clone());
        }
        reasons.extend(outcome.carried.iter().cloned());
        if matches.has_agreements {
            collect_upstream_agreed(recipe, matches, rel, position, reasons);
        }
        position = matches.candidates[&rel.id][position][0] as usize;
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
