//! Lookups that found several records which agree on every field the recipe reads.
use super::{check, lookups::Candidates, records::Records};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

/// Direct fields of `rel.from` that `rel` reads to compute its keys, range
/// values, validity date, and period key (following any dotted bridge key to
/// its starting hop on `rel.from`).
fn rel_direct_inputs(
    recipe: &Recipe,
    rel_id: &str,
    visited: &mut BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
    let Some(rel) = recipe.relationships.iter().find(|r| r.id == rel_id) else {
        return;
    };
    for key_name in rel
        .from_keys
        .iter()
        .chain(rel.range_keys.iter().map(|rk| &rk.value))
    {
        let (path, field) = crate::validation::key_path(recipe, &rel.from, key_name);
        if path.is_empty() {
            out.insert(field.to_owned());
        } else if visited.insert(path[0].to_owned()) {
            rel_direct_inputs(recipe, path[0], visited, out);
        }
    }
    if let Some(v) = &rel.validity {
        out.insert(v.date.clone());
    }
    if let Some(pm) = &rel.period {
        out.insert(pm.key.clone());
    }
}

fn record_path_reads(
    recipe: &Recipe,
    path: &[&str],
    field: &str,
    read_fields: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let Some(&last_id) = path.last() else {
        return;
    };
    let last_fields = read_fields.entry(last_id.to_owned()).or_default();
    last_fields.insert(field.to_owned());
    for pair in path.windows(2) {
        let mut visited = BTreeSet::new();
        rel_direct_inputs(
            recipe,
            pair[1],
            &mut visited,
            read_fields.entry(pair[0].to_owned()).or_default(),
        );
    }
}

fn collect_expr_reads(
    expr: &Expr,
    recipe: &Recipe,
    seen_features: &mut BTreeSet<String>,
    read_fields: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match expr {
        Expr::Field { field, path, .. } if !path.is_empty() => {
            let hops: Vec<&str> = path.iter().map(String::as_str).collect();
            record_path_reads(recipe, &hops, field, read_fields);
        }
        Expr::Feature { id } => {
            if seen_features.insert(id.clone()) {
                if let Some(f) = recipe.features.iter().find(|f| f.id == *id) {
                    collect_expr_reads(&f.expr, recipe, seen_features, read_fields);
                }
            }
        }
        _ => {
            for child in crate::validation::children(expr) {
                collect_expr_reads(child, recipe, seen_features, read_fields);
            }
        }
    }
}

/// For each relationship, the set of target fields the recipe reads through it:
/// fields referenced by expressions, fields read by downstream hops in
/// multi-hop paths or dotted keys, and allocation quantity/partition fields.
pub(super) fn read_fields_by_relationship(recipe: &Recipe) -> BTreeMap<String, BTreeSet<String>> {
    let mut read_fields: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut seen_features = BTreeSet::new();
    for output in &recipe.outputs {
        if let Some(e) = &output.eligibility {
            collect_expr_reads(e, recipe, &mut seen_features, &mut read_fields);
        }
        for column in &output.columns {
            collect_expr_reads(&column.expr, recipe, &mut seen_features, &mut read_fields);
        }
        if let Some(e) = &output.filter {
            collect_expr_reads(e, recipe, &mut seen_features, &mut read_fields);
        }
        for agg in &output.aggregates {
            collect_expr_reads(&agg.expr, recipe, &mut seen_features, &mut read_fields);
            if let Some(f) = &agg.filter {
                collect_expr_reads(f, recipe, &mut seen_features, &mut read_fields);
            }
        }
        for a in &output.allocations {
            collect_expr_reads(&a.weight, recipe, &mut seen_features, &mut read_fields);
            if let Some(f) = &a.recipient_filter {
                collect_expr_reads(f, recipe, &mut seen_features, &mut read_fields);
            }
            let via_fields = read_fields.entry(a.via.clone()).or_default();
            via_fields.insert(a.quantity.field.clone());
            via_fields.extend(a.partition.iter().cloned());
        }
    }
    for rel in &recipe.relationships {
        for key_name in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            let (path, field) = crate::validation::key_path(recipe, &rel.from, key_name);
            if !path.is_empty() {
                record_path_reads(recipe, &path, field, &mut read_fields);
            }
        }
    }
    read_fields
}

