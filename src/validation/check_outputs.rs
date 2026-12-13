//! Checks of features and outputs: their types, the paths they read along, and the
//! grain of what they add up.
use super::{
    check_populations::{check_allocation_types, check_population_output},
    declarations::{relationship, source},
    error,
    expressions::{boolean, children, expression_type},
    output_scope::{
        Purpose, STATUS_COLUMNS, aggregate_type, computed_type, group_scope, line_scope,
        rewrite_output_refs,
    },
    ownership::{Ownership, check_not_repeated, ownership},
};
use crate::model::*;
use std::collections::BTreeSet;

/// Every field `e` reads is the anchor's own, or is reached by a path that starts at
/// the anchor.
pub(super) fn check_output_paths(e: &Expr, r: &Recipe, anchor: &str) -> Result<()> {
    paths_from(e, r, anchor, &mut BTreeSet::new())
}

/// `seen` holds the features already looked into.
fn paths_from(e: &Expr, r: &Recipe, anchor: &str, seen: &mut BTreeSet<String>) -> Result<()> {
    match e {
        Expr::Field { source, path, .. } => {
            if source != anchor && path.is_empty() {
                return Err(error("INVALID_PATH", "nonlocal field requires named path"));
            }
            if let Some(first) = path.first() {
                if relationship(r, first)?.from != anchor {
                    return Err(error("INVALID_PATH", "path must start at output anchor"));
                }
            }
        }
        Expr::Feature { id } => {
            if seen.insert(id.clone()) {
                if let Some(f) = r.feature(id) {
                    paths_from(&f.expr, r, anchor, seen)?;
                }
            }
        }
        Expr::Aggregate {
            relationship: id, ..
        } => {
            if relationship(r, id)?.from != anchor {
                return Err(error("INVALID_PATH", "aggregate must begin at anchor"));
            }
        }
        _ => {
            for child in children(e) {
                paths_from(child, r, anchor, seen)?;
            }
        }
    }
    Ok(())
}

pub(super) fn check_expressions(r: &Recipe) -> Result<()> {
    for f in &r.features {
        expression_type(&f.expr, r)?;
    }
    for out in &r.outputs {
        for c in &out.columns {
            expression_type(&c.expr, r)?;
        }
        check_allocation_types(r, out)?;
        if let Some(p) = &out.eligibility {
            boolean(expression_type(p, r)?)?;
        }
        for aggregate in &out.aggregates {
            check_measure_type(r, out, aggregate)?;
        }
        if !out.computed.is_empty() && out.aggregates.is_empty() {
            return Err(error(
                "INVALID_GROUPING",
                format!(
                    "output {} computes columns from measures, but declares none; declare at least one aggregate",
                    out.id
                ),
            ));
        }
        for c in &out.computed {
            computed_type(c, r, out)?;
        }
        // The final predicate runs after grouping on grouped outputs, otherwise on
        // each line; either way it may read the output's own columns.
        if let Some(p) = &out.filter {
            let scoped = if out.aggregates.is_empty() {
                line_scope(p, out, Purpose::Typing)?
            } else {
                group_scope(p, r, out, Purpose::Typing)?
            };
            boolean(expression_type(&scoped, r)?)?;
        }
    }
    Ok(())
}

/// A measure reduces a type that its function accepts.
fn check_measure_type(r: &Recipe, out: &Output, aggregate: &GroupAggregate) -> Result<()> {
    let extremum = matches!(
        aggregate.function,
        AggregateFunction::Min | AggregateFunction::Max
    );
    if aggregate.context && !extremum {
        return Err(error(
            "UNSUPPORTED_OPERATION",
            format!(
                "context reduction {} must be min or max; a broadcast value is never added up",
                aggregate.name
            ),
        ));
    }
    aggregate_type(aggregate, r, out)?;
    if let Some(p) = &aggregate.filter {
        let scoped = line_scope(p, out, Purpose::Typing)?;
        boolean(expression_type(&scoped, r)?)?;
    }
    Ok(())
}

