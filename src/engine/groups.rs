//! Reduce the lines of a grouped output to one row per group. Workers reduce the groups;
//! their rows and errors are taken back in key order.
use super::{
    check,
    expressions::reduce,
    grouped_lines::{Arranged, GroupedLines, key_names},
    measure_subject,
    reasons::{Causes, group_reason},
    status::{RowStatus, Standing},
    tag_expr, tag_filter, tag_measure,
};
use crate::{model::*, parallel, scalar::DistinctKey};
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
    sync::atomic::AtomicBool,
};

/// Lines one worker reduces at a time, in whole groups.
const LINES_PER_JOB: usize = 2048;

/// The reference of the record at a position.
pub(super) type ReferenceAt<'a> = &'a (dyn Fn(usize) -> SourceReference + Sync);

/// One group, as the row it became.
pub(super) struct GroupRow {
    pub(super) values: BTreeMap<String, Value>,
    pub(super) status: RowStatus,
    /// What its `_reason` is made from, for an output that summarises this one.
    pub(super) causes: Causes,
}

/// How many groups there were, and what they left out.
pub(super) struct Grouping {
    /// Groups that the final predicate kept.
    pub(super) rows: usize,
    pub(super) groups: usize,
    pub(super) null_inputs: BTreeMap<String, usize>,
}

/// Reduce eligible lines to one row per present group. Groups are never
/// manufactured; measure input predicates have already been applied; the final
/// predicate selects group rows afterwards and changes no measure. `reference` gives
/// an error the records of the lines it is about. Each row goes to `write` in key
/// order while later groups are still reduced, so they are never all held.
pub(super) fn group(
    recipe: &Recipe,
    output: &Output,
    mut lines: GroupedLines,
    reference: ReferenceAt<'_>,
    policy: &Policy,
    cancel: &AtomicBool,
    mut write: impl FnMut(GroupRow) -> Result<()>,
) -> Result<Grouping> {
    let groups = lines.arrange();
    let threads = if lines.len() > LINES_PER_JOB && groups.len() > 1 {
        parallel::workers()
    } else {
        1
    };
    let reducer = Reducer {
        recipe,
        output,
        of_groups: recipe
            .output(&output.anchor)
            .is_some_and(|read| !read.aggregates.is_empty()),
        names: key_names(output),
        lines: &lines,
        groups: &groups,
        reference,
        policy,
        cancel,
    };
    let mut rows = 0;
    let mut null_inputs = BTreeMap::new();
    parallel::ordered(
        threads,
        |job: Range<usize>| -> Result<Vec<Reduced>> {
            job.map(|nth| reducer.reduce(nth)).collect()
        },
        |submit| {
            let mut start = 0;
            while start < groups.len() {
                let mut lines = 0;
                let filled = (start..groups.len()).find(|&nth| {
                    lines += groups.at(nth).1.len();
                    lines >= LINES_PER_JOB
                });
                let end = filled.map_or(groups.len(), |last| last + 1);
                submit(start..end)?;
                start = end;
            }
            Ok(())
        },
        |reduced| {
            for Reduced { row, skipped } in reduced? {
                if let Some(row) = row {
                    write(row)?;
                    rows += 1;
                }
                for (measure, nulls) in skipped {
                    *null_inputs.entry(measure.to_owned()).or_default() += nulls;
                }
            }
            Ok(())
        },
    )?;
    Ok(Grouping {
        rows,
        groups: groups.len(),
        null_inputs,
    })
}

/// What one group came to.
struct Reduced<'a> {
    /// `None` when the final predicate leaves the group out.
    row: Option<GroupRow>,
    /// The measures that skipped null inputs, with how many.
    skipped: Vec<(&'a str, usize)>,
}

/// What reducing any group of one output needs.
struct Reducer<'a> {
    recipe: &'a Recipe,
    output: &'a Output,
    /// Whether the lines are themselves groups of another output.
    of_groups: bool,
    /// The columns of the groups' keys.
    names: Vec<&'a str>,
    lines: &'a GroupedLines,
    groups: &'a Arranged,
    reference: ReferenceAt<'a>,
    policy: &'a Policy,
    cancel: &'a AtomicBool,
}

impl<'a> Reducer<'a> {
    /// Reduce the group that comes `nth` in key order.
    fn reduce(&self, nth: usize) -> Result<Reduced<'a>> {
        let Self {
            recipe,
            output,
            of_groups,
            lines: held,
            groups,
            cancel,
            ..
        } = *self;
        check(cancel)?;
        let (group, lines) = groups.at(nth);
        let names = self.names.iter().map(|&name| name.to_owned());
        let mut result: BTreeMap<String, Value> =
            names.zip(held.key(group).iter().cloned()).collect();
        let mut skipped = vec![];
        for (i, aggregate) in output.aggregates.iter().enumerate() {
            let values: Vec<&Value> = lines
                .iter()
                .filter_map(|&line| held.input(line, i))
                .collect();
            if aggregate.function.reads_value() {
                let nulls = values.iter().filter(|v| ***v == Value::Null).count();
                if nulls > 0 {
                    skipped.push((aggregate.name.as_str(), nulls));
                }
            }
            if aggregate.context {
                self.check_context(aggregate, lines, i, &values)?;
            }
            result.insert(
                aggregate.name.clone(),
                reduce(
                    values.iter().copied(),
                    aggregate.function,
                    aggregate.order_statistic.as_deref(),
                )
                .map_err(|e| tag_measure(e, output, aggregate))?,
            );
        }
        // A measure that skipped null inputs is never labelled complete.
        let complete = if skipped.is_empty() {
            Standing::Matched
        } else {
            Standing::Incomplete
        };
        let standings = lines.iter().map(|&line| held.standing(line));
        let standing = standings.fold(complete, Ord::max);
        let status = RowStatus::from(standing);
        result.insert("_status".into(), status.into());
        let read: Vec<&Causes> = lines.iter().map(|&line| held.causes(line)).collect();
        let (reason, causes) = group_reason(&output.id, &read, of_groups, &skipped);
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
            let selected = finished(predicate, &result).map_err(|e| tag_filter(e, output))?;
            if selected != (Value::Boolean { value: true }) {
                return Ok(Reduced { row: None, skipped });
            }
        }
        for measure in output.aggregates.iter().filter(|a| a.hidden) {
            result.remove(&measure.name);
        }
        Ok(Reduced {
            row: Some(GroupRow {
                values: result,
                status,
                causes,
            }),
            skipped,
        })
    }
    /// A named context reduction is valid only when every non-null value of the
    /// broadcast context in the group is equal.
    fn check_context(
        &self,
        aggregate: &GroupAggregate,
        lines: &[u32],
        index: usize,
        values: &[&Value],
    ) -> Result<()> {
        let (output, held) = (self.output, self.lines);
        // `count_distinct` counts by the same key, so the two agree on what is different.
        let mut distinct: HashSet<DistinctKey, ahash::RandomState> = HashSet::default();
        let mut samples: Vec<&Value> = vec![];
        for (position, &value) in values.iter().enumerate() {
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
        let given = |line: &&u32| held.input(**line, index).is_some();
        let affected = lines.iter().filter(given).count();
        let references = lines.iter().filter(given);
        let references = references.map(|&line| (self.reference)(held.record(line)));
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
