//! Outputs that summarise another output. The finished rows of the output they
//! read stay in memory, counted once toward `limits.retained_bytes`, until the
//! last such output has read them.
use super::{
    check, engine_error,
    groups::{GroupRow, Grouping, Member, group, group_key},
    reasons::{Causes, text_bytes},
    status::{RowStatus, Standing},
    tag_expr,
};
use crate::{
    evidence,
    model::*,
    record::{FieldMap, FieldNames},
    results::{Record, Results},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::AtomicBool},
};

/// One row of an output, after its final filter.
pub(super) struct FinishedRow {
    values: FieldMap<Value>,
    status: RowStatus,
    reason: Value,
    causes: Causes,
    /// The output, and the record or group the row was made from.
    reference: SourceReference,
    bytes: usize,
}
impl FinishedRow {
    /// `row` holds at least the columns in `names`, and its `_reason`.
    pub(super) fn new(
        names: &FieldNames,
        row: &BTreeMap<String, Value>,
        status: RowStatus,
        causes: Causes,
        reference: SourceReference,
    ) -> Result<Self> {
        let columns = names.iter().map(|name| row.get(name).cloned());
        let values = columns.map(|v| v.unwrap_or(Value::Null)).collect();
        let values = FieldMap::from_values(names.clone(), values);
        let reason = row["_reason"].clone();
        let bytes =
            crate::admission::serialized_size(&(&values, status, &reason, &reference.location))
                .map_err(engine_error)?
                + text_bytes(&causes);
        Ok(Self {
            values,
            status,
            reason,
            causes,
            reference,
            bytes,
        })
    }
}

/// The finished rows that later outputs still have to read.
pub(super) struct Finished<'a> {
    /// The outputs left to read each output.
    readers: BTreeMap<&'a str, usize>,
    names: BTreeMap<&'a str, FieldNames>,
    rows: BTreeMap<&'a str, Vec<FinishedRow>>,
    limit: usize,
    /// Everything this run retains: source records, allocation entries and rows.
    pub(super) retained: usize,
}
impl<'a> Finished<'a> {
    pub(super) fn new(recipe: &'a Recipe, retained: usize, policy: &Policy) -> Self {
        let mut readers = BTreeMap::new();
        for output in &recipe.outputs {
            for read in output.read_outputs(recipe) {
                *readers.entry(read).or_default() += 1;
            }
        }
        let names = readers
            .keys()
            .map(|id| {
                let output = recipe.output(id).expect("read output");
                let columns: BTreeSet<&str> = crate::validation::finished_columns(output)
                    .into_iter()
                    .collect();
                let names = columns.into_iter().map(str::to_owned).collect();
                (*id, Arc::new(names))
            })
            .collect();
        Self {
            readers,
            names,
            rows: BTreeMap::new(),
            limit: policy.limits.retained_bytes,
            retained,
        }
    }
    /// The columns to keep of `output`'s rows, when a later output reads them.
    pub(super) fn names(&self, output: &str) -> Option<FieldNames> {
        self.names.get(output).cloned()
    }
    pub(super) fn keep(&mut self, output: &'a str, row: FinishedRow) -> Result<()> {
        let retained = self.retained.saturating_add(row.bytes);
        let rows = self.rows.entry(output).or_default();
        if retained > self.limit {
            return Err(Error::new(
                "RESOURCE_LIMIT",
                Phase::Execution,
                format!(
                    "the rows of output {output}, kept for the outputs that read them, bring retained bytes to {retained}, more than limits.retained_bytes ({}); {} rows were kept",
                    self.limit,
                    rows.len()
                ),
            )
            .with_subject(format!("output:{output}"))
            .with_check("budget"));
        }
        self.retained = retained;
        rows.push(row);
        Ok(())
    }
    /// Drop the rows of `output` once its last reader has finished.
    fn read_by_one(&mut self, output: &str) {
        let left = self.readers.get_mut(output).expect("a read output");
        *left -= 1;
        if *left == 0 {
            let rows = self.rows.remove(output).unwrap_or_default();
            self.retained -= rows.iter().map(|row| row.bytes).sum::<usize>();
        }
    }
}

/// The rows of a grouped output, written to the results and kept for its readers.
pub(super) fn write_groups<'a>(
    output: &'a Output,
    grouping: Grouping,
    results: &mut Results<'_>,
    finished: &mut Finished<'a>,
) -> Result<()> {
    let names = finished.names(&output.id);
    for GroupRow {
        values: row,
        status,
        causes,
    } in grouping.rows
    {
        if let Some(names) = &names {
            let keys: BTreeMap<&str, serde_json::Value> = output
                .group_by
                .iter()
                .map(|name| (name.as_str(), crate::adapters::plain_value(&row[name])))
                .collect();
            let reference = SourceReference {
                source: output.id.as_str().into(),
                binding: output.id.as_str().into(),
                // A group is made from many records, so it has no file of its own.
                fingerprint: "".into(),
                location: serde_json::to_string(&keys).map_err(engine_error)?,
            };
            finished.keep(
                &output.id,
                FinishedRow::new(names, &row, status, causes, reference)?,
            )?;
        }
        results.row(&output.id, row)?;
    }
    Ok(())
}