pub(super) fn check_outputs(r: &Recipe) -> Result<()> {
    for out in &r.outputs {
        source(r, &out.anchor)?;
        check_population_output(r, out)?;
        if r.output(&out.anchor).is_some() {
            check_summary_of_output(out)?;
        }
        for c in &out.columns {
            check_output_paths(&c.expr, r, &out.anchor)?;
        }
        if let Some(p) = &out.eligibility {
            check_output_paths(p, r, &out.anchor)?;
        }
        if let (Some(p), true) = (&out.filter, out.aggregates.is_empty()) {
            check_output_paths(&line_scope(p, out, Purpose::Typing)?, r, &out.anchor)?;
        }
        check_grouping(r, out)?;
        for aggregate in &out.aggregates {
            check_measure(r, out, aggregate)?;
        }
    }
    Ok(())
}

/// What a row of the output stands for: a detail record, a line or a group.
fn check_grouping(r: &Recipe, out: &Output) -> Result<()> {
    let names_parent =
        |rel: &Relationship| rel.to == out.anchor && rel.cardinality == Cardinality::OneToMany;
    if out.detail && !r.relationships.iter().any(names_parent) {
        return Err(error(
            "INVALID_DETAIL",
            format!(
                "detail output {} needs a one_to_many relationship to its anchor {} that names the parent",
                out.id, out.anchor
            ),
        ));
    }
    for g in &out.group_by {
        if !out.columns.iter().any(|c| c.name == *g) {
            return Err(error("MISSING_REFERENCE", format!("group column {g}")));
        }
    }
    if out.detail && !out.aggregates.is_empty() {
        return Err(error(
            "INVALID_GROUPING",
            format!(
                "detail output {} keeps one row per detail record; aggregate it in a separate output anchored at {}",
                out.id, out.anchor
            ),
        ));
    }
    if !out.group_by.is_empty() && out.aggregates.is_empty() {
        return Err(error(
            "INVALID_GROUPING",
            format!(
                "output {} declares group_by without measures; declare at least one aggregate",
                out.id
            ),
        ));
    }
    Ok(())
}

/// What a measure reads is the anchor's to reduce. A value repeated from a coarser
/// record would be counted once for each line.
fn check_measure(r: &Recipe, out: &Output, aggregate: &GroupAggregate) -> Result<()> {
    // A measure's value is part of its line's status, so it cannot read it.
    rewrite_output_refs(&aggregate.expr, &out.id, &mut |name| {
        if STATUS_COLUMNS.contains(&name) {
            Err(error(
                "MISSING_REFERENCE",
                format!(
                    "measure {} cannot read {name}; line status is available to aggregate input predicates and final predicates",
                    aggregate.name
                ),
            ))
        } else {
            Ok(Expr::Literal { value: Value::Null })
        }
    })?;
    let expr = line_scope(&aggregate.expr, out, Purpose::Typing)?;
    check_output_paths(&expr, r, &out.anchor)?;
    if let Some(p) = &aggregate.filter {
        check_output_paths(&line_scope(p, out, Purpose::Typing)?, r, &out.anchor)?;
    }
    if aggregate.function == AggregateFunction::Sum {
        check_not_repeated(
            &format!("measure {}", aggregate.name),
            &expr,
            r,
            &out.anchor,
        )?;
    }
    if ownership(&expr, r, &out.anchor) != Ownership::Broadcast {
        return Ok(());
    }
    match aggregate.function {
        AggregateFunction::Sum => Err(error(
            "GRAIN_VIOLATION",
            format!(
                "measure {} sums a value broadcast along a to-one path; it is context, not additive at {} grain; aggregate it from its original source",
                aggregate.name, out.anchor
            ),
        )),
        AggregateFunction::Min | AggregateFunction::Max if !aggregate.context => Err(error(
            "GRAIN_VIOLATION",
            format!(
                "measure {} reduces a broadcast value; declare it a context reduction (\"context\": true) so equality is validated, or aggregate it from its original source",
                aggregate.name
            ),
        )),
        _ => Ok(()),
    }
}

/// An output of another output's rows groups them. Everything else about a row was
/// decided by the output that made it.
fn check_summary_of_output(out: &Output) -> Result<()> {
    if out.aggregates.is_empty() {
        return Err(error(
            "INVALID_GROUPING",
            format!(
                "output {} reads the rows of output {}, so it must summarise them; declare aggregates",
                out.id, out.anchor
            ),
        ));
    }
    if out.eligibility.is_some() {
        return Err(error(
            "INVALID_GROUPING",
            format!(
                "output {} reads the rows of output {}, which are already selected; filter {} or give an aggregate a filter",
                out.id, out.anchor, out.anchor
            ),
        ));
    }
    Ok(())
}
