//! Outputs that read the finished rows of others: to group them, or to stack them and
//! add windows. Workers calculate the rows of the output by column; what they made is
//! taken back in order.
use super::{
    by_column::{
        self, ColumnLines, JoinedColumns, Note, Origin, OwnRows, RankedColumns, RowPlan,
        calculate_windows,
    },
    finished_rows::{Finished, FinishedRows, KeptRow, in_parts},
    groups::{Grouper, key_names},
    status::{RowStatus, Standing},
    tag_expr, tag_measure, tag_measure_filter, unmade,
};
use crate::{
    columns::part_of,
    evidence,
    model::*,
    record::FieldMap,
    results::{Encoded, Encoder, Record, Results},
};
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

/// Rows that a worker reads at a time, and those of them that have evidence, on average.
/// Evidence takes far more memory than values do.
const PART_ROWS: usize = 16_384;
const PART_RECORDED: usize = 1024;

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

/// What reading the rows of other outputs needs.
#[derive(Clone, Copy)]
struct Reader<'r, 'a> {
    recipe: &'a Recipe,
    output: &'a Output,
    plan: &'r RowPlan<'a>,
    policy: &'r Policy,
    cancel: &'r AtomicBool,
}

/// Evidence that a worker made, ready to be written.
struct Evidence {
    items: Vec<Encoded>,
    encoder: Encoder,
}

impl Evidence {
    fn write(self, results: &mut Results<'_>) -> Result<()> {
        results.encoded(self.items.into_iter().map(Ok), &self.encoder)
    }
}

impl<'a> Reader<'_, 'a> {
    /// Rows of `table` that a worker takes at a time.
    fn size(&self, table: &JoinedColumns) -> usize {
        let recorded = match self.policy.evidence.includes_resolved() {
            true => table.rows,
            false => table.notes.len(),
        };
        let few = PART_RECORDED.saturating_mul(table.rows) / recorded.max(1);
        part_of(PART_ROWS).min(few.max(1))
    }

    /// The rows of `table` at `part` whose evidence the policy asks for.
    fn recorded(&self, table: &JoinedColumns, part: Range<usize>) -> Vec<usize> {
        if self.policy.evidence.includes_resolved() {
            return part.collect();
        }
        let notes = table.notes.between(part.start, part.end);
        let notes = notes.filter(|(_, note)| note.status != RowStatus::Matched);
        notes.map(|(index, _)| index).collect()
    }

    /// The error of the first of `rows` at `part` that has one.
    fn failure(&self, rows: &FinishedRows<'_>, mut part: Range<usize>) -> Error {
        let error = part.find_map(|index| {
            let checked = check_row(self.recipe, self.output, rows.at(index));
            checked.err()
        });
        error.unwrap_or_else(|| {
            let id = &self.output.id;
            unmade(
                self.cancel,
                format!("rows of output {id} fail together and not alone"),
            )
        })
    }

    /// The evidence of `rows`, which are of `table`. `source` is where they came from, when
    /// that is not the output they are of, and `lines` what those from `first` on give to
    /// their groups.
    fn evidence(
        &self,
        rows: &FinishedRows<'_>,
        recorded: Vec<usize>,
        as_text: bool,
        source: Option<&Arc<str>>,
        lines: Option<(&ColumnLines, usize)>,
    ) -> Result<Evidence> {
        let output = self.output;
        let names = key_names(output);
        let mut evidence = Evidence {
            items: Vec::with_capacity(recorded.len()),
            encoder: Encoder::new(as_text),
        };
        for index in recorded {
            let row = rows.at(index);
            let mut reference = row.reference();
            if let Some(source) = source {
                reference.source = Arc::clone(source);
            }
            let given = lines.map(|(lines, first)| (lines, index - first));
            let inputs = given.map(|(lines, line)| {
                let measures = output.aggregates.iter().enumerate();
                let counted = |(at, measure): (usize, &'a GroupAggregate)| {
                    (measure.name.as_str(), lines.counts(line, at))
                };
                measures.map(counted).collect()
            });
            let group = given.map(|(lines, line)| {
                let key = names.iter().zip(lines.key(line));
                let plain = |value| crate::adapters::plain_value(&value);
                key.map(|(&name, value)| (name.to_owned(), plain(value)))
                    .collect()
            });
            let record = evidence::Primary {
                // Its rows come from an output, and not from a page.
                field_locations: None,
                aggregate_inputs: inputs,
                allocations: None,
                duplicates: vec![],
                excluded: None,
                group,
                member: None,
                original: &original(&row.values()),
                output: &output.id,
                parent: None,
                reason: row.reason.clone(),
                relationships: smallvec::SmallVec::new(),
                source: (&reference).into(),
                status: row.status,
                tiers: BTreeMap::new(),
            };
            let record = evidence.encoder.record(Record::Primary, &record)?;
            evidence.items.push(record);
        }
        Ok(evidence)
    }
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
    let evidence_before = results.count(Record::Primary);
    let reader = Reader {
        recipe,
        output,
        plan: &RowPlan::new(recipe, output),
        policy,
        cancel,
    };
    let count = if !output.stack.is_empty() || !output.windows.is_empty() {
        let parts: Vec<&'a str> = output.read_outputs(recipe).collect();
        stacked(reader, &parts, ranked, finished, results)?
    } else {
        grouped(reader, ranked, finished, results)?
    };
    Ok((count, results.count(Record::Primary) - evidence_before))
}

