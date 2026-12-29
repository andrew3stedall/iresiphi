//! Describe a recipe's steps as nodes that name what they depend on. It reads no file.
use super::{
    declarations::{
        activity, completeness_rule, key_path, key_reads, population_output, relationship_reads,
    },
    dependencies::{Dependencies, output_dependencies},
    expand::expand,
    expressions::too_deep,
    formula::{formula, measure_formula},
    levels::{level_of, levels},
    lineage::{anchor_node, column_node, expression_node},
    output_scope::{
        Purpose, aggregate_type, computed_scope, computed_type, group_scope, line_scope,
    },
    schema::{output_columns, output_schema},
    validate,
};
use crate::model::*;
use crate::names::names;
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;

fn sorted<'a, T>(items: &'a [T], id: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let mut items: Vec<_> = items.iter().collect();
    items.sort_by(|a, b| id(a).cmp(id(b)));
    items
}

/// Logical explanation with stable declaration IDs. It never opens sources,
/// runs data checks or claims a cost optimum.
pub fn explain(declared: &Recipe) -> Json {
    let deep = too_deep(declared).into_iter().map(Error::completed);
    if let Some(e) = Error::first_of(deep) {
        return json!({"valid": false, "diagnostic": e});
    }
    let r = &expand(declared);
    let mut nodes = vec![];
    for s in sorted(&r.sources, |s| &s.id) {
        if r.population(&s.id).is_none() && r.output(&s.id).is_none() {
            nodes.push(source_node(s));
        }
    }
    for p in sorted(&r.populations, |p| &p.id) {
        nodes.push(population_node(r, p));
    }
    for rel in sorted(&r.relationships, |x| &x.id) {
        nodes.push(relationship_node(r, rel));
    }
    for f in sorted(&r.features, |f| &f.id) {
        nodes.push(expression_node(
            format!("feature:{}", f.id),
            "feature",
            &f.expr,
            r,
        ));
    }
    let dependencies = output_dependencies(r);
    for out in sorted(&r.outputs, |o| &o.id) {
        output_nodes(r, out, &dependencies, &mut nodes);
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
        // Always empty: a recipe with an unsupported operation does not load.
        "unsupported": [],
    })
}

