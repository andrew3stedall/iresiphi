//! Calculate one line of an output: its columns, how its lookups came out, whether
//! the output selects it, and where its values go.
use super::{
    by_column::Note,
    caused_by_record, check,
    checks::ClashGroup,
    expressions::{LineTotals, OutputExpression},
    finished_rows::FinishedRow,
    key_values,
    line_evidence::{GroupInputs, LineRecord},
    lines::{Chunk, LinePlan, Lines},
    lookups::{Outcome, resolve_path},
    reasons::{Cause, Causes},
    records::View,
    status::RowStatus,
    tag_expr, tag_filter, tag_measure, tag_measure_filter,
};
use crate::held::Held;
use crate::model::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

/// One line while it is being calculated.
pub(super) struct Line<'p, 'a> {
    pub(super) plan: &'p LinePlan<'a>,
    /// Position of its record among those of the anchor.
    pub(super) index: usize,
    pub(super) view: View<'p>,
    /// What its lookups, parent, allocations and business keys came to.
    pub(super) reasons: Vec<Outcome>,
    pub(super) tier_evidence: BTreeMap<String, serde_json::Value>,
    /// Lookups reached through another one, with the record each started from.
    pub(super) hops: Vec<(String, usize)>,
}

/// The values of a line's columns: by name, or in column order when they go
/// straight to the encoder.
struct LineValues<'p> {
    named: BTreeMap<String, Value>,
    ordered: smallvec::SmallVec<[Cow<'p, Value>; 16]>,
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

/// A line as far as its eligibility and columns.
struct Begun<'p, 'a> {
    line: Line<'p, 'a>,
    values: LineValues<'p>,
    totals: LineTotals,
}

impl<'p, 'a> Begun<'p, 'a> {
    /// The same line for the output of `plan`, which begins every line as this one's
    /// output does.
    fn shared_with(&self, plan: &'p LinePlan<'a>) -> Self {
        debug_assert!(!plan.ordered, "a grouped output reads its values by name");
        let Self {
            line,
            values,
            totals,
        } = self;
        let named = if line.plan.ordered {
            let names = plan.output.columns.iter().map(|c| c.name.clone());
            let values = values.ordered.iter().map(|value| value.as_ref().clone());
            names.zip(values).collect()
        } else {
            values.named.clone()
        };
        Self {
            line: Line {
                plan,
                index: line.index,
                view: line.view,
                reasons: line.reasons.clone(),
                tier_evidence: line.tier_evidence.clone(),
                hops: line.hops.clone(),
            },
            values: LineValues {
                named,
                ordered: smallvec::SmallVec::new(),
            },
            // Slots are numbered from the first column on, so those of equal columns
            // are equal.
            totals: totals.clone(),
        }
    }
}

impl<'a> LinePlan<'a> {
    /// Calculate line `index` and give what it produced to `out`. `next` is the output
    /// that shares this pass, and is dropped when it cannot make the line.
    pub(super) fn line(
        &self,
        index: usize,
        chunk: &Chunk<'_>,
        out: &mut Lines,
        next: &mut Option<(&LinePlan<'a>, Lines<'a, '_>)>,
    ) -> Result<()> {
        check(self.inputs.cancel)?;
        let Some(begun) = self.begin_line(index, chunk)? else {
            return Ok(());
        };
        if let Some((plan, made)) = next
            && plan
                .finish_line(begun.shared_with(plan), chunk, made)
                .is_err()
        {
            *next = None;
        }
        self.finish_line(begun, chunk, out)
    }

    /// The columns of line `index`, or `None` when the line is not eligible.
    fn begin_line<'p>(
        &'p self,
        index: usize,
        chunk: &'p Chunk<'_>,
    ) -> Result<Option<Begun<'p, 'a>>> {
        let mut line = Line {
            plan: self,
            index,
            view: chunk.view(self),
            reasons: vec![],
            tier_evidence: BTreeMap::new(),
            hops: vec![],
        };
        if !line.eligible()? {
            return Ok(None);
        }
        let (values, totals) = line.columns()?;
        Ok(Some(Begun {
            line,
            values,
            totals,
        }))
    }

    /// Finish a line for this output and give what it produced to `out`.
    fn finish_line<'p>(
        &'p self,
        begun: Begun<'p, 'a>,
        chunk: &'p Chunk<'_>,
        out: &mut Lines,
    ) -> Result<()> {
        let output = self.output;
        let Begun {
            mut line,
            mut values,
            mut totals,
        } = begun;
        let index = line.index;
        out.eligible += 1;
        line.graduated(&mut values.named)?;
        let inputs = line.measure_inputs(&values.named, &mut totals)?;
        let parent = line.parent(&mut values.named);
        line.allocated(&mut values.named);
        let clashes = line.clashes();
        let settled = line.settle();
        let mut causes = if self.grouped() || self.kept() {
            line.causes()
        } else {
            vec![]
        };
        values.settle(&settled, self.ordered);

        let inputs = line.kept_inputs(inputs, &values.named, &mut totals)?;
        let resolved = settled.status == RowStatus::Matched;
        let full_evidence = self.inputs.full_evidence();
        // A summary of the selected lines does not show the others, so one that
        // did not resolve is still counted and recorded.
        let excluded = match &self.filter {
            Some(predicate) => !line
                .selects(predicate, &values.named, &mut totals)
                .map_err(|e| tag_filter(e, output))?,
            None => false,
        };
        let is_apart = out.apart.is_some();
        if let Some(apart) = &mut out.apart {
            apart.push(Note {
                status: settled.status,
                reason: settled.reason.clone(),
                causes: std::mem::take(&mut causes),
            });
        }
        if excluded {
            if !self.kept() || (resolved && !full_evidence) {
                return Ok(());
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
        let recorded = full_evidence || !resolved || settled.agreed;
        let mut lookups = smallvec::SmallVec::new();
        if recorded {
            line.view = chunk.complete_view(self)?;
            if !full_evidence && !excluded && resolved {
                out.agreed_duplicate_recorded += 1;
            }
            lookups = line.record_lookups(out)?;
        }
        let reference = &line.view.row(&output.anchor, index).reference;
        let mut grouping = None;
        if self.grouped() {
            let named = |name: &&str| values.named.get(*name).unwrap_or(&Value::Null);
            let key: smallvec::SmallVec<[&Value; 8]> = self.key_names.iter().map(named).collect();
            let keys = self.key_names.iter().copied().zip(key.iter().copied());
            grouping = recorded.then(|| GroupInputs::new(output, keys, &inputs));
            if !is_apart {
                let standing = settled.status.into();
                out.grouped.push(index, &key, standing, causes, inputs)?;
            }
        } else if !excluded && !is_apart {
            self.write(values, &settled, causes, reference, out)?;
        }
        if recorded {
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
                out.locations.push(reference.location.clone());
            }
        }
        out.recording += recording.elapsed();
        Ok(())
    }

    /// Write a selected line as a row: to the totals, to the outputs that read it,
    /// and to the table.
    fn write(
        &self,
        values: LineValues<'_>,
        settled: &Settled,
        causes: Causes,
        reference: &SourceReference,
        out: &mut Lines,
    ) -> Result<()> {
        let LineValues { named, ordered } = values;
        if let Some(kinds) = &self.kinds {
            let value = |i: usize, name: &str| {
                if self.ordered {
                    ordered[self.numeric_slots[i]].as_ref()
                } else {
                    &named[name]
                }
            };
            out.totals
                .add(kinds, value, settled.status == RowStatus::Matched)?;
        }
        if self.ordered {
            out.items.push(out.encoder.ordered_row(&ordered));
            return Ok(());
        }
        if let Some(names) = &self.kept_names {
            let reference = SourceReference {
                source: self.output.id.as_str().into(),
                ..reference.clone()
            };
            out.finished.push(FinishedRow::new(
                names,
                &named,
                settled.status,
                causes,
                reference,
            )?);
        }
        out.row(named)
    }
}

impl LineValues<'_> {
    /// Add the status columns every row has.
    fn settle(&mut self, settled: &Settled, ordered: bool) {
        let status = settled.status.into();
        if ordered {
            self.ordered.push(Cow::Owned(status));
            self.ordered.push(Cow::Owned(settled.reason.clone()));
        } else {
            self.named.insert("_status".into(), status);
            self.named.insert("_reason".into(), settled.reason.clone());
        }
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
            &self.view,
            inputs.matches,
            (&self.plan.output.anchor, self.index),
            &mut self.reasons,
            &mut self.hops,
            field,
        )
    }

    /// The values of the line's columns, and the totals over details they needed.
    fn columns(&mut self) -> Result<(LineValues<'p>, LineTotals)> {
        let plan = self.plan;
        let (output, inputs) = (plan.output, &plan.inputs);
        let mut values = LineValues {
            named: BTreeMap::new(),
            ordered: smallvec::SmallVec::new(),
        };
        let mut totals = LineTotals::default();
        for (column, expression) in output.columns.iter().zip(&plan.expressions) {
            if plan.ordered
                && let Expr::Field {
                    source,
                    field,
                    path,
                } = &column.expr
                && path.is_empty()
                && source == &output.anchor
            {
                let fields = &self.view.row(source, self.index).fields;
                let value = fields.get(field).unwrap_or(&Value::Null);
                values.ordered.push(Cow::Borrowed(value));
                continue;
            }
            let view = self.view;
            let value = expression
                .evaluate(
                    inputs.records.recipe,
                    &plan.features,
                    (&view, inputs.matches, self.index),
                    &mut totals,
                    &mut |s, f, p| self.resolve((s, f, p)),
                )
                .map_err(|e| {
                    let subject = format!("output:{}/column:{}", output.id, column.name);
                    tag_expr(e, subject, &column.name)
                })?;
            if plan.ordered {
                values.ordered.push(Cow::Owned(value));
            } else {
                values.named.insert(column.name.clone(), value);
            }
        }
        Ok((values, totals))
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
        let (recipe, view, index) = (inputs.records.recipe, self.view, self.index);
        let mut found = Vec::with_capacity(output.aggregates.len());
        for (aggregate, (input, _)) in output.aggregates.iter().zip(&plan.measures) {
            let value = input
                .evaluate(
                    recipe,
                    &plan.features,
                    (&view, inputs.matches, index),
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
            (&self.view, matches, self.index),
            totals,
            &mut |s, f, p| match own_value(plan.output, values, (s, f, p)) {
                Some(value) => Ok(value),
                None => resolve_path(
                    recipe,
                    &self.view,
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
            let records = self.plan.inputs.records;
            let row = records.record(&rel.from, *index as usize);
            let identity = records
                .recipe
                .source(&rel.from)
                .map(|s| key_values(Held::Whole(&row), &s.identity))
                .unwrap_or_default();
            let named = serde_json::json!({
                "relationship": rel.id,
                "source": rel.from,
                "identity": identity,
            });
            parent = Value::String {
                value: named.to_string().into(),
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
