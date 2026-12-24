//! Outputs that read the finished rows of others: to group them, or to stack them and
//! add windows. Workers read the rows and make those of the output; what they made is
//! taken back in order.
use super::{
    finished_rows::{Finished, KeptRow, in_parts, rows_at},
    grouped_lines::{GroupedLines, key_names},
    groups::group,
    made_rows::{MadeRows, OutputRow, RowMaker},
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
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

/// How many of the rows an output read had each standing.
type Standings = BTreeMap<Standing, usize>;

/// The rows of a grouped output's lines, as one worker read them.
struct Read {
    lines: GroupedLines,
    standings: Standings,
    /// The evidence of the lines.
    evidence: MadeRows,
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
    let maker = RowMaker::new(output, results, finished);
    let mut lines = GroupedLines::new(output);
    let empty = lines.part();
    let read = |part: Range<usize>| {
        let mut lines = empty.part();
        let mut standings = Standings::new();
        let mut evidence = maker.start();
        for index in part {
            let row = rows.at(index);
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
                evidence.record(&record)?;
            }
            lines.push(index, &key, standing, row.causes.clone(), inputs)?;
        }
        Ok(Read {
            lines,
            standings,
            evidence,
        })
    };
    let mut standings = Standings::new();
    in_parts(rows.len(), cancel, read, |read| {
        lines.append(read.lines);
        for (standing, count) in read.standings {
            *standings.entry(standing).or_default() += count;
        }
        read.evidence.write(&output.id, results, finished)
    })?;
    let reference = |index: usize| rows.at(index).reference();
    let write = |made: MadeRows| made.write(&output.id, results, finished);
    let grouping = group(
        recipe, output, &maker, lines, &reference, policy, cancel, write,
    )?;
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
    let origins: Vec<Arc<str>> = parts.iter().map(|part| origin(part)).collect();
    let tables: Vec<_> = parts.iter().map(|part| finished.rows(part)).collect();
    let count: usize = tables.iter().map(|rows| rows.len()).sum();
    let window_values = super::windows::calculate(output, &tables, finished.budget(), cancel)?;
    let maker = RowMaker::new(output, results, finished);
    let make = |part: Range<usize>| {
        let mut standings = Standings::new();
        let mut made = maker.start();
        for (index, (table, row)) in part.clone().zip(rows_at(&tables, part)) {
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
            for (window, calculated) in output.windows.iter().zip(&window_values) {
                values.insert(window.name.clone(), calculated[index].clone());
            }
            values.insert("_status".into(), row.status.into());
            values.insert("_reason".into(), row.reason.clone());
            let reference = SourceReference {
                source: origins[table].clone(),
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
                made.record(&record)?;
            }
            let row = OutputRow {
                values,
                status: row.status,
                causes: row.causes.clone(),
            };
            maker.row(&mut made, row, |_| Ok(reference))?;
        }
        Ok((made, standings))
    };
    let mut standings = Standings::new();
    in_parts(count, cancel, make, |(made, found)| {
        for (standing, count) in found {
            *standings.entry(standing).or_default() += count;
        }
        made.write(&output.id, results, finished)
    })?;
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
