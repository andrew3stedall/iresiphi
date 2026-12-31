//! The evidence of one line: the records it was calculated from, every candidate its
//! lookups found, and why it has its status.
use super::{
    checks::ClashGroup,
    key_values,
    line::{Line, Settled},
    lines::{Inputs, Lines},
    lookups::Outcome,
    relationship,
    status::RowStatus,
};
use crate::evidence;
use crate::held::Held;
use crate::model::*;
use crate::results::Record;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

type Lookups<'a> = smallvec::SmallVec<[evidence::Lookup<'a>; 4]>;

/// What a grouped output took from a line.
pub(super) struct GroupInputs<'a> {
    keys: BTreeMap<String, serde_json::Value>,
    /// For each measure, whether the line counts toward it.
    measures: BTreeMap<&'a str, bool>,
}

impl<'a> GroupInputs<'a> {
    pub(super) fn new<'k>(
        output: &'a Output,
        keys: impl Iterator<Item = (&'k str, &'k Value)>,
        inputs: &[Option<Value>],
    ) -> Self {
        Self {
            keys: keys
                .map(|(name, value)| (name.to_owned(), crate::adapters::plain_value(value)))
                .collect(),
            measures: output
                .aggregates
                .iter()
                .zip(inputs)
                .map(|(a, input)| (a.name.as_str(), input.is_some()))
                .collect(),
        }
    }
}

/// What the evidence record of a line says beside its source record and status.
pub(super) struct LineRecord<'e> {
    pub(super) lookups: Lookups<'e>,
    pub(super) grouping: Option<GroupInputs<'e>>,
    pub(super) parent: Option<&'e SourceReference>,
    pub(super) clashes: &'e [Arc<ClashGroup>],
    pub(super) excluded: bool,
}

impl<'p> Line<'p, '_> {
    /// Record every candidate and detail record the line's lookups found, and
    /// describe each lookup.
    pub(super) fn record_lookups(&self, out: &mut Lines) -> Result<Lookups<'p>> {
        let Inputs {
            records,
            matches,
            key_paths,
            ..
        } = &self.plan.inputs;
        let output = &self.plan.output.id;
        let anchor = &self
            .records
            .row(&self.plan.output.anchor, self.index)
            .reference;
        // The lookups left to describe, with the record each starts from. Those a
        // lookup's keys were read through are added as they are met.
        let mut steps = smallvec::SmallVec::<[(&Relationship, usize); 8]>::new();
        steps.extend(self.plan.relationships.iter().map(|&rel| (rel, self.index)));
        let hops = self.hops.iter();
        steps.extend(hops.map(|(id, from)| (relationship(records.recipe, id), *from)));
        let mut described = BTreeSet::new();
        let mut lookups = Lookups::new();
        let mut step = 0;
        while step < steps.len() {
            let (rel, position) = steps[step];
            step += 1;
            if !described.insert((rel.id.as_str(), position)) {
                continue;
            }
            for path in &key_paths[rel.id.as_str()] {
                let mut from = position;
                for &hop in path {
                    steps.push((hop, from));
                    if matches.outcomes[&hop.id][from].status != RowStatus::Matched {
                        break;
                    }
                    from = matches.candidates[&hop.id][from][0] as usize;
                }
            }
            let found = &matches.candidates[&rel.id][position];
            let outcome = &matches.outcomes[&rel.id][position];
            for &candidate in found {
                let target = self.records.row(&rel.to, candidate as usize);
                if rel.cardinality == Cardinality::OneToMany {
                    let detail = evidence::Detail {
                        detail: (&target.reference).into(),
                        field_locations: target.field_locations.as_ref(),
                        original: &target.raw,
                        output,
                        parent: anchor.into(),
                        relationship: &rel.id,
                    };
                    out.record(Record::Detail, detail)?;
                } else {
                    let candidate = evidence::Candidate {
                        agreed: outcome.agreed_duplicates.then_some(true),
                        anchor: anchor.into(),
                        candidate: (&target.reference).into(),
                        candidate_count: found.len(),
                        field_locations: target.field_locations.as_ref(),
                        fields: (self.plan.inputs.policy.evidence == Evidence::FullCompact)
                            .then_some(&target.fields),
                        original: &target.raw,
                        output,
                        relationship: &rel.id,
                        selected: outcome.status == RowStatus::Matched,
                        status: outcome.status,
                    };
                    out.record(Record::Candidate, candidate)?;
                }
            }
            lookups.push(self.lookup(rel, found, outcome));
        }
        Ok(lookups)
    }

    fn lookup(
        &self,
        rel: &'p Relationship,
        found: &'p [u32],
        outcome: &'p Outcome,
    ) -> evidence::Lookup<'p> {
        let to_one = rel.cardinality != Cardinality::OneToMany;
        let target = |&position: &u32| self.records.row(&rel.to, position as usize);
        let references = || {
            found
                .iter()
                .map(|i| (&target(i).reference).into())
                .collect()
        };
        let compact = to_one && self.plan.inputs.policy.evidence == Evidence::FullCompact;
        evidence::Lookup {
            agreed_references: (to_one && outcome.agreed_duplicates).then(references),
            ambiguous_references: if to_one && outcome.status == RowStatus::Ambiguous {
                references()
            } else {
                vec![]
            },
            candidate_count: found.len(),
            candidates: found
                .iter()
                .map(|i| {
                    let row = target(i);
                    if compact {
                        evidence::CandidateObservation::Reference((&row.reference).into())
                    } else {
                        evidence::CandidateObservation::Inline(row.into())
                    }
                })
                .collect(),
            cardinality: &rel.cardinality,
            reason: outcome.reason.as_deref(),
            relationship: &rel.id,
            selected: (to_one && outcome.status == RowStatus::Matched)
                .then(|| (&target(&found[0]).reference).into()),
            status: outcome.status,
        }
    }

    /// Write the line's own evidence record.
    pub(super) fn record<'e>(
        &'e self,
        record: LineRecord<'e>,
        settled: &'e Settled,
        out: &mut Lines,
    ) -> Result<()> {
        let plan = self.plan;
        let row = self.records.row(&plan.output.anchor, self.index);
        let member = plan.member_identity.as_ref();
        let (group, aggregate_inputs) = match record.grouping {
            Some(grouping) => (Some(grouping.keys), Some(grouping.measures)),
            None => (None, None),
        };
        let allocations = (member.is_some() && !plan.allocations.is_empty()).then(|| {
            plan.allocations
                .iter()
                .map(|allocated| {
                    (
                        allocated.declared.name.as_str(),
                        allocated.outcome.evidence(self.index),
                    )
                })
                .collect()
        });
        out.record(
            Record::Primary,
            evidence::Primary {
                aggregate_inputs,
                allocations,
                duplicates: record
                    .clashes
                    .iter()
                    .map(|group| evidence::DuplicateLink {
                        check: &group.check_id,
                        group: group.number,
                        group_size: group.members.len(),
                    })
                    .collect(),
                excluded: record.excluded.then_some(true),
                field_locations: row.field_locations.as_ref(),
                group,
                member: member.map(|identity| key_values(Held::Whole(row), identity)),
                original: &row.raw,
                output: &plan.output.id,
                parent: plan.output.detail.then(|| record.parent.map(Into::into)),
                reason: settled.reason.clone(),
                relationships: record.lookups,
                source: (&row.reference).into(),
                status: settled.status,
                tiers: self.tier_evidence.clone(),
            },
        )
    }
}
