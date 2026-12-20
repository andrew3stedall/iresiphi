//! Describe the columns of every output: type, grain and where each value comes from.
use super::{
    declarations::population_output,
    expand::expand,
    expressions::expression_type,
    lineage::{anchor_node, column_origins, origins},
    output_scope::{Purpose, aggregate_type, computed_scope, computed_type, line_scope},
    ownership::{additive, ownership},
};
use crate::model::*;
use serde_json::{Value as Json, json};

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

pub(super) fn output_columns(r: &Recipe, out: &Output) -> Json {
    let anchor_grain = r
        .source(&out.anchor)
        .map(|s| s.grain.clone())
        .unwrap_or_default();
    let grouped = !out.aggregates.is_empty();
    let grain = if grouped {
        &out.group_by
    } else {
        &anchor_grain
    };
    let mut columns = if grouped {
        group_columns(r, out, &anchor_grain)
    } else {
        line_columns(r, out, grain)
    };
    let mut text = |name: &str, role: &str| {
        columns.push(json!({"name": name, "type": Type::String, "role": role, "grain": grain}))
    };
    text("_status", "status");
    text("_reason", "reason");
    if out.detail && !grouped {
        text("_parent", "parent");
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
    if population_output(r, out) {
        schema["anchor"] = json!(format!("population:{}", out.anchor));
        schema["population"] = json!(format!("population:{}", out.anchor));
    }
    if !out.stack.is_empty() {
        let stacked: Vec<_> = out.stack.iter().map(|id| anchor_node(r, id)).collect();
        schema["stack"] = json!(stacked);
    }
    schema
}

fn column(r: &Recipe, out: &Output, c: &Column, role: &str, grain: &[String]) -> Json {
    let mut column = json!({
        "name": c.name,
        "type": expression_type(&c.expr, r).ok().flatten(),
        "role": role,
        "ownership": ownership(&c.expr, r, &out.anchor).name(),
        "grain": grain,
        "origins": column_origins(&c.expr, out, r),
    });
    if population_output(r, out) {
        column["additive"] = json!(additive(r, out, c));
    }
    column
}

/// The columns of an output with a row for each line.
fn line_columns(r: &Recipe, out: &Output, grain: &[String]) -> Vec<Json> {
    let columns = out
        .columns
        .iter()
        .map(|c| column(r, out, c, "column", grain));
    let windows = out.windows.iter().map(|window| {
        json!({
            "name": window.name,
            "type": super::check_outputs::window_type(r, out, window).ok(),
            "role": "window",
            "ownership": "broadcast",
            "grain": grain,
            "window": window,
        })
    });
    let allocations = out
        .allocations
        .iter()
        .map(|a| allocation_column(r, a, grain));
    let graduated = out.graduated.iter().map(|tier| {
        json!({
            "name":tier.name,"type":Type::Decimal,"role":"graduated","ownership":"owned",
            "grain":grain,"graduated":tier,
        })
    });
    columns
        .chain(allocations)
        .chain(windows)
        .chain(graduated)
        .collect()
}

/// The columns of an output with a row for each group: its keys, the measures that are
/// not hidden, and the columns computed from them.
fn group_columns(r: &Recipe, out: &Output, anchor_grain: &[String]) -> Vec<Json> {
    let grain = &out.group_by;
    let mut columns = vec![];
    for g in grain {
        if let Some(c) = out.columns.iter().find(|c| c.name == *g) {
            columns.push(column(r, out, c, "group_key", grain));
        }
    }
    for a in out.aggregates.iter().filter(|a| !a.hidden) {
        let input = line_scope(&a.expr, out, Purpose::Lineage).unwrap_or_else(|_| a.expr.clone());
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
        let value = computed_scope(&c.expr, &c.name, r, out, Purpose::Lineage)
            .unwrap_or_else(|_| c.expr.clone());
        columns.push(json!({
            "name": c.name,
            "type": computed_type(&c.expr, &c.name, r, out).ok().flatten(),
            "role": "computed",
            "ownership": "aggregated",
            "grain": grain,
            "origins": origins(&value, r),
        }));
    }
    columns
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
            "origin_grain": r.source(&a.quantity.source).map(|s| &s.grain),
            "transition": "allocated",
        }],
    })
}
