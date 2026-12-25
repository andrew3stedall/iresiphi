//! What a group of lines comes to, worked out by itself. Groups are made by column; when one
//! of them fails, this finds which, and what its error says.
use super::{
    by_column::ColumnLines,
    check,
    expressions::reduce,
    measure_subject,
    reasons::{Causes, group_reason},
    status::{RowStatus, Standing},
    tag_expr, tag_filter, tag_measure,
};
use crate::{model::*, scalar::DistinctKey};
use std::{
    collections::{BTreeMap, HashSet},
    sync::atomic::AtomicBool,
};

/// The reference of the record at a position.
pub(super) type ReferenceAt<'a> = &'a (dyn Fn(usize) -> SourceReference + Sync);

/// The columns `output` groups by, in the order its key text has them.
pub(super) fn key_names(output: &Output) -> Vec<&str> {
    let mut names: Vec<&str> = output.group_by.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// What grouping the lines of one output needs, beside the lines.
#[derive(Clone, Copy)]
pub(super) struct Grouper<'g, 'a> {
    pub(super) recipe: &'a Recipe,
    pub(super) output: &'a Output,
    /// Gives an error the records of the lines it is about.
    pub(super) reference: ReferenceAt<'g>,
    pub(super) policy: &'g Policy,
    pub(super) cancel: &'g AtomicBool,
}

impl<'a> Grouper<'_, 'a> {
    /// Whether the lines are themselves groups of another output.
    pub(super) fn of_groups(&self) -> bool {
        let read = self.recipe.output(&self.output.anchor);
        read.is_some_and(|read| !read.aggregates.is_empty())
    }

    /// Reduce the group that has `lines`, and give the error of doing so.
    pub(super) fn check_group(&self, held: &ColumnLines, lines: &[u32]) -> Result<()> {
        let Self {
            recipe,
            output,
            cancel,
            ..
        } = *self;
        check(cancel)?;
        let first = lines[0] as usize;
        let names = key_names(output).into_iter().map(str::to_owned);
        let mut result: BTreeMap<String, Value> = names.zip(held.key(first)).collect();
        let mut skipped = vec![];
        for (i, aggregate) in output.aggregates.iter().enumerate() {
            let values = lines.iter().map(|&line| held.input(line as usize, i));
            let values: Vec<Value> = values.flatten().collect();
            if aggregate.function.reads_value() {
                let nulls = values.iter().filter(|v| **v == Value::Null).count();
                if nulls > 0 {
                    skipped.push((aggregate.name.as_str(), nulls));
                }
            }
            if aggregate.context {
                self.check_context(aggregate, (held, lines, i), &values)?;
            }
            let order_statistic = aggregate.order_statistic.as_deref();
            let reduced = reduce(values.iter(), aggregate.function, order_statistic);
            let reduced = reduced.map_err(|e| tag_measure(e, output, aggregate))?;
            result.insert(aggregate.name.clone(), reduced);
        }
        let notes: Vec<_> = lines.iter().map(|&line| held.note(line as usize)).collect();
        // A measure that skipped null inputs is never labelled complete.
        let complete = match skipped.is_empty() {
            true => Standing::Matched,
            false => Standing::Incomplete,
        };
        let standings = notes.iter().map(|note| Standing::from(note.status));
        let status = RowStatus::from(standings.fold(complete, Ord::max));
        result.insert("_status".into(), status.into());
        let read: Vec<&Causes> = notes.iter().map(|note| &note.causes).collect();
        let (reason, _) = group_reason(&output.id, &read, self.of_groups(), &skipped);
        result.insert("_reason".into(), reason);
        // Computed columns and the final predicate read the group row itself.
        let finished = |expr: &Expr, row: &BTreeMap<String, Value>| {
            crate::eval::eval_validated(
                expr,
                recipe,
                &mut |source: &str, name: &str, _: &[String]| {
                    if source != output.id {
                        return Err(Error::new(
                            "GRAIN_VIOLATION",
                            Phase::Execution,
                            format!("{source} has no single value after grouping"),
                        ));
                    }
                    Ok(row.get(name).cloned().unwrap_or(Value::Null))
                },
            )
        };
        for column in &output.computed {
            let value = finished(&column.expr, &result).map_err(|e| {
                tag_expr(
                    e,
                    format!("output:{}/computed:{}", output.id, column.name),
                    &column.name,
                )
            })?;
            result.insert(column.name.clone(), value);
        }
        if let Some(predicate) = &output.filter {
            finished(predicate, &result).map_err(|e| tag_filter(e, output))?;
        }
        Ok(())
    }

    /// A named context reduction is valid only when every non-null value of the
    /// broadcast context in the group is equal.
    fn check_context(
        &self,
        aggregate: &GroupAggregate,
        (held, lines, index): (&ColumnLines, &[u32], usize),
        values: &[Value],
    ) -> Result<()> {
        let output = self.output;
        // `count_distinct` counts by the same key, so the two agree on what is different.
        let mut distinct: HashSet<DistinctKey, ahash::RandomState> = HashSet::default();
        let mut samples: Vec<&Value> = vec![];
        for (position, value) in values.iter().enumerate() {
            if position % 1024 == 0 {
                check(self.cancel)?;
            }
            if *value == Value::Null {
                continue;
            }
            if distinct.insert(crate::scalar::distinct_key(value)?)
                && samples.len() < Error::SAMPLE_CAP
            {
                samples.push(value);
            }
        }
        if distinct.len() <= 1 {
            return Ok(());
        }
        let given = |line: &&u32| held.input(**line as usize, index).is_some();
        let affected = lines.iter().filter(given).count();
        let references = lines.iter().filter(given);
        let references = references.map(|&line| (self.reference)(held.record(line as usize)));
        Err(Error::new(
            "CONTEXT_NOT_CONSTANT",
            Phase::Aggregate,
            format!(
                "context reduction {} of output {} found {} different values in one group of {} lines; broadcast context is not additive and has no single value here",
                aggregate.name,
                output.id,
                distinct.len(),
                affected
            ),
        )
        .with_subject(measure_subject(output, aggregate))
        .with_check("aggregate.context")
        .with_affected(affected, references)
        .with_values(
            self.policy.diagnostic_values,
            samples
                .iter()
                .map(|v| crate::adapters::plain_value(v))
                .collect(),
        ))
    }
}