/// Summarise the rows of the output that `output` reads: its counts for the
/// manifest, and the evidence records it made.
pub(super) fn summarise<'a>(
    recipe: &Recipe,
    output: &'a Output,
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(serde_json::Value, usize)> {
    let evidence_before = results.count(Record::Primary);
    let full_evidence = policy.evidence.includes_resolved();
    if !output.stack.is_empty() || !output.windows.is_empty() {
        let parts: Vec<&'a str> = output.read_outputs(recipe).collect();
        return stacked(recipe, output, &parts, finished, results, policy, cancel);
    }
    let rows = finished
        .rows
        .get(output.anchor.as_str())
        .map_or(&[][..], Vec::as_slice);
    let mut members = Vec::with_capacity(rows.len());
    let mut standings: BTreeMap<Standing, usize> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let standing = Standing::from(row.status);
        *standings.entry(standing).or_default() += 1;
        let member = member(recipe, output, row, standing)?;
        if full_evidence || standing != Standing::Matched {
            let original = row
                .values
                .iter()
                .map(|(name, value)| (name.clone(), crate::adapters::plain_value(value)))
                .collect();
            let record = evidence::Primary {
                aggregate_inputs: Some(
                    output
                        .aggregates
                        .iter()
                        .zip(&member.inputs)
                        .map(|(a, input)| (a.name.as_str(), input.is_some()))
                        .collect(),
                ),
                allocations: None,
                duplicates: vec![],
                excluded: None,
                group: Some(
                    member
                        .keys
                        .iter()
                        .map(|(k, v)| (k.clone(), crate::adapters::plain_value(v)))
                        .collect(),
                ),
                member: None,
                original: &original,
                output: &output.id,
                parent: None,
                reason: row.reason.clone(),
                relationships: smallvec::SmallVec::new(),
                source: (&row.reference).into(),
                status: row.status,
                tiers: BTreeMap::new(),
            };
            results.record(
                Record::Primary,
                serde_json::to_value(record).map_err(engine_error)?,
            )?;
        }
        members.push(member);
    }
    let grouping = group(recipe, output, &members, policy, cancel)?;
    let tally = |standing| standings.get(&standing).copied().unwrap_or(0);
    let count = serde_json::json!({
        "source_rows": rows.len(),
        "eligible_rows": rows.len(),
        "output_rows": grouping.rows.len(),
        "group_rows": grouping.groups,
        "resolved_rows": tally(Standing::Matched),
        "unresolved_rows": tally(Standing::Unresolved),
        "incomplete_rows": tally(Standing::Incomplete),
        "aggregate_null_inputs": grouping.null_inputs,
    });
    drop(members);
    write_groups(output, grouping, results, finished)?;
    finished.read_by_one(&output.anchor);
    Ok((count, results.count(Record::Primary) - evidence_before))
}

