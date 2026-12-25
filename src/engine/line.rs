//! Calculate one line of an output by itself: how its lookups came out, whether the output
//! selects it, and its evidence. Its values are found here too, because what is wrong with
//! it can depend on them, but those that are written are calculated by column.
use super::{
    by_column::Note,
    caused_by_record, check,
    checks::ClashGroup,
    expressions::{LineTotals, OutputExpression},
    key_values,
    line_evidence::{GroupInputs, LineRecord},
    lines::{LinePlan, Lines},
    lookups::{Outcome, resolve_path},
    reasons::{Cause, Causes},
    records::Fetched,
    status::RowStatus,
    tag_expr, tag_filter, tag_measure, tag_measure_filter,
};
use crate::held::Held;
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

/// One line while it is being calculated.
pub(super) struct Line<'p, 'a> {
    pub(super) plan: &'p LinePlan<'a>,
    /// Position of its record among those of the anchor.
    pub(super) index: usize,
    pub(super) records: &'p Fetched,
    /// What its lookups, parent, allocations and business keys came to.
    pub(super) reasons: Vec<Outcome>,
    pub(super) tier_evidence: BTreeMap<String, serde_json::Value>,
    /// Lookups reached through another one, with the record each started from.
    pub(super) hops: Vec<(String, usize)>,
}

/// What a measure's input came to on one line.
enum Input {
    Value(Value),
    /// The line's values made it fail, which matters only if the measure's filter
    /// keeps the line.
    Held(Error),
}

/// The status of a line, which is the worst of what was found.
pub(super) struct Settled {
    pub(super) status: RowStatus,
    /// Why, as text, or null when there is nothing to say.
    pub(super) reason: Value,
    /// Whether a lookup resolved through several agreeing records.
    agreed: bool,
}

impl<'a> LinePlan<'a> {
    /// Calculate line `index` from `records`, and give its evidence and what counts it to
    /// `out`. Gives what it says of itself, or `None` when it is not eligible.
    pub(super) fn line(
        &self,
        index: usize,
        records: &Fetched,
        out: &mut Lines,
    ) -> Result<Option<Note>> {
        check(self.inputs.cancel)?;
        let output = self.output;
        let mut line = Line {
            plan: self,
            index,
            records,
            reasons: vec![],
            tier_evidence: BTreeMap::new(),
            hops: vec![],
        };
        if !line.eligible()? {
            return Ok(None);
        }
        let mut totals = LineTotals::default();
        let mut values = line.columns(&mut totals)?;
        out.eligible += 1;
        line.graduated(&mut values)?;
        let inputs = line.measure_inputs(&values, &mut totals)?;
        let parent = line.parent(&mut values);
        line.allocated(&mut values);
        let clashes = line.clashes();
        let settled = line.settle();
        let causes = if self.grouped() || self.kept() {
            line.causes()
        } else {
            vec![]
        };
        values.insert("_status".into(), settled.status.into());
        values.insert("_reason".into(), settled.reason.clone());

        let inputs = line.kept_inputs(inputs, &values, &mut totals)?;
        let resolved = settled.status == RowStatus::Matched;
        let full_evidence = self.inputs.full_evidence();
        // A summary of the selected lines does not show the others, so one that
        // did not resolve is still counted and recorded.
        let excluded = match &self.filter {
            Some(predicate) => !line
                .selects(predicate, &values, &mut totals)
                .map_err(|e| tag_filter(e, output))?,
            None => false,
        };
        let note = Note {
            status: settled.status,
            reason: settled.reason.clone(),
            causes,
        };
        if excluded {
            if !self.kept() || (resolved && !full_evidence) {
                return Ok(Some(note));
            }
            out.excluded_unresolved += usize::from(!resolved);
            out.excluded_recorded += 1;
        } else {
            *out.statuses.entry(settled.status).or_default() += 1;
        }
        if !output.detail && !(excluded && resolved) {
            out.resolved.push((index, resolved));
        }

        let recording = Instant::now();
        // Resolved lines are counted, not recorded, unless the policy asks for full
        // evidence or the line resolved through agreeing duplicate candidates.
        if full_evidence || !resolved || settled.agreed {
            if !full_evidence && !excluded && resolved {
                out.agreed_duplicate_recorded += 1;
            }
            let lookups = line.record_lookups(out)?;
            let grouping = self.grouped().then(|| {
                let named = |name: &&'a str| (*name, values.get(*name).unwrap_or(&Value::Null));
                GroupInputs::new(output, self.key_names.iter().map(named), &inputs)
            });
            let record = LineRecord {
                lookups,
                grouping,
                parent: parent.as_ref(),
                clashes,
                excluded,
            };
            line.record(record, &settled, out)?;
        } else {
            out.unrecorded += 1;
        }
        if !excluded {
            out.selected += 1;
            if !self.unique_locations {
                let reference = &records.row(&output.anchor, index).reference;
                out.locations.push(reference.location.clone());
            }
        }
        out.recording += recording.elapsed();
        Ok(Some(note))
    }
}