fn values_agree(a: &Value, b: &Value) -> Result<bool> {
    match (a, b) {
        (Value::Null, Value::Null) => Ok(true),
        (Value::Null, _) | (_, Value::Null) => Ok(false),
        _ => Ok(crate::eval::compare(a, b)? == Some(std::cmp::Ordering::Equal)),
    }
}

fn rows_agree_on_fields(rows: &[&Row], fields: &BTreeSet<String>) -> Result<bool> {
    let Some((first, rest)) = rows.split_first() else {
        return Ok(true);
    };
    for field in fields {
        let expected = first.fields.get(field).unwrap_or(&Value::Null);
        for other in rest {
            let actual = other.fields.get(field).unwrap_or(&Value::Null);
            if !values_agree(expected, actual)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// For each anchor line `l`, whether `rel` has more than one non-shared
/// candidate and every candidate agrees on all fields the recipe reads from
/// `rel`. Fetches only the duplicate candidates when `rel.to` (or its
/// population recipient source) was spilled.
#[allow(clippy::too_many_arguments)]
pub(super) fn candidates_agree_for_rel(
    Records {
        sources,
        streams,
        populations,
        ..
    }: Records<'_>,
    rel: &Relationship,
    right: &[Row],
    found: &[Candidates],
    shared: &[bool],
    read_fields: &BTreeSet<String>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<bool>> {
    let mut agreed = vec![false; found.len()];
    if rel.cardinality == Cardinality::OneToMany {
        return Ok(agreed);
    }
    let multi: Vec<usize> = (0..found.len())
        .filter(|&l| !shared[l] && found[l].len() > 1)
        .collect();
    if multi.is_empty() {
        return Ok(agreed);
    }
    if read_fields.is_empty() {
        for l in multi {
            agreed[l] = true;
        }
        return Ok(agreed);
    }
    let pop = populations.get(&rel.to);
    let spilled_target = match pop {
        Some(members) => streams.spilled(&members.recipients),
        None => streams.spilled(&rel.to),
    };
    if !spilled_target {
        for l in multi {
            let candidates: Vec<&Row> = found[l].iter().map(|&c| &right[c]).collect();
            agreed[l] = rows_agree_on_fields(&candidates, read_fields)?;
        }
        return Ok(agreed);
    }
    let source = pop.map_or(rel.to.as_str(), |members| members.recipients.as_str());
    let projection = streams.spill_projection(source, |field| read_fields.contains(field));
    let batch_size = policy.limits.batch_rows.max(1);
    for chunk in multi.chunks(batch_size) {
        check(cancel)?;
        match pop {
            None => {
                let positions: Vec<usize> = chunk
                    .iter()
                    .flat_map(|&l| found[l].iter().copied())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let fetched_rows = streams
                    .fetch(
                        &rel.to,
                        &sources[&rel.to],
                        &positions,
                        projection.as_ref(),
                        cancel,
                    )
                    .map_err(|e| {
                        if e.code == "CANCELLED" {
                            Error::new("CANCELLED", "execution", "run cancelled")
                        } else {
                            e
                        }
                    })?;
                let by_pos: BTreeMap<usize, Row> =
                    positions.into_iter().zip(fetched_rows).collect();
                for &l in chunk {
                    let candidates: Vec<&Row> = found[l].iter().map(|c| &by_pos[c]).collect();
                    agreed[l] = rows_agree_on_fields(&candidates, read_fields)?;
                }
            }
            Some(members) => {
                let recipient_positions: Vec<usize> = chunk
                    .iter()
                    .flat_map(|&l| found[l].iter().map(|&c| members.recipient(c)))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let fetched_rows = streams
                    .fetch(
                        &members.recipients,
                        &sources[&members.recipients],
                        &recipient_positions,
                        projection.as_ref(),
                        cancel,
                    )
                    .map_err(|e| {
                        if e.code == "CANCELLED" {
                            Error::new("CANCELLED", "execution", "run cancelled")
                        } else {
                            e
                        }
                    })?;
                let recipients_by_pos: BTreeMap<usize, Row> =
                    recipient_positions.into_iter().zip(fetched_rows).collect();
                for &l in chunk {
                    let built: Vec<Row> = found[l]
                        .iter()
                        .map(|&c| members.key(c, &recipients_by_pos[&members.recipient(c)]))
                        .collect();
                    let refs: Vec<&Row> = built.iter().collect();
                    agreed[l] = rows_agree_on_fields(&refs, read_fields)?;
                }
            }
        }
    }
    Ok(agreed)
}
