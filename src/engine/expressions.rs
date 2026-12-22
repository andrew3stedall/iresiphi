//! Expressions of an output prepared once and evaluated for each line, with the
//! totals over detail records they contain.
use super::{
    at_record, engine_error,
    lookups::Matches,
    records::View,
    totals::{Sum, add_decimal},
};
use crate::model::*;
use smol_str::ToSmolStr;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Bind an output's own column references to this line's values, then resolve
/// per-line detail aggregates and features.
pub(super) fn bind_line(
    expr: &Expr,
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    output: &Output,
    row_index: usize,
    values: &BTreeMap<String, Value>,
) -> Result<Expr> {
    let bound = crate::validation::rewrite_output_refs(expr, &output.id, &mut |name| {
        if let Some(column) = output.columns.iter().find(|column| column.name == name) {
            return Ok(column.expr.clone());
        }
        let value = values.get(name).cloned().unwrap_or(Value::Null);
        if value == Value::Null
            && (output.allocations.iter().any(|a| a.name == name)
                || output.graduated.iter().any(|tier| tier.name == name))
        {
            return Ok(crate::validation::typed_null(Some(Type::Decimal)));
        }
        Ok(Expr::Literal { value })
    })?;
    prepare(
        Cow::Owned(bound),
        recipe,
        sources,
        matches,
        &output.anchor,
        row_index,
        &output.complete,
    )
    .map(Cow::into_owned)
}

/// Reduce the values of the records an aggregate counts. Only `count_records`
/// counts a null.
pub(super) fn reduce<'a>(
    values: impl ExactSizeIterator<Item = &'a Value>,
    function: AggregateFunction,
    order_statistic: Option<&OrderStatistic>,
) -> Result<Value> {
    let records = values.len();
    let mut values = values.filter(|v| **v != Value::Null);
    let count = |n: usize| Value::Int64 {
        value: n.to_smolstr(),
    };
    match function {
        AggregateFunction::CountRecords => Ok(count(records)),
        AggregateFunction::CountNonNull => Ok(count(values.count())),
        AggregateFunction::CountDistinct => {
            let mut seen = HashSet::new();
            for value in values {
                seen.insert(crate::scalar::distinct_key(value)?);
            }
            Ok(count(seen.len()))
        }
        AggregateFunction::Sum => sum(values),
        AggregateFunction::Median | AggregateFunction::Percentile => {
            let options = order_statistic.expect("validated order statistic options");
            crate::scalar::order_statistic(values, function, options)
        }
        AggregateFunction::Min | AggregateFunction::Max => {
            let wanted = if function == AggregateFunction::Min {
                Ordering::Less
            } else {
                Ordering::Greater
            };
            let Some(mut chosen) = values.next() else {
                return Ok(Value::Null);
            };
            for value in values {
                if crate::eval::compare(value, chosen)? == Some(wanted) {
                    chosen = value;
                }
            }
            Ok(chosen.clone())
        }
    }
}

/// The error for a total of integers, named by `what`, that is not itself an `int64`.
pub(super) fn int_sum_overflow(what: &str) -> Error {
    Error::new(
        "ARITHMETIC_OVERFLOW",
        Phase::Aggregate,
        format!("{what} of int64 values is outside the int64 range"),
    )
    .with_remediation(
        "The exact total does not fit a 64-bit integer (-9223372036854775808 to 9223372036854775807). Cast the input to decimal before summing it, which allows 38 digits, or group more finely.",
    )
}

