//! Exact totals of each output's numeric columns: over every line, over those that
//! resolved and over those that did not.
use super::engine_error;
use crate::model::*;
use std::collections::BTreeMap;

/// Exact sum of one numeric column over a subset of lines. A subset containing a
/// null has no total: the total is reported as null with the null count beside it.
#[derive(Default, Clone)]
pub(super) struct Sum {
    pub(super) value: num_bigint::BigInt,
    pub(super) scale: u8,
    pub(super) nulls: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Numeric {
    Int,
    Decimal,
}

#[derive(Default, Clone)]
pub(super) struct ColumnTotals {
    pub(super) population: Sum,
    pub(super) comparable: Sum,
    pub(super) unresolved: Sum,
}

#[derive(Default, Clone)]
pub(super) struct ScopeTotals {
    pub(super) rows: [usize; 3],
    pub(super) columns: BTreeMap<String, ColumnTotals>,
}

impl ScopeTotals {
    /// Add one output row; `matched` rows are comparable.
    pub(super) fn add<'a>(
        &mut self,
        names: &BTreeMap<String, Numeric>,
        value: impl Fn(usize, &str) -> &'a Value,
        matched: bool,
    ) -> Result<()> {
        self.rows[0] += 1;
        self.rows[if matched { 1 } else { 2 }] += 1;
        for (i, (name, &kind)) in names.iter().enumerate() {
            if !self.columns.contains_key(name) {
                self.columns.insert(name.clone(), ColumnTotals::default());
            }
            let column = self.columns.get_mut(name).expect("just inserted");
            let subset = if matched {
                &mut column.comparable
            } else {
                &mut column.unresolved
            };
            match (value(i, name), kind) {
                (Value::Null, Numeric::Int) => {
                    add_int(&mut column.population, None);
                    add_int(subset, None);
                }
                (Value::Null, Numeric::Decimal) => {
                    add_decimal(&mut column.population, None);
                    add_decimal(subset, None);
                }
                (Value::Int64 { value }, Numeric::Int) => {
                    let v = value.parse::<i128>().map_err(engine_error)?;
                    add_int(&mut column.population, Some(v));
                    add_int(subset, Some(v));
                }
                (Value::Decimal { value }, Numeric::Decimal) => {
                    let d = crate::scalar::Decimal::parse(value).map_err(engine_error)?;
                    let v = (d.coefficient, d.scale);
                    add_decimal(&mut column.population, Some(v));
                    add_decimal(subset, Some(v));
                }
                _ => return Err(engine_error("numeric column holds a non-numeric value")),
            }
        }
        Ok(())
    }
    /// Add the totals of other rows of the same columns. Sums are exact, so
    /// the grouping of rows does not change them.
    pub(super) fn merge(&mut self, other: &ScopeTotals) {
        for (total, rows) in self.rows.iter_mut().zip(other.rows) {
            *total += rows;
        }
        for (name, column) in &other.columns {
            let total = self.columns.entry(name.clone()).or_default();
            total.population.merge(&column.population);
            total.comparable.merge(&column.comparable);
            total.unresolved.merge(&column.unresolved);
        }
    }
}

impl Sum {
    pub(super) fn merge(&mut self, other: &Sum) {
        let ten = |digits: u8| num_bigint::BigInt::from(10).pow(u32::from(digits));
        self.nulls += other.nulls;
        if other.scale > self.scale {
            self.value *= ten(other.scale - self.scale);
            self.scale = other.scale;
        }
        if other.scale == self.scale {
            self.value += &other.value;
        } else {
            self.value += &other.value * ten(self.scale - other.scale);
        }
    }
}

fn add_int(sum: &mut Sum, value: Option<i128>) {
    match value {
        None => sum.nulls += 1,
        Some(v) => sum.value += v,
    }
}

