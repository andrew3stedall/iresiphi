//! Expressions that read an output's own columns. Which of those exist depends on when
//! the expression runs: for each line, or for each group once the lines are reduced.
use super::{
    error,
    expressions::{children, expression_type, reduced_type, typed_null},
};
use crate::model::*;
use serde_json::Value as Json;
use std::collections::BTreeSet;

/// Rewrite every reference to an output's own columns
/// (`{"op":"field","source":<output id>,"field":<name>}`) with `resolve(name)`.
/// Aggregate input predicates are detail-scoped and left untouched.
pub(super) fn rewrite_output_refs(
    e: &Expr,
    output: &str,
    resolve: &mut dyn FnMut(&str) -> Result<Expr>,
) -> Result<Expr> {
    fn walk(
        value: &mut Json,
        output: &str,
        resolve: &mut dyn FnMut(&str) -> Result<Expr>,
    ) -> Result<()> {
        match value {
            Json::Object(map) => {
                match map.get("op").and_then(Json::as_str) {
                    Some("aggregate") => return Ok(()),
                    Some("field") if map.get("source").and_then(Json::as_str) == Some(output) => {
                        if map
                            .get("path")
                            .and_then(Json::as_array)
                            .is_some_and(|p| !p.is_empty())
                        {
                            return Err(error(
                                "INVALID_PATH",
                                format!(
                                    "a reference to output {output}'s own columns has no relationship path"
                                ),
                            ));
                        }
                        let name = map.get("field").and_then(Json::as_str).unwrap_or_default();
                        *value =
                            serde_json::to_value(resolve(name)?).expect("expressions serialize");
                        return Ok(());
                    }
                    _ => {}
                }
                for child in map.values_mut() {
                    walk(child, output, resolve)?;
                }
            }
            Json::Array(items) => {
                for child in items {
                    walk(child, output, resolve)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut value = serde_json::to_value(e).map_err(|x| error("INVALID_RECIPE", x.to_string()))?;
    walk(&mut value, output, resolve)?;
    serde_json::from_value(value).map_err(|x| error("INVALID_RECIPE", x.to_string()))
}

/// Columns that a run adds to say whether a line resolved, and why not.
pub(super) const STATUS_COLUMNS: [&str; 2] = ["_status", "_reason"];

/// What a reference to an output's column is replaced for.
#[derive(Clone, Copy)]
pub(super) enum Purpose {
    /// To type the expression. A value becomes a null of its type.
    Typing,
    /// To trace the expression. A value becomes the expression that gives it.
    Lineage,
}
impl Purpose {
    /// A value that the run makes, so that no expression gives it.
    fn made_by_run(self, data_type: Type) -> Expr {
        match self {
            Purpose::Typing => typed_null(Some(data_type)),
            Purpose::Lineage => typed_null(None),
        }
    }
    /// A value that `e` gives.
    fn value(self, e: Expr, type_of: impl Fn(&Expr) -> Result<Option<Type>>) -> Result<Expr> {
        match self {
            Purpose::Typing => Ok(typed_null(type_of(&e)?)),
            Purpose::Lineage => Ok(e),
        }
    }
}

/// Line-grain scope of an output: its own columns (by their expressions) and the
/// line `_status`/`_reason`. Grouped measures do not exist yet at this grain.
pub(super) fn line_scope(e: &Expr, out: &Output, purpose: Purpose) -> Result<Expr> {
    rewrite_output_refs(e, &out.id, &mut |name| {
        if STATUS_COLUMNS.contains(&name) {
            return Ok(purpose.made_by_run(Type::String));
        }
        if let Some(c) = out.columns.iter().find(|c| c.name == name) {
            return Ok(c.expr.clone());
        }
        // Allocated values exist after allocation, before the output filter.
        if out.allocations.iter().any(|a| a.name == name)
            || out.graduated.iter().any(|tier| tier.name == name)
        {
            return Ok(purpose.made_by_run(Type::Decimal));
        }
        Err(if out.aggregates.iter().any(|a| a.name == name) {
            error(
                "GRAIN_VIOLATION",
                format!(
                    "measure {name} of output {} exists only after grouping",
                    out.id
                ),
            )
        } else {
            error(
                "MISSING_REFERENCE",
                format!("output {} column {name}", out.id),
            )
        })
    })
}

/// Group-grain scope of a grouped output's final predicate: only its group keys,
/// measures, computed columns and `_status` exist after grouping.
pub(super) fn group_scope(e: &Expr, r: &Recipe, out: &Output, purpose: Purpose) -> Result<Expr> {
    group_values(e, r, out, purpose, None)
}

/// The same scope for a computed column, which reads no other computed column.
/// `e` is its expression or a part of it.
pub(super) fn computed_scope(
    e: &Expr,
    column: &str,
    r: &Recipe,
    out: &Output,
    purpose: Purpose,
) -> Result<Expr> {
    group_values(e, r, out, purpose, Some(column))
}

/// `computed` names the computed column that `e` belongs to, if it is one.
fn group_values(
    e: &Expr,
    r: &Recipe,
    out: &Output,
    purpose: Purpose,
    computed: Option<&str>,
) -> Result<Expr> {
    if line_values(e, r, &out.id, &mut BTreeSet::new()) {
        let reader = computed.map_or("a final predicate".into(), |name| {
            format!("computed column {name}")
        });
        return Err(error(
            "GRAIN_VIOLATION",
            format!(
                "after grouping, output {} has one row per group; {reader} may read only its group keys, measures and _status",
                out.id
            ),
        ));
    }
    rewrite_output_refs(e, &out.id, &mut |name| {
        if name == "_status" {
            return Ok(purpose.made_by_run(Type::String));
        }
        let key = out.columns.iter().find(|c| c.name == name);
        if let (Some(c), true) = (key, out.group_by.iter().any(|g| g == name)) {
            return purpose.value(c.expr.clone(), |e| expression_type(e, r));
        }
        if let Some(a) = out.aggregates.iter().find(|a| a.name == name) {
            return Ok(match purpose {
                Purpose::Typing => typed_null(aggregate_type(a, r, out)?),
                Purpose::Lineage => line_scope(&a.expr, out, purpose)?,
            });
        }
        if let Some(c) = out.computed.iter().find(|c| c.name == name) {
            if let Some(reader) = computed {
                return Err(error(
                    "INVALID_GROUPING",
                    format!(
                        "computed column {reader} of output {} reads computed column {name}; read the measures it is made from",
                        out.id
                    ),
                ));
            }
            let value = computed_scope(&c.expr, &c.name, r, out, purpose)?;
            return purpose.value(value, |e| expression_type(e, r));
        }
        Err(error(
            "GRAIN_VIOLATION",
            format!(
                "{name} is not a group key or measure of grouped output {}",
                out.id
            ),
        ))
    })
}

/// True when an expression reads line-grain values: a source field or a per-line
/// aggregate rather than one of the output's own columns.
fn line_values(e: &Expr, r: &Recipe, output: &str, seen: &mut BTreeSet<String>) -> bool {
    match e {
        Expr::Field { source, .. } => source != output,
        Expr::Aggregate { .. } => true,
        Expr::Feature { id } => {
            seen.insert(id.clone())
                && r.feature(id)
                    .is_some_and(|f| line_values(&f.expr, r, output, seen))
        }
        _ => children(e)
            .into_iter()
            .any(|child| line_values(child, r, output, seen)),
    }
}

/// Result type of a grouped measure.
pub(super) fn aggregate_type(a: &GroupAggregate, r: &Recipe, out: &Output) -> Result<Option<Type>> {
    let input = expression_type(&line_scope(&a.expr, out, Purpose::Typing)?, r)?;
    reduced_type(a.function, a.order_statistic.as_deref(), || Ok(input))
}

/// Result type of a computed column, or of `e`, a part of its expression.
pub(super) fn computed_type(
    e: &Expr,
    column: &str,
    r: &Recipe,
    out: &Output,
) -> Result<Option<Type>> {
    expression_type(&computed_scope(e, column, r, out, Purpose::Typing)?, r)
}