/// The exact sum of `values`, none of them null. The sum of no values is null.
fn sum<'a>(values: impl Iterator<Item = &'a Value>) -> Result<Value> {
    let mut values = values.peekable();
    let Some(first) = values.peek() else {
        return Ok(Value::Null);
    };
    match first {
        Value::Int64 { .. } => {
            // Later values can bring a total back in range, so only the final one
            // has to fit.
            let mut sum: i128 = 0;
            for value in values {
                let Value::Int64 { value } = value else {
                    return Err(Error::new(
                        "TYPE_MISMATCH",
                        Phase::Aggregate,
                        "mixed sum types",
                    ));
                };
                let value: i64 = value.parse().map_err(engine_error)?;
                sum = sum
                    .checked_add(i128::from(value))
                    .ok_or_else(|| int_sum_overflow("sum"))?;
            }
            let sum = i64::try_from(sum).map_err(|_| int_sum_overflow("sum"))?;
            Ok(Value::Int64 {
                value: sum.to_smolstr(),
            })
        }
        Value::Decimal { .. } => {
            // Accumulate ordinary fixed-scale amounts in a register. If a
            // partial sum outgrows a decimal, keep exact wide arithmetic
            // until the end: later terms can cancel the excess.
            let mut narrow = crate::scalar::Decimal {
                coefficient: 0,
                scale: 0,
            };
            let mut wide = None;
            for value in values {
                let Value::Decimal { value } = value else {
                    return Err(Error::new(
                        "TYPE_MISMATCH",
                        Phase::Aggregate,
                        "mixed sum types",
                    ));
                };
                let d = crate::scalar::Decimal::parse(value).map_err(engine_error)?;
                if wide.is_none()
                    && let Ok(total) = narrow.checked_add(d)
                {
                    narrow = total;
                    continue;
                }
                let sum = wide.get_or_insert_with(|| Sum {
                    value: narrow.coefficient.into(),
                    scale: narrow.scale,
                    nulls: 0,
                });
                add_decimal(sum, Some((d.coefficient, d.scale)));
            }
            let d = match wide {
                None => narrow,
                Some(sum) => {
                    crate::scalar::Decimal::from_big(sum.value, sum.scale).map_err(|e| {
                        Error::new("ARITHMETIC_OVERFLOW", Phase::Aggregate, e.to_string())
                    })?
                }
            };
            Ok(Value::Decimal {
                value: d.to_smolstr(),
            })
        }
        _ => Err(Error::new(
            "TYPE_MISMATCH",
            Phase::Aggregate,
            "sum requires numeric values",
        )),
    }
}

pub(super) fn prepare<'a>(
    expr: Cow<'a, Expr>,
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    anchor: &str,
    row_index: usize,
    complete: &[String],
) -> Result<Cow<'a, Expr>> {
    if matches!(expr.as_ref(), Expr::Field { .. } | Expr::Literal { .. }) {
        return Ok(expr);
    }
    let mut value = serde_json::to_value(expr.as_ref()).map_err(engine_error)?;
    fn visit(
        value: &mut serde_json::Value,
        recipe: &Recipe,
        sources: &View<'_>,
        matches: &Matches,
        anchor: &str,
        row_index: usize,
        complete: &[String],
    ) -> Result<()> {
        if value.get("op").and_then(|x| x.as_str()) == Some("aggregate") {
            let expr: Expr = serde_json::from_value(value.clone()).map_err(engine_error)?;
            if let Expr::Aggregate {
                relationship,
                function,
                order_statistic,
                field,
                expr: calculation,
                filter,
            } = &expr
            {
                let rel = recipe.relationship(relationship).unwrap();
                if rel.from != anchor {
                    return Err(Error::new(
                        "INVALID_PATH",
                        Phase::Aggregate,
                        "aggregate must start at anchor",
                    ));
                }
                let reduced = DetailAggregate::new(
                    recipe,
                    rel,
                    (*function, order_statistic.as_deref()),
                    (field.as_deref(), calculation.as_deref()),
                    filter.as_deref(),
                    complete,
                )
                .evaluate(recipe, sources, matches, row_index)?;
                let replacement = if reduced == Value::Null {
                    crate::validation::typed_null(crate::validation::expression_type(
                        &expr, recipe,
                    )?)
                } else {
                    Expr::Literal { value: reduced }
                };
                *value = serde_json::to_value(replacement).map_err(engine_error)?;
                return Ok(());
            }
        }
        if value.get("op").and_then(|x| x.as_str()) == Some("feature") {
            let id = value["id"].as_str().unwrap();
            let feature = recipe.feature(id).unwrap();
            *value = serde_json::to_value(&feature.expr).map_err(engine_error)?;
            return visit(value, recipe, sources, matches, anchor, row_index, complete);
        }
        match value {
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    visit(child, recipe, sources, matches, anchor, row_index, complete)?;
                }
            }
            serde_json::Value::Array(array) => {
                for child in array {
                    visit(child, recipe, sources, matches, anchor, row_index, complete)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    visit(
        &mut value, recipe, sources, matches, anchor, row_index, complete,
    )?;
    serde_json::from_value(value)
        .map(Cow::Owned)
        .map_err(engine_error)
}

pub(super) struct DetailAggregate<'a> {
    pub(super) rel: &'a Relationship,
    pub(super) function: AggregateFunction,
    pub(super) order_statistic: Option<&'a OrderStatistic>,
    pub(super) field: Option<&'a str>,
    /// Reduced instead of `field`.
    pub(super) calculation: Option<&'a Expr>,
    pub(super) filter: Option<&'a Expr>,
    pub(super) empty_sum: Option<Value>,
}