fn source_node(s: &Source) -> Json {
    let mut scan = json!({
        "id": format!("source:{}", s.id),
        "kind": "scan",
        "placement": "local",
        "fields": s.projection.fields.iter().map(|(name, f)| json!({"id":format!("source:{}/field:{name}",s.id),"path":f.path,"type":f.data_type,"nullable":f.nullable})).collect::<Vec<_>>(),
        "identity": s.identity,
        "grain": s.grain,
        "estimates": {"rows":null,"bytes":null,"status":"unknown"},
    });
    // A source without an array has one level, which says nothing.
    if s.projection.array.is_some() {
        scan["levels"] = json!(levels(&s.projection));
        for (field, name) in scan["fields"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .zip(s.projection.fields.keys())
        {
            field["level"] = json!(level_of(&s.projection, name));
        }
    }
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
    scan
}

fn relationship_node(r: &Recipe, rel: &Relationship) -> Json {
    let mut depends_on =
        BTreeSet::from([format!("source:{}", rel.from), format!("source:{}", rel.to)]);
    for (via, _) in relationship_reads(r, rel) {
        depends_on.extend(via.iter().map(|id| format!("relationship:{id}")));
    }
    let reads = |source: &str, key| {
        key_reads(r, source, key)
            .into_iter()
            .map(|(via, field)| json!({"via":via,"field":field}))
            .collect::<Vec<_>>()
    };
    let keys: Vec<_> = rel
        .from_keys
        .iter()
        .zip(&rel.to_keys)
        .map(|(from, to)| {
            if from.calculation.is_none() && to.calculation.is_none() {
                let (via, terminal) = key_path(r, &rel.from, &from.name);
                return json!({"from":from.name,"to":to.name,"via":via,"field":terminal});
            }
            json!({
                "from": from.name,
                "to": to.name,
                "from_reads": reads(&rel.from, from),
                "to_reads": reads(&rel.to, to),
            })
        })
        .collect();
    let range_keys: Vec<_> = rel
        .range_keys
        .iter()
        .map(|range| {
            let mut key = json!({
                "value": range.value.name,
                "lower": range.lower,
                "upper": range.upper,
                "bounds": range.bounds,
                "predicate": range_predicate(range),
            });
            if range.value.calculation.is_some() {
                key["reads"] = json!(reads(&rel.from, &range.value));
            } else {
                let (via, terminal) = key_path(r, &rel.from, &range.value.name);
                key["via"] = json!(via);
                key["field"] = json!(terminal);
            }
            key
        })
        .collect();
    let mut node = json!({
        "id": format!("relationship:{}", rel.id),
        "kind": if rel.cardinality == Cardinality::OneToMany { "detail" } else { "checked_lookup" },
        "from": format!("source:{}", rel.from),
        "to": format!("source:{}", rel.to),
        "keys": keys,
        "cardinality": rel.cardinality,
        "validity": rel.validity.as_ref().map(|v| json!({"date":v.date.name,"valid_from":v.valid_from,"valid_to":v.valid_to,"predicate":"valid_from <= date < valid_to; null valid_to is open-ended"})),
        "strict": rel.strict,
        "depends_on": depends_on,
    });
    if !range_keys.is_empty() {
        node["range_keys"] = json!(range_keys);
    }
    if let Some(v) = &rel.validity
        && v.date.calculation.is_some()
    {
        node["validity"]["reads"] = json!(reads(&rel.from, &v.date));
    }
    if let Some(pm) = &rel.period {
        node["period"] = json!({"key": pm.key, "date": pm.date, "derive": pm.calendar.derivation(),
            "rule": format!("the member's period equals the {} of the date as recorded; dates are business-local and never converted between time zones", pm.calendar.key_description())});
        if pm.calendar != Calendar::Month {
            node["period"]["calendar"] = json!(pm.calendar);
        }
    }
    node
}

fn range_predicate(range: &RangeKey) -> String {
    let (after, before) = match range.bounds {
        RangeBounds::HalfOpen => ("<=", "<"),
        RangeBounds::Inclusive => ("<=", "<="),
        RangeBounds::UpperInclusive => ("<", "<="),
        RangeBounds::Exclusive => ("<", "<"),
    };
    format!(
        "{} {after} {} {before} {}; null bounds are open-ended",
        range.lower, range.value, range.upper
    )
}

/// The nodes of one output: its predicates, columns, measures, computed columns and
/// allocations, then the output itself, which names them.
fn output_nodes(r: &Recipe, out: &Output, dependencies: &Dependencies, nodes: &mut Vec<Json>) {
    let base = format!("output:{}", out.id);
    let anchor_grain = r
        .source(&out.anchor)
        .map(|s| s.grain.clone())
        .unwrap_or_default();
    let grouped = !out.aggregates.is_empty();
    let stages = predicate_nodes(r, out);
    let mut columns = vec![];
    for c in &out.columns {
        let id = format!("{base}/column:{}", c.name);
        columns.push(column_node(id, &c.expr, out, r));
    }
    for tier in &out.graduated {
        columns.push(json!({
            "id": format!("{base}/graduated:{}", tier.name),
            "kind": "graduated",
            "graduated": tier,
            "ownership": "owned",
            "depends_on": [format!("relationship:{}", tier.relationship)],
        }));
    }
    for window in &out.windows {
        columns.push(json!({
            "id": format!("{base}/window:{}", window.name),
            "kind": "window",
            "depends_on": [format!("output:{}", out.anchor)],
            "window": window,
            "ownership": "broadcast",
            "tie_breaker": "anchor output row order",
            "null_order": "last",
        }));
    }
    for a in &out.aggregates {
        columns.push(measure_node(r, out, a, &anchor_grain));
    }
    for c in &out.computed {
        columns.push(computed_node(r, out, c));
    }
    for a in &out.allocations {
        columns.push(allocation_node(r, out, a));
    }
    let ids = |nodes: &[Json]| nodes.iter().map(|n| n["id"].clone()).collect::<Vec<_>>();
    let transitions = if grouped {
        vec![json!({"from":anchor_grain,"to":out.group_by,"operation":"group_by"})]
    } else {
        vec![]
    };
    let mut node = json!({
        "id": base,
        "kind": "output",
        "depends_on": dependencies.subjects(&out.id),
        "anchor": anchor_node(r, &out.anchor),
        "anchor_grain": anchor_grain,
        "grain": if grouped { &out.group_by } else { &anchor_grain },
        "grain_transitions": transitions,
        "population_stages": ids(&stages),
        "columns": ids(&columns),
        "schema": output_columns(r, out),
        "detail": out.detail,
        "output_order": "unspecified",
    });
    let mut parents = out.detail_relationships(r);
    if let (Some(rel), None) = (parents.next(), parents.next()) {
        node["detail_relationship"] = json!(rel.id);
    }
    if population_output(r, out) {
        node["anchor"] = json!(format!("population:{}", out.anchor));
        node["population"] = json!(format!("population:{}", out.anchor));
        node["completeness"] = completeness(r, out);
    }
    if !out.stack.is_empty() {
        let stacked: Vec<_> = out.stack.iter().map(|id| anchor_node(r, id)).collect();
        node["stack"] = json!(stacked);
        node["output_order"] =
            json!("the anchor output's rows, then the rows of each stacked output in order");
    }
    nodes.extend(stages);
    nodes.extend(columns);
    nodes.push(node);
}

names! {
    /// When a predicate or a column of an output applies.
    enum Applies {
        PopulationEligibility = "population_eligibility",
        BeforeGrouping = "before_grouping",
        AfterGrouping = "after_grouping",
        AfterAllocation = "after_allocation",
        FinalSelection = "final_selection",
    }
}
impl Applies {
    /// What an output predicate that applies here keeps.
    fn retains(self) -> &'static str {
        match self {
            Self::AfterAllocation => {
                "population members where the predicate is true; it runs after allocation and never changes shares or the recipients in any denominator"
            }
            Self::AfterGrouping => {
                "group rows where the predicate is true; it changes no measure and no group population"
            }
            Self::PopulationEligibility | Self::BeforeGrouping | Self::FinalSelection => {
                "rows where the predicate is true; false and unknown are excluded"
            }
        }
    }
}

