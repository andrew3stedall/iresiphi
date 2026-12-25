//! Outputs that read the finished rows of others: to group them, or to stack them and
//! add windows. Workers read the rows and make those of the output; what they made is
//! taken back in order.
use super::{
    by_column::{JoinedColumns, Note, Origin, OwnRows, RankedColumns, RowPlan, calculate_windows},
    finished_rows::{Finished, FinishedRows, KeptRow, ROWS_PER_JOB, cut, in_parts, rows_at},
    grouped_lines::{GroupedLines, GroupedParts, key_names},
    groups::Grouper,
    made_rows::{MadeRows, OutputRow, RowMaker},
    status::{RowStatus, Standing},
    tag_expr, tag_measure, tag_measure_filter,
};
use crate::{
    columns, evidence,
    model::*,
    record::FieldMap,
    results::{Record, Results},
};
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

/// Rows that are read together by column. When that fails, they are read in the parts that
/// reading one row after another has, so that the same error comes first.
fn column_rows() -> usize {
    if columns::splits_few() {
        ROWS_PER_JOB
    } else {
        16 * ROWS_PER_JOB
    }
}

/// How many of the rows an output read had each standing.
#[derive(Default)]
struct Standings(BTreeMap<Standing, usize>);

impl Standings {
    fn add(&mut self, standing: Standing, rows: usize) {
        *self.0.entry(standing).or_default() += rows;
    }

    fn merge(&mut self, other: Self) {
        other
            .0
            .into_iter()
            .for_each(|(standing, rows)| self.add(standing, rows));
    }

    fn of(&self, standing: Standing) -> usize {
        self.0.get(&standing).copied().unwrap_or(0)
    }

    /// Those of `rows` rows, of which `notes` has the ones that say something.
    fn noted<'n>(rows: usize, notes: impl Iterator<Item = &'n Arc<Note>>) -> Self {
        let mut standings = Self::default();
        let mut others = 0;
        for note in notes {
            standings.add(note.status.into(), 1);
            others += 1;
        }
        standings.add(Standing::Matched, rows - others);
        standings
    }
}

/// `rows` by column, when that is likely to be faster. Rows that did not match are also read
/// one by one, for their evidence.
fn by_column<'r>(rows: &'r FinishedRows<'_>, policy: &Policy) -> Option<&'r JoinedColumns> {
    if policy.evidence.includes_resolved() {
        return None;
    }
    rows.by_column()
        .filter(|table| table.notes.len() <= table.rows / 2)
}

/// Summarise the rows of the output that `output` reads: its counts for the
/// manifest, and the evidence records it made.
pub(super) fn summarise<'a>(
    recipe: &'a Recipe,
    output: &'a Output,
    ranked: &RankedColumns,
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(serde_json::Value, usize)> {
    if !output.stack.is_empty() || !output.windows.is_empty() {
        let parts: Vec<&'a str> = output.read_outputs(recipe).collect();
        return stacked(
            recipe, output, &parts, ranked, finished, results, policy, cancel,
        );
    }
    let evidence_before = results.count(Record::Primary);
    let rows = finished.rows(&output.anchor);
    let maker = RowMaker::new(output, results, finished);
    let reader = LineReader {
        recipe,
        output,
        names: key_names(output),
        rows: &rows,
        maker: &maker,
        none: GroupedLines::new(output),
        full_evidence: policy.evidence.includes_resolved(),
    };
    let table = by_column(&rows, policy);
    let plan = RowPlan::new(recipe, output);
    let read = |part: Range<usize>| {
        let of_table = table.and_then(|table| {
            let lines = plan.lines(table, part.clone())?;
            let notes = table.notes.between(part.start, part.end);
            let mut evidence = maker.start();
            for (index, note) in notes.clone() {
                if note.status != RowStatus::Matched {
                    reader.line(index, &mut evidence).ok()?;
                }
            }
            let standings = Standings::noted(part.len(), notes.map(|(_, note)| note));
            let mut read = GroupedParts::default();
            read.push_columns(lines);
            Some(Read {
                lines: read,
                standings,
                evidence,
            })
        });
        Ok(match of_table {
            Some(read) => vec![Ok(read)],
            None => {
                let parts = cut(part, ROWS_PER_JOB);
                parts.map(|part| reader.lines(part)).collect()
            }
        })
    };
    let mut lines = GroupedParts::default();
    let mut standings = Standings::default();
    let size = if table.is_some() {
        column_rows()
    } else {
        ROWS_PER_JOB
    };
    in_parts(
        0..rows.len(),
        size,
        cancel,
        read,
        |parts: Vec<Result<Read>>| {
            parts.into_iter().try_for_each(|read| {
                let read = read?;
                lines.append(read.lines);
                standings.merge(read.standings);
                read.evidence.write(&output.id, results, finished)
            })
        },
    )?;
    let grouper = Grouper {
        recipe,
        output,
        reference: &|index| rows.at(index).reference(),
        policy,
        cancel,
        ranked,
    };
    let grouping = grouper.write(lines, &reader.none, results, finished)?;
    let count = serde_json::json!({
        "source_rows": rows.len(),
        "eligible_rows": rows.len(),
        "output_rows": grouping.rows,
        "group_rows": grouping.groups,
        "resolved_rows": standings.of(Standing::Matched),
        "unresolved_rows": standings.of(Standing::Unresolved),
        "incomplete_rows": standings.of(Standing::Incomplete),
        "aggregate_null_inputs": grouping.null_inputs,
    });
    finished.read_by_one(&output.anchor);
    Ok((count, results.count(Record::Primary) - evidence_before))
}