impl<'a> DetailAggregate<'a> {
    pub(super) fn new(
        recipe: &Recipe,
        rel: &'a Relationship,
        (function, order_statistic): (AggregateFunction, Option<&'a OrderStatistic>),
        (field, calculation): (Option<&'a str>, Option<&'a Expr>),
        filter: Option<&'a Expr>,
        complete: &[String],
    ) -> Self {
        let empty_sum = (function == AggregateFunction::Sum && complete.contains(&rel.id))
            .then(|| zero_sum(recipe, rel, field, calculation));
        Self {
            rel,
            function,
            order_statistic,
            field,
            calculation,
            filter,
            empty_sum,
        }
    }

    pub(super) fn evaluate(
        &self,
        recipe: &Recipe,
        sources: &View<'_>,
        matches: &Matches,
        row_index: usize,
    ) -> Result<Value> {
        let Self {
            rel,
            function,
            order_statistic,
            field,
            calculation,
            filter,
            empty_sum,
        } = self;
        let relationship = &rel.id;
        let candidates = &matches.candidates[relationship][row_index];
        let shared = matches.shared_detail.get(relationship);
        if *function == AggregateFunction::CountRecords && filter.is_none() && shared.is_none() {
            return Ok(Value::Int64 {
                value: candidates.len().to_smolstr(),
            });
        }
        let mut values = smallvec::SmallVec::<[Cow<'_, Value>; 4]>::new();
        for candidate in candidates.iter().map(|&position| position as usize) {
            let row = sources.row(&rel.to, candidate);
            let read = |e: &Expr| {
                crate::eval::eval_validated(e, recipe, &mut |source, f, path| {
                    if source != rel.to || !path.is_empty() {
                        return Err(Error::new(
                            "INVALID_PATH",
                            Phase::Aggregate,
                            "an aggregate must read its detail source",
                        ));
                    }
                    Ok(row.fields.get(f).cloned().unwrap_or(Value::Null))
                })
                .map_err(|e| at_record(e, &row.reference))
            };
            if let Some(p) = filter {
                if read(p)? != (Value::Boolean { value: true }) {
                    continue;
                }
            }
            if shared.is_some_and(|children| children.contains(&candidate)) {
                let mut error = Error::new(
                    "DETAIL_MULTIPLE_PARENTS",
                    Phase::Aggregate,
                    "cannot aggregate a detail record claimed by multiple parents",
                )
                .with_subject(format!("relationship:{relationship}"))
                .with_check("aggregate.detail_parent");
                error.samples.push(row.reference.clone());
                return Err(error);
            }
            values.push(match calculation {
                Some(e) => Cow::Owned(read(e)?),
                None => Cow::Borrowed(
                    field
                        .and_then(|f| row.fields.get(f))
                        .unwrap_or(&Value::Null),
                ),
            });
        }
        // No observed records in declared-complete activity means zero.
        if values.is_empty()
            && let Some(zero) = empty_sum
        {
            return Ok(zero.clone());
        }
        let value = reduce(
            values.iter().map(AsRef::as_ref),
            *function,
            *order_statistic,
        )?;
        // The numeric reducers build canonical text themselves. An extremum
        // comes directly from the source, so normalize it as a literal would.
        if matches!(function, AggregateFunction::Min | AggregateFunction::Max) {
            crate::validation::canonical_value(&value)
        } else {
            Ok(value)
        }
    }
}

/// The detail aggregates a column needs, in the order preparation checks them.
pub(super) struct OutputExpression<'a> {
    pub(super) expr: &'a Expr,
    pub(super) aggregates: Vec<(&'a Expr, DetailAggregate<'a>, usize)>,
}

impl<'a> OutputExpression<'a> {
    pub(super) fn new(
        expr: &'a Expr,
        recipe: &'a Recipe,
        output: &Output,
        features: &BTreeMap<&'a str, &'a Expr>,
    ) -> Self {
        let mut plan = Self {
            expr,
            aggregates: Vec::new(),
        };
        plan.collect_aggregates(expr, recipe, output, features, &mut BTreeSet::new());
        plan
    }