/// The predicates of an output, each with when it applies and what it keeps.
fn predicate_nodes(r: &Recipe, out: &Output) -> Vec<Json> {
    let grouped = !out.aggregates.is_empty();
    let mut nodes = vec![];
    if let Some(p) = &out.eligibility {
        let applies = if grouped {
            Applies::BeforeGrouping
        } else {
            Applies::PopulationEligibility
        };
        nodes.push(("eligibility", p, p.clone(), applies));
    }
    if let Some(p) = &out.filter {
        // Lineage of output-column references is the lineage of their values.
        let (lineage, applies) = if grouped {
            (
                group_scope(p, r, out, Purpose::Lineage),
                Applies::AfterGrouping,
            )
        } else if population_output(r, out) {
            (
                line_scope(p, out, Purpose::Lineage),
                Applies::AfterAllocation,
            )
        } else {
            (
                line_scope(p, out, Purpose::Lineage),
                Applies::FinalSelection,
            )
        };
        nodes.push(("filter", p, lineage.unwrap_or_else(|_| p.clone()), applies));
    }
    nodes
        .into_iter()
        .map(|(name, declared, lineage, applies)| {
            let id = format!("output:{}/{name}", out.id);
            let mut node = expression_node(id, "population_stage", &lineage, r);
            node["formula"] = json!(formula(declared));
            node["applies"] = json!(applies);
            node["retains"] = json!(applies.retains());
            node
        })
        .collect()
}

