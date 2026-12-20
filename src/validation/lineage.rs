//! Trace what an expression reads, and how each value reached its grain.
use super::{
    declarations::part_of,
    expressions::{children, expression_type},
    formula::formula,
    ownership::own_field,
};
use crate::model::*;
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;

/// What an expression reads, as the node that explains it says.
#[derive(Default)]
struct Lineage {
    depends_on: BTreeSet<String>,
    origins: BTreeSet<(String, String, Vec<String>)>,
    operations: BTreeSet<String>,
    grain_transitions: Vec<Json>,
}

fn op_name(e: &Expr) -> String {
    serde_json::to_value(e)
        .ok()
        .and_then(|v| v.get("op").and_then(Json::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// Add what `e` reads to `out`. `direct` is false inside a feature: the node depends
/// on the feature, and the feature's own node on what it reads. `seen` holds the
/// features already followed.
fn trace(e: &Expr, r: &Recipe, direct: bool, seen: &mut BTreeSet<String>, out: &mut Lineage) {
    out.operations.insert(op_name(e));
    match e {
        Expr::Field {
            source,
            field,
            path,
        } => trace_field(r, source, field, path, direct, out),
        Expr::Feature { id } => {
            if direct {
                out.depends_on.insert(format!("feature:{id}"));
            }
            if seen.insert(id.clone()) {
                if let Some(f) = r.feature(id) {
                    trace(&f.expr, r, false, seen, out);
                }
            }
        }
        Expr::Aggregate {
            relationship,
            function,
            field,
            expr,
            filter,
            ..
        } => {
            if direct {
                out.depends_on
                    .insert(format!("relationship:{relationship}"));
            }
            if let Some(e) = expr {
                trace_reduced(e, r, relationship, direct, out);
            }
            trace_reduction(r, relationship, *function, field.as_ref(), out);
            if let Some(filter) = filter {
                trace(filter, r, direct, seen, out);
            }
        }
        _ => {
            for child in children(e) {
                trace(child, r, direct, seen, out);
            }
        }
    }
}

fn trace_field(
    r: &Recipe,
    source: &str,
    field: &str,
    path: &[String],
    direct: bool,
    out: &mut Lineage,
) {
    let via: Vec<_> = path.iter().map(|p| format!("relationship:{p}")).collect();
    if direct {
        out.depends_on.insert(match r.output(source) {
            Some(read) => output_column_node(read, field),
            None => format!("source:{source}/field:{field}"),
        });
        out.depends_on.extend(via.iter().cloned());
    }
    out.origins
        .insert((source.into(), field.into(), path.to_vec()));
    // A field reached along a to-one path is broadcast context from a
    // coarser record; it keeps that record's grain as its origin.
    let rels: Vec<_> = path.iter().filter_map(|id| r.relationship(id)).collect();
    let Some(first) = rels.first() else {
        return;
    };
    if rels.iter().any(|x| x.cardinality == Cardinality::OneToMany) {
        return;
    }
    let transition = json!({
        "from": format!("source:{source}"),
        "to": format!("source:{}", first.from),
        "via": via,
        "operation": "broadcast",
        "validated": "to-one lookup; unmatched or ambiguous candidates broadcast null with a status, never a selected value",
        "additive": false,
    });
    if !out.grain_transitions.contains(&transition) {
        out.grain_transitions.push(transition);
    }
}

/// Trace the expression an aggregate reduces. The fields it reads reach this grain
/// through the reduction.
fn trace_reduced(e: &Expr, r: &Recipe, relationship: &str, direct: bool, out: &mut Lineage) {
    let mut input = Lineage::default();
    trace(e, r, direct, &mut BTreeSet::new(), &mut input);
    out.depends_on.append(&mut input.depends_on);
    out.operations.append(&mut input.operations);
    let reduced = |(source, field, _)| (source, field, vec![relationship.to_owned()]);
    out.origins.extend(input.origins.into_iter().map(reduced));
}

fn trace_reduction(
    r: &Recipe,
    relationship: &str,
    function: AggregateFunction,
    field: Option<&String>,
    out: &mut Lineage,
) {
    if let Some(rel) = r.relationship(relationship) {
        if let Some(f) = field {
            out.origins
                .insert((rel.to.clone(), f.clone(), vec![relationship.to_owned()]));
        }
        out.grain_transitions.push(json!({
            "from": format!("source:{}", rel.to),
            "to": format!("source:{}", rel.from),
            "via": format!("relationship:{relationship}"),
            "function": function,
        }));
    }
}

pub(super) fn expression_node(id: String, kind: &str, e: &Expr, r: &Recipe) -> Json {
    stacked_expression_node(id, kind, e, &[e.clone()], r)
}

/// [`expression_node`] for a column of `out`: a stack's column depends on the same
/// column of every output it stacks.
pub(super) fn column_node(id: String, e: &Expr, out: &Output, r: &Recipe) -> Json {
    stacked_expression_node(id, "column", e, &stacked(e, out), r)
}

fn stacked_expression_node(id: String, kind: &str, e: &Expr, read: &[Expr], r: &Recipe) -> Json {
    let mut lineage = Lineage::default();
    for read in read {
        trace(read, r, true, &mut BTreeSet::new(), &mut lineage);
    }
    json!({
        "id": id,
        "kind": kind,
        "formula": formula(e),
        "type": expression_type(e, r).ok().flatten(),
        "depends_on": lineage.depends_on,
        "operations": lineage.operations,
        "measure_origins": lineage.origins.iter().map(|o| origin_json(r, o)).collect::<Vec<_>>(),
        "grain_transitions": lineage.grain_transitions,
        // Always empty: a recipe with an unsupported operation does not load.
        "unsupported": [],
    })
}

/// A contributing source field with the grain it originates at and how it reached
/// the expression: `owned` (read directly), `repeated` (read directly from an outer
/// level of its file, which is coarser than the grain given here), `broadcast` (along a
/// to-one path) or `aggregated` (reduced from a one-to-many detail collection).
fn origin_json(r: &Recipe, (s, f, p): &(String, String, Vec<String>)) -> Json {
    let grain = r.source(s).map(|x| &x.grain);
    let transition = match p.last().and_then(|id| r.relationship(id)) {
        _ if r.output(s).is_some() || p.is_empty() => own_field(r, s, f).name(),
        Some(rel) if rel.cardinality == Cardinality::OneToMany => "aggregated",
        _ => "broadcast",
    };
    json!({"source":anchor_node(r, s),"field":f,"path":p,"origin_grain":grain,"transition":transition})
}

pub(super) fn origins(e: &Expr, r: &Recipe) -> Vec<Json> {
    let mut lineage = Lineage::default();
    trace(e, r, true, &mut BTreeSet::new(), &mut lineage);
    lineage.origins.iter().map(|o| origin_json(r, o)).collect()
}

/// [`origins`] of a column of `out`, which for a stack reads the same column of
/// every stacked output.
pub(super) fn column_origins(e: &Expr, out: &Output, r: &Recipe) -> Vec<Json> {
    let mut lineage = Lineage::default();
    for e in stacked(e, out) {
        trace(&e, r, true, &mut BTreeSet::new(), &mut lineage);
    }
    lineage.origins.iter().map(|o| origin_json(r, o)).collect()
}

/// `e`, and for a stack `e` read from each stacked output in place of the anchor.
fn stacked(e: &Expr, out: &Output) -> Vec<Expr> {
    let mut all = vec![e.clone()];
    for part in &out.stack {
        let mut from_part = |name: &str| {
            Ok(Expr::Field {
                source: part.clone(),
                field: name.into(),
                path: vec![],
            })
        };
        if let Ok(read) = super::output_scope::rewrite_output_refs(e, &out.anchor, &mut from_part) {
            all.push(read);
        }
    }
    all
}

/// The node ID of a source, or of the output whose rows are read as one.
pub(super) fn anchor_node(r: &Recipe, id: &str) -> String {
    let kind = r.output(id).map_or("source", |_| "output");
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
    part_of(out, kind, name)
}
