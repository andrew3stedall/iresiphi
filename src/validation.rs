//! Decide whether a recipe makes sense before anything is read, and describe it.
//!
//! - [`validate`] runs the checks listed in `STAGES`, in order, and opens no file.
//!   [`validate_bound`] adds whether the bound files can be read, and on request a
//!   full check of their data.
//! - [`explain`] and [`explain_bound`] describe the recipe's steps and say where
//!   every output column comes from.
//! - `expression_type` gives the type of an expression, and `expand` turns
//!   populations and outputs that others read into sources, so that the rest of
//!   the code treats them like any other source.
//! - Canonical JSON and the recipe hash are made here.
use crate::cancel::Cancellation;
use crate::model::*;
use serde::{Deserialize, Serialize, de};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub status: String,
    pub coverage: String,
    pub diagnostic: Option<Error>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub valid: bool,
    pub checks: Vec<Check>,
}
fn error(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, "validation", message)
}
fn iso_date_shape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}
pub fn value_type(v: &Value) -> Result<Option<Type>> {
    Ok(match v {
        Value::Null => None,
        Value::Boolean { .. } => Some(Type::Boolean),
        Value::String { .. } => Some(Type::String),
        Value::Int64 { value } => {
            value
                .parse::<i64>()
                .map_err(|_| error("INVALID_VALUE", "invalid Int64"))?;
            Some(Type::Int64)
        }
        Value::Decimal { value } => {
            crate::scalar::Decimal::parse(value).map_err(|e| {
                let code = if e.is_overflow() {
                    "PRECISION_OVERFLOW"
                } else {
                    "INVALID_VALUE"
                };
                error(code, e.to_string())
            })?;
            Some(Type::Decimal)
        }
        Value::Date { value } => {
            if !iso_date_shape(value) {
                return Err(error("INVALID_VALUE", "date must be YYYY-MM-DD"));
            }
            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map_err(|_| error("INVALID_VALUE", "invalid calendar date"))?;
            Some(Type::Date)
        }
    })
}
/// Validate a tagged value and return its canonical transport form
/// (`+007.5` at scale 2 becomes `7.50`; `-0` becomes `0`).
pub fn canonical_value(v: &Value) -> Result<Value> {
    value_type(v)?;
    Ok(match v {
        Value::Int64 { value } => Value::Int64 {
            value: value.parse::<i64>().expect("validated").to_string(),
        },
        Value::Decimal { value } => Value::Decimal {
            value: crate::scalar::Decimal::parse(value)
                .expect("validated")
                .to_string(),
        },
        other => other.clone(),
    })
}
fn check_scale(scale: u8) -> Result<()> {
    if scale > crate::scalar::MAX_PRECISION {
        return Err(error("INVALID_TYPE", "decimal scale must be at most 38"));
    }
    Ok(())
}
fn check_type(_t: &Type) -> Result<()> {
    Ok(())
}
fn source<'a>(r: &'a Recipe, id: &str) -> Result<&'a Source> {
    r.sources
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("source {id}")))
}
fn field<'a>(r: &'a Recipe, s: &str, f: &str) -> Result<&'a Field> {
    source(r, s)?
        .projection
        .fields
        .get(f)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("field {s}.{f}")))
}
fn relationship<'a>(r: &'a Recipe, id: &str) -> Result<&'a Relationship> {
    r.relationships
        .iter()
        .find(|x| x.id == id)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("relationship {id}")))
}
/// Split a lookup key into relationship hops and its terminal projected field.
pub(crate) fn key_path<'a>(r: &Recipe, source: &str, key: &'a str) -> (Vec<&'a str>, &'a str) {
    if field(r, source, key).is_ok() {
        return (Vec::new(), key);
    }
    let mut parts: Vec<_> = key.split('.').collect();
    let terminal = parts.pop().unwrap_or(key);
    (parts, terminal)
}
fn key_target<'a, 'b>(
    r: &'a Recipe,
    source_id: &'b str,
    key: &'b str,
) -> Result<(&'a str, &'b str, &'a Field)> {
    let (path, terminal) = key_path(r, source_id, key);
    let mut current: &str = source_id;
    let mut resolved_source: Option<&'a str> = None;
    for part in path {
        let rel = relationship(r, part)?;
        if rel.from != current || rel.cardinality == Cardinality::OneToMany {
            return Err(error(
                "INVALID_PATH",
                "lookup key must follow named to-one path",
            ));
        }
        current = &rel.to;
        resolved_source = Some(&rel.to);
    }
    let src = match resolved_source {
        Some(id) => id,
        None => source(r, source_id)?.id.as_str(),
    };
    Ok((src, terminal, field(r, src, terminal)?))
}
pub(crate) fn key_field<'a>(r: &'a Recipe, source_id: &str, key: &str) -> Result<&'a Field> {
    key_target(r, source_id, key).map(|(_, _, f)| f)
}
fn compatible(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>> {
    match (a, b) {
        (None, b) => Ok(b),
        (a, None) => Ok(a),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        _ => Err(error("TYPE_MISMATCH", "explicit cast required")),
    }
}
fn boolean(t: Option<Type>) -> Result<()> {
    if t.is_some() && t != Some(Type::Boolean) {
        return Err(error("TYPE_MISMATCH", "Boolean required"));
    }
    Ok(())
}
/// Aggregate functions supported by format 0.1. Everything else, including
/// average, distinct count and allocation, is an explicit unsupported operation.
const AGGREGATES: [&str; 5] = ["count_records", "count_non_null", "sum", "min", "max"];
fn unsupported_aggregate(function: &str) -> Error {
    error(
        "UNSUPPORTED_OPERATION",
        format!("aggregate function {function} is not supported in format 0.1"),
    )
}
pub fn expression_type(e: &Expr, r: &Recipe) -> Result<Option<Type>> {
    expression_depth(e, r)?;
    infer(e, r, &mut BTreeSet::new())
}
fn infer(e: &Expr, r: &Recipe, visiting: &mut BTreeSet<String>) -> Result<Option<Type>> {
    use Expr::*;
    match e {
        Literal { value } => value_type(value),
        Field {
            source: s,
            field: f,
            path,
        } => {
            let mut end = None;
            for id in path {
                let rel = relationship(r, id)?;
                if end.is_some_and(|x| x != &rel.from) {
                    return Err(error("INVALID_PATH", "disconnected relationship path"));
                }
                if rel.cardinality == Cardinality::OneToMany {
                    return Err(error("GRAIN_VIOLATION", "scalar detail requires aggregate"));
                }
                end = Some(&rel.to);
            }
            if end.is_some_and(|x| x != s) {
                return Err(error("INVALID_PATH", "path does not reach source"));
            }
            Ok(Some(field(r, s, f)?.data_type.clone()))
        }
        Feature { id } => {
            if !visiting.insert(id.clone()) {
                return Err(error("CYCLIC_DEPENDENCY", id));
            }
            let feature = r
                .features
                .iter()
                .find(|f| f.id == *id)
                .ok_or_else(|| error("MISSING_REFERENCE", format!("feature {id}")))?;
            let result = infer(&feature.expr, r, visiting);
            visiting.remove(id);
            result
        }
        Divide {
            left, right, scale, ..
        } => {
            check_scale(*scale)?;
            match (infer(left, r, visiting)?, infer(right, r, visiting)?) {
                (a, b) if a == b || a.is_none() || b.is_none() => {
                    if matches!(a.or(b), None | Some(Type::Int64 | Type::Decimal)) {
                        return Ok(Some(Type::Decimal));
                    }
                }
                _ => {}
            }
            Err(error(
                "TYPE_MISMATCH",
                "division requires two integers or two decimals",
            ))
        }
        Add { left, right } | Subtract { left, right } | Multiply { left, right } => {
            let a = infer(left, r, visiting)?;
            let b = infer(right, r, visiting)?;
            match (a, b) {
                (None, None) => Ok(None),
                (None, Some(t)) | (Some(t), None) if matches!(t, Type::Int64 | Type::Decimal) => {
                    Ok(Some(t))
                }
                (Some(Type::Int64), Some(Type::Int64)) => Ok(Some(Type::Int64)),
                (Some(Type::Decimal), Some(Type::Decimal)) => Ok(Some(Type::Decimal)),
                _ => Err(error(
                    "TYPE_MISMATCH",
                    "arithmetic requires same numeric domains",
                )),
            }
        }
        Equal { left, right } | Less { left, right } | LessEqual { left, right } => {
            let a = infer(left, r, visiting)?;
            let b = infer(right, r, visiting)?;
            compatible(a, b)?;
            Ok(Some(Type::Boolean))
        }
        And { left, right } | Or { left, right } => {
            boolean(infer(left, r, visiting)?)?;
            boolean(infer(right, r, visiting)?)?;
            Ok(Some(Type::Boolean))
        }
        Not { expr } => {
            boolean(infer(expr, r, visiting)?)?;
            Ok(Some(Type::Boolean))
        }
        IsNull { expr } => {
            infer(expr, r, visiting)?;
            Ok(Some(Type::Boolean))
        }
        ValidOn {
            date,
            valid_from,
            valid_to,
        } => {
            for part in [date, valid_from, valid_to] {
                if !matches!(infer(part, r, visiting)?, None | Some(Type::Date)) {
                    return Err(error("TYPE_MISMATCH", "validity predicate requires dates"));
                }
            }
            Ok(Some(Type::Boolean))
        }
        Coalesce { values } => {
            if values.is_empty() {
                return Err(error("INVALID_EXPRESSION", "coalesce requires values"));
            }
            let mut ty = None;
            for v in values {
                ty = compatible(ty, infer(v, r, visiting)?)?;
            }
            Ok(ty)
        }
        Case {
            condition,
            then,
            otherwise,
        } => {
            boolean(infer(condition, r, visiting)?)?;
            compatible(infer(then, r, visiting)?, infer(otherwise, r, visiting)?)
        }
        Cast { expr, data_type } => {
            let source = infer(expr, r, visiting)?;
            check_type(data_type)?;
            let allowed = match (&source, data_type) {
                (None, _) => true,
                (Some(a), b) if a == b => true,
                (_, Type::String) => true,
                (Some(Type::String), _) => true,
                (Some(Type::Int64), Type::Decimal)
                | (Some(Type::Decimal), Type::Decimal)
                | (Some(Type::Decimal), Type::Int64) => true,
                _ => false,
            };
            if !allowed {
                return Err(error("INVALID_CAST", "unsupported explicit conversion"));
            }
            Ok(Some(data_type.clone()))
        }
        Quantize { expr, scale, .. } => {
            if !matches!(infer(expr, r, visiting)?, None | Some(Type::Decimal)) {
                return Err(error("TYPE_MISMATCH", "quantize requires decimal"));
            }
            check_scale(*scale)?;
            Ok(Some(Type::Decimal))
        }
        Aggregate {
            relationship: relationship_id,
            function,
            field: f,
            expr,
            filter,
        } => {
            let rel = relationship(r, relationship_id)?;
            if expr.is_some() && (f.is_some() || function == "count_records") {
                return Err(error(
                    "INVALID_RECIPE",
                    format!(
                        "aggregate over {} declares expr {}",
                        rel.id,
                        if f.is_some() {
                            "and field; declare the one it reduces"
                        } else {
                            "but count_records counts records and reads no value"
                        }
                    ),
                ));
            }
            let mut input = || match (f, expr) {
                (_, Some(e)) => {
                    detail_input(e, r, rel, &mut BTreeSet::new())?;
                    infer(e, r, visiting)
                }
                (Some(f), None) => Ok(Some(field(r, &rel.to, f)?.data_type.clone())),
                (None, None) => Err(error("MISSING_REFERENCE", "aggregate field or expr")),
            };
            let result = match function.as_str() {
                "count_records" => Ok(Some(Type::Int64)),
                "count_non_null" => {
                    input()?;
                    Ok(Some(Type::Int64))
                }
                "sum" | "min" | "max" => {
                    let t = input()?;
                    if function == "sum" && !matches!(t, None | Some(Type::Decimal | Type::Int64)) {
                        Err(error("TYPE_MISMATCH", "sum requires numeric input"))
                    } else {
                        Ok(t)
                    }
                }
                other => Err(unsupported_aggregate(other)),
            }?;
            // Only an observed detail collection is reduced per anchor; reducing the
            // candidates of a to-one lookup would select among ambiguous context.
            if rel.cardinality != Cardinality::OneToMany {
                return Err(error(
                    "GRAIN_VIOLATION",
                    format!(
                        "aggregate over {} requires a one_to_many detail relationship; a to-one lookup is broadcast context",
                        rel.id
                    ),
                ));
            }
            if let Some(p) = filter {
                boolean(infer(p, r, visiting)?)?;
                detail_input(p, r, rel, &mut BTreeSet::new())?;
            }
            Ok(result)
        }
    }
}
/// What an aggregate reduces, and its input predicate, read only the detail record
/// being reduced: a lookup inside a total would need a status of its own.
fn detail_input(
    e: &Expr,
    r: &Recipe,
    rel: &Relationship,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    match e {
        Expr::Field { source, path, .. } => {
            if *source != rel.to || !path.is_empty() {
                return Err(error(
                    "INVALID_PATH",
                    format!(
                        "an aggregate over {} may read only {} fields; to total a looked-up value, make an output with a row per {} record, then group it",
                        rel.id, rel.to, rel.to
                    ),
                ));
            }
        }
        Expr::Aggregate { .. } => {
            return Err(error(
                "GRAIN_VIOLATION",
                "an aggregate's expr and filter cannot contain nested aggregates",
            ));
        }
        Expr::Feature { id } => {
            if seen.insert(id.clone()) {
                if let Some(f) = r.features.iter().find(|f| f.id == *id) {
                    detail_input(&f.expr, r, rel, seen)?;
                }
            }
        }
        _ => {
            for child in children(e) {
                detail_input(child, r, rel, seen)?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output-scoped references and measure ownership.

/// Rewrite every reference to an output's own columns
/// (`{"op":"field","source":<output id>,"field":<name>}`) with `resolve(name)`.
/// Aggregate input predicates are detail-scoped and left untouched.
pub(crate) fn rewrite_output_refs(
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
pub(crate) fn typed_null(t: Option<Type>) -> Expr {
    let null = Expr::Literal { value: Value::Null };
    match t {
        Some(data_type) => Expr::Cast {
            expr: Box::new(null),
            data_type,
        },
        None => null,
    }
}
const STATUS_COLUMNS: [&str; 2] = ["_status", "_reason"];
/// Line-grain scope of an output: its own columns (by their expressions) and the
/// line `_status`/`_reason`. Grouped measures do not exist yet at this grain.
fn line_scope(e: &Expr, out: &Output, lineage: bool) -> Result<Expr> {
    rewrite_output_refs(e, &out.id, &mut |name| {
        if STATUS_COLUMNS.contains(&name) {
            return Ok(if lineage {
                Expr::Literal { value: Value::Null }
            } else {
                typed_null(Some(Type::String))
            });
        }
        if let Some(c) = out.columns.iter().find(|c| c.name == name) {
            return Ok(c.expr.clone());
        }
        // Allocated values exist after allocation, before the output filter.
        if out.allocations.iter().any(|a| a.name == name) {
            return Ok(if lineage {
                Expr::Literal { value: Value::Null }
            } else {
                typed_null(Some(Type::Decimal))
            });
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
/// measures, computed columns and `_status` exist after grouping. For typing they
/// become typed nulls; for lineage they become the expressions that produce them.
fn group_scope(e: &Expr, r: &Recipe, out: &Output, lineage: bool) -> Result<Expr> {
    group_values(e, r, out, lineage, None)
}
/// The same scope for a computed column, which reads no other computed column.
fn computed_scope(c: &Column, r: &Recipe, out: &Output, lineage: bool) -> Result<Expr> {
    group_values(&c.expr, r, out, lineage, Some(&c.name))
}
fn group_values(
    e: &Expr,
    r: &Recipe,
    out: &Output,
    lineage: bool,
    computed: Option<&str>,
) -> Result<Expr> {
    if line_values(e, r, &out.id, &mut BTreeSet::new()) {
        return Err(error(
            "GRAIN_VIOLATION",
            format!(
                "after grouping, output {} has one row per group; {} may read only its group keys, measures and _status",
                out.id,
                computed.map_or("a final predicate".into(), |name| format!(
                    "computed column {name}"
                ))
            ),
        ));
    }
    rewrite_output_refs(e, &out.id, &mut |name| {
        if name == "_status" {
            return Ok(if lineage {
                Expr::Literal { value: Value::Null }
            } else {
                typed_null(Some(Type::String))
            });
        }
        if out.group_by.iter().any(|g| g == name) {
            if let Some(c) = out.columns.iter().find(|c| c.name == name) {
                return Ok(if lineage {
                    c.expr.clone()
                } else {
                    typed_null(expression_type(&c.expr, r)?)
                });
            }
        }
        if let Some(a) = out.aggregates.iter().find(|a| a.name == name) {
            return Ok(if lineage {
                line_scope(&a.expr, out, true)?
            } else {
                typed_null(aggregate_type(a, r, out)?)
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
            let value = computed_scope(c, r, out, lineage)?;
            return Ok(if lineage {
                value
            } else {
                typed_null(expression_type(&value, r)?)
            });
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
                && r.features
                    .iter()
                    .find(|f| f.id == *id)
                    .is_some_and(|f| line_values(&f.expr, r, output, seen))
        }
        _ => children(e)
            .into_iter()
            .any(|child| line_values(child, r, output, seen)),
    }
}
/// Result type of a grouped measure.
pub(crate) fn aggregate_type(a: &GroupAggregate, r: &Recipe, out: &Output) -> Result<Option<Type>> {
    let input = expression_type(&line_scope(&a.expr, out, false)?, r)?;
    match a.function.as_str() {
        "count_records" | "count_non_null" => Ok(Some(Type::Int64)),
        "sum" => match input {
            Some(Type::Decimal | Type::Int64) | None => Ok(input),
            _ => Err(error("TYPE_MISMATCH", "sum requires numeric input")),
        },
        "min" | "max" => Ok(input),
        other => Err(unsupported_aggregate(other)),
    }
}
/// Result type of a computed column.
fn computed_type(c: &Column, r: &Recipe, out: &Output) -> Result<Option<Type>> {
    expression_type(&computed_scope(c, r, out, false)?, r)
}
/// The grain a value belongs to, relative to an output anchor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ownership {
    /// A literal: no grain.
    Constant,
    /// Owned by the recipient (anchor) record, including per-anchor detail aggregates.
    Owned,
    /// Repeated context from a coarser record along a to-one path.
    Broadcast,
}
impl Ownership {
    fn name(self) -> &'static str {
        match self {
            Ownership::Constant => "constant",
            Ownership::Owned => "owned",
            Ownership::Broadcast => "broadcast",
        }
    }
    /// The ownership [`expand`] recorded for a column that another output reads.
    fn of_column(r: &Recipe, output: &str, column: &str) -> Self {
        match field(r, output, column).map(|f| f.path.as_str()) {
            Ok("constant") => Ownership::Constant,
            Ok("owned") => Ownership::Owned,
            _ => Ownership::Broadcast,
        }
    }
}
/// Ownership of an expression. Any additive broadcast term makes the result
/// broadcast (summing it would count the context once per recipient), while a
/// product with a recipient-owned factor is owned by the recipient, such as a line
/// quantity times a broadcast unit rate. A quotient follows its numerator: a line
/// charge over a broadcast total is owned, a broadcast fee over a line quantity
/// is not.
///
/// A column of an output keeps its own ownership when a later output reads it, so
/// a repeated value does not become additive by being renamed or added to.
fn ownership(e: &Expr, r: &Recipe, anchor: &str, seen: &mut BTreeSet<String>) -> Ownership {
    let read = |source: &str, name: &str, path: &[String]| {
        if !path.is_empty() || source != anchor {
            Ownership::Broadcast
        } else if declared_output(r, anchor).is_some() {
            Ownership::of_column(r, anchor, name)
        } else {
            Ownership::Owned
        }
    };
    combined_ownership(e, r, &read, seen)
}
fn combined_ownership(
    e: &Expr,
    r: &Recipe,
    read: &dyn Fn(&str, &str, &[String]) -> Ownership,
    seen: &mut BTreeSet<String>,
) -> Ownership {
    let combine = |parts: Vec<Ownership>, product: bool| {
        let has = |o| parts.contains(&o);
        match (product, has(Ownership::Owned), has(Ownership::Broadcast)) {
            (true, true, _) | (false, true, false) => Ownership::Owned,
            (_, _, true) => Ownership::Broadcast,
            _ => Ownership::Constant,
        }
    };
    match e {
        Expr::Literal { .. } => Ownership::Constant,
        Expr::Field {
            source,
            field,
            path,
        } => read(source, field, path),
        Expr::Aggregate { .. } => Ownership::Owned,
        Expr::Feature { id } => {
            if !seen.insert(id.clone()) {
                return Ownership::Constant;
            }
            let result = r
                .features
                .iter()
                .find(|f| f.id == *id)
                .map_or(Ownership::Constant, |f| {
                    combined_ownership(&f.expr, r, read, seen)
                });
            seen.remove(id);
            result
        }
        Expr::Multiply { left, right } => combine(
            vec![
                combined_ownership(left, r, read, seen),
                combined_ownership(right, r, read, seen),
            ],
            true,
        ),
        // A share of something is owned as that something is. Only a constant
        // numerator leaves the divisor to decide.
        Expr::Divide { left, right, .. } => match combined_ownership(left, r, read, seen) {
            Ownership::Constant => combined_ownership(right, r, read, seen),
            owner => owner,
        },
        Expr::Case {
            then, otherwise, ..
        } => combine(
            vec![
                combined_ownership(then, r, read, seen),
                combined_ownership(otherwise, r, read, seen),
            ],
            false,
        ),
        _ => combine(
            children(e)
                .into_iter()
                .map(|child| combined_ownership(child, r, read, seen))
                .collect(),
            false,
        ),
    }
}
fn check_output_paths(
    e: &Expr,
    r: &Recipe,
    anchor: &str,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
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
                if let Some(f) = r.features.iter().find(|f| f.id == *id) {
                    check_output_paths(&f.expr, r, anchor, seen)?;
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
                check_output_paths(child, r, anchor, seen)?;
            }
        }
    }
    Ok(())
}
pub(crate) fn children(e: &Expr) -> Vec<&Expr> {
    use Expr::*;
    match e {
        Add { left, right }
        | Subtract { left, right }
        | Multiply { left, right }
        | Divide { left, right, .. }
        | Equal { left, right }
        | Less { left, right }
        | LessEqual { left, right }
        | And { left, right }
        | Or { left, right } => vec![left, right],
        Not { expr } | IsNull { expr } | Cast { expr, .. } | Quantize { expr, .. } => vec![expr],
        ValidOn {
            date,
            valid_from,
            valid_to,
        } => vec![date, valid_from, valid_to],
        Coalesce { values } => values.iter().collect(),
        Case {
            condition,
            then,
            otherwise,
        } => vec![condition, then, otherwise],
        Aggregate { expr, filter, .. } => expr.iter().chain(filter).map(|e| &**e).collect(),
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// Canonical JSON and content identity.

/// Rewrite tagged Int64/decimal literals to canonical text so equal values
/// have one serialization. Invalid literals are left for validation to reject.
fn normalize_literals(value: &mut Json) {
    match value {
        Json::Object(map) => {
            let literal = match (
                map.get("kind").and_then(Json::as_str),
                map.get("value").and_then(Json::as_str),
            ) {
                (Some("int64"), Some(text)) if map.len() == 2 => {
                    Some(Value::Int64 { value: text.into() })
                }
                (Some("decimal"), Some(text)) if map.len() == 2 => {
                    Some(Value::Decimal { value: text.into() })
                }
                _ => None,
            };
            if let Some(Ok(canonical)) = literal.as_ref().map(canonical_value) {
                *value = serde_json::to_value(canonical).expect("values serialize");
                return;
            }
            for child in map.values_mut() {
                normalize_literals(child);
            }
        }
        Json::Array(values) => values.iter_mut().for_each(normalize_literals),
        _ => {}
    }
}
/// Recursively key-sorted, compact UTF-8 JSON with preserved array order.
pub fn canonical_json(value: &Json) -> String {
    fn sort(value: &Json) -> Json {
        match value {
            Json::Object(map) => {
                let ordered: BTreeMap<_, _> =
                    map.iter().map(|(k, v)| (k.clone(), sort(v))).collect();
                serde_json::to_value(ordered).expect("JSON values serialize")
            }
            Json::Array(values) => Json::Array(values.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort(value)).expect("JSON values serialize")
}
fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}
fn content_hash(value: &Json) -> String {
    let mut value = value.clone();
    normalize_literals(&mut value);
    sha256_hex(&canonical_json(&value))
}
fn declaration(r: &Recipe, id: &str) -> Option<Json> {
    r.sources
        .iter()
        .find(|s| s.id == id)
        .and_then(|s| serde_json::to_value(s).ok())
        .or_else(|| {
            r.features
                .iter()
                .find(|f| f.id == id)
                .and_then(|f| serde_json::to_value(f).ok())
        })
        .or_else(|| {
            r.relationships
                .iter()
                .find(|x| x.id == id)
                .and_then(|x| serde_json::to_value(x).ok())
        })
}

// ---------------------------------------------------------------------------
// Document loading: duplicate keys and deferred constructs.

const DUPLICATE_KEY: &str = "iresiphi duplicate object key";
/// Accepts any JSON while rejecting repeated object keys, which serde would
/// otherwise resolve silently (last value wins for maps).
struct UniqueKeys;
impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(UniqueKeys)
    }
}
impl<'de> de::Visitor<'de> for UniqueKeys {
    type Value = UniqueKeys;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        while a.next_element::<UniqueKeys>()?.is_some() {}
        Ok(self)
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = a.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("{DUPLICATE_KEY} {key:?}")));
            }
            a.next_value::<UniqueKeys>()?;
        }
        Ok(self)
    }
}
/// Operation names deliberately deferred by the preview. They fail with an
/// explicit diagnostic instead of a generic unknown-variant parse error.
const DEFERRED_OPERATIONS: [&str; 20] = [
    "window",
    "rank",
    "row_number",
    "lag",
    "lead",
    "udf",
    "python",
    "callback",
    "regex",
    "sql",
    "average",
    "avg",
    "mean",
    "distinct_count",
    "count_distinct",
    "allocate",
    "allocation",
    "fx",
    "tax",
    "tier",
];
const DEFERRED_TYPES: [&str; 7] = [
    "timestamp",
    "timestamp_tz",
    "time",
    "float",
    "float32",
    "float64",
    "double",
];
fn deferred(value: &Json, pointer: &str) -> Result<()> {
    match value {
        Json::Object(map) => {
            if let Some(op) = map.get("op").and_then(Json::as_str) {
                if DEFERRED_OPERATIONS.contains(&op) {
                    return Err(error(
                        "UNSUPPORTED_OPERATION",
                        format!("operation {op} at {pointer} is deferred in format 0.1"),
                    ));
                }
            }
            if let Some(kind) = map.get("kind").and_then(Json::as_str) {
                if DEFERRED_TYPES.contains(&kind) {
                    return Err(error(
                        "UNSUPPORTED_TYPE",
                        format!("type {kind} at {pointer} is deferred in format 0.1"),
                    ));
                }
            }
            for (key, child) in map {
                if pointer.is_empty() && key == "annotations" {
                    continue;
                }
                deferred(child, &format!("{pointer}/{key}"))?;
            }
        }
        Json::Array(values) => {
            for (i, child) in values.iter().enumerate() {
                deferred(child, &format!("{pointer}/{i}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}
/// Saved documents must not carry machine-specific absolute paths.
fn machine_path(text: &str) -> bool {
    let b = text.as_bytes();
    text.starts_with('/')
        || text.starts_with('\\')
        || text.starts_with('~')
        || text.to_ascii_lowercase().starts_with("file:")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}
fn no_machine_paths(value: &Json, place: &str) -> Result<()> {
    match value {
        Json::String(text) if machine_path(text) => Err(error(
            "ABSOLUTE_PATH",
            format!("{place} contains an absolute machine path; bind paths at run time"),
        )),
        Json::Object(map) => map
            .iter()
            .try_for_each(|(k, v)| no_machine_paths(v, &format!("{place}/{k}"))),
        Json::Array(values) => values.iter().try_for_each(|v| no_machine_paths(v, place)),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Static validation stages.

type Stage = (&'static str, &'static str, fn(&Recipe) -> Result<()>);
const STAGES: [Stage; 8] = [
    (
        "format",
        "document format_version and nonsemantic annotations; no source data read",
        check_format,
    ),
    (
        "capabilities",
        "required capabilities against this build; no source data read",
        check_capabilities,
    ),
    (
        "identifiers",
        "declaration IDs and output column names; no source data read",
        check_identifiers,
    ),
    (
        "bundled_definitions",
        "bundled definition content hashes and provenance; no source data read",
        check_bundles,
    ),
    (
        "sources",
        "declared projections, field types, identity and grain; no source data read",
        check_sources,
    ),
    (
        "relationships",
        "relationship endpoints, key types, validity fields and cycles; no source data read",
        check_relationships,
    ),
    (
        "expressions",
        "feature, column, predicate and aggregate typing, references and supported operations; no source data read",
        check_expressions,
    ),
    (
        "outputs",
        "output anchors, named paths and grain rules; no source data read",
        check_outputs,
    ),
];
fn check_format(r: &Recipe) -> Result<()> {
    if r.format_version != "0.1" {
        return Err(error(
            "UNSUPPORTED_VERSION",
            format!(
                "format_version {:?} is not accepted; this build reads exactly \"0.1\"",
                r.format_version
            ),
        ));
    }
    no_machine_paths(
        &serde_json::to_value(&r.annotations).expect("annotations serialize"),
        "annotations",
    )
}
fn check_capabilities(r: &Recipe) -> Result<()> {
    const SUPPORTED: [&str; 14] = [
        "sqlite",
        "population",
        "allocation",
        "local",
        "json",
        "csv",
        "xlsx",
        "exact_decimal",
        "date",
        "lookup",
        "aggregate",
        "broadcast",
        "memory",
        "bundle",
    ];
    for cap in &r.required_capabilities {
        if !SUPPORTED.contains(&cap.as_str()) {
            return Err(error("UNSUPPORTED_CAPABILITY", cap));
        }
    }
    // Populations, completeness and allocation name the capability they need,
    // so a document says what it requires before any of its declarations are
    // read.
    let declared = |cap: &str| r.required_capabilities.iter().any(|c| c == cap);
    if !r.populations.is_empty() && !declared("population") {
        return Err(error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares populations; add \"population\" to required_capabilities",
        ));
    }
    if r.outputs.iter().any(|o| !o.allocations.is_empty()) && !declared("allocation") {
        return Err(error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares allocations; add \"allocation\" to required_capabilities",
        ));
    }
    Ok(())
}
fn check_identifiers(r: &Recipe) -> Result<()> {
    let mut ids = BTreeSet::new();
    // An output that another one reads is among the sources already.
    let read: BTreeSet<&String> = r.outputs.iter().map(|o| &o.anchor).collect();
    for id in r
        .sources
        .iter()
        .map(|s| &s.id)
        .chain(r.relationships.iter().map(|s| &s.id))
        .chain(r.features.iter().map(|s| &s.id))
        .chain(
            r.outputs
                .iter()
                .map(|s| &s.id)
                .filter(|id| !read.contains(id)),
        )
    {
        if id.is_empty() || !ids.insert(id) {
            return Err(error("DUPLICATE_ID", format!("declaration ID {id:?}")));
        }
    }
    for s in &r.sources {
        let mut unique_ids = BTreeSet::new();
        for u in &s.unique {
            if u.id.is_empty() || !unique_ids.insert(u.id.as_str()) {
                return Err(error(
                    "DUPLICATE_ID",
                    format!("source {} unique check {:?}", s.id, u.id),
                ));
            }
        }
    }
    for out in &r.outputs {
        if [
            "_evidence",
            "_candidate_evidence",
            "_detail_evidence",
            "_reconciliation",
            "_allocation_evidence",
        ]
        .contains(&out.id.as_str())
        {
            return Err(error(
                "DUPLICATE_ID",
                format!("output {} is reserved for bundle metadata", out.id),
            ));
        }
        unique_names(
            out,
            out.columns
                .iter()
                .map(|c| &c.name)
                .chain(out.allocations.iter().map(|a| &a.name)),
        )?;
        // A group row holds its keys, measures and computed columns. Those may share
        // the name of another line column: they are never read at the same grain.
        unique_names(
            out,
            out.group_by
                .iter()
                .chain(out.aggregates.iter().map(|a| &a.name))
                .chain(out.computed.iter().map(|c| &c.name)),
        )?;
    }
    check_output_order(r)
}
/// An output that summarises another one is declared after it.
fn check_output_order(r: &Recipe) -> Result<()> {
    let positions: BTreeMap<&str, usize> = r
        .outputs
        .iter()
        .enumerate()
        .map(|(position, out)| (out.id.as_str(), position))
        .collect();
    for (position, out) in r.outputs.iter().enumerate() {
        let Some(&read) = positions.get(out.anchor.as_str()) else {
            continue;
        };
        if read < position {
            continue;
        }
        // Each output reads one anchor, so following them either ends at a source
        // or returns to this output through every output of the cycle.
        let mut cycle = vec![out.id.as_str()];
        let mut next = read;
        while next != position && cycle.len() <= r.outputs.len() {
            cycle.push(&r.outputs[next].id);
            match positions.get(r.outputs[next].anchor.as_str()) {
                Some(&anchor) => next = anchor,
                None => break,
            }
        }
        return Err(if next == position {
            cycle.push(&out.id);
            error(
                "DEPENDENCY_CYCLE",
                format!(
                    "outputs summarise each other in a cycle: {}",
                    cycle.join(" reads ")
                ),
            )
        } else {
            error(
                "FORWARD_REFERENCE",
                format!(
                    "output {} reads output {}, which is declared after it; declare {} first",
                    out.id, out.anchor, out.anchor
                ),
            )
        }
        .with_subject(format!("output:{}", out.id)));
    }
    Ok(())
}
fn unique_names<'a>(out: &Output, names: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        if name.is_empty()
            || !seen.insert(name)
            || ["_status", "_reason", "_parent"].contains(&name.as_str())
        {
            return Err(error(
                "DUPLICATE_ID",
                format!("output {} column {name:?}", out.id),
            ));
        }
    }
    Ok(())
}
fn check_bundles(r: &Recipe) -> Result<()> {
    for (id, definition) in &r.bundled_definitions {
        if definition.content_hash != content_hash(&definition.content) {
            return Err(error("CONTENT_HASH_MISMATCH", id));
        }
        if declaration(r, id).as_ref() != Some(&definition.content) {
            return Err(error("BUNDLED_DEFINITION_MISMATCH", id));
        }
        if let Some(provenance) = &definition.provenance {
            no_machine_paths(&json!(provenance), &format!("bundled_definitions/{id}"))?;
        }
    }
    Ok(())
}
fn check_sources(r: &Recipe) -> Result<()> {
    for s in &r.sources {
        // The rows of an output, whose columns are checked with it.
        if declared_output(r, &s.id).is_some() {
            continue;
        }
        if !s.projection.each.is_empty() {
            s.projection.check_json_projection()?;
        }
        if s.identity.is_empty() || s.grain.is_empty() {
            return Err(error(
                "INVALID_IDENTITY",
                "identity and grain must be explicit",
            ));
        }
        for f in s.projection.fields.values() {
            check_type(&f.data_type)?;
        }
        for key in s.identity.iter().chain(&s.grain) {
            field(r, &s.id, key)?;
        }
        for key in &s.identity {
            if field(r, &s.id, key)?.nullable {
                return Err(error("INVALID_IDENTITY", "identity cannot be nullable"));
            }
        }
        for u in &s.unique {
            if u.keys.is_empty() {
                return Err(error(
                    "INVALID_UNIQUE_KEY",
                    format!(
                        "source {} unique check {} requires at least one key field",
                        s.id, u.id
                    ),
                ));
            }
            let mut seen = BTreeSet::new();
            for key in &u.keys {
                if !seen.insert(key.as_str()) {
                    return Err(error(
                        "INVALID_UNIQUE_KEY",
                        format!(
                            "source {} unique check {} repeats key field {key:?}",
                            s.id, u.id
                        ),
                    ));
                }
                field(r, &s.id, key)?;
            }
        }
    }
    check_populations(r)
}
fn check_relationships(r: &Recipe) -> Result<()> {
    for rel in &r.relationships {
        for end in [&rel.from, &rel.to] {
            if declared_output(r, end).is_some() {
                return Err(error(
                    "INVALID_RELATIONSHIP",
                    format!(
                        "relationship {} joins output {end}, but relationships join sources; a later output reads {end} by anchoring at it",
                        rel.id
                    ),
                ));
            }
        }
        source(r, &rel.from)?;
        source(r, &rel.to)?;
        check_period_match(r, rel)?;
        if (rel.from_keys.is_empty() && rel.range_keys.is_empty())
            || rel.from_keys.len() != rel.to_keys.len()
        {
            return Err(error(
                "INVALID_RELATIONSHIP",
                "keys must be nonempty and same length",
            ));
        }
        for (a, b) in rel.from_keys.iter().zip(&rel.to_keys) {
            if key_field(r, &rel.from, a)?.data_type != field(r, &rel.to, b)?.data_type {
                return Err(error(
                    "TYPE_MISMATCH",
                    "relationship keys require equal types",
                ));
            }
        }
        for rk in &rel.range_keys {
            let (_, _, val_field) = key_target(r, &rel.from, &rk.value)?;
            let lo_field = field(r, &rel.to, &rk.lower)?;
            let hi_field = field(r, &rel.to, &rk.upper)?;
            let numeric_compatible = matches!(
                (
                    &val_field.data_type,
                    &lo_field.data_type,
                    &hi_field.data_type
                ),
                (Type::Int64, Type::Int64, Type::Int64)
                    | (Type::Decimal, Type::Decimal, Type::Decimal)
            );
            if !numeric_compatible {
                return Err(error(
                    "TYPE_MISMATCH",
                    "range keys require matching numeric types (Int64 or Decimal)",
                ));
            }
        }
        if let Some(v) = &rel.validity {
            for (s, k) in [
                (&rel.from, &v.date),
                (&rel.to, &v.valid_from),
                (&rel.to, &v.valid_to),
            ] {
                if field(r, s, k)?.data_type != Type::Date {
                    return Err(error("TYPE_MISMATCH", "validity fields require Date"));
                }
            }
            if field(r, &rel.from, &v.date)?.nullable || field(r, &rel.to, &v.valid_from)?.nullable
            {
                return Err(error(
                    "INVALID_RELATIONSHIP",
                    "invoice date and valid_from are required",
                ));
            }
        }
    }
    fn visit_relationship<'a>(
        rel: &'a Relationship,
        r: &'a Recipe,
        active: &mut BTreeSet<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if done.contains(rel.id.as_str()) {
            return Ok(());
        }
        if !active.insert(&rel.id) {
            return Err(error("CYCLIC_DEPENDENCY", &rel.id));
        }
        for key in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            for id in key_path(r, &rel.from, key).0 {
                visit_relationship(relationship(r, id)?, r, active, done)?;
            }
        }
        active.remove(rel.id.as_str());
        done.insert(&rel.id);
        Ok(())
    }
    let mut relationships_done = BTreeSet::new();
    for rel in &r.relationships {
        visit_relationship(rel, r, &mut BTreeSet::new(), &mut relationships_done)?;
    }
    fn visit<'a>(
        id: &'a str,
        r: &'a Recipe,
        active: &mut BTreeSet<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if done.contains(id) {
            return Ok(());
        }
        if !active.insert(id) {
            return Err(error("CYCLIC_DEPENDENCY", id));
        }
        for rel in r.relationships.iter().filter(|x| x.from == id) {
            visit(&rel.to, r, active, done)?;
        }
        active.remove(id);
        done.insert(id);
        Ok(())
    }
    let mut done = BTreeSet::new();
    for s in &r.sources {
        visit(&s.id, r, &mut BTreeSet::new(), &mut done)?;
    }
    Ok(())
}
fn check_expressions(r: &Recipe) -> Result<()> {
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
            if !AGGREGATES.contains(&aggregate.function.as_str()) {
                return Err(unsupported_aggregate(&aggregate.function));
            }
            if aggregate.context && !["min", "max"].contains(&aggregate.function.as_str()) {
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
                let scoped = line_scope(p, out, false)?;
                boolean(expression_type(&scoped, r)?)?;
            }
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
                line_scope(p, out, false)?
            } else {
                group_scope(p, r, out, false)?
            };
            boolean(expression_type(&scoped, r)?)?;
        }
    }
    Ok(())
}
fn check_outputs(r: &Recipe) -> Result<()> {
    for out in &r.outputs {
        source(r, &out.anchor)?;
        check_population_output(r, out)?;
        if declared_output(r, &out.anchor).is_some() {
            check_summary_of_output(out)?;
        }
        for c in &out.columns {
            check_output_paths(&c.expr, r, &out.anchor, &mut BTreeSet::new())?;
        }
        if let Some(p) = &out.eligibility {
            check_output_paths(p, r, &out.anchor, &mut BTreeSet::new())?;
        }
        if let (Some(p), true) = (&out.filter, out.aggregates.is_empty()) {
            check_output_paths(
                &line_scope(p, out, false)?,
                r,
                &out.anchor,
                &mut BTreeSet::new(),
            )?;
        }
        if out.detail
            && !r
                .relationships
                .iter()
                .any(|rel| rel.to == out.anchor && rel.cardinality == Cardinality::OneToMany)
        {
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
        for aggregate in &out.aggregates {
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
            let expr = line_scope(&aggregate.expr, out, false)?;
            check_output_paths(&expr, r, &out.anchor, &mut BTreeSet::new())?;
            if let Some(p) = &aggregate.filter {
                check_output_paths(
                    &line_scope(p, out, false)?,
                    r,
                    &out.anchor,
                    &mut BTreeSet::new(),
                )?;
            }
            let owner = ownership(&expr, r, &out.anchor, &mut BTreeSet::new());
            match aggregate.function.as_str() {
                "sum" if owner == Ownership::Broadcast => {
                    return Err(error(
                        "GRAIN_VIOLATION",
                        format!(
                            "measure {} sums a value broadcast along a to-one path; it is context, not additive at {} grain; aggregate it from its original source",
                            aggregate.name, out.anchor
                        ),
                    ));
                }
                "min" | "max" if owner == Ownership::Broadcast && !aggregate.context => {
                    return Err(error(
                        "GRAIN_VIOLATION",
                        format!(
                            "measure {} reduces a broadcast value; declare it a context reduction (\"context\": true) so equality is validated, or aggregate it from its original source",
                            aggregate.name
                        ),
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(())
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
/// Conservative bound for recursive typing on an ordinary 2 MiB host thread.
/// Check iteratively before expansion (which clones expressions) or validation.
pub(crate) const EXPRESSION_DEPTH: usize = 18;

fn expression_depth(e: &Expr, r: &Recipe) -> Result<()> {
    let mut pending = vec![(e, 0, Vec::<&str>::new())];
    while let Some((expr, depth, mut features)) = pending.pop() {
        if depth > EXPRESSION_DEPTH {
            return Err(error(
                "EXPRESSION_DEPTH",
                "expression exceeds the maximum depth of 18 (including feature references)",
            ));
        }
        if let Expr::Feature { id } = expr {
            // Leave cycles to the existing cycle diagnostic.
            if !features.contains(&id.as_str()) {
                if let Some(f) = r.features.iter().find(|f| f.id == *id) {
                    features.push(id);
                    pending.push((&f.expr, depth + 1, features));
                }
            }
        } else {
            for child in children(expr) {
                pending.push((child, depth + 1, features.clone()));
            }
        }
    }
    Ok(())
}
fn check_expression_depth(r: &Recipe) -> Result<()> {
    let mut roots: Vec<&Expr> = r.features.iter().map(|f| &f.expr).collect();
    roots.extend(r.populations.iter().filter_map(|p| p.filter.as_ref()));
    for o in &r.outputs {
        roots.extend(o.columns.iter().map(|c| &c.expr));
        roots.extend(o.eligibility.iter().chain(o.filter.iter()));
        for a in &o.aggregates {
            roots.push(&a.expr);
            roots.extend(a.filter.iter());
        }
        roots.extend(o.computed.iter().map(|c| &c.expr));
        for a in &o.allocations {
            roots.push(&a.weight);
            roots.extend(a.recipient_filter.iter());
        }
    }
    for root in roots {
        expression_depth(root, r)?;
    }
    Ok(())
}
fn static_report(r: &Recipe) -> Vec<Check> {
    if let Err(e) = check_expression_depth(r) {
        return vec![Check {
            id: "expressions".into(),
            status: "failed".into(),
            coverage: "iterative expression depth preflight; no source data read".into(),
            diagnostic: Some(e.with_check("expressions").completed()),
        }];
    }
    let r = &expand(r);
    let mut failed = false;
    STAGES
        .iter()
        .map(|(id, coverage, stage)| {
            if failed {
                return Check {
                    id: (*id).into(),
                    status: "not-run".into(),
                    coverage: "none; an earlier static check failed".into(),
                    diagnostic: None,
                };
            }
            let result = stage(r);
            failed = result.is_err();
            Check {
                id: (*id).into(),
                status: if failed { "failed" } else { "passed" }.into(),
                coverage: (*coverage).into(),
                diagnostic: result.err().map(|e| e.with_check(*id).completed()),
            }
        })
        .collect()
}
fn static_checks(r: &Recipe) -> Result<()> {
    check_expression_depth(r)?;
    let r = &expand(r);
    for (_, _, stage) in STAGES {
        stage(r)?;
    }
    Ok(())
}
/// `validate(recipe)`: version, reference, type, path, grain and capability
/// validation without opening sources. It never implies data correctness.
pub fn validate(r: &Recipe) -> Report {
    let mut checks = static_report(r);
    checks.push(Check {
        id: "data".into(),
        status: "not-run".into(),
        coverage: "none; static validation reads no source data".into(),
        diagnostic: None,
    });
    Report {
        valid: checks.iter().all(|c| c.status != "failed"),
        checks,
    }
}

// ---------------------------------------------------------------------------
// Explain.

#[derive(Default)]
struct Lineage {
    depends_on: BTreeSet<String>,
    origins: BTreeSet<(String, String, Vec<String>)>,
    operations: BTreeSet<String>,
    grain_transitions: Vec<Json>,
    unsupported: Vec<Json>,
}
fn op_name(e: &Expr) -> String {
    serde_json::to_value(e)
        .ok()
        .and_then(|v| v.get("op").and_then(Json::as_str).map(str::to_owned))
        .unwrap_or_default()
}
fn trace(e: &Expr, r: &Recipe, direct: bool, seen: &mut BTreeSet<String>, out: &mut Lineage) {
    out.operations.insert(op_name(e));
    match e {
        Expr::Field {
            source,
            field,
            path,
        } => {
            if direct {
                out.depends_on.insert(match declared_output(r, source) {
                    Some(read) => output_column_node(read, field),
                    None => format!("source:{source}/field:{field}"),
                });
                out.depends_on
                    .extend(path.iter().map(|p| format!("relationship:{p}")));
            }
            out.origins
                .insert((source.clone(), field.clone(), path.clone()));
            // A field reached along a to-one path is broadcast context from a
            // coarser record; it keeps that record's grain as its origin.
            let rels: Vec<_> = path
                .iter()
                .filter_map(|id| r.relationships.iter().find(|x| x.id == *id))
                .collect();
            if let (Some(first), true) = (
                rels.first(),
                !rels.is_empty() && rels.iter().all(|x| x.cardinality != Cardinality::OneToMany),
            ) {
                let transition = json!({
                    "from":format!("source:{source}"),"to":format!("source:{}",first.from),
                    "via":path.iter().map(|p| format!("relationship:{p}")).collect::<Vec<_>>(),
                    "operation":"broadcast",
                    "validated":"to-one lookup; unmatched or ambiguous candidates broadcast null with a status, never a selected value",
                    "additive":false,
                });
                if !out.grain_transitions.contains(&transition) {
                    out.grain_transitions.push(transition);
                }
            }
        }
        Expr::Feature { id } => {
            if direct {
                out.depends_on.insert(format!("feature:{id}"));
            }
            if seen.insert(id.clone()) {
                if let Some(f) = r.features.iter().find(|f| f.id == *id) {
                    trace(&f.expr, r, false, seen, out);
                }
            }
        }
        Expr::Aggregate {
            relationship,
            function,
            field,
            expr,
            ..
        } => {
            if direct {
                out.depends_on
                    .insert(format!("relationship:{relationship}"));
            }
            if let Some(e) = expr {
                // The fields it reads reach this grain through the reduction.
                let mut input = Lineage::default();
                trace(e, r, direct, &mut BTreeSet::new(), &mut input);
                out.depends_on.append(&mut input.depends_on);
                out.operations.append(&mut input.operations);
                out.unsupported.append(&mut input.unsupported);
                out.origins.extend(
                    input
                        .origins
                        .into_iter()
                        .map(|(source, field, _)| (source, field, vec![relationship.clone()])),
                );
            }
            if !AGGREGATES.contains(&function.as_str()) {
                out.unsupported.push(json!({
                    "code":"UNSUPPORTED_OPERATION","operation":function,
                    "reason":"aggregate function is not supported in format 0.1"
                }));
            }
            if let Some(rel) = r.relationships.iter().find(|x| x.id == *relationship) {
                if let Some(f) = field {
                    out.origins
                        .insert((rel.to.clone(), f.clone(), vec![relationship.clone()]));
                }
                out.grain_transitions.push(json!({
                    "from":format!("source:{}",rel.to),"to":format!("source:{}",rel.from),
                    "via":format!("relationship:{relationship}"),"function":function
                }));
            }
        }
        _ => {}
    }
    if let Expr::Aggregate { filter, .. } = e {
        // What it reduces is traced above.
        if let Some(filter) = filter {
            trace(filter, r, direct, seen, out);
        }
        return;
    }
    for child in children(e) {
        trace(child, r, direct, seen, out);
    }
}
fn expression_node(id: String, kind: &str, e: &Expr, r: &Recipe, all: &mut Vec<Json>) -> Json {
    let mut lineage = Lineage::default();
    trace(e, r, true, &mut BTreeSet::new(), &mut lineage);
    for item in &lineage.unsupported {
        let mut item = item.clone();
        item["node"] = json!(id);
        all.push(item);
    }
    json!({
        "id": id,
        "kind": kind,
        "type": expression_type(e, r).ok().flatten(),
        "depends_on": lineage.depends_on,
        "operations": lineage.operations,
        "measure_origins": lineage.origins.iter().map(|o| origin_json(r, o)).collect::<Vec<_>>(),
        "grain_transitions": lineage.grain_transitions,
        "unsupported": lineage.unsupported,
    })
}
/// A contributing source field with the grain it originates at and how it reached
/// the expression: `owned` (read directly), `broadcast` (along a to-one path) or
/// `aggregated` (reduced from a one-to-many detail collection).
fn origin_json(r: &Recipe, (s, f, p): &(String, String, Vec<String>)) -> Json {
    let grain = r.sources.iter().find(|x| x.id == *s).map(|x| &x.grain);
    let transition = match p
        .last()
        .and_then(|id| r.relationships.iter().find(|x| x.id == *id))
    {
        _ if declared_output(r, s).is_some() => Ownership::of_column(r, s, f).name(),
        _ if p.is_empty() => "owned",
        Some(rel) if rel.cardinality == Cardinality::OneToMany => "aggregated",
        _ => "broadcast",
    };
    json!({"source":anchor_node(r, s),"field":f,"path":p,"origin_grain":grain,"transition":transition})
}
fn origins(e: &Expr, r: &Recipe) -> Vec<Json> {
    let mut lineage = Lineage::default();
    trace(e, r, true, &mut BTreeSet::new(), &mut lineage);
    lineage.origins.iter().map(|o| origin_json(r, o)).collect()
}
/// Published columns of every output with their types and measure ownership:
/// the grain each value belongs to, the grain each contributing field originates
/// at, and how it got there.
pub fn output_schema(r: &Recipe) -> Json {
    let r = &expand(r);
    Json::Object(
        r.outputs
            .iter()
            .map(|out| (out.id.clone(), output_columns(r, out)))
            .collect(),
    )
}
fn output_columns(r: &Recipe, out: &Output) -> Json {
    let anchor_grain = r
        .sources
        .iter()
        .find(|s| s.id == out.anchor)
        .map(|s| s.grain.clone())
        .unwrap_or_default();
    let grouped = !out.aggregates.is_empty();
    let grain = if grouped {
        out.group_by.clone()
    } else {
        anchor_grain.clone()
    };
    let members = population_output(r, out);
    let column = |c: &Column, role: &str| {
        let mut column = json!({
            "name": c.name,
            "type": expression_type(&c.expr, r).ok().flatten(),
            "role": role,
            "ownership": ownership(&c.expr, r, &out.anchor, &mut BTreeSet::new()).name(),
            "grain": grain,
            "origins": origins(&c.expr, r),
        });
        if members {
            column["additive"] = json!(additive(r, out, c));
        }
        column
    };
    let mut columns = vec![];
    if grouped {
        for g in &out.group_by {
            if let Some(c) = out.columns.iter().find(|c| c.name == *g) {
                columns.push(column(c, "group_key"));
            }
        }
        for a in out.aggregates.iter().filter(|a| !a.hidden) {
            let input = line_scope(&a.expr, out, true).unwrap_or_else(|_| a.expr.clone());
            columns.push(json!({
                "name": a.name,
                "type": aggregate_type(a, r, out).ok().flatten(),
                "role": "aggregate",
                "function": a.function,
                "context_reduction": a.context,
                "input_filter": a.filter.is_some(),
                "ownership": "aggregated",
                "grain": grain,
                "input_grain": anchor_grain,
                "origins": origins(&input, r),
            }));
        }
        for c in &out.computed {
            let value = computed_scope(c, r, out, true).unwrap_or_else(|_| c.expr.clone());
            columns.push(json!({
                "name": c.name,
                "type": computed_type(c, r, out).ok().flatten(),
                "role": "computed",
                "ownership": "aggregated",
                "grain": grain,
                "origins": origins(&value, r),
            }));
        }
    } else {
        for c in &out.columns {
            columns.push(column(c, "column"));
        }
        for a in &out.allocations {
            columns.push(allocation_column(r, a, &grain));
        }
    }
    columns.push(json!({"name":"_status","type":{"kind":"string"},"role":"status","grain":grain}));
    if !grouped {
        columns
            .push(json!({"name":"_reason","type":{"kind":"string"},"role":"reason","grain":grain}));
    }
    if out.detail && !grouped {
        columns
            .push(json!({"name":"_parent","type":{"kind":"string"},"role":"parent","grain":grain}));
    }
    let line_inputs: Vec<_> = out
        .columns
        .iter()
        .filter(|c| grouped && !out.group_by.contains(&c.name))
        .map(|c| &c.name)
        .collect();
    let mut schema = json!({
        "anchor": anchor_node(r, &out.anchor),
        "anchor_grain": anchor_grain,
        "grain": grain,
        "grouped": grouped,
        "columns": columns,
        "line_inputs": line_inputs,
    });
    if members {
        schema["anchor"] = json!(format!("population:{}", out.anchor));
        schema["population"] = json!(format!("population:{}", out.anchor));
    }
    schema
}
/// A population-output column is additive when it is numeric and owned by the
/// member; broadcast context and constants are excluded from totals.
pub(crate) fn additive(r: &Recipe, out: &Output, c: &Column) -> bool {
    matches!(
        expression_type(&c.expr, r),
        Ok(Some(Type::Int64 | Type::Decimal))
    ) && ownership(&c.expr, r, &out.anchor, &mut BTreeSet::new()) == Ownership::Owned
}
/// Schema of an allocated column: owned by the recipient through allocation,
/// originating at the quantity source's partition grain.
fn allocation_column(r: &Recipe, a: &Allocation, grain: &[String]) -> Json {
    json!({
        "name": a.name,
        "type": Type::Decimal,
        "role": "allocation",
        "ownership": "allocated",
        "additive": true,
        "grain": grain,
        "partition": a.partition,
        "residual": a.residual,
        "origins": [{
            "source": format!("source:{}", a.quantity.source),
            "field": a.quantity.field,
            "path": [a.via],
            "origin_grain": r.sources.iter().find(|s| s.id == a.quantity.source).map(|s| &s.grain),
            "transition": "allocated",
        }],
    })
}
fn sorted<'a, T>(items: &'a [T], id: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let mut items: Vec<_> = items.iter().collect();
    items.sort_by(|a, b| id(a).cmp(id(b)));
    items
}
/// Logical explanation with stable declaration IDs. It never opens sources,
/// runs data checks or claims a cost optimum.
pub fn explain(declared: &Recipe) -> Json {
    if let Err(e) = check_expression_depth(declared) {
        return json!({"valid": false, "diagnostic": e.completed()});
    }
    let r = &expand(declared);
    let mut nodes = vec![];
    let mut unsupported = vec![];
    for s in sorted(&r.sources, |s| &s.id) {
        if population(r, &s.id).is_some() || declared_output(r, &s.id).is_some() {
            continue;
        }
        let mut scan = json!({
            "id": format!("source:{}", s.id),
            "kind": "scan",
            "placement": "local",
            "fields": s.projection.fields.iter().map(|(name, f)| json!({"id":format!("source:{}/field:{name}",s.id),"path":f.path,"type":f.data_type,"nullable":f.nullable})).collect::<Vec<_>>(),
            "identity": s.identity,
            "grain": s.grain,
            "estimates": {"rows":null,"bytes":null,"status":"unknown"},
        });
        if !s.unique.is_empty() {
            scan["unique"] = json!(
                s.unique
                    .iter()
                    .map(|u| json!({
                        "id": format!("source:{}/unique:{}", s.id, u.id),
                        "name": u.id,
                        "keys": u.keys,
                        "null_policy": "nulls_distinct",
                    }))
                    .collect::<Vec<_>>()
            );
        }
        nodes.push(scan);
    }
    for p in sorted(&r.populations, |p| &p.id) {
        nodes.push(population_node(r, p, &mut unsupported));
    }
    for rel in sorted(&r.relationships, |x| &x.id) {
        let mut depends_on =
            BTreeSet::from([format!("source:{}", rel.from), format!("source:{}", rel.to)]);
        let keys: Vec<_> = rel
            .from_keys
            .iter()
            .zip(&rel.to_keys)
            .map(|(from, to)| {
                let (via, terminal) = key_path(r, &rel.from, from);
                for id in &via {
                    depends_on.insert(format!("relationship:{id}"));
                }
                json!({"from":from,"to":to,"via":via,"field":terminal})
            })
            .collect();
        let range_keys: Vec<_> = rel
            .range_keys
            .iter()
            .map(|rk| {
                let (via, terminal) = key_path(r, &rel.from, &rk.value);
                for id in &via {
                    depends_on.insert(format!("relationship:{id}"));
                }
                let predicate = match rk.bounds {
                    RangeBounds::HalfOpen => {
                        format!(
                            "{} <= {} < {}; null bounds are open-ended",
                            rk.lower, rk.value, rk.upper
                        )
                    }
                    RangeBounds::Inclusive => {
                        format!(
                            "{} <= {} <= {}; null bounds are open-ended",
                            rk.lower, rk.value, rk.upper
                        )
                    }
                    RangeBounds::UpperInclusive => {
                        format!(
                            "{} < {} <= {}; null bounds are open-ended",
                            rk.lower, rk.value, rk.upper
                        )
                    }
                    RangeBounds::Exclusive => {
                        format!(
                            "{} < {} < {}; null bounds are open-ended",
                            rk.lower, rk.value, rk.upper
                        )
                    }
                };
                json!({
                    "value": rk.value,
                    "via": via,
                    "field": terminal,
                    "lower": rk.lower,
                    "upper": rk.upper,
                    "bounds": rk.bounds,
                    "predicate": predicate,
                })
            })
            .collect();
        nodes.push(json!({
            "id": format!("relationship:{}", rel.id),
            "kind": if rel.cardinality == Cardinality::OneToMany { "detail" } else { "checked_lookup" },
            "from": format!("source:{}", rel.from),
            "to": format!("source:{}", rel.to),
            "keys": keys,
            "cardinality": rel.cardinality,
            "validity": rel.validity.as_ref().map(|v| json!({"date":v.date,"valid_from":v.valid_from,"valid_to":v.valid_to,"predicate":"valid_from <= date < valid_to; null valid_to is open-ended"})),
            "strict": rel.strict,
            "depends_on": depends_on,
        }));
        if !range_keys.is_empty() {
            if let Some(node) = nodes.last_mut() {
                node["range_keys"] = json!(range_keys);
            }
        }
        if let (Some(pm), Some(node)) = (&rel.period, nodes.last_mut()) {
            node["period"] = json!({"key": pm.key, "date": pm.date, "derive": "calendar_month",
                "rule": "the member's period equals the calendar month (YYYY-MM) of the date as recorded; dates are business-local and never converted between time zones"});
        }
    }
    for f in sorted(&r.features, |f| &f.id) {
        nodes.push(expression_node(
            format!("feature:{}", f.id),
            "feature",
            &f.expr,
            r,
            &mut unsupported,
        ));
    }
    for out in sorted(&r.outputs, |o| &o.id) {
        let base = format!("output:{}", out.id);
        let anchor_grain = r
            .sources
            .iter()
            .find(|s| s.id == out.anchor)
            .map(|s| s.grain.clone())
            .unwrap_or_default();
        let grouped = !out.aggregates.is_empty();
        let mut stages = vec![];
        for (name, predicate) in [("eligibility", &out.eligibility), ("filter", &out.filter)] {
            if let Some(p) = predicate {
                // Lineage of output-column references is the lineage of their values.
                let (lineage, applies) = match (name, grouped) {
                    ("eligibility", true) => (Ok(p.clone()), "before_grouping"),
                    ("eligibility", false) => (Ok(p.clone()), "population_eligibility"),
                    (_, true) => (group_scope(p, r, out, true), "after_grouping"),
                    _ if population_output(r, out) => {
                        (line_scope(p, out, true), "after_allocation")
                    }
                    _ => (line_scope(p, out, true), "final_selection"),
                };
                let mut node = expression_node(
                    format!("{base}/{name}"),
                    "population_stage",
                    &lineage.unwrap_or_else(|_| p.clone()),
                    r,
                    &mut unsupported,
                );
                node["applies"] = json!(applies);
                node["retains"] = json!(if applies == "after_allocation" {
                    "member rows where the predicate is true; it runs after allocation and never changes shares or the recipients in any denominator"
                } else if applies == "after_grouping" {
                    "group rows where the predicate is true; it changes no measure and no group population"
                } else {
                    "rows where the predicate is true; false and unknown are excluded"
                });
                stages.push(node["id"].clone());
                nodes.push(node);
            }
        }
        let mut columns = vec![];
        for c in &out.columns {
            let node = expression_node(
                format!("{base}/column:{}", c.name),
                "column",
                &c.expr,
                r,
                &mut unsupported,
            );
            columns.push(node["id"].clone());
            nodes.push(node);
        }
        let mut transitions = vec![];
        for a in &out.aggregates {
            let mut node = expression_node(
                format!("{base}/aggregate:{}", a.name),
                "grouped_aggregate",
                &line_scope(&a.expr, out, true).unwrap_or_else(|_| a.expr.clone()),
                r,
                &mut unsupported,
            );
            node["type"] = json!(aggregate_type(a, r, out).ok().flatten());
            node["function"] = json!(a.function);
            node["context_reduction"] = json!(a.context);
            if a.hidden {
                node["hidden"] = json!(true);
            }
            node["input_grain"] = json!(anchor_grain);
            node["grain"] = json!(out.group_by);
            if let Some(p) = &a.filter {
                let mut filter = expression_node(
                    format!("{base}/aggregate:{}/filter", a.name),
                    "aggregate_input_filter",
                    &line_scope(p, out, true).unwrap_or_else(|_| p.clone()),
                    r,
                    &mut unsupported,
                );
                filter["applies"] = json!("before_grouping");
                filter["retains"] = json!(
                    "lines where the predicate is true contribute to this measure only; the group population is unchanged"
                );
                node["input_filter"] = filter;
            }
            if !AGGREGATES.contains(&a.function.as_str()) {
                let item = json!({"node":node["id"],"code":"UNSUPPORTED_OPERATION","operation":a.function,"reason":"aggregate function is not supported in format 0.1"});
                node["unsupported"]
                    .as_array_mut()
                    .unwrap()
                    .push(item.clone());
                unsupported.push(item);
            }
            columns.push(node["id"].clone());
            nodes.push(node);
        }
        for c in &out.computed {
            let mut node = expression_node(
                format!("{base}/computed:{}", c.name),
                "computed_column",
                &computed_scope(c, r, out, true).unwrap_or_else(|_| c.expr.clone()),
                r,
                &mut unsupported,
            );
            node["type"] = json!(computed_type(c, r, out).ok().flatten());
            node["applies"] = json!("after_grouping");
            node["grain"] = json!(out.group_by);
            columns.push(node["id"].clone());
            nodes.push(node);
        }
        if !out.aggregates.is_empty() {
            transitions.push(json!({"from":anchor_grain,"to":out.group_by,"operation":"group_by"}));
        }
        for a in &out.allocations {
            let node = allocation_node(r, out, a, &mut unsupported);
            columns.push(node["id"].clone());
            nodes.push(node);
        }
        let mut node = json!({
            "id": base,
            "kind": "output",
            "anchor": anchor_node(r, &out.anchor),
            "anchor_grain": anchor_grain,
            "grain": if out.aggregates.is_empty() { json!(anchor_grain) } else { json!(out.group_by) },
            "grain_transitions": transitions,
            "population_stages": stages,
            "columns": columns,
            "schema": output_columns(r, out),
            "detail": out.detail,
            "output_order": "unspecified",
        });
        if population_output(r, out) {
            node["anchor"] = json!(format!("population:{}", out.anchor));
            node["population"] = json!(format!("population:{}", out.anchor));
            node["completeness"] = completeness(r, out);
        }
        nodes.push(node);
    }
    json!({
        "recipe": {"name": r.name, "format_version": r.format_version, "hash": declared.hash().ok()},
        "validation": validate(declared),
        "placement": "local",
        "estimates": {"rows": null, "bytes": null, "status": "unknown"},
        "data_checks": "not-run",
        "output_order": "unspecified",
        "nodes": nodes,
        "output_schema": output_schema(r),
        "unsupported": unsupported,
    })
}

// ---------------------------------------------------------------------------
// Portable document identity, persistence and bundling.

impl Recipe {
    /// Bundle one of this recipe's own declarations with its content hash.
    pub fn bundle_definition(&mut self, id: &str, provenance: Option<String>) -> Result<()> {
        let content = declaration(self, id).ok_or_else(|| error("MISSING_REFERENCE", id))?;
        self.bundled_definitions.insert(
            id.to_string(),
            BundledDefinition {
                content_hash: content_hash(&content),
                content,
                provenance,
            },
        );
        Ok(())
    }

    /// Copy a catalog declaration into this recipe and bundle it, so the saved
    /// document is self-contained. A name already used by different content
    /// requires an explicit `alias`; identical content is idempotent.
    pub fn bundle_from(&mut self, catalog: &Catalog, id: &str, alias: Option<&str>) -> Result<()> {
        let name = alias.unwrap_or(id);
        if name.is_empty() {
            return Err(error("DUPLICATE_ID", "alias must be nonempty"));
        }
        enum Item {
            Source(Source),
            Relationship(Relationship),
            Feature(Feature),
        }
        let item = if let Some(s) = catalog.sources.iter().find(|s| s.id == id) {
            let mut s = s.clone();
            s.id = name.into();
            Item::Source(s)
        } else if let Some(x) = catalog.relationships.iter().find(|x| x.id == id) {
            let mut x = x.clone();
            x.id = name.into();
            Item::Relationship(x)
        } else if let Some(f) = catalog.features.iter().find(|f| f.id == id) {
            let mut f = f.clone();
            f.id = name.into();
            Item::Feature(f)
        } else {
            return Err(error(
                "MISSING_REFERENCE",
                format!("catalog {} has no declaration {id}", catalog.name),
            ));
        };
        let content = match &item {
            Item::Source(x) => serde_json::to_value(x),
            Item::Relationship(x) => serde_json::to_value(x),
            Item::Feature(x) => serde_json::to_value(x),
        }
        .map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        let taken = declaration(self, name).is_some() || self.outputs.iter().any(|o| o.id == name);
        if taken {
            if declaration(self, name).as_ref() == Some(&content) {
                return Ok(());
            }
            return Err(error(
                "NAME_CONFLICT",
                format!(
                    "{name} is already declared with different content; bundle it under an explicit alias"
                ),
            ));
        }
        let provenance = format!(
            "catalog {}{} declaration {id}",
            catalog.name,
            catalog
                .revision
                .as_ref()
                .map(|r| format!(" revision {r}"))
                .unwrap_or_default()
        );
        no_machine_paths(&json!(provenance), "catalog provenance")?;
        match item {
            Item::Source(x) => self.sources.push(x),
            Item::Relationship(x) => self.relationships.push(x),
            Item::Feature(x) => self.features.push(x),
        }
        self.bundled_definitions.insert(
            name.to_string(),
            BundledDefinition {
                content_hash: content_hash(&content),
                content,
                provenance: Some(provenance),
            },
        );
        Ok(())
    }

    /// Load a `.iresiphi` document: exact UTF-8 JSON, no duplicate object keys,
    /// no unknown properties, and complete static validation before any binding.
    pub fn from_json(text: &str) -> Result<Self> {
        serde_json::from_str::<UniqueKeys>(text).map_err(|e| {
            let message = e.to_string();
            if message.contains(DUPLICATE_KEY) {
                error("DUPLICATE_KEY", message)
            } else {
                crate::recipe_fault::not_json(&e)
            }
        })?;
        let value: Json =
            serde_json::from_str(text).map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        deferred(&value, "")?;
        let r: Self = serde_json::from_str(text)
            .map_err(|e| crate::recipe_fault::not_a_recipe(&value, &e))?;
        static_checks(&r)?;
        Ok(r)
    }
    pub fn to_json(&self) -> Result<String> {
        static_checks(self)?;
        serde_json::to_string(self).map_err(|e| error("INVALID_RECIPE", e.to_string()))
    }
    /// Canonical semantic content: annotations removed, ID-keyed declaration
    /// lists ordered by ID (their order is not significant), capabilities as a
    /// sorted set, and numeric literals in canonical tagged text. All other
    /// arrays keep their order.
    pub fn canonical_json(&self) -> Result<String> {
        static_checks(self)?;
        let mut value =
            serde_json::to_value(self).map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        let root = value.as_object_mut().expect("recipe is an object");
        root.remove("annotations");
        for key in ["sources", "relationships", "features", "outputs"] {
            if let Some(Json::Array(items)) = root.get_mut(key) {
                items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            }
        }
        if let Some(Json::Array(items)) = root.get_mut("required_capabilities") {
            items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            items.dedup();
        }
        normalize_literals(&mut value);
        Ok(canonical_json(&value))
    }
    /// SHA-256 (lowercase hex) of [`Recipe::canonical_json`].
    pub fn hash(&self) -> Result<String> {
        Ok(sha256_hex(&self.canonical_json()?))
    }
}

/// Lowercase hexadecimal encoding of a digest.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Bound validation and explain.

fn unreadable(cause: &std::io::Error, source: &str) -> Error {
    error("SOURCE_ACCESS", crate::adapters::unreadable(cause))
        .with_subject(format!("source:{source}"))
}
/// Every file is for a source the recipe has. A file under another name would
/// never be read, and the caller would not know.
pub(crate) fn check_files_have_sources(recipe: &Recipe, bindings: &Bindings) -> Result<()> {
    let sources: Vec<&str> = recipe.sources.iter().map(|s| s.id.as_str()).collect();
    let Some(unknown) = bindings
        .keys()
        .find(|name| !sources.contains(&name.as_str()))
    else {
        return Ok(());
    };
    let hint = known_names(unknown, &sources);
    Err(error(
        "UNKNOWN_SOURCE",
        format!("a file is given for {unknown}, and the recipe has no such source; {hint}"),
    ))
}
/// What to say after refusing the name `unknown`: the name it is close to, or every
/// name there is.
pub(crate) fn known_names(unknown: &str, known: &[&str]) -> String {
    let closest = known
        .iter()
        .map(|name| (edits(unknown, name), name))
        .min()
        .filter(|(edits, name)| edits * 2 <= name.chars().count());
    match closest {
        Some((_, name)) => format!("did you mean {name}?"),
        None => format!("it has {}", known.join(", ")),
    }
}
/// How many characters to insert, remove or replace to turn `a` into `b`.
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replaced = diagonal + usize::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = replaced.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}
fn bound_feasibility(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    inspect: bool,
) -> Result<()> {
    check_files_have_sources(recipe, bindings)?;
    // Say which file is missing before saying that none may be read.
    for source in &recipe.sources {
        if !bindings.contains_key(&source.id) {
            return Err(error(
                "MISSING_BINDING",
                format!("missing binding {}", source.id),
            ));
        }
    }
    if policy.allowed_read_roots.is_empty() {
        return Err(error("POLICY_DENIED", "no allowed read roots"));
    }
    crate::sink::check_spill_directory(policy, "validation")?;
    if inspect && let Some(directory) = &policy.spill_directory {
        crate::sink::open_spill_directory(directory, policy).map_err(|mut e| {
            e.phase = "validation".into();
            e
        })?;
    }
    // A placement the policy requires but the plan cannot give is infeasible
    // before any source is opened.
    crate::placement::plan(recipe, bindings, policy)?;
    for source in &recipe.sources {
        let binding = &bindings[&source.id];
        if !["json", "csv", "xlsx", "sqlite"].contains(&binding.adapter.as_str()) {
            return Err(error("UNSUPPORTED_ADAPTER", &binding.adapter));
        }
        if !binding.path.is_absolute()
            || binding
                .path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(error(
                "POLICY_DENIED",
                "bound source path must be absolute and contain no parent traversal",
            ));
        }
        policy
            .allowed_read_roots
            .iter()
            .find(|root| root.is_absolute() && binding.path.starts_with(root))
            .ok_or_else(|| error("POLICY_DENIED", "source outside allowed read roots"))?;
        if inspect {
            let mut current = std::path::PathBuf::new();
            for part in binding.path.components() {
                current.push(part.as_os_str());
                let metadata =
                    std::fs::symlink_metadata(&current).map_err(|e| unreadable(&e, &source.id))?;
                if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                    return Err(error("POLICY_DENIED", "source path contains symlink"));
                }
            }
            let metadata =
                std::fs::metadata(&binding.path).map_err(|e| unreadable(&e, &source.id))?;
            if !metadata.is_file() {
                return Err(error("SOURCE_ACCESS", "source must be a file"));
            }
            if metadata.len() > policy.limits.file_bytes as u64 {
                return Err(error(
                    "RESOURCE_LIMIT",
                    "encoded source exceeds file budget",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &std::fs::Metadata) -> bool {
    false
}
/// Data-check categories reported by full bound validation, with the run
/// diagnostic codes that establish a failure in each category.
const DATA_CHECKS: [(&str, &[&str]); 4] = [
    (
        "data.types",
        &[
            "INVALID_VALUE",
            "INVALID_DECIMAL",
            "PRECISION_OVERFLOW",
            "INVALID_DATE",
            "TYPE_MISMATCH",
            "NULL_REQUIRED",
            "UNKNOWN_PATH",
            "INVALID_JSON",
            "DUPLICATE_JSON_KEY",
            "INVALID_CSV",
            "INVALID_XLSX",
            "INVALID_SQLITE",
            "XLSX_QUANTIZATION_REQUIRED",
            "XLSX_CELL_ERROR",
            "FORMULA_CACHE_MISSING",
        ],
    ),
    ("data.identity", &["NULL_IDENTITY", "DUPLICATE_IDENTITY"]),
    ("data.relationships", &["CARDINALITY_VIOLATION"]),
    ("data.rate_validity", &["INVALID_INTERVAL"]),
];
/// `validate(recipe, bindings, policy)`. With `data_checks = "none"` (the
/// default) it adds binding/access feasibility without reading file contents;
/// `"full"` scans every selected source population. There is no sampled mode.
pub fn validate_bound(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    data_checks: &str,
) -> Report {
    let never = std::sync::atomic::AtomicBool::new(false);
    validate_bound_with_cancel(recipe, bindings, policy, data_checks, &never)
}
/// [`validate_bound`] whose `"full"` data checks run under `cancel`. A
/// cancelled run leaves the report invalid: the `data` check is `"cancelled"`
/// with the run's `CANCELLED` diagnostic and every `data.*` check is
/// `"not-run"`. Modes that do not execute never read `cancel`.
pub fn validate_bound_with_cancel<C: Cancellation + ?Sized>(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    data_checks: &str,
    cancel: &C,
) -> Report {
    let mut report = validate(recipe);
    if !report.valid {
        return report;
    }
    if !["none", "full"].contains(&data_checks) {
        report.valid = false;
        report.checks.push(Check {
            id: "data_mode".into(),
            status: "failed".into(),
            coverage: "requested mode".into(),
            diagnostic: Some(error(
                "UNSUPPORTED_OPERATION",
                "data_checks accepts none or full; there is no sampled mode",
            )),
        });
        return report;
    }
    let feasibility = bound_feasibility(recipe, bindings, policy, true)
        .map_err(|e| e.with_check("access").completed());
    report.valid = feasibility.is_ok();
    report.checks.push(Check {
        id: "access".into(),
        status: if feasibility.is_ok() {
            "passed"
        } else {
            "failed"
        }
        .into(),
        coverage: "declared bindings and local file metadata; file contents not scanned".into(),
        diagnostic: feasibility.err(),
    });
    if !report.valid {
        return report;
    }
    // Only a full check honours the token: the other modes never execute.
    let never = std::sync::atomic::AtomicBool::new(false);
    let schema_cancel = if data_checks == "full" {
        cancel.flag()
    } else {
        &never
    };
    let schema =
        crate::adapters::inspect_schemas_with_cancel(recipe, bindings, policy, schema_cancel);
    let schema_cancelled = schema.as_ref().is_err_and(|e| e.code == "CANCELLED")
        && schema_cancel.load(std::sync::atomic::Ordering::Acquire);
    report.valid = schema.is_ok();
    report.checks.push(Check {
        id: "source_schema".into(),
        status: match &schema {
            Ok(_) => "passed",
            Err(_) if schema_cancelled => "cancelled",
            Err(_) => "failed",
        }
        .into(),
        coverage: match &schema {
            Ok(n) => format!(
                "{n} bound sources: CSV headers, XLSX sheets and header rows, JSON array and required header pointers; no records decoded"
            ),
            Err(_) if schema_cancelled => "incomplete; cancelled before every source was inspected".into(),
            Err(_) => "incomplete; stopped at the first schema mismatch".into(),
        },
        diagnostic: schema.err().map(Error::completed),
    });
    // A cancelled inspection still reaches the run below, which sees the token
    // before reading any source and reports the data checks as cancelled.
    if !report.valid && !schema_cancelled {
        return report;
    }
    if data_checks == "full" {
        let run = crate::engine::ExecutionContext::default().run(recipe, bindings, policy, cancel);
        let passed = run.status == "succeeded" || run.status == "succeeded_with_unresolved";
        let cancelled = run.status == "cancelled";
        let diagnostic = run.diagnostics.into_iter().find(|d| d.severity == "error");
        let rows = &run.manifest["source_rows"];
        report.valid = passed;
        report.checks.retain(|c| c.id != "data");
        report.checks.push(Check {
            id: "data".into(),
            status: if passed {
                "passed"
            } else if cancelled {
                "cancelled"
            } else {
                "failed"
            }
            .into(),
            coverage: if passed {
                format!("complete selected materialization and required execution checks; source rows {rows}")
            } else if cancelled {
                "incomplete; cancelled before the run finished".into()
            } else {
                "incomplete; stopped at first failure".into()
            },
            diagnostic: diagnostic.clone(),
        });
        let failed_category = diagnostic.as_ref().and_then(|d| {
            DATA_CHECKS
                .iter()
                .find(|(_, codes)| codes.contains(&d.code.as_str()))
                .map(|(id, _)| *id)
        });
        for (id, _) in DATA_CHECKS {
            let (status, coverage, diagnostic) = if passed {
                (
                    "passed",
                    run.manifest["check_results"]
                        .as_array()
                        .and_then(|checks| checks.iter().find(|check| check["id"] == id))
                        .and_then(|check| check["coverage"].as_str())
                        .unwrap_or(
                            "complete selected materialization; see source placement coverage",
                        )
                        .to_string(),
                    None,
                )
            } else if failed_category == Some(id) {
                (
                    "failed",
                    "incomplete; run stopped at the first failure".into(),
                    diagnostic.clone(),
                )
            } else {
                (
                    "not-run",
                    "incomplete; run stopped before this check completed".into(),
                    None,
                )
            };
            report.checks.push(Check {
                id: id.into(),
                status: status.into(),
                coverage,
                diagnostic,
            });
        }
    }
    report
}
/// Describe bound placement without opening source files or performing data checks.
pub fn explain_bound(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Json {
    let mut explanation = explain(recipe);
    let feasibility = bound_feasibility(recipe, bindings, policy, false);
    // With a lenient copy of the policy the plan always resolves, so explain can
    // still show each placement and reason when the real policy is infeasible.
    let mut lenient = policy.clone();
    if lenient.placement == Placement::RequireSource {
        lenient.placement = Placement::PreferSource;
    }
    let mut plan = crate::placement::plan(recipe, bindings, &lenient).unwrap_or_default();
    for decision in &mut plan.decisions {
        decision["policy"] = json!(policy.placement);
    }
    let shared_json = crate::adapters::nested_owners(recipe, bindings);
    explanation["bound"] = json!({
        "feasible": feasibility.is_ok(),
        "diagnostic": feasibility.err(),
        "budgets": policy.limits,
        "reads": recipe.sources.iter().map(|source| json!({
            "source": format!("source:{}", source.id),
            "adapter": bindings.get(&source.id).map(|b| &b.adapter),
            "capabilities": bindings.get(&source.id).map(|b| crate::adapters::adapter_capabilities(&b.adapter,shared_json.contains_key(b.path.as_os_str().as_encoded_bytes()))),
            "location": "local",
            "scan": if let Some(transfer) = plan.transfers.get(&source.id) { format!("reduced at the source to keys transferred from `{}`", transfer.from) } else if let Some(from) = plan.reductions.get(&source.id) { format!("reduced at the source to keys of `{from}`") } else if plan.pushed.contains_key(&source.id) { "filtered at the source".into() } else { "every record".into() },
            "rows": null,
            "bytes": null,
            "estimate_status": "unknown",
        })).collect::<Vec<_>>(),
        "transfers": plan.transfer_records,
        "placement": {"policy": policy.placement, "transfers": policy.transfers, "operations": plan.decisions},
        "source_access": "not-run",
        "data_checks": "not-run",
    });
    explanation
}

// ---------------------------------------------------------------------------
// Explicit populations and allocation. The contract is in docs/spec/slice-2.md.

/// The population declared with `id`, if any.
pub(crate) fn population<'a>(r: &'a Recipe, id: &str) -> Option<&'a Population> {
    r.populations.iter().find(|p| p.id == id)
}
/// True when `out` anchors at an explicit population.
pub(crate) fn population_output(r: &Recipe, out: &Output) -> bool {
    population(r, &out.anchor).is_some()
}
/// The output declared with `id`, if any.
pub(crate) fn declared_output<'a>(r: &'a Recipe, id: &str) -> Option<&'a Output> {
    r.outputs.iter().find(|o| o.id == id)
}
/// The node ID of a source, or of the output whose rows are read as one.
fn anchor_node(r: &Recipe, id: &str) -> String {
    let kind = declared_output(r, id).map_or("source", |_| "output");
    format!("{kind}:{id}")
}
/// The explain node that makes one column of an output's rows.
fn output_column_node(out: &Output, name: &str) -> String {
    let kind = if out.allocations.iter().any(|a| a.name == name) {
        "allocation"
    } else if out.computed.iter().any(|c| c.name == name) {
        "computed"
    } else if out.aggregates.iter().any(|a| a.name == name) {
        "aggregate"
    } else {
        "column"
    };
    format!("output:{}/{kind}:{name}", out.id)
}
/// The columns of an output's rows that a later output may read, in result order.
pub(crate) fn finished_columns(out: &Output) -> Vec<&str> {
    if out.aggregates.is_empty() {
        let columns = out.columns.iter().map(|c| c.name.as_str());
        let allocations = out.allocations.iter().map(|a| a.name.as_str());
        columns.chain(allocations).collect()
    } else {
        let keys = out.group_by.iter().map(String::as_str);
        let measures = out.aggregates.iter().filter(|a| !a.hidden);
        keys.chain(measures.map(|a| a.name.as_str()))
            .chain(out.computed.iter().map(|c| c.name.as_str()))
            .collect()
    }
}
/// The rows of `out` as a source for a later output. A field's `path` holds its
/// [`Ownership`], which an output's rows have no other use for. A column whose
/// type is wrong is left out: checking `out` itself reports it first.
fn output_rows(r: &Recipe, out: &Output) -> Source {
    let grouped = !out.aggregates.is_empty();
    let owner = |e: &Expr| ownership(e, r, &out.anchor, &mut BTreeSet::new());
    let column = |name: &str| out.columns.iter().find(|c| c.name == name);
    let in_group = |name: &str| match out.aggregates.iter().find(|a| a.name == name) {
        Some(a) if a.context => Ownership::Broadcast,
        Some(_) => Ownership::Owned,
        None => column(name).map_or(Ownership::Constant, |c| owner(&c.expr)),
    };
    let typed = |name: &str| -> Result<(Option<Type>, Ownership)> {
        if out.allocations.iter().any(|a| a.name == name) {
            return Ok((Some(Type::Decimal), Ownership::Owned));
        }
        if grouped {
            if let Some(c) = out.computed.iter().find(|c| c.name == name) {
                let read = |_: &str, name: &str, _: &[String]| in_group(name);
                let owner = combined_ownership(&c.expr, r, &read, &mut BTreeSet::new());
                return Ok((computed_type(c, r, out)?, owner));
            }
            if let Some(a) = out.aggregates.iter().find(|a| a.name == name) {
                return Ok((aggregate_type(a, r, out)?, in_group(name)));
            }
        }
        let c = column(name).ok_or_else(|| error("MISSING_REFERENCE", name))?;
        Ok((expression_type(&c.expr, r)?, owner(&c.expr)))
    };
    let fields = finished_columns(out)
        .into_iter()
        .filter_map(|name| {
            let (data_type, owner) = typed(name).ok()?;
            let rows = Field {
                path: owner.name().into(),
                data_type: data_type.unwrap_or(Type::String),
                nullable: true,
                header: false,
            };
            Some((name.to_owned(), rows))
        })
        .collect();
    let grain = if grouped {
        out.group_by.clone()
    } else {
        source(r, &out.anchor)
            .map(|s| s.grain.clone())
            .unwrap_or_default()
    };
    Source {
        id: out.id.clone(),
        projection: Projection {
            each: Vec::new(),
            array: None,
            fields,
        },
        identity: grain.clone(),
        grain,
        unique: Vec::new(),
    }
}
/// A copy of `r` in which each population is also a source: the recipient's
/// fields plus the period field, with the recipient identity and grain extended
/// by the period. Relationships, expressions and outputs then address members
/// the same way they address any source. The rows of an output that another output
/// reads are a source in the same way. Never serialized: canonical JSON and
/// hashes come from the declared recipe.
pub(crate) fn expand(r: &Recipe) -> Recipe {
    let mut expanded = r.clone();
    for p in &r.populations {
        let recipients = r.sources.iter().find(|s| s.id == p.recipients);
        let mut fields = recipients
            .map(|s| s.projection.fields.clone())
            .unwrap_or_default();
        fields.insert(
            p.period.field.clone(),
            Field {
                path: String::new(),
                data_type: Type::String,
                nullable: false,
                header: false,
            },
        );
        let extend = |keys: Option<&Vec<String>>| {
            let mut keys = keys.cloned().unwrap_or_default();
            keys.push(p.period.field.clone());
            keys
        };
        expanded.sources.push(Source {
            id: p.id.clone(),
            projection: Projection {
                each: Vec::new(),
                array: None,
                fields,
            },
            identity: extend(recipients.map(|s| &s.identity)),
            grain: extend(recipients.map(|s| &s.grain)),
            unique: Vec::new(),
        });
    }
    // In declared order, so an output reads what the ones before it finished.
    let read: BTreeSet<&String> = r.outputs.iter().map(|o| &o.anchor).collect();
    for out in r.outputs.iter().filter(|o| read.contains(&o.id)) {
        let rows = output_rows(&expanded, out);
        expanded.sources.push(rows);
    }
    expanded
}
/// `YYYY-MM` with a month from 01 to 12.
pub(crate) fn calendar_month(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 7
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_digit())
        && matches!(text[5..].parse::<u8>(), Ok(1..=12))
}
/// A recipient filter reads recipient fields only: no paths, no aggregates.
fn recipient_predicate(
    e: &Expr,
    r: &Recipe,
    recipients: &str,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    match e {
        Expr::Field { source, path, .. } => {
            if source != recipients || !path.is_empty() {
                return Err(error(
                    "INVALID_PATH",
                    format!(
                        "a population filter reads only fields of its recipient source {recipients}"
                    ),
                ));
            }
        }
        Expr::Aggregate { .. } => {
            return Err(error(
                "INVALID_PATH",
                "a population filter cannot aggregate; it selects recipient records",
            ));
        }
        Expr::Feature { id } => {
            if seen.insert(id.clone()) {
                if let Some(f) = r.features.iter().find(|f| f.id == *id) {
                    recipient_predicate(&f.expr, r, recipients, seen)?;
                }
            }
        }
        _ => {
            for child in children(e) {
                recipient_predicate(child, r, recipients, seen)?;
            }
        }
    }
    Ok(())
}
fn invalid_population(message: impl Into<String>) -> Error {
    error("INVALID_POPULATION", message)
}
fn invalid_allocation(message: impl Into<String>) -> Error {
    error("INVALID_ALLOCATION", message)
}
/// Population declarations: recipients, period set and recipient filter.
fn check_populations(r: &Recipe) -> Result<()> {
    for p in &r.populations {
        let period_source = p.period.from.as_ref().map(|from| &from.source);
        for id in std::iter::once(&p.recipients).chain(period_source) {
            if declared_output(r, id).is_some() {
                return Err(invalid_population(format!(
                    "population {} must read a declared source, not output {id}",
                    p.id
                )));
            }
        }
        if population(r, &p.recipients).is_some() {
            return Err(invalid_population(format!(
                "population {} must cross a declared source, not another population",
                p.id
            )));
        }
        let recipients = source(r, &p.recipients)?;
        let period = &p.period;
        if period.field.is_empty() || recipients.projection.fields.contains_key(&period.field) {
            return Err(invalid_population(format!(
                "period field {:?} of population {} must be a new name, not a field of {}",
                period.field, p.id, p.recipients
            )));
        }
        match (&period.values, &period.from) {
            (Some(values), None) => {
                if values.is_empty() {
                    return Err(invalid_population(format!(
                        "population {} lists no periods",
                        p.id
                    )));
                }
                let mut seen = BTreeSet::new();
                for value in values {
                    if !calendar_month(value) {
                        return Err(error(
                            "INVALID_PERIOD",
                            format!(
                                "period {value:?} of population {} is not a calendar month YYYY-MM",
                                p.id
                            ),
                        ));
                    }
                    if !seen.insert(value) {
                        return Err(invalid_population(format!(
                            "population {} lists period {value} twice",
                            p.id
                        )));
                    }
                }
            }
            (None, Some(from)) => {
                if population(r, &from.source).is_some() {
                    return Err(invalid_population(
                        "a period set is read from a declared source",
                    ));
                }
                if field(r, &from.source, &from.field)?.data_type != Type::String {
                    return Err(error(
                        "TYPE_MISMATCH",
                        format!(
                            "period set of population {} reads {}.{}, which must be calendar-month text (string)",
                            p.id, from.source, from.field
                        ),
                    ));
                }
            }
            _ => {
                return Err(invalid_population(format!(
                    "population {} declares its periods either as listed values or from a named source field, exactly one of the two; nothing infers them",
                    p.id
                )));
            }
        }
        if let Some(filter) = &p.filter {
            boolean(expression_type(filter, r)?)?;
            recipient_predicate(filter, r, &p.recipients, &mut BTreeSet::new())?;
        }
    }
    Ok(())
}
/// A period-derived key joins finer records to a population by the calendar
/// period of a target date.
fn check_period_match(r: &Recipe, rel: &Relationship) -> Result<()> {
    let Some(pm) = &rel.period else {
        return Ok(());
    };
    let Some(p) = population(r, &rel.from) else {
        return Err(error(
            "INVALID_RELATIONSHIP",
            format!(
                "relationship {} derives a period key but starts at {}, which is not a population",
                rel.id, rel.from
            ),
        ));
    };
    if pm.key != p.period.field {
        return Err(error(
            "INVALID_RELATIONSHIP",
            format!(
                "relationship {} must match the period field {} of population {}",
                rel.id, p.period.field, p.id
            ),
        ));
    }
    if rel.validity.is_some() {
        return Err(error(
            "INVALID_RELATIONSHIP",
            format!(
                "relationship {} declares both validity and a period key",
                rel.id
            ),
        ));
    }
    if field(r, &rel.to, &pm.date)?.data_type != Type::Date {
        return Err(error(
            "TYPE_MISMATCH",
            format!(
                "period derivation of {} requires {}.{} to be a date",
                rel.id, rel.to, pm.date
            ),
        ));
    }
    Ok(())
}
/// Typing of allocation declarations.
fn check_allocation_types(r: &Recipe, out: &Output) -> Result<()> {
    for a in &out.allocations {
        let quantity = field(r, &a.quantity.source, &a.quantity.field)?;
        if quantity.data_type != Type::Decimal {
            return Err(error(
                "TYPE_MISMATCH",
                format!(
                    "allocation {} quantity {}.{} must be a decimal",
                    a.name, a.quantity.source, a.quantity.field
                ),
            ));
        }
        check_scale(a.scale)?;
        if !matches!(
            expression_type(&a.weight, r)?,
            Some(Type::Int64 | Type::Decimal)
        ) {
            return Err(error(
                "TYPE_MISMATCH",
                format!("allocation {} weight must be Int64 or decimal", a.name),
            ));
        }
        if let Some(filter) = &a.recipient_filter {
            if expression_type(filter, r)? != Some(Type::Boolean) {
                return Err(error(
                    "TYPE_MISMATCH",
                    format!("recipient filter of allocation {} must be Boolean", a.name),
                ));
            }
        }
    }
    Ok(())
}
/// Shape of a population output, its completeness declaration and allocations.
fn check_population_output(r: &Recipe, out: &Output) -> Result<()> {
    if !population_output(r, out) {
        if !out.complete.is_empty() {
            return Err(invalid_population(format!(
                "output {} declares complete activity, which applies to members of an explicit population only",
                out.id
            )));
        }
        if !out.allocations.is_empty() {
            return Err(invalid_allocation(format!(
                "output {} allocates, but allocation needs an explicit population as the output anchor",
                out.id
            )));
        }
        return Ok(());
    }
    if out.eligibility.is_some() {
        return Err(invalid_population(format!(
            "output {} anchors at population {}; declare the recipient subset in the population's filter",
            out.id, out.anchor
        )));
    }
    if out.detail || !out.aggregates.is_empty() || !out.group_by.is_empty() {
        return Err(invalid_population(format!(
            "output {} keeps one row per member of population {}; it is neither a detail output nor regrouped",
            out.id, out.anchor
        )));
    }
    for id in &out.complete {
        let rel = relationship(r, id)?;
        if rel.from != out.anchor || rel.cardinality != Cardinality::OneToMany {
            return Err(invalid_population(format!(
                "complete activity {id} must be a one_to_many relationship from population {}",
                out.anchor
            )));
        }
    }
    for a in &out.allocations {
        let via = relationship(r, &a.via)?;
        if via.from != out.anchor
            || via.to != a.quantity.source
            || via.cardinality != Cardinality::ManyToOne
            || via.validity.is_some()
            || via.period.is_some()
            || !via.range_keys.is_empty()
        {
            return Err(invalid_allocation(format!(
                "allocation {} assigns partitions through {}, which must be a plain many_to_one relationship from population {} to quantity source {}",
                a.name, a.via, out.anchor, a.quantity.source
            )));
        }
        let coarse = source(r, &a.quantity.source)?;
        let set = |keys: &[String]| keys.iter().cloned().collect::<BTreeSet<_>>();
        if a.partition.is_empty()
            || set(&a.partition).len() != a.partition.len()
            || set(&a.partition) != set(&coarse.grain)
            || set(&a.partition) != set(&via.to_keys)
        {
            return Err(invalid_allocation(format!(
                "allocation {} partition {:?} must be the grain {:?} of {} and the target keys of {}",
                a.name, a.partition, coarse.grain, coarse.id, via.id
            )));
        }
        check_output_paths(&a.weight, r, &out.anchor, &mut BTreeSet::new())?;
        if let Some(filter) = &a.recipient_filter {
            check_output_paths(filter, r, &out.anchor, &mut BTreeSet::new())?;
        }
    }
    Ok(())
}
/// The empty-member rule of one activity relationship of a population output,
/// and the statement explain and the run manifest give for it.
pub(crate) fn completeness_rule(
    r: &Recipe,
    out: &Output,
    rel: &Relationship,
) -> (&'static str, String) {
    if out.complete.contains(&rel.id) {
        (
            "declared_complete",
            format!(
                "Declared complete: a member with no {} records through {} has sum 0 and count 0. Completeness is a declared assumption, not an observation; the run does not verify it.",
                rel.to, rel.id
            ),
        )
    } else {
        let _ = r;
        (
            "observed_only",
            format!(
                "Not declared complete: a member with no {} records through {} has a null sum, min and max and a count of 0; an absence of records is never read as zero.",
                rel.to, rel.id
            ),
        )
    }
}
/// One-to-many activity relationships from a population output's anchor.
pub(crate) fn activity<'a>(r: &'a Recipe, out: &Output) -> Vec<&'a Relationship> {
    r.relationships
        .iter()
        .filter(|rel| rel.from == out.anchor && rel.cardinality == Cardinality::OneToMany)
        .collect()
}
fn completeness(r: &Recipe, out: &Output) -> Json {
    Json::Object(
        activity(r, out)
            .into_iter()
            .map(|rel| {
                let (rule, statement) = completeness_rule(r, out, rel);
                (
                    rel.id.clone(),
                    json!({"relationship": format!("relationship:{}", rel.id), "source": format!("source:{}", rel.to), "rule": rule, "statement": statement}),
                )
            })
            .collect(),
    )
}
fn population_node(r: &Recipe, p: &Population, unsupported: &mut Vec<Json>) -> Json {
    let member = r.sources.iter().find(|s| s.id == p.id);
    let mut depends_on = vec![format!("source:{}", p.recipients)];
    let period = match (&p.period.values, &p.period.from) {
        (Some(values), _) => {
            json!({"field": p.period.field, "calendar": "month", "values": values, "source": "listed"})
        }
        (_, Some(from)) => {
            depends_on.push(format!("source:{}", from.source));
            json!({"field": p.period.field, "calendar": "month", "from": format!("source:{}/field:{}", from.source, from.field),
                "source": "distinct values of the named field, read at run time"})
        }
        _ => Json::Null,
    };
    let filter = p.filter.as_ref().map(|f| {
        let mut node = expression_node(
            format!("population:{}/filter", p.id),
            "population_stage",
            f,
            r,
            unsupported,
        );
        node["applies"] = json!("before_population");
        node["retains"] =
            json!("recipient records where the predicate is true; false and unknown are excluded");
        node
    });
    json!({
        "id": format!("population:{}", p.id),
        "kind": "population",
        "recipients": format!("source:{}", p.recipients),
        "filter": filter,
        "period": period,
        "identity": member.map(|s| &s.identity),
        "grain": member.map(|s| &s.grain),
        "size": "recipients that pass the filter times periods; counted against limits.anchor_rows before any member is materialized",
        "inference": "The population is never inferred from observed activity or from the requested grain: it is exactly the declared recipients crossed with the declared periods.",
        "depends_on": depends_on,
        "estimates": {"rows": null, "bytes": null, "status": "unknown"},
    })
}
fn allocation_node(r: &Recipe, out: &Output, a: &Allocation, unsupported: &mut Vec<Json>) -> Json {
    let base = format!("output:{}/allocation:{}", out.id, a.name);
    let mut node = expression_node(base.clone(), "allocation", &a.weight, r, unsupported);
    let weight_type = node["type"].take();
    node["type"] = json!(Type::Decimal);
    node["scale"] = json!(a.scale);
    node["weight_type"] = weight_type;
    node["quantity"] = json!(format!(
        "source:{}/field:{}",
        a.quantity.source, a.quantity.field
    ));
    node["partition"] = json!(a.partition);
    node["partition_source"] = json!(format!("source:{}", a.quantity.source));
    node["via"] = json!(format!("relationship:{}", a.via));
    node["recipients"] = json!(format!("population:{}", out.anchor));
    node["residual"] = json!(a.residual);
    node["rounding"] = json!(match a.residual {
        ResidualPolicy::LargestRemainder =>
            "quantize toward zero, then give the remaining last-place units one each to recipients in descending fractional remainder, ties by ascending recipient identity; assigned amounts sum exactly to the quantity",
        ResidualPolicy::Report =>
            "quantize half-even; the residual (quantity minus assigned sum, possibly negative) is reported per partition",
    });
    node["null_weight"] = json!(a.null_weight.unwrap_or(NullWeight::Error));
    node["unallocated"] = json!(a.unallocated.unwrap_or(Unallocated::Error));
    node["share"] = json!(format!(
        "quantity × weight ÷ sum of weights in the partition, in exact decimal arithmetic, then quantized to scale {}",
        a.scale
    ));
    node["denominator"] = json!(
        "every recipient of the partition that passes the recipient filter, including members the output filter later removes; dependency pruning never drops a recipient from the denominator"
    );
    node["conservation"] = json!(
        "checked per partition after every run: assigned sum plus residual equals the quantity exactly; a violation fails the run"
    );
    node["missing_quantity"] = json!(
        "a recipient whose partition has no quantity is assigned null and its row is unresolved, never zero"
    );
    if let Some(filter) = &a.recipient_filter {
        let mut filter = expression_node(
            format!("{base}/recipient_filter"),
            "allocation_recipient_filter",
            filter,
            r,
            unsupported,
        );
        filter["applies"] = json!("before_normalization");
        filter["retains"] = json!(
            "members where the predicate is true are recipients; the rest are excluded before weights are summed, so the filter changes shares"
        );
        node["recipient_filter"] = filter;
    }
    if let Some(depends_on) = node["depends_on"].as_array_mut() {
        for id in [
            format!("population:{}", out.anchor),
            format!("relationship:{}", a.via),
            format!("source:{}/field:{}", a.quantity.source, a.quantity.field),
        ] {
            depends_on.push(json!(id));
        }
    }
    if let Some(transitions) = node["grain_transitions"].as_array_mut() {
        transitions.push(json!({
            "from": format!("source:{}", a.quantity.source),
            "to": format!("population:{}", out.anchor),
            "via": format!("relationship:{}", a.via),
            "operation": "allocate",
            "additive": true,
            "validated": "partition keys unique; shares conserve the quantity per partition",
        }));
    }
    node
}