/// The rows of a grouped output's lines, as one worker read them.
struct Read {
    lines: GroupedParts,
    standings: Standings,
    /// The evidence of the lines.
    evidence: MadeRows,
}

/// Reads the lines of a grouped output one after another.
struct LineReader<'r, 'a> {
    recipe: &'a Recipe,
    output: &'a Output,
    /// The columns of the groups' keys.
    names: Vec<&'a str>,
    rows: &'r FinishedRows<'a>,
    maker: &'r RowMaker<'a>,
    /// None of the lines.
    none: GroupedLines,
    full_evidence: bool,
}

/// What one row gives to its group.
struct Line {
    key: Vec<Value>,
    inputs: Vec<Option<Value>>,
}

impl LineReader<'_, '_> {
    fn lines(&self, part: Range<usize>) -> Result<Read> {
        let mut lines = self.none.part();
        let mut standings = Standings::default();
        let mut evidence = self.maker.start();
        for index in part {
            let row = self.rows.at(index);
            let standing = Standing::from(row.status);
            standings.add(standing, 1);
            let Line { key, inputs } = self.line(index, &mut evidence)?;
            let key: Vec<&Value> = key.iter().collect();
            lines.push(index, &key, standing, row.causes.clone(), inputs)?;
        }
        let mut read = GroupedParts::default();
        read.push(lines);
        Ok(Read {
            lines: read,
            standings,
            evidence,
        })
    }

    /// Read the row at `index`, and add its evidence to `evidence` when the policy asks for
    /// it.
    fn line(&self, index: usize, evidence: &mut MadeRows) -> Result<Line> {
        let Self {
            recipe,
            output,
            names,
            ..
        } = self;
        let row = self.rows.at(index);
        let read = row.values();
        let (mut values, inputs) = given(recipe, output, &read, row)?;
        if self.full_evidence || row.status != RowStatus::Matched {
            let key = names.iter().map(|&name| (name, &values[name]));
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
                    key.map(|(name, value)| (name.to_owned(), crate::adapters::plain_value(value)))
                        .collect(),
                ),
                member: None,
                original: &original(&read),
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
        let key = names.iter().map(|name| values.remove(name));
        let key = key.map(|value| value.unwrap_or(Value::Null)).collect();
        Ok(Line { key, inputs })
    }
}

/// The values of a row as its evidence shows them.
fn original(read: &FieldMap<Value>) -> FieldMap<serde_json::Value> {
    read.iter()
        .map(|(name, value)| (name.clone(), crate::adapters::plain_value(value)))
        .collect()
}

