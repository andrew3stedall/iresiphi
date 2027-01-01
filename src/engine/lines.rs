//! What calculating the lines of an output needs, and what some of them came to. The values
//! of lines are calculated by column. A line that has something to say of itself is also
//! calculated by itself, for that and for its evidence.
use super::{
    LINE_CHUNK,
    allocation_entries::WeightReasons,
    at_record,
    by_column::{ColumnLines, FinishedColumns, MadeRows, Note},
    checks::Uniqueness,
    evidence_budget,
    expressions::{OutputExpression, features, share_totals},
    groups::key_names,
    lookups::{Matches, detail_parents},
    matched::MatchLists,
    records::{Records, fetch_batch},
    status::RowStatus,
    totals::{Numeric, ScopeTotals},
    unwritten::{Recorded, Unwritten},
};
use crate::model::*;
use crate::results::{Encoded, Encoder, Record};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// What calculating any output reads. Nothing in it changes while outputs run, so
/// worker threads share it.
#[derive(Clone, Copy)]
pub(super) struct Inputs<'a> {
    /// The recipe as written. `records.recipe` also declares its populations and
    /// the outputs that others read as sources.
    pub(super) declared: &'a Recipe,
    pub(super) records: Records<'a>,
    pub(super) matches: &'a Matches,
    pub(super) uniqueness: &'a Uniqueness,
    /// For each relationship, the lookups each of its keys is read through.
    pub(super) key_paths: &'a BTreeMap<&'a str, Vec<Vec<&'a Relationship>>>,
    pub(super) policy: &'a Policy,
    pub(super) cancel: &'a AtomicBool,
}

impl Inputs<'_> {
    /// Whether every line is recorded as evidence, not only those with a problem.
    pub(super) fn full_evidence(&self) -> bool {
        self.policy.evidence.includes_resolved()
    }

    /// The source whose records `anchor`'s uniqueness checks cover: itself, or the
    /// recipients of a population.
    pub(super) fn checked_source<'s>(&'s self, anchor: &'s str) -> &'s str {
        match self.records.populations.get(anchor) {
            Some(members) => &members.recipients,
            None => anchor,
        }
    }
}

/// An allocation that ran, and why the weights of members did not resolve.
pub(super) struct Allocated<'a> {
    pub(super) declared: &'a Allocation,
    pub(super) outcome: crate::allocation::Outcome,
    pub(super) weight_reasons: WeightReasons,
}

/// How to calculate the lines of one output, decided once for all of them.
pub(super) struct LinePlan<'a> {
    pub(super) inputs: Inputs<'a>,
    pub(super) output: &'a Output,
    /// The relationships that start from the output's anchor.
    pub(super) relationships: Vec<&'a Relationship>,
    /// The relationship and its parent lines for each record of a detail output.
    pub(super) parents: Option<(&'a Relationship, MatchLists)>,
    pub(super) allocations: Vec<Allocated<'a>>,
    /// Features by name.
    pub(super) features: BTreeMap<&'a str, &'a Expr>,
    pub(super) expressions: Vec<OutputExpression<'a>>,
    /// The input and the filter of each measure of a grouped output.
    pub(super) measures: Vec<(OutputExpression<'a>, Option<OutputExpression<'a>>)>,
    /// The columns of a grouped output's keys.
    pub(super) key_names: Vec<&'a str>,
    /// What selects lines. The filter of a grouped output selects groups instead.
    pub(super) filter: Option<OutputExpression<'a>>,
    /// The table's columns when its destination takes text.
    pub(super) columns: Option<Vec<String>>,
    /// The numeric columns whose totals are reported.
    pub(super) kinds: Option<BTreeMap<String, Numeric>>,
    /// The columns a later output reads.
    pub(super) kept_names: Option<crate::record::FieldNames>,
    /// Identity fields of the population the output has a line per member of.
    pub(super) member_identity: Option<Vec<String>>,
    /// Whether two records can never have the same location.
    pub(super) unique_locations: bool,
}

impl<'a> LinePlan<'a> {
    pub(super) fn new(
        inputs: Inputs<'a>,
        output: &'a Output,
        allocations: Vec<Allocated<'a>>,
        columns: Option<Vec<String>>,
        kinds: Option<BTreeMap<String, Numeric>>,
        kept_names: Option<crate::record::FieldNames>,
        unique_locations: bool,
    ) -> Self {
        let Inputs {
            records, matches, ..
        } = inputs;
        let recipe = records.recipe;
        let features = features(recipe);
        let new = |expr| OutputExpression::new(expr, recipe, output, &features);
        let mut expressions: Vec<_> = output.columns.iter().map(|c| new(&c.expr)).collect();
        let mut measures: Vec<_> = output
            .aggregates
            .iter()
            .map(|measure| (new(&measure.expr), measure.filter.as_ref().map(new)))
            .collect();
        let mut filter = output
            .filter
            .as_ref()
            .filter(|_| measures.is_empty())
            .map(new);
        share_totals(
            expressions
                .iter_mut()
                .chain(
                    measures
                        .iter_mut()
                        .flat_map(|(input, filter)| std::iter::once(input).chain(filter)),
                )
                .chain(&mut filter),
        );
        Self {
            inputs,
            output,
            relationships: recipe
                .relationships
                .iter()
                .filter(|rel| rel.from == output.anchor)
                .collect(),
            parents: output
                .detail_relationships(recipe)
                .next()
                .map(|rel| (rel, detail_parents(records, matches, rel))),
            allocations,
            features,
            expressions,
            measures,
            key_names: key_names(output),
            filter,
            columns,
            kinds,
            kept_names,
            member_identity: crate::validation::population_output(recipe, output)
                .then(|| recipe.source(&output.anchor))
                .flatten()
                .map(|source| source.identity.clone()),
            unique_locations,
        }
    }