/// The value a line already has for a field that names one of the output's own
/// columns: null when it has none yet. `None` for a field of any other source.
fn own_value(
    output: &Output,
    values: &BTreeMap<String, Value>,
    (source, field, path): (&str, &str, &[String]),
) -> Option<Value> {
    (source == output.id && path.is_empty())
        .then(|| values.get(field).cloned().unwrap_or(Value::Null))
}

impl LinePlan<'_> {
    /// How the `_parent` of a detail record names the line it belongs to, which is that of
    /// `record`.
    pub(super) fn parent(&self, rel: &Relationship, record: Held<'_>) -> String {
        let source = self.inputs.records.recipe.source(&rel.from);
        let identity = source.map(|source| key_values(record, &source.identity));
        serde_json::json!({
            "relationship": rel.id,
            "source": rel.from,
            "identity": identity.unwrap_or_default(),
        })
        .to_string()
    }
}

impl<'p> Line<'p, '_> {
    /// Whether the line takes part: what its eligibility reads counts toward its
    /// status.
    fn eligible(&mut self) -> Result<bool> {
        let output = self.plan.output;
        let Some(predicate) = &output.eligibility else {
            return Ok(true);
        };
        let recipe = self.plan.inputs.records.recipe;
        let value =
            crate::eval::eval_validated(predicate, recipe, &mut |s, f, p| self.resolve((s, f, p)))
                .map_err(|e| {
                    let subject = format!("output:{}/eligibility", output.id);
                    tag_expr(e, subject, "eligibility")
                })?;
        Ok(value == (Value::Boolean { value: true }))
    }

    /// The value of a field, through the lookups in its path. A lookup that did not
    /// resolve gives null and leaves its reason with the line.
    fn resolve(&mut self, field: (&str, &str, &[String])) -> Result<Value> {
        let inputs = &self.plan.inputs;
        resolve_path(
            inputs.records.recipe,
            self.records,
            inputs.matches,
            (&self.plan.output.anchor, self.index),
            &mut self.reasons,
            &mut self.hops,
            field,
        )
    }

    /// The values of the line's columns. `totals` gets the totals over details they needed.
    fn columns(&mut self, totals: &mut LineTotals) -> Result<BTreeMap<String, Value>> {
        let plan = self.plan;
        let (output, inputs) = (plan.output, &plan.inputs);
        let mut values = BTreeMap::new();
        for (column, expression) in output.columns.iter().zip(&plan.expressions) {
            let value = expression
                .evaluate(
                    inputs.records.recipe,
                    &plan.features,
                    (self.records, inputs.matches, self.index),
                    totals,
                    &mut |s, f, p| self.resolve((s, f, p)),
                )
                .map_err(|e| {
                    let subject = format!("output:{}/column:{}", output.id, column.name);
                    tag_expr(e, subject, &column.name)
                })?;
            values.insert(column.name.clone(), value);
        }
        Ok(values)
    }

    /// The value each measure of a grouped output takes from this line. The lookups
    /// they read are part of the line's status, also when the measure's filter leaves
    /// the line out. The filter may read that status, so it is applied later, by
    /// [`Self::kept_inputs`].
    fn measure_inputs(
        &mut self,
        values: &BTreeMap<String, Value>,
        totals: &mut LineTotals,
    ) -> Result<Vec<Input>> {
        let plan = self.plan;
        let (output, inputs) = (plan.output, &plan.inputs);
        let (recipe, index) = (inputs.records.recipe, self.index);
        let mut found = Vec::with_capacity(output.aggregates.len());
        for (aggregate, (input, _)) in output.aggregates.iter().zip(&plan.measures) {
            let value = input
                .evaluate(
                    recipe,
                    &plan.features,
                    (self.records, inputs.matches, index),
                    totals,
                    &mut |s, f, p| match own_value(output, values, (s, f, p)) {
                        Some(value) => Ok(value),
                        None => self.resolve((s, f, p)),
                    },
                )
                .map_err(|e| tag_measure(e, output, aggregate));
            found.push(match value {
                Ok(value) => Input::Value(value),
                Err(error) if caused_by_record(&error.code) => Input::Held(error),
                Err(error) => return Err(error),
            });
        }
        Ok(found)
    }

    /// The inputs that the measures' filters keep, before lines are grouped. A filter
    /// decides first: an input it leaves out cannot fail the run.
    fn kept_inputs(
        &self,
        inputs: Vec<Input>,
        values: &BTreeMap<String, Value>,
        totals: &mut LineTotals,
    ) -> Result<Vec<Option<Value>>> {
        let output = self.plan.output;
        let mut kept = Vec::with_capacity(inputs.len());
        let measures = output.aggregates.iter().zip(&self.plan.measures);
        for (input, (aggregate, (_, filter))) in inputs.into_iter().zip(measures) {
            if let Some(predicate) = filter {
                let selected = self
                    .selects(predicate, values, totals)
                    .map_err(|e| tag_measure_filter(e, output, aggregate))?;
                if !selected {
                    kept.push(None);
                    continue;
                }
            }
            kept.push(match input {
                Input::Value(value) => Some(value),
                Input::Held(error) => return Err(error),
            });
        }
        Ok(kept)
    }

    /// Whether `predicate` is true of the line. A selection reads lookups without
    /// changing the line's status.
    fn selects(
        &self,
        predicate: &OutputExpression<'_>,
        values: &BTreeMap<String, Value>,
        totals: &mut LineTotals,
    ) -> Result<bool> {
        let plan = self.plan;
        let (recipe, matches) = (plan.inputs.records.recipe, plan.inputs.matches);
        let (mut reasons, mut hops) = (vec![], vec![]);
        let value = predicate.evaluate(
            recipe,
            &plan.features,
            (self.records, matches, self.index),
            totals,
            &mut |s, f, p| match own_value(plan.output, values, (s, f, p)) {
                Some(value) => Ok(value),
                None => resolve_path(
                    recipe,
                    self.records,
                    matches,
                    (&plan.output.anchor, self.index),
                    &mut reasons,
                    &mut hops,
                    (s, f, p),
                ),
            },
        )?;
        Ok(value == (Value::Boolean { value: true }))
    }

    /// The line a detail record belongs to, added to its values as `_parent`.
    fn parent(&mut self, values: &mut BTreeMap<String, Value>) -> Option<SourceReference> {
        let through = self.plan.parents.as_ref()?.iter();
        let found: Vec<_> = through
            .flat_map(|(rel, parents)| parents[self.index].iter().map(move |&line| (rel, line)))
            .collect();
        let (status, detail) = match found.len() {
            1 => (RowStatus::Matched, None),
            0 => (RowStatus::Unmatched, Some("no parent line".to_string())),
            n => (RowStatus::Ambiguous, Some(format!("{n} parent lines"))),
        };
        self.reasons.insert(
            0,
            Outcome {
                status,
                reason: detail.map(|d| format!("parent {status}: {d}")),
                inherited: false,
                agreed_duplicates: false,
                carried: Default::default(),
            },
        );
        let mut reference = None;
        let mut parent = Value::Null;
        if let [(rel, index)] = found.as_slice() {
            let row = self.plan.inputs.records.record(&rel.from, *index as usize);
            parent = Value::String {
                value: self.plan.parent(rel, Held::Whole(&row)).into(),
            };
            reference = Some(row.reference.clone());
        }
        values.insert("_parent".into(), parent);
        reference
    }

    /// Add what each allocation assigned to the line. A recipient read the quantity
    /// through a lookup, so it also reports the outcomes which that lookup carries.
    fn allocated(&mut self, values: &mut BTreeMap<String, Value>) {
        for allocated in &self.plan.allocations {
            let assignment = allocated.outcome.member(self.index);
            values.insert(allocated.declared.name.clone(), assignment.value.clone());
            let weight = allocated.weight_reasons.get(&self.index);
            self.reasons.extend(weight.into_iter().flatten().cloned());
            if let Some(reason) = &assignment.unresolved {
                self.reasons.push(Outcome {
                    status: RowStatus::Unmatched,
                    reason: Some(reason.clone()),
                    inherited: false,
                    agreed_duplicates: false,
                    carried: Default::default(),
                });
            }
            if assignment.recipient {
                let outcomes = &self.plan.inputs.matches.outcomes[&allocated.declared.via];
                self.reasons
                    .extend(outcomes[self.index].carried.iter().cloned());
            }
        }
    }

    /// Position of the record whose business keys were checked: the line's own, or
    /// its recipient's when the output has a line per member of a population.
    pub(super) fn checked_record(&self) -> usize {
        let populations = self.plan.inputs.records.populations;
        match populations.get(&self.plan.output.anchor) {
            Some(members) => members.recipient(self.index),
            None => self.index,
        }
    }

    /// The groups of records that share a business key with the line's.
    fn clashes(&mut self) -> &'p [Arc<ClashGroup>] {
        let inputs = &self.plan.inputs;
        let source = inputs.checked_source(&self.plan.output.anchor);
        let Some(clashes) = inputs.uniqueness.get(source) else {
            return &[];
        };
        let clashes = clashes.per_row[self.checked_record()].as_slice();
        for group in clashes {
            let others = group.members.len() - 1;
            let word = if others == 1 { "record" } else { "records" };
            self.reasons.push(Outcome {
                status: RowStatus::Duplicate,
                reason: Some(format!(
                    "{} duplicate: shares key with {others} other {word}",
                    group.check_id
                )),
                inherited: false,
                agreed_duplicates: false,
                carried: Default::default(),
            });
        }
        clashes
    }

    /// What kept the line from resolving, for an output that summarises it.
    fn causes(&self) -> Causes {
        let mut texts: Vec<&str> = vec![];
        for found in self
            .reasons
            .iter()
            .filter(|o| o.status != RowStatus::Matched)
        {
            let text = found.reason.as_deref().unwrap_or(found.status.as_str());
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
        let cause = |text: &str| (Cause::Line(text.into()), 0);
        texts.into_iter().map(cause).collect()
    }

    /// The status of the line and the reasons for it, each said once.
    fn settle(&mut self) -> Settled {
        self.reasons
            .retain(|o| o.status != RowStatus::Matched || o.agreed_duplicates);
        let reasons = &self.reasons;
        let status = [
            RowStatus::Duplicate,
            RowStatus::Ambiguous,
            RowStatus::Unmatched,
        ]
        .into_iter()
        .find(|status| reasons.iter().any(|o| o.status == *status))
        .unwrap_or(RowStatus::Matched);
        let mut texts: Vec<&str> = vec![];
        for text in reasons.iter().filter_map(|o| o.reason.as_deref()) {
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
        Settled {
            status,
            reason: if texts.is_empty() {
                Value::Null
            } else {
                Value::String {
                    value: texts.join("; ").into(),
                }
            },
            agreed: reasons.iter().any(|o| o.agreed_duplicates),
        }
    }
}