fn measure_node(r: &Recipe, out: &Output, a: &GroupAggregate, anchor_grain: &[String]) -> Json {
    let id = format!("output:{}/aggregate:{}", out.id, a.name);
    let mut node = expression_node(
        id.clone(),
        "grouped_aggregate",
        &line_scope(&a.expr, out, Purpose::Lineage).unwrap_or_else(|_| a.expr.clone()),
        r,
    );
    node["type"] = json!(aggregate_type(a, r, out).ok().flatten());
    node["function"] = json!(a.function);
    node["formula"] = json!(measure_formula(a));
    node["context_reduction"] = json!(a.context);
    if a.per_line {
        node["per_line"] = json!(true);
    }
    if a.hidden {
        node["hidden"] = json!(true);
    }
    node["input_grain"] = json!(anchor_grain);
    node["grain"] = json!(out.group_by);
    if let Some(p) = &a.filter {
        let mut filter = expression_node(
            format!("{id}/filter"),
            "aggregate_input_filter",
            &line_scope(p, out, Purpose::Lineage).unwrap_or_else(|_| p.clone()),
            r,
        );
        filter["formula"] = json!(formula(p));
        filter["applies"] = json!(Applies::BeforeGrouping);
        filter["retains"] = json!(
            "lines where the predicate is true contribute to this measure only; the group population is unchanged"
        );
        node["input_filter"] = filter;
    }
    node
}

fn computed_node(r: &Recipe, out: &Output, c: &Column) -> Json {
    let mut node = expression_node(
        format!("output:{}/computed:{}", out.id, c.name),
        "computed_column",
        &computed_scope(&c.expr, &c.name, r, out, Purpose::Lineage)
            .unwrap_or_else(|_| c.expr.clone()),
        r,
    );
    node["type"] = json!(computed_type(&c.expr, &c.name, r, out).ok().flatten());
    node["formula"] = json!(formula(&c.expr));
    node["applies"] = json!(Applies::AfterGrouping);
    node["grain"] = json!(out.group_by);
    node
}

pub(super) fn completeness(r: &Recipe, out: &Output) -> Json {
    Json::Object(
        activity(r, out)
            .into_iter()
            .map(|rel| {
                let (rule, statement) = completeness_rule(out, rel);
                (
                    rel.id.clone(),
                    json!({"relationship": format!("relationship:{}", rel.id), "source": format!("source:{}", rel.to), "rule": rule, "statement": statement}),
                )
            })
            .collect(),
    )
}

fn population_node(r: &Recipe, p: &Population) -> Json {
    let member = r.source(&p.id);
    let mut depends_on = vec![format!("source:{}", p.recipients)];
    let mut period = match (&p.period.values, &p.period.from) {
        (Some(values), _) => {
            json!({"field": p.period.field, "calendar": p.period.calendar, "values": values, "source": "listed"})
        }
        (_, Some(from)) => {
            depends_on.push(format!("source:{}", from.source));
            json!({"field": p.period.field, "calendar": p.period.calendar, "from": format!("source:{}/field:{}", from.source, from.field),
                "source": "distinct values of the named field, read at run time"})
        }
        _ => Json::Null,
    };
    if let Some(boundaries) = &p.period.boundaries {
        period["boundaries"] = json!(boundaries);
        period["bounds"] = json!("half_open");
    }
    let filter = p.filter.as_ref().map(|f| {
        let mut node = expression_node(
            format!("population:{}/filter", p.id),
            "population_stage",
            f,
            r,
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

fn allocation_node(r: &Recipe, out: &Output, a: &Allocation) -> Json {
    let base = format!("output:{}/allocation:{}", out.id, a.name);
    let mut node = expression_node(base.clone(), "allocation", &a.weight, r);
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
