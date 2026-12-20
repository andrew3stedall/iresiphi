//! The evidence of one line: the records it was calculated from, every candidate its
//! lookups found, and why it has its status.
use super::{
    checks::DuplicateClash,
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

type Lookups<'a> = smallvec::SmallVec<[evidence::Lookup<'a>; 4]>;

/// What a grouped output took from a line.
pub(super) struct GroupInputs<'a> {
    keys: BTreeMap<String, serde_json::Value>,
    /// For each measure, whether the line counts toward it.
    measures: BTreeMap<&'a str, bool>,
}

impl<'a> GroupInputs<'a> {
    pub(super) fn new(
        output: &'a Output,
        keys: &BTreeMap<String, Value>,
        inputs: &[Option<Value>],
    ) -> Self {
        Self {
            keys: keys
                .iter()
                .map(|(name, value)| (name.clone(), crate::adapters::plain_value(value)))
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
    pub(super) clashes: &'e [DuplicateClash],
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
            .view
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
                let target = self.view.row(&rel.to, candidate as usize);
                if rel.cardinality == Cardinality::OneToMany {
                    let detail = evidence::Detail {
                        detail: (&target.reference).into(),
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
        let view = self.view;
        let to_one = rel.cardinality != Cardinality::OneToMany;
        let target = |&position: &u32| view.row(&rel.to, position as usize);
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
        let row = self.view.row(&plan.output.anchor, self.index);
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
                duplicates: self.duplicates(record.clashes),
                excluded: record.excluded.then_some(true),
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

    /// The other records that share a business key with the line's.
    fn duplicates(&self, clashes: &[DuplicateClash]) -> Vec<serde_json::Value> {
        if clashes.is_empty() {
            return vec![];
        }
        let Inputs {
            declared, records, ..
        } = &self.plan.inputs;
        let id = self.plan.inputs.checked_source(&self.plan.output.anchor);
        let source = declared.source(id);
        let rows = &records.sources[id];
        let own = self.checked_record();
        let other = |&index: &usize| {
            let sibling = rows.at(index);
            let identity = source.map(|s| key_values(sibling, &s.identity));
            serde_json::json!({
                "reference": sibling.reference(),
                "identity": identity.unwrap_or(serde_json::Value::Null),
            })
        };
        clashes
            .iter()
            .map(|clash| {
                let others = clash.group.iter().filter(|&&index| index != own);
                serde_json::json!({
                    "check": clash.check_id,
                    "keys": clash.keys,
                    "group_size": clash.group.len(),
                    "other_records": others.map(other).collect::<Vec<_>>(),
                })
            })
            .collect()
    }
}