pub(super) fn add_decimal(sum: &mut Sum, value: Option<(i128, u8)>) {
    match value {
        None => sum.nulls += 1,
        // The common case: the scale the sum already has.
        Some((coeff, scale)) if scale == sum.scale => sum.value += coeff,
        Some((coeff, scale)) => {
            if scale > sum.scale {
                let factor = num_bigint::BigInt::from(10).pow(u32::from(scale - sum.scale));
                sum.value *= factor;
                sum.scale = scale;
                sum.value += coeff;
            } else {
                let factor = num_bigint::BigInt::from(10).pow(u32::from(sum.scale - scale));
                sum.value += num_bigint::BigInt::from(coeff) * factor;
            }
        }
    }
}

fn render(
    sum: &Sum,
    kind: Numeric,
    subject: Option<String>,
    label: &str,
) -> Result<serde_json::Value> {
    if sum.nulls > 0 {
        return Ok(serde_json::Value::Null);
    }
    Ok(match kind {
        Numeric::Int => serde_json::json!(sum.value.to_string()),
        Numeric::Decimal => {
            let d =
                crate::scalar::Decimal::from_big(sum.value.clone(), sum.scale).map_err(|_| {
                    let mut err = Error::new(
                        "ARITHMETIC_OVERFLOW",
                        Phase::Report,
                        format!("review total for {label} exceeds decimal precision 38"),
                    );
                    if let Some(s) = subject {
                        err = err.with_subject(s);
                    }
                    err
                })?;
            serde_json::json!(d.to_string())
        }
    })
}

fn scope_totals_json(
    scope: Option<&str>,
    totals: &ScopeTotals,
    kinds: &BTreeMap<String, Numeric>,
) -> Result<serde_json::Value> {
    let mut columns = serde_json::Map::new();
    for (name, t) in &totals.columns {
        let kind = kinds[name];
        let subject = scope.map(|o| format!("output:{o}/column:{name}"));
        columns.insert(
            name.clone(),
            serde_json::json!({
                "population": render(&t.population, kind, subject.clone(), name)?,
                "comparable": render(&t.comparable, kind, subject.clone(), name)?,
                "unresolved": render(&t.unresolved, kind, subject, name)?,
                "null_rows": t.population.nulls,
            }),
        );
    }
    Ok(
        serde_json::json!({"rows":{"population":totals.rows[0],"resolved":totals.rows[1],"unresolved":totals.rows[2]},"columns":columns}),
    )
}

/// Totals of one line-grain primary output.
struct OutputTotals {
    /// A population output: totals only additive member-grain columns.
    pub(super) members: bool,
    pub(super) kinds: BTreeMap<String, Numeric>,
    pub(super) excluded: serde_json::Map<String, serde_json::Value>,
    pub(super) totals: ScopeTotals,
}

/// Full-population, comparable (resolved) and unresolved totals of numeric
/// columns. Rows are added as they are produced, so no output table is needed.
pub(super) struct ReviewTotals {
    pub(super) disjoint_anchors: bool,
    outputs: BTreeMap<String, OutputTotals>,
    pub(super) combined: ScopeTotals,
    pub(super) combined_kinds: BTreeMap<String, Option<Numeric>>,
}