    pub(super) fn collect_aggregates(
        &mut self,
        expr: &'a Expr,
        recipe: &'a Recipe,
        output: &Output,
        features: &BTreeMap<&'a str, &'a Expr>,
        seen_features: &mut BTreeSet<&'a str>,
    ) {
        match expr {
            Expr::Feature { id } => {
                if seen_features.insert(id) {
                    self.collect_aggregates(
                        features[id.as_str()],
                        recipe,
                        output,
                        features,
                        seen_features,
                    );
                }
            }
            Expr::Aggregate {
                relationship,
                function,
                order_statistic,
                field,
                expr: calculation,
                filter,
            } => {
                let rel = recipe.relationship(relationship).unwrap();
                let aggregate = DetailAggregate::new(
                    recipe,
                    rel,
                    (*function, order_statistic.as_deref()),
                    (field.as_deref(), calculation.as_deref()),
                    filter.as_deref(),
                    &output.complete,
                );
                self.aggregates.push((expr, aggregate, 0));
            }
            Expr::Case {
                condition,
                then,
                otherwise,
            } => {
                // Preparation used sorted JSON object keys to order competing failures.
                for child in [condition, otherwise, then] {
                    self.collect_aggregates(child, recipe, output, features, seen_features);
                }
            }
            _ => {
                for child in crate::validation::children(expr) {
                    self.collect_aggregates(child, recipe, output, features, seen_features);
                }
            }
        }
    }

    pub(super) fn evaluate(
        &self,
        recipe: &Recipe,
        features: &BTreeMap<&str, &Expr>,
        (sources, matches, row_index): (&View<'_>, &Matches, usize),
        values: &mut Vec<Value>,
        resolver: &mut impl FnMut(&str, &str, &[String]) -> Result<Value>,
    ) -> Result<Value> {
        // Check reductions even in branches CASE and COALESCE might skip.
        for (_, aggregate, slot) in &self.aggregates {
            if *slot == values.len() {
                values.push(aggregate.evaluate(recipe, sources, matches, row_index)?);
            }
        }
        crate::eval::eval_bound(
            self.expr,
            &|id| features.get(id).copied(),
            resolver,
            &mut |expr| {
                let (_, _, slot) = self
                    .aggregates
                    .iter()
                    .find(|(node, _, _)| std::ptr::eq(*node, expr))
                    .expect("every aggregate evaluated by this expression has a slot");
                Ok(values[*slot].clone())
            },
        )
    }
}

/// The sum of no records of a declared-complete activity, typed as the sum of
/// `field` would be.
fn zero_sum(
    recipe: &Recipe,
    rel: &Relationship,
    field: Option<&str>,
    calculation: Option<&Expr>,
) -> Value {
    let data_type = match calculation {
        Some(e) => crate::validation::expression_type(e, recipe).ok().flatten(),
        None => recipe
            .source(&rel.to)
            .and_then(|s| field.and_then(|f| s.projection.fields.get(f)))
            .map(|f| f.data_type.clone()),
    };
    match data_type {
        Some(Type::Decimal) => Value::Decimal { value: "0".into() },
        _ => Value::Int64 { value: "0".into() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_integer_sum_must_fit_only_at_the_end() {
        let int = |value: &i64| Value::Int64 {
            value: value.to_smolstr(),
        };
        let sum = |inputs: &[i64]| {
            let values: Vec<_> = inputs.iter().map(int).collect();
            reduce(values.iter(), AggregateFunction::Sum, None)
        };
        let (min, max) = (i64::MIN, i64::MAX);
        for (inputs, total) in [([max, 1, -1], max), ([max, -1, 1], max), ([min, max, 1], 0)] {
            assert_eq!(sum(&inputs).unwrap(), int(&total), "{inputs:?}");
        }
        for inputs in [[max, 1], [min, -1]] {
            let error = sum(&inputs).unwrap_err();
            assert_eq!(error.code, "ARITHMETIC_OVERFLOW", "{inputs:?}");
            assert_eq!(
                error.message,
                "sum of int64 values is outside the int64 range"
            );
        }
    }
}
