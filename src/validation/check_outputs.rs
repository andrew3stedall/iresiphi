//! Checks of features and outputs: their types, the paths they read along, and the
//! grain of what they add up.
use super::{
    check_populations::{check_allocation_types, check_population_output},
    declarations::{part_of, relationship, source},
    error,
    expressions::{children, expression_type},
    faults::{Faults, Place, cycles},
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

pub(super) fn check_expressions(r: &Recipe, faults: &mut Faults) {
    let type_of = |e: &Expr| expression_type(e, r);
    let typed = |e: &Expr| type_of(e).map(drop);
    let used = |id| match r.feature(id) {
        Some(f) => features_used(&f.expr),
        None => Vec::new(),
    };
    for id in cycles(r.features.iter().map(|f| f.id.as_str()), &used) {
        faults.fail(&format!("feature:{id}"), error("CYCLIC_DEPENDENCY", id));
    }
    for f in &r.features {
        let subject = format!("feature:{}", f.id);
        faults.expression(&subject, &f.expr, Place::Alone, &typed);
    }
    for out in &r.outputs {
        for c in &out.columns {
            let subject = part_of(out, "column", &c.name);
            if !faults.expression(&subject, &c.expr, Place::Alone, &typed) {
                faults.breaks_column(out, &c.name);
            }
        }
        check_allocation_types(r, out, faults);
        if let Some(p) = &out.eligibility {
            let subject = format!("output:{}/eligibility", out.id);
            faults.predicate(&subject, p, Place::Alone, &type_of);
        }
        for aggregate in &out.aggregates {
            check_measure_type(r, out, aggregate, faults);
        }
        if !out.computed.is_empty() && out.aggregates.is_empty() {
            let message = format!(
                "output {} computes columns from measures, but declares none; declare at least one aggregate",
                out.id
            );
            let subject = format!("output:{}", out.id);
            faults.fail(&subject, error("INVALID_GROUPING", message));
        } else {
            for c in &out.computed {
                let subject = part_of(out, "computed", &c.name);
                let typed = |e: &Expr| computed_type(e, &c.name, r, out).map(drop);
                if !faults.expression(&subject, &c.expr, Place::Group(out), &typed) {
                    faults.breaks_group(out, &c.name);
                }
            }
        }
        // The final predicate runs after grouping on grouped outputs, otherwise on
        // each line; either way it may read the output's own columns.
        if let Some(p) = &out.filter {
            let subject = format!("output:{}/filter", out.id);
            if out.aggregates.is_empty() {
                faults.predicate(&subject, p, Place::Line(out), &|e| line_type(e, r, out));
            } else {
                faults.predicate(&subject, p, Place::Group(out), &|e| {
                    expression_type(&group_scope(e, r, out, Purpose::Typing)?, r)
                });
            }
        }
    }
}

/// The features that `e` names itself.
fn features_used(e: &Expr) -> Vec<&str> {
    match e {
        Expr::Feature { id } => vec![id],
        _ => children(e).into_iter().flat_map(features_used).collect(),
    }
}

/// The type of an expression that runs for each line of `out`.
fn line_type(e: &Expr, r: &Recipe, out: &Output) -> Result<Option<Type>> {
    expression_type(&line_scope(e, out, Purpose::Typing)?, r)
}

/// A measure reduces a type that its function accepts.
fn check_measure_type(r: &Recipe, out: &Output, aggregate: &GroupAggregate, faults: &mut Faults) {
    let subject = &part_of(out, "aggregate", &aggregate.name);
    let extremum = matches!(
        aggregate.function,
        AggregateFunction::Min | AggregateFunction::Max
    );
    if aggregate.context && !extremum && !faults.relies_on_group(out, &aggregate.name) {
        let message = format!(
            "context reduction {} must be min or max; a broadcast value is never added up",
            aggregate.name
        );
        faults.fail(subject, error("UNSUPPORTED_OPERATION", message));
    }
    if aggregate.per_line && aggregate.function != AggregateFunction::Sum {
        faults.fail(
            subject,
            error(
                "UNSUPPORTED_OPERATION",
                "per_line applies only to sum measures",
            ),
        );
    }
    let type_of = |e: &Expr| line_type(e, r, out);
    let typed = |e: &Expr| type_of(e).map(drop);
    let sound = faults.expression(subject, &aggregate.expr, Place::Line(out), &typed)
        && faults.check(subject, aggregate_type(aggregate, r, out));
    if !sound {
        faults.breaks_group(out, &aggregate.name);
    }
    if let Some(p) = &aggregate.filter {
        faults.predicate(subject, p, Place::Line(out), &type_of);
    }
}

pub(super) fn check_outputs(r: &Recipe, faults: &mut Faults) {
    for out in &r.outputs {
        let subject = &format!("output:{}", out.id);
        // Where a path starts and what a line owns depend on the anchor.
        if faults.relies_on(&out.anchor) || !faults.check(subject, source(r, &out.anchor)) {
            faults.breaks(&out.id);
            continue;
        }
        check_population_output(r, out, faults);
        check_graduated(r, out, subject, faults);
        if !out.windows.is_empty() {
            check_windows(r, out, subject, faults);
        } else if r.output(&out.anchor).is_some() {
            check_summary_of_output(out, subject, faults);
        }
        if !out.stack.is_empty() {
            check_stack(r, out, subject, faults);
        }
        let reached = |e: &Expr| check_output_paths(e, r, &out.anchor);
        for c in &out.columns {
            let subject = part_of(out, "column", &c.name);
            if !faults.expression(&subject, &c.expr, Place::Alone, &reached) {
                faults.breaks_column(out, &c.name);
            }
        }
        if let Some(p) = &out.eligibility {
            let subject = format!("output:{}/eligibility", out.id);
            faults.expression(&subject, p, Place::Alone, &reached);
        }
        let reached = |e: &Expr| reached(&line_scope(e, out, Purpose::Typing)?);
        if let (Some(p), true) = (&out.filter, out.aggregates.is_empty()) {
            let subject = format!("output:{}/filter", out.id);
            faults.expression(&subject, p, Place::Line(out), &reached);
        }
        check_grouping(r, out, subject, faults);
        for aggregate in &out.aggregates {
            check_measure(r, out, aggregate, &reached, faults);
        }
    }
}

/// What a row of the output stands for: a detail record, a line or a group.
fn check_grouping(r: &Recipe, out: &Output, subject: &str, faults: &mut Faults) {
    if let Some(order) = &out.column_order {
        let visible: BTreeSet<_> = out
            .aggregates
            .iter()
            .filter(|a| !a.hidden)
            .map(|a| &a.name)
            .chain(out.computed.iter().map(|c| &c.name))
            .collect();
        if out.aggregates.is_empty()
            || order.len() != visible.len()
            || order.iter().collect::<BTreeSet<_>>() != visible
        {
            faults.fail(subject, error("INVALID_OUTPUT", "column_order must list each visible aggregate and computed column exactly once on a grouped output"));
        }
    }
    if !out.detail && out.detail_relationship.is_some() {
        faults.fail(
            subject,
            error(
                "INVALID_DETAIL",
                "detail_relationship requires detail: true",
            ),
        );
    } else if out.detail && !faults.relies_on_document() {
        let mut parents = out.detail_relationships(r);
        let problem = match (parents.next(), parents.next(), &out.detail_relationship) {
            (Some(_), None, _) => None,
            (None, _, Some(id)) => Some(format!(
                "detail_relationship {id} must name a one_to_many relationship to anchor {}",
                out.anchor
            )),
            (None, _, None) => Some(format!(
                "detail output {} needs a one_to_many relationship to its anchor {} that names the parent",
                out.id, out.anchor
            )),
            (Some(_), Some(_), _) => Some(format!(
                "several one_to_many relationships reach {}; set detail_relationship to name the parent relationship for {}",
                out.anchor, out.id
            )),
        };
        if let Some(message) = problem {
            faults.fail(subject, error("INVALID_DETAIL", message));
        }
    }
    for g in &out.group_by {
        if !out.columns.iter().any(|c| c.name == *g) {
            faults.fail(
                subject,
                error("MISSING_REFERENCE", format!("group column {g}")),
            );
        }
    }
    if out.detail && !out.aggregates.is_empty() {
        let message = format!(
            "detail output {} keeps one row per detail record; aggregate it in a separate output anchored at {}",
            out.id, out.anchor
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
    let reported = !out.computed.is_empty() || r.output(&out.anchor).is_some();
    if !out.group_by.is_empty() && out.aggregates.is_empty() && !reported {
        let message = format!(
            "output {} declares group_by without measures; declare at least one aggregate",
            out.id
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
}

/// What a measure reads is the anchor's to reduce. `reached` checks the paths of an
/// expression that runs for each line.
fn check_measure(
    r: &Recipe,
    out: &Output,
    aggregate: &GroupAggregate,
    reached: &dyn Fn(&Expr) -> Result<()>,
    faults: &mut Faults,
) {
    let subject = &part_of(out, "aggregate", &aggregate.name);
    let sound = faults.expression(subject, &aggregate.expr, Place::Line(out), &|e| {
        reads_no_status(e, out, aggregate)?;
        reached(e)
    });
    if let Some(p) = &aggregate.filter {
        faults.expression(subject, p, Place::Line(out), reached);
    }
    if sound && !faults.relies_on_group(out, &aggregate.name) {
        faults.check(subject, check_reduction(r, out, aggregate));
    }
}

/// A measure's value is part of its line's status, so it cannot read it.
fn reads_no_status(e: &Expr, out: &Output, aggregate: &GroupAggregate) -> Result<()> {
    let read = |name: &str| {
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
    };
    rewrite_output_refs(e, &out.id, &mut { read }).map(drop)
}

/// A value repeated from a coarser record would be counted once for each line.
fn check_reduction(r: &Recipe, out: &Output, aggregate: &GroupAggregate) -> Result<()> {
    let expr = line_scope(&aggregate.expr, out, Purpose::Typing)?;
    if aggregate.function == AggregateFunction::Sum {
        check_not_repeated(
            &format!("measure {}", aggregate.name),
            &expr,
            r,
            &out.anchor,
        )?;
    }
    let owner = ownership(&expr, r, &out.anchor);
    if !matches!(owner, Ownership::Broadcast | Ownership::Context) {
        return Ok(());
    }
    match aggregate.function {
        AggregateFunction::Median | AggregateFunction::Percentile => Err(error(
            "GRAIN_VIOLATION",
            format!(
                "measure {} ranks a broadcast value; aggregate it from its original source",
                aggregate.name
            ),
        )),
        AggregateFunction::Sum if !aggregate.per_line || owner == Ownership::Context => Err(error(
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

fn check_graduated(r: &Recipe, out: &Output, subject: &str, faults: &mut Faults) {
    if !out.graduated.is_empty() && (r.output(&out.anchor).is_some() || !out.aggregates.is_empty())
    {
        faults.fail(
            subject,
            error(
                "INVALID_TIERS",
                "graduated charges belong to source or population rows before grouping",
            ),
        );
    }
    for tier in &out.graduated {
        let place = &part_of(out, "graduated", &tier.name);
        faults.check(place, super::expressions::check_scale(tier.scale));
        let numeric = |source: &str, name: &str| -> Result<()> {
            let field = super::declarations::field(r, source, name)?;
            if !matches!(field.data_type, Type::Int64 | Type::Decimal) {
                return Err(error(
                    "TYPE_MISMATCH",
                    format!("{source}.{name} must be numeric"),
                ));
            }
            Ok(())
        };
        faults.check(place, numeric(&out.anchor, &tier.quantity));
        faults.check(
            place,
            check_not_repeated(
                &tier.name,
                &Expr::Field {
                    source: out.anchor.clone(),
                    field: tier.quantity.clone(),
                    path: vec![],
                },
                r,
                &out.anchor,
            ),
        );
        if let Some(rel) = faults.value(place, relationship(r, &tier.relationship)) {
            if rel.from != out.anchor || rel.cardinality != Cardinality::OneToMany {
                faults.fail(
                    place,
                    error(
                        "INVALID_TIERS",
                        "tier schedule requires a one_to_many relationship from the output anchor",
                    ),
                );
            }
            for name in [&tier.lower, &tier.upper, &tier.rate] {
                faults.check(place, numeric(&rel.to, name));
            }
        }
    }
}

pub(super) fn window_type(r: &Recipe, out: &Output, window: &WindowColumn) -> Result<Type> {
    use WindowFunction::*;
    let field_type = |name: &str| {
        super::declarations::field(r, &out.anchor, name).map(|field| field.data_type.clone())
    };
    let value = window.value.as_deref().map(field_type).transpose()?;
    match (window.function, value) {
        (RowNumber | Rank | DenseRank, None) | (RunningCount, _) => Ok(Type::Int64),
        (Lag | Lead | RunningMin | RunningMax, Some(kind)) => Ok(kind),
        (RunningSum, Some(kind @ (Type::Int64 | Type::Decimal))) => Ok(kind),
        _ => Err(error(
            "INVALID_WINDOW",
            "window function has an invalid input column",
        )),
    }
}

fn check_windows(r: &Recipe, out: &Output, subject: &str, faults: &mut Faults) {
    if r.output(&out.anchor).is_none()
        || out.eligibility.is_some()
        || out.filter.is_some()
        || out.detail
        || !out.aggregates.is_empty()
        || !out.group_by.is_empty()
        || !out.stack.is_empty()
        || !out.allocations.is_empty()
        || !out.graduated.is_empty()
        || !out.complete.is_empty()
        || !out.computed.is_empty()
    {
        faults.fail(
            subject,
            error(
                "INVALID_WINDOW",
                "a window output reads one earlier output without grouping, filtering or stacking",
            ),
        );
        return;
    }
    let mut names: BTreeSet<_> = out
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    names.extend(STATUS_COLUMNS);
    for window in &out.windows {
        let place = &part_of(out, "window", &window.name);
        if window.name.is_empty() || !names.insert(&window.name) {
            faults.fail(
                place,
                error(
                    "INVALID_WINDOW",
                    "window name must be a distinct output column",
                ),
            );
        }
        if window.order_by.is_empty() {
            faults.fail(
                place,
                error("INVALID_WINDOW", "window requires an explicit order_by"),
            );
        }
        if window.offset.is_some_and(|offset| {
            offset == 0 || !matches!(window.function, WindowFunction::Lag | WindowFunction::Lead)
        }) {
            faults.fail(
                place,
                error(
                    "INVALID_WINDOW",
                    "only lag and lead accept a positive offset",
                ),
            );
        }
        for name in window
            .partition_by
            .iter()
            .chain(window.order_by.iter().map(|order| &order.field))
        {
            faults.check(place, super::declarations::field(r, &out.anchor, name));
        }
        faults.check(place, window_type(r, out, window));
    }
}

/// An output of another output's rows groups them. Everything else about a row was
/// decided by the output that made it.
fn check_summary_of_output(out: &Output, subject: &str, faults: &mut Faults) {
    // Computed columns without measures are reported with their types. A stack
    // without measures keeps one row for each row of its parts.
    if out.aggregates.is_empty() && out.computed.is_empty() && out.stack.is_empty() {
        let message = format!(
            "output {} reads the rows of output {}, so it must summarise them; declare aggregates",
            out.id, out.anchor
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
    if out.eligibility.is_some() {
        let message = format!(
            "output {} reads the rows of output {}, which are already selected; filter {} or give an aggregate a filter",
            out.id, out.anchor, out.anchor
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
}

/// A stack appends the rows of earlier outputs to its anchor's rows, as they are. Each
/// part has one row for each record of a source or population, and the anchor's
/// columns with their types, so every row of the stack means the same thing whichever
/// source it came from, and names the record it came from.
fn check_stack(r: &Recipe, out: &Output, subject: &str, faults: &mut Faults) {
    let Some(anchor) = r.output(&out.anchor) else {
        let message = format!(
            "output {} stacks outputs onto {}, which is not an output; anchor it at the first output to stack",
            out.id, out.anchor
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
        return;
    };
    // A stack keeps the rows of its parts as they are. Anything else is done in a
    // part, or in a later output that reads the stack.
    let as_they_are = out.aggregates.is_empty()
        && out.computed.is_empty()
        && out.allocations.is_empty()
        && out.complete.is_empty()
        && out.group_by.is_empty()
        && out.eligibility.is_none()
        && out.filter.is_none()
        && !out.detail;
    if !as_they_are {
        let message = format!(
            "output {} keeps every row of its parts as it is; filter, calculate or summarise in the parts, or in a later output that reads the stack",
            out.id
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
    let names = stacked_columns(anchor);
    let passed_through = |c: &Column| {
        matches!(&c.expr, Expr::Field { source, field, path }
            if *source == anchor.id && *field == c.name && path.is_empty())
    };
    let columns: BTreeSet<&str> = out.columns.iter().map(|c| c.name.as_str()).collect();
    if columns != names
        || out.columns.len() != names.len()
        || !out.columns.iter().all(passed_through)
    {
        let message = format!(
            "output {} has each column of {} under its own name, and nothing else: {}",
            out.id,
            anchor.id,
            names.iter().copied().collect::<Vec<_>>().join(", ")
        );
        faults.fail(subject, error("INVALID_GROUPING", message));
    }
    // Every part has one row for each record of a source or a population, so each row
    // of the stack names the record it came from.
    let not_record_rows = |part: &Output| {
        let why = if !part.aggregates.is_empty() {
            "is a summary"
        } else if part.detail {
            "is a detail output"
        } else if r.output(&part.anchor).is_some() {
            "reads another output"
        } else {
            return None;
        };
        Some(error(
            "INVALID_GROUPING",
            format!(
                "output {} stacks {}, which {why}; stack outputs that have one row for each record of a source or population",
                out.id, part.id
            ),
        ))
    };
    let anchor_fault = not_record_rows(anchor);
    let anchor_rows = anchor_fault.is_none();
    if let Some(fault) = anchor_fault {
        faults.fail(subject, fault);
    }
    let position = |id: &str| r.outputs.iter().position(|o| o.id == id);
    let mut seen = BTreeSet::from([anchor.id.as_str()]);
    let type_of = |output: &str, name: &str| {
        source(r, output)
            .ok()
            .and_then(|s| s.projection.fields.get(name))
            .map(|f| f.data_type.clone())
    };
    for part in &out.stack {
        let Some(other) = r
            .output(part)
            .filter(|_| position(part) < position(&out.id))
        else {
            let message = format!("stacked output {part}: declare it before {}", out.id);
            faults.fail(subject, error("MISSING_REFERENCE", message));
            continue;
        };
        if !seen.insert(part) {
            let message = format!("output {} stacks the rows of {part} twice", out.id);
            faults.fail(subject, error("INVALID_GROUPING", message));
            continue;
        }
        if let Some(fault) = not_record_rows(other) {
            faults.fail(subject, fault);
            continue;
        }
        if !anchor_rows {
            continue;
        }
        let theirs = stacked_columns(other);
        if names != theirs {
            let missing: Vec<_> = names.symmetric_difference(&theirs).copied().collect();
            let message = format!(
                "output {} stacks {part} onto {}, but only one of them has the columns {}; give both the same columns",
                out.id,
                anchor.id,
                missing.join(", ")
            );
            faults.fail(subject, error("INVALID_GROUPING", message));
            continue;
        }
        for name in &names {
            let (a, b) = (type_of(&anchor.id, name), type_of(part, name));
            if a.is_some() && b.is_some() && a != b {
                let message = format!(
                    "column {name} is {} in {} and {} in {part}; stacked columns have one type",
                    describe(a.as_ref()),
                    anchor.id,
                    describe(b.as_ref())
                );
                faults.fail(subject, error("TYPE_MISMATCH", message));
            }
        }
    }
}

fn stacked_columns(o: &Output) -> BTreeSet<&str> {
    super::declarations::finished_columns(o)
        .into_iter()
        .collect()
}

fn describe(t: Option<&Type>) -> String {
    t.map_or_else(
        || "untyped".into(),
        |t| serde_json::to_string(t).unwrap_or_default(),
    )
}
