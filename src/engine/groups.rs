//! Reduce the lines of a grouped output to one row per group.
use super::{
    expressions::reduce,
    reasons::{Causes, group_reason},
    tag_expr,
};
use crate::model::*;
use std::collections::BTreeMap;

pub(super) fn group_key<'a>(values: impl IntoIterator<Item = &'a Value>) -> Result<String> {
    crate::scalar::key_with_nulls(values)
}

/// One eligible anchor line of a grouped output.
pub(super) struct Member {
    /// Canonical text of the group key values.
    pub(super) key: String,
    pub(super) keys: BTreeMap<String, Value>,
    pub(super) standing: Standing,
    /// Why the line did not resolve.
    pub(super) causes: Causes,
    /// Per measure: the line's input value, or `None` when the aggregate input
    /// predicate excluded the line from that measure.
    pub(super) inputs: Vec<Option<Value>>,
    pub(super) reference: SourceReference,
}

/// How far a group can be trusted, from its least certain line.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Standing {
    Matched,
    /// A measure skipped a null input.
    Incomplete,
    Unresolved,
}

impl Standing {
    /// The standing of a row with this `_status`.
    pub(super) fn named(status: &str) -> Self {
        match status {
            "matched" => Standing::Matched,
            "incomplete" => Standing::Incomplete,
            _ => Standing::Unresolved,
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Standing::Matched => "matched",
            Standing::Incomplete => "incomplete",
            Standing::Unresolved => "unresolved",
        }
    }
}

/// One group, as the row it became.
pub(super) struct GroupRow {
    pub(super) values: BTreeMap<String, Value>,
    /// What its `_reason` is made from, for an output that summarises this one.
    pub(super) causes: Causes,
}

pub(super) struct Grouping {
    pub(super) rows: Vec<GroupRow>,
    pub(super) groups: usize,
    pub(super) null_inputs: BTreeMap<String, usize>,
}

/// Reduce eligible lines to one row per present group. Groups are never
/// manufactured; measure input predicates have already been applied; the final
/// predicate selects group rows afterwards and changes no measure.
pub(super) fn group(
    recipe: &Recipe,
    output: &Output,
    members: &[Member],
    policy: &Policy,
) -> Result<Grouping> {
    let mut groups: BTreeMap<&str, Vec<&Member>> = BTreeMap::new();
    for member in members {
        groups.entry(member.key.as_str()).or_default().push(member);
    }
    let of_groups = recipe
        .output(&output.anchor)
        .is_some_and(|read| !read.aggregates.is_empty());
    let mut null_inputs = BTreeMap::new();
    let mut rows = vec![];
    for lines in groups.values() {
        let mut result = lines[0].keys.clone();
        let mut skipped = vec![];
        for (i, aggregate) in output.aggregates.iter().enumerate() {
            let values: Vec<Value> = lines.iter().filter_map(|m| m.inputs[i].clone()).collect();
            if ["sum", "min", "max"].contains(&aggregate.function.as_str()) {
                let nulls = values.iter().filter(|v| **v == Value::Null).count();
                if nulls > 0 {
                    skipped.push((aggregate.name.as_str(), nulls));
                    *null_inputs.entry(aggregate.name.clone()).or_default() += nulls;
                }
            }
            if aggregate.context {
                check_context(output, aggregate, lines, i, &values, policy)?;
            }
            result.insert(
                aggregate.name.clone(),
                reduce(values.iter(), &aggregate.function).map_err(|e| {
                    tag_expr(
                        e,
                        format!("output:{}/aggregate:{}", output.id, aggregate.name),
                        &aggregate.name,
                    )
                })?,
            );
        }
        // A measure that skipped null inputs is never labelled complete.
        let complete = if skipped.is_empty() {
            Standing::Matched
        } else {
            Standing::Incomplete
        };
        let status = lines.iter().map(|m| m.standing).fold(complete, Ord::max);
        result.insert(
            "_status".into(),
            Value::String {
                value: status.name().into(),
            },
        );
        let read: Vec<&Causes> = lines.iter().map(|line| &line.causes).collect();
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
                            "execution",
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
            if finished(predicate, &result)? != (Value::Boolean { value: true }) {
                continue;
            }
        }
        for measure in output.aggregates.iter().filter(|a| a.hidden) {
            result.remove(&measure.name);
        }
        rows.push(GroupRow {
            values: result,
            causes,
        });
    }
    Ok(Grouping {
        rows,
        groups: groups.len(),
        null_inputs,
    })
}

/// A named context reduction is valid only when every non-null value of the
/// broadcast context in the group is equal.
fn check_context(
    output: &Output,
    aggregate: &GroupAggregate,
    lines: &[&Member],
    index: usize,
    values: &[Value],
    policy: &Policy,
) -> Result<()> {
    let present: Vec<&Value> = values.iter().filter(|v| **v != Value::Null).collect();
    let mut distinct: Vec<&Value> = vec![];
    for value in &present {
        if !distinct.iter().any(|d| {
            crate::eval::compare(d, value).ok().flatten() == Some(std::cmp::Ordering::Equal)
        }) {
            distinct.push(value);
        }
    }
    if distinct.len() <= 1 {
        return Ok(());
    }
    let affected: Vec<&Member> = lines
        .iter()
        .copied()
        .filter(|m| m.inputs[index].is_some())
        .collect();
    Err(Error::new(
        "CONTEXT_NOT_CONSTANT",
        "aggregate",
        format!(
            "context reduction {} of output {} found {} different values in one group of {} lines; broadcast context is not additive and has no single value here",
            aggregate.name,
            output.id,
            distinct.len(),
            affected.len()
        ),
    )
    .with_subject(format!("output:{}/aggregate:{}", output.id, aggregate.name))
    .with_check("aggregate.context")
    .with_outputs(vec![output.id.clone()])
    .with_affected(affected.len(), affected.iter().map(|m| &m.reference))
    .with_values(
        policy.diagnostic_values,
        distinct
            .iter()
            .take(Error::SAMPLE_CAP)
            .map(|v| crate::adapters::plain_value(v))
            .collect(),
    ))
}
