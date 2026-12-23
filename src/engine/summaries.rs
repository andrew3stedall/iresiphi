//! Outputs that read the finished rows of others: to group them, or to stack them and
//! add windows.
use super::{
    check, engine_error,
    finished_rows::{Finished, FinishedRow, FinishedRows, KeptRow},
    grouped_lines::{GroupedLines, key_names},
    groups::{GroupRow, group},
    status::Standing,
    tag_expr, tag_measure, tag_measure_filter,
};
use crate::{
    evidence,
    model::*,
    record::FieldMap,
    results::{Record, Results},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicBool},
};

/// Writes each row of a grouped output to the results, and keeps it for its readers.
pub(super) fn group_writer<'w>(
    output: &'w Output,
    results: &'w mut Results<'_>,
    finished: &'w mut Finished<'_>,
) -> impl FnMut(GroupRow) -> Result<()> + 'w {
    let names = finished.names(&output.id);
    let id: Arc<str> = output.id.as_str().into();
    // A group is made from many records, so it has no file of its own.
    let no_file: Arc<str> = "".into();
    move |group| {
        let GroupRow {
            values: row,
            status,
            causes,
        } = group;
        if let Some(names) = &names {
            let keys: BTreeMap<&str, serde_json::Value> = output
                .group_by
                .iter()
                .map(|name| (name.as_str(), crate::adapters::plain_value(&row[name])))
                .collect();
            let reference = SourceReference {
                source: id.clone(),
                binding: id.clone(),
                fingerprint: no_file.clone(),
                location: serde_json::to_string(&keys).map_err(engine_error)?,
            };
            let row = FinishedRow::new(names, &row, status, causes, reference)?;
            finished.keep(&output.id, row)?;
        }
        results.row(&output.id, row)
    }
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
    let rows = finished.rows(&output.anchor);
    let names = key_names(output);
    let mut lines = GroupedLines::new(output);
    let mut standings: BTreeMap<Standing, usize> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let standing = Standing::from(row.status);
        *standings.entry(standing).or_default() += 1;
        let read = row.values();
        let (values, inputs) = given(recipe, output, &read, row)?;
        let key: Vec<&Value> = names.iter().map(|name| &values[name]).collect();
        if full_evidence || standing != Standing::Matched {
            let original = read
                .iter()
                .map(|(name, value)| (name.clone(), crate::adapters::plain_value(value)))
                .collect();
            let reference = row.reference();
            let record = evidence::Primary {
                aggregate_inputs: Some(
                    output
                        .aggregates
                        .iter()
                        .zip(&inputs)
                        .map(|(a, input)| (a.name.as_str(), input.is_some()))
                        .collect(),
                ),
                allocations: None,
                duplicates: vec![],
                excluded: None,
                group: Some(
                    names
                        .iter()
                        .zip(&key)
                        .map(|(&k, v)| (k.to_owned(), crate::adapters::plain_value(v)))
                        .collect(),
                ),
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
        lines.push(index, &key, standing, row.causes.clone(), inputs)?;
    }
    let reference = |index: usize| rows.at(index).reference();
    let write = group_writer(output, results, finished);
    let grouping = group(recipe, output, lines, &reference, policy, cancel, write)?;
    let tally = |standing| standings.get(&standing).copied().unwrap_or(0);
    let count = serde_json::json!({
        "source_rows": rows.len(),
        "eligible_rows": rows.len(),
        "output_rows": grouping.rows,
        "group_rows": grouping.groups,
        "resolved_rows": tally(Standing::Matched),
        "unresolved_rows": tally(Standing::Unresolved),
        "incomplete_rows": tally(Standing::Incomplete),
        "aggregate_null_inputs": grouping.null_inputs,
    });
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
    let origin = |part: &'a str| -> Arc<str> {
        recipe
            .output(part)
            .map_or(part, |read| read.anchor.as_str())
            .into()
    };
    let read: Vec<(Arc<str>, Arc<FinishedRows>)> = parts
        .iter()
        .map(|part| (origin(part), finished.rows(part)))
        .collect();
    let count: usize = read.iter().map(|(_, rows)| rows.len()).sum();
    let mut window_values = Vec::new();
    if !output.windows.is_empty() {
        let mut budget = finished.budget();
        let rows: Vec<&FinishedRows> = read.iter().map(|(_, rows)| &**rows).collect();
        for window in &output.windows {
            let values =
                super::windows::calculate(window, &rows, cancel, &mut budget).map_err(|error| {
                    tag_expr(
                        error,
                        format!("output:{}/window:{}", output.id, window.name),
                        &window.name,
                    )
                })?;
            window_values.push(values.into_iter());
        }
    }
    let names = finished.names(&output.id);
    let mut standings: BTreeMap<Standing, usize> = BTreeMap::new();
    let rows = read
        .iter()
        .flat_map(|(origin, rows)| rows.iter().map(move |row| (origin, row)));
    for (index, (origin, row)) in rows.enumerate() {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let standing = Standing::from(row.status);
        *standings.entry(standing).or_default() += 1;
        let read = row.values();
        let mut values: BTreeMap<String, Value> = BTreeMap::new();
        for column in &output.columns {
            let value = crate::eval::eval_validated(
                &column.expr,
                recipe,
                &mut |source: &str, name: &str, _: &[String]| {
                    let value = match source == output.id {
                        true => values.get(name),
                        false => read.get(name),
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
        for (window, calculated) in output.windows.iter().zip(&mut window_values) {
            values.insert(
                window.name.clone(),
                calculated.next().expect("window covers every row"),
            );
        }
        values.insert("_status".into(), row.status.into());
        values.insert("_reason".into(), row.reason.clone());
        let reference = SourceReference {
            source: origin.clone(),
            ..row.reference()
        };
        if full_evidence || standing != Standing::Matched {
            let original = read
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
        if let Some(names) = &names {
            let row = FinishedRow::new(names, &values, row.status, row.causes.clone(), reference)?;
            finished.keep(&output.id, row)?;
        }
        results.row(&output.id, values)?;
    }
    let tally = |standing| standings.get(&standing).copied().unwrap_or(0);
    let mut count = serde_json::json!({
        "source_rows": count,
        "eligible_rows": count,
        "output_rows": count,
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
    for part in parts {
        finished.read_by_one(part);
    }
    Ok((count, results.count(Record::Primary) - evidence_before))
}

/// What one row gives to its group: the values of the output's columns, among which
/// are those it groups by, and the row's input to each measure. `read` has the values of
/// `row`.
fn given<'a>(
    recipe: &Recipe,
    output: &'a Output,
    read: &FieldMap<Value>,
    row: KeptRow<'_>,
) -> Result<(BTreeMap<&'a str, Value>, Vec<Option<Value>>)> {
    let mut values: BTreeMap<&str, Value> = BTreeMap::new();
    let evaluate = |expr: &Expr, values: &BTreeMap<&str, Value>| {
        crate::eval::eval_validated(
            expr,
            recipe,
            &mut |source: &str, name: &str, _: &[String]| {
                let value = if source == output.id {
                    values.get(name)
                } else {
                    read.get(name)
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
        // The filter decides first: an input it leaves out cannot fail the run.
        let counted = match &aggregate.filter {
            Some(filter) => {
                let selected = evaluate(filter, &values)
                    .map_err(|e| tag_measure_filter(e, output, aggregate))?;
                selected == (Value::Boolean { value: true })
            }
            None => true,
        };
        inputs.push(if counted {
            Some(
                evaluate(&aggregate.expr, &values)
                    .map_err(|e| tag_measure(e, output, aggregate))?,
            )
        } else {
            None
        });
    }
    Ok((values, inputs))
}