impl ReviewTotals {
    /// Every line-grain output that is not a detail output is totalled. An output of
    /// another output's rows, such as a stack, repeats lines already totalled.
    pub(super) fn new(recipe: &Recipe) -> Self {
        let mut outputs = BTreeMap::new();
        let mut anchors = std::collections::BTreeSet::new();
        let mut disjoint_anchors = true;
        let mut combined_kinds: BTreeMap<String, Option<Numeric>> = BTreeMap::new();
        for output in recipe
            .outputs
            .iter()
            .filter(|o| o.aggregates.is_empty() && !o.detail && recipe.output(&o.anchor).is_none())
        {
            // Population outputs total only what is additive at member grain: owned
            // measures and allocated columns. Broadcast context is excluded, and
            // population outputs stay out of the combined review totals.
            let members = crate::validation::population_output(recipe, output);
            if !members && !anchors.insert(&output.anchor) {
                disjoint_anchors = false;
            }
            let mut excluded = serde_json::Map::new();
            let mut kinds = BTreeMap::new();
            for column in &output.columns {
                let kind = match crate::validation::expression_type(&column.expr, recipe) {
                    Ok(Some(Type::Int64)) => Numeric::Int,
                    Ok(Some(Type::Decimal)) => Numeric::Decimal,
                    _ => continue,
                };
                if members && !crate::validation::additive(recipe, output, column) {
                    let broadcast =
                        matches!(&column.expr, Expr::Field { path, .. } if !path.is_empty());
                    excluded.insert(
                        column.name.clone(),
                        serde_json::json!({
                            "transition": if broadcast { "broadcast" } else { "not_owned" },
                            "reason": "context repeated on each member; summing it would count one coarse value once per member",
                        }),
                    );
                    continue;
                }
                kinds.insert(column.name.clone(), kind);
                if !members {
                    let entry = combined_kinds
                        .entry(column.name.clone())
                        .or_insert(Some(kind));
                    if *entry != Some(kind) {
                        *entry = None;
                    }
                }
            }
            if members {
                for a in &output.allocations {
                    kinds.insert(a.name.clone(), Numeric::Decimal);
                }
            }
            outputs.insert(
                output.id.clone(),
                OutputTotals {
                    members,
                    kinds,
                    excluded,
                    totals: ScopeTotals::default(),
                },
            );
        }
        Self {
            outputs,
            disjoint_anchors,
            combined: ScopeTotals::default(),
            combined_kinds,
        }
    }
    /// The columns totalled for `output`, if it is totalled.
    pub(super) fn kinds(&self, output: &str) -> Option<BTreeMap<String, Numeric>> {
        self.outputs.get(output).map(|totals| totals.kinds.clone())
    }
    /// Add the totals of a chunk of `output`'s rows.
    pub(super) fn merge(&mut self, output: &str, chunk: ScopeTotals) {
        let Some(totals) = self.outputs.get_mut(output) else {
            return;
        };
        totals.totals.merge(&chunk);
        if self.disjoint_anchors && !totals.members {
            self.combined.merge(&chunk);
        }
    }
    pub(super) fn finish(
        self,
        recipe: &Recipe,
        allocations: &BTreeMap<String, serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let allocation_summary = |output: &Output, a: &Allocation| {
            let summary = &allocations[&output.id][a.name.as_str()];
            serde_json::json!({
                "source": summary["quantity"],
                "source_total": summary["source_total"],
                "assigned_total": summary["assigned_total"],
                "residual_total": summary["residual_total"],
                "conserved": summary["conserved"],
                "scope": "every partition of the quantity source, including members the output filter removed",
            })
        };
        let mut by_output = serde_json::Map::new();
        for (id, totals) in &self.outputs {
            let output = recipe.output(id).expect("totalled output is declared");
            let entry = if totals.totals.rows[0] == 0 {
                serde_json::json!({})
            } else {
                let mut json = scope_totals_json(Some(id), &totals.totals, &totals.kinds)?;
                if totals.members || !totals.excluded.is_empty() {
                    json["excluded"] = totals.excluded.clone().into();
                }
                if totals.members {
                    for a in &output.allocations {
                        if totals.kinds.contains_key(&a.name) {
                            json["columns"][a.name.as_str()]["allocation"] =
                                allocation_summary(output, a);
                        }
                    }
                }
                json
            };
            by_output.insert(id.clone(), entry);
        }
        let kinds: BTreeMap<String, Numeric> = self
            .combined_kinds
            .into_iter()
            .filter_map(|(name, kind)| kind.map(|k| (name, k)))
            .collect();
        let all = if self.disjoint_anchors && self.combined.rows[0] > 0 {
            let mut combined = self.combined;
            combined.columns.retain(|name, _| kinds.contains_key(name));
            scope_totals_json(None, &combined, &kinds)?
        } else {
            serde_json::json!({})
        };
        let mut totals = serde_json::json!({"by_output":by_output,"combined":all});
        if !self.disjoint_anchors {
            totals["combined_withheld_reason"] = "shared_output_anchor".into();
        }
        Ok(totals)
    }
}