    pub(super) fn grouped(&self) -> bool {
        !self.output.aggregates.is_empty()
    }

    /// Whether a later output reads this one's lines.
    pub(super) fn kept(&self) -> bool {
        self.kept_names.is_some()
    }

    /// Nothing made yet of `lines`.
    pub(super) fn begin<'u>(&self, lines: Range<usize>, unwritten: &'u Unwritten) -> Lines<'a, 'u> {
        Lines::new(self.columns.is_some(), lines, unwritten)
    }

    /// Calculate each of `lines` by itself, for what it says and for its evidence, which goes
    /// to `out` with what counts it. None for a line that is not eligible.
    pub(super) fn apart(&self, lines: &[usize], out: &mut Lines) -> Result<Vec<Option<Note>>> {
        let anchor = self.output.anchor.as_str();
        let mut said = Vec::with_capacity(lines.len());
        for lines in lines.chunks(LINE_CHUNK) {
            let records = fetch_batch(self.inputs.records, self.inputs.matches, anchor, lines);
            for &index in lines {
                let line = self.line(index, &records, out);
                said.push(line.map_err(|e| at_record(e, &records.row(anchor, index).reference))?);
            }
        }
        Ok(said)
    }
}

/// What a chunk of anchor lines produced, applied to the run in line order.
pub(super) struct Lines<'a, 'u> {
    pub(super) rows: Option<MadeRows>,
    /// Evidence records in the order the lines made them.
    pub(super) items: Vec<Encoded>,
    pub(super) encoder: Encoder,
    /// The error of a line, after everything in `items`.
    pub(super) failure: Option<Error>,
    pub(super) lines: Range<usize>,
    pub(super) eligible: usize,
    pub(super) selected: usize,
    /// Selected lines whose evidence the policy does not ask for.
    pub(super) unrecorded: usize,
    pub(super) agreed_duplicate_recorded: usize,
    pub(super) statuses: BTreeMap<RowStatus, usize>,
    /// Each selected line of a primary output, and whether it resolved.
    pub(super) resolved: Vec<(usize, bool)>,
    /// Selected lines that resolved and are not among those.
    pub(super) matched: Vec<std::ops::Range<usize>>,
    /// The source location of each selected line.
    pub(super) locations: Vec<String>,
    /// What the lines of a grouped output give to their groups.
    pub(super) grouped: Option<ColumnLines>,
    pub(super) totals: ScopeTotals,
    /// The same rows for a later output that reads them.
    pub(super) finished: Option<FinishedColumns<'a>>,
    /// Lines the final filter left out that did not resolve, and the evidence
    /// records of every line it left out.
    pub(super) excluded_unresolved: usize,
    pub(super) excluded_recorded: usize,
    pub(super) recording: std::time::Duration,
    recorded: Recorded<'u>,
}

impl<'u> Lines<'_, 'u> {
    fn new(as_text: bool, lines: Range<usize>, unwritten: &'u Unwritten) -> Self {
        Self {
            recorded: Recorded::new(unwritten, lines.start),
            items: Vec::new(),
            rows: None,
            encoder: Encoder::new(as_text),
            failure: None,
            lines,
            eligible: 0,
            selected: 0,
            unrecorded: 0,
            agreed_duplicate_recorded: 0,
            statuses: BTreeMap::new(),
            resolved: Vec::new(),
            matched: Vec::new(),
            locations: Vec::new(),
            grouped: None,
            totals: ScopeTotals::default(),
            finished: None,
            excluded_unresolved: 0,
            excluded_recorded: 0,
            recording: std::time::Duration::ZERO,
        }
    }
    pub(super) fn record(&mut self, kind: Record, record: impl Serialize) -> Result<()> {
        let item = self.encoder.record(kind, &record)?;
        let exceeds = self.recorded.add(item.spent());
        self.items.push(item);
        if exceeds {
            // Writing what is recorded up to here fails first, with the exact size.
            return Err(evidence_budget(
                "evidence exceeds limits.output_bytes or limits.retained_bytes",
            ));
        }
        Ok(())
    }
}