/// An output that keeps every row of the outputs it stacks, in their order: the
/// anchor's rows, then each stacked output's. A row keeps its status, its reason and
/// the record it was made from, so its evidence names the original source record.
fn stacked<'a>(
    recipe: &'a Recipe,
    output: &'a Output,
    parts: &[&'a str],
    ranked: &RankedColumns,
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(serde_json::Value, usize)> {
    let evidence_before = results.count(Record::Primary);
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
    let budget = finished.budget();
    let columns: Option<Vec<_>> = tables
        .iter()
        .map(|rows| by_column(rows, policy))
        .collect::<Option<_>>();
    let windows = match &columns {
        Some(columns) => calculate_windows(output, columns, budget, ranked, cancel)?,
        None => None,
    };
    let columns = columns.zip(windows);
    let window_values = match columns {
        Some(_) => None,
        None => Some(super::windows::calculate(output, &tables, budget, cancel)?),
    };
    let maker = RowMaker::new(output, results, finished);
    let maker = StackMaker {
        recipe,
        output,
        origins,
        tables: &tables,
        windows: window_values,
        maker: &maker,
        full_evidence: policy.evidence.includes_resolved(),
    };
    let mut standings = Standings::default();
    if let Some((columns, windows)) = &columns {
        let plan = RowPlan::new(recipe, output);
        let written = results.columns(&output.id);
        let kept = finished.names(&output.id);
        let mut before = 0;
        for (nth, table) in columns.iter().enumerate() {
            // The rows of the table among those of all.
            let first = before;
            before += table.rows;
            let make = |all: Range<usize>| {
                let windows = windows.iter().map(|values| values.after(all.start));
                let part = all.start - first..all.end - first;
                let origin = Origin::Rows {
                    source: Arc::clone(&maker.origins[nth]),
                    rows: Arc::clone(&tables[nth]),
                    first: part.start,
                };
                let forms = (written.as_deref(), kept.as_ref());
                let rows = plan.rows(table, part.clone(), windows.collect(), forms, origin);
                let of_table = rows.and_then(|rows| {
                    let notes = table.notes.between(part.start, part.end);
                    let mut evidence = maker.maker.start();
                    for (index, note) in notes.clone() {
                        if note.status != RowStatus::Matched {
                            let row = tables[nth].at(index);
                            maker.record(nth, &row, &row.values(), &mut evidence).ok()?;
                        }
                    }
                    let standings = Standings::noted(part.len(), notes.map(|(_, note)| note));
                    Some((rows, evidence, standings))
                });
                Ok((all, of_table))
            };
            in_parts(
                first..before,
                column_rows(),
                cancel,
                make,
                |(part, made)| {
                    if let Some((OwnRows { rows, kept }, evidence, found)) = made
                        && kept
                            .as_ref()
                            .is_none_or(|kept| kept.bytes() <= finished.budget())
                        && rows.fit(results, evidence.items())
                    {
                        standings.merge(found);
                        rows.write(&output.id, results)?;
                        evidence.write(&output.id, results, finished)?;
                        if let Some(kept) = kept {
                            finished.keep_columns(&output.id, kept);
                        }
                        return Ok(());
                    }
                    let window = |window: &crate::columns::Vector, at| window.cell(at).to_value();
                    cut(part, ROWS_PER_JOB).try_for_each(|part| {
                        let (made, found) =
                            maker.rows(part, |nth, index| window(&windows[nth], index))?;
                        standings.merge(found);
                        made.write(&output.id, results, finished)
                    })
                },
            )?;
        }
    } else {
        let windows = maker.windows.as_deref().unwrap_or(&[]);
        let make = |part| maker.rows(part, |nth: usize, index: usize| windows[nth][index].clone());
        in_parts(0..count, ROWS_PER_JOB, cancel, make, |(made, found)| {
            standings.merge(found);
            made.write(&output.id, results, finished)
        })?;
    }
    let mut count = serde_json::json!({
        "source_rows": count,
        "eligible_rows": count,
        "output_rows": count,
        "resolved_rows": standings.of(Standing::Matched),
        "unresolved_rows": standings.of(Standing::Unresolved),
        "incomplete_rows": standings.of(Standing::Incomplete),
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

/// Makes the rows of an output that stacks others one after another.
struct StackMaker<'r, 'a> {
    recipe: &'a Recipe,
    output: &'a Output,
    /// Where the rows of each table came from.
    origins: Vec<Arc<str>>,
    tables: &'r [Arc<FinishedRows<'a>>],
    /// The value of each window for each row, when they were not calculated by column.
    windows: Option<Vec<Vec<Value>>>,
    maker: &'r RowMaker<'a>,
    full_evidence: bool,
}

impl StackMaker<'_, '_> {
    /// The rows at `part` among those of every table. `window` gives the value of a window,
    /// by its position, for one of them.
    fn rows(
        &self,
        part: Range<usize>,
        window: impl Fn(usize, usize) -> Value,
    ) -> Result<(MadeRows, Standings)> {
        let Self { recipe, output, .. } = self;
        let mut standings = Standings::default();
        let mut made = self.maker.start();
        for (index, (table, row)) in part.clone().zip(rows_at(self.tables, part)) {
            standings.add(row.status.into(), 1);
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
            for (nth, declared) in output.windows.iter().enumerate() {
                values.insert(declared.name.clone(), window(nth, index));
            }
            values.insert("_status".into(), row.status.into());
            values.insert("_reason".into(), row.reason.clone());
            if self.full_evidence || row.status != RowStatus::Matched {
                self.record(table, &row, &read, &mut made)?;
            }
            let reference = self.reference(table, &row);
            let row = OutputRow {
                values,
                status: row.status,
                causes: row.causes.clone(),
            };
            self.maker.row(&mut made, row, |_| Ok(reference))?;
        }
        Ok((made, standings))
    }

    fn reference(&self, table: usize, row: &KeptRow<'_>) -> SourceReference {
        SourceReference {
            source: self.origins[table].clone(),
            ..row.reference()
        }
    }

    /// Add the evidence of a row of `table`, whose values are `read`.
    fn record(
        &self,
        table: usize,
        row: &KeptRow<'_>,
        read: &FieldMap<Value>,
        made: &mut MadeRows,
    ) -> Result<()> {
        let reference = self.reference(table, row);
        let record = evidence::Primary {
            aggregate_inputs: None,
            allocations: None,
            duplicates: vec![],
            excluded: None,
            group: None,
            member: None,
            original: &original(read),
            output: &self.output.id,
            parent: None,
            reason: row.reason.clone(),
            relationships: smallvec::SmallVec::new(),
            source: (&reference).into(),
            status: row.status,
            tiers: BTreeMap::new(),
        };
        made.record(&record)
    }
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