/// An output that groups the rows of another.
fn grouped<'a>(
    reader: Reader<'_, 'a>,
    ranked: &RankedColumns,
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
) -> Result<serde_json::Value> {
    let output = reader.output;
    let rows = finished.rows(&output.anchor);
    let table = rows.joined()?;
    let as_text = results.columns(&output.id).is_some();
    let read = |part: Range<usize>| {
        let lines = reader.plan.lines(table, part.clone());
        let lines = lines.ok_or_else(|| reader.failure(&rows, part.clone()))?;
        let notes = table.notes.between(part.start, part.end);
        let standings = Standings::noted(part.len(), notes.map(|(_, note)| note));
        let recorded = reader.recorded(table, part.clone());
        let given = Some((&lines, part.start));
        let evidence = reader.evidence(&rows, recorded, as_text, None, given)?;
        Ok((lines, standings, evidence))
    };
    let mut lines = Vec::new();
    let mut standings = Standings::default();
    in_parts(
        0..rows.len(),
        reader.size(table),
        reader.cancel,
        read,
        |(read, found, evidence)| {
            lines.push(read);
            standings.merge(found);
            evidence.write(results)
        },
    )?;
    let grouper = Grouper {
        recipe: reader.recipe,
        output,
        reference: &|index| rows.at(index).reference(),
        policy: reader.policy,
        cancel: reader.cancel,
    };
    let grouping = by_column::write_groups(&grouper, &lines, ranked, (results, finished))?;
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
    Ok(count)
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
    reader: Reader<'_, 'a>,
    parts: &[&'a str],
    ranked: &RankedColumns,
    finished: &mut Finished<'a>,
    results: &mut Results<'_>,
) -> Result<serde_json::Value> {
    let output = reader.output;
    let read: Vec<_> = parts.iter().map(|part| finished.rows(part)).collect();
    let tables = read.iter().map(|rows| rows.joined());
    let tables = tables.collect::<Result<Vec<&JoinedColumns>>>()?;
    let budget = finished.budget();
    let windows = calculate_windows(output, &tables, budget, ranked, reader.cancel)?;
    let written = results.columns(&output.id);
    let kept = finished.names(&output.id);
    let mut standings = Standings::default();
    let mut before = 0;
    for ((part, rows), table) in parts.iter().zip(&read).zip(&tables) {
        // Each part has a row for each record of a source or population, which is where
        // the row came from.
        let source = reader.recipe.output(part);
        let source: Arc<str> = source.map_or(*part, |read| read.anchor.as_str()).into();
        let make = |part: Range<usize>| {
            let values = |values: &crate::columns::Vector| values.after(before + part.start);
            let origin = Origin::Rows {
                source: Arc::clone(&source),
                rows: Arc::clone(rows),
                first: part.start,
            };
            let forms = (written.as_deref(), kept.as_ref());
            let windows = windows.iter().map(values).collect();
            let made = reader
                .plan
                .rows(table, part.clone(), windows, forms, origin);
            let made = made.ok_or_else(|| reader.failure(rows, part.clone()))?;
            let recorded = reader.recorded(table, part.clone());
            let as_text = written.is_some();
            let evidence = reader.evidence(rows, recorded, as_text, Some(&source), None)?;
            let notes = table.notes.between(part.start, part.end);
            let standings = Standings::noted(part.len(), notes.map(|(_, note)| note));
            Ok((made, evidence, standings))
        };
        in_parts(
            0..table.rows,
            reader.size(table),
            reader.cancel,
            make,
            |(OwnRows { rows, kept }, evidence, found)| {
                standings.merge(found);
                rows.write(&output.id, results)?;
                evidence.write(results)?;
                match kept {
                    Some(kept) => finished.keep_columns(&output.id, kept),
                    None => Ok(()),
                }
            },
        )?;
        before += table.rows;
    }
    let mut count = serde_json::json!({
        "source_rows": before,
        "eligible_rows": before,
        "output_rows": before,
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
    Ok(count)
}

/// Calculate by itself what `row` gives to `output`, for the error of doing so: the columns
/// that the output declares, and the input of each measure.
fn check_row(recipe: &Recipe, output: &Output, row: KeptRow<'_>) -> Result<()> {
    let read = &row.values();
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
        if counted {
            evaluate(&aggregate.expr, &values).map_err(|e| tag_measure(e, output, aggregate))?;
        }
    }
    Ok(())
}