/// An output that keeps every row of the outputs it stacks, in their order: the
/// anchor's rows, then each stacked output's. A row keeps its status, its reason and
/// the record it was made from, so its evidence names the original source record.
fn stacked<'a>(
    recipe: &Recipe,
    output: &'a Output,
    parts: &[&'a str],
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(serde_json::Value, usize)> {
    let evidence_before = results.count(Record::Primary);
    let full_evidence = policy.evidence.includes_resolved();
    // Each part has a row for each record of a source or population, which is where
    // the row came from.
    let origin = |part: &'a str| -> String {
        recipe
            .output(part)
            .map_or(part, |read| read.anchor.as_str())
            .to_owned()
    };
    let rows: Vec<(String, &FinishedRow)> = parts
        .iter()
        .flat_map(|part| {
            let rows = finished.rows.get(part).map_or(&[][..], Vec::as_slice);
            rows.iter().map(|row| (origin(part), row))
        })
        .collect();
    let mut window_values = Vec::new();
    let mut window_budget = finished.limit.saturating_sub(finished.retained);
    if !output.windows.is_empty() {
        let values: Vec<_> = rows.iter().map(|(_, row)| &row.values).collect();
        for window in &output.windows {
            let values = super::windows::calculate(window, &values, cancel, &mut window_budget)
                .map_err(|error| {
                    tag_expr(
                        error,
                        format!("output:{}/window:{}", output.id, window.name),
                        &window.name,
                    )
                })?;
            window_values.push(values.into_iter());
        }
    }
    let mut standings: BTreeMap<Standing, usize> = BTreeMap::new();
    let mut made = Vec::with_capacity(rows.len());
    for (index, (origin, row)) in rows.iter().enumerate() {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let standing = Standing::from(row.status);
        *standings.entry(standing).or_default() += 1;
        let mut values: BTreeMap<String, Value> = BTreeMap::new();
        for column in &output.columns {
            let value = crate::eval::eval_validated(
                &column.expr,
                recipe,
                &mut |source: &str, name: &str, _: &[String]| {
                    let value = match source == output.id {
                        true => values.get(name),
                        false => row.values.get(name),
                    };
                    Ok(value.cloned().unwrap_or(Value::Null))
                },
            )
            .map_err(|e| {
                let subject = format!("output:{}/column:{}", output.id, column.name);
                tag_expr(e, subject, &column.name)
            })?;
            values.insert(column.name.clone(), value);
        }
        if !output.windows.is_empty() {
            let row_bytes = crate::admission::result_row_size(&values)
                .saturating_add(row.reference.location.len())
                .saturating_add(text_bytes(&row.causes));
            window_budget = window_budget.checked_sub(row_bytes).ok_or_else(|| {
                Error::new(
                    "RESOURCE_LIMIT",
                    Phase::Execution,
                    "window output rows exceed limits.retained_bytes",
                )
                .with_subject(format!("output:{}", output.id))
                .with_check("budget")
            })?;
        }
        for (window, calculated) in output.windows.iter().zip(&mut window_values) {
            values.insert(
                window.name.clone(),
                calculated.next().expect("window covers every row"),
            );
        }
        values.insert("_status".into(), row.status.into());
        values.insert("_reason".into(), row.reason.clone());
        let reference = SourceReference {
            source: origin.as_str().into(),
            ..row.reference.clone()
        };
        if full_evidence || standing != Standing::Matched {
            let original = row
                .values
                .iter()
                .map(|(name, value)| (name.clone(), crate::adapters::plain_value(value)))
                .collect();
            let record = evidence::Primary {
                aggregate_inputs: None,
                allocations: None,
                duplicates: vec![],
                excluded: None,
                group: None,
                member: None,
                original: &original,
                output: &output.id,
                parent: None,
                reason: row.reason.clone(),
                relationships: smallvec::SmallVec::new(),
                source: (&reference).into(),
                status: row.status,
                tiers: BTreeMap::new(),
            };
            results.record(
                Record::Primary,
                serde_json::to_value(record).map_err(engine_error)?,
            )?;
        }
        made.push((values, row.status, row.causes.clone(), reference));
    }
    let tally = |standing| standings.get(&standing).copied().unwrap_or(0);
    let mut count = serde_json::json!({
        "source_rows": rows.len(),
        "eligible_rows": rows.len(),
        "output_rows": rows.len(),
        "resolved_rows": tally(Standing::Matched),
        "unresolved_rows": tally(Standing::Unresolved),
        "incomplete_rows": tally(Standing::Incomplete),
        "stacked": parts,
    });
    if !output.windows.is_empty() {
        count
            .as_object_mut()
            .expect("count object")
            .remove("stacked");
        count["windows"] = serde_json::json!(output.windows.len());
    }
    drop(rows);
    let names = finished.names(&output.id);
    for (values, status, causes, reference) in made {
        if let Some(names) = &names {
            let row = FinishedRow::new(names, &values, status, causes, reference)?;
            finished.keep(&output.id, row)?;
        }
        results.row(&output.id, values)?;
    }
    for part in parts {
        finished.read_by_one(part);
    }
    Ok((count, results.count(Record::Primary) - evidence_before))
}

/// What one row gives to its group.
fn member(
    recipe: &Recipe,
    output: &Output,
    row: &FinishedRow,
    standing: Standing,
) -> Result<Member> {
    let mut values: BTreeMap<&str, Value> = BTreeMap::new();
    let evaluate = |expr: &Expr, values: &BTreeMap<&str, Value>| {
        crate::eval::eval_validated(
            expr,
            recipe,
            &mut |source: &str, name: &str, _: &[String]| {
                let value = if source == output.id {
                    values.get(name)
                } else {
                    row.values.get(name)
                };
                Ok(value.cloned().unwrap_or(Value::Null))
            },
        )
    };
    for column in &output.columns {
        let value = evaluate(&column.expr, &values).map_err(|e| {
            let subject = format!("output:{}/column:{}", output.id, column.name);
            tag_expr(e, subject, &column.name)
        })?;
        values.insert(&column.name, value);
    }
    values.insert("_status", row.status.into());
    values.insert("_reason", row.reason.clone());
    let mut inputs = Vec::with_capacity(output.aggregates.len());
    for aggregate in &output.aggregates {
        let tagged = |e, label: &str| {
            let subject = format!("output:{}/aggregate:{}", output.id, aggregate.name);
            tag_expr(e, subject, label)
        };
        // The filter decides first: an input it leaves out cannot fail the run.
        let counted = match &aggregate.filter {
            Some(filter) => {
                let selected = evaluate(filter, &values)
                    .map_err(|e| tagged(e, &format!("{} filter", aggregate.name)))?;
                selected == (Value::Boolean { value: true })
            }
            None => true,
        };
        inputs.push(if counted {
            Some(evaluate(&aggregate.expr, &values).map_err(|e| tagged(e, &aggregate.name))?)
        } else {
            None
        });
    }
    let keys: BTreeMap<String, Value> = output
        .group_by
        .iter()
        .map(|name| (name.clone(), values[name.as_str()].clone()))
        .collect();
    Ok(Member {
        key: group_key(keys.values())?,
        keys,
        standing,
        causes: row.causes.clone(),
        inputs,
        reference: row.reference.clone(),
    })
}
