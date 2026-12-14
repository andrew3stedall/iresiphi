//! Checks of sources and of the relationships between them.
use super::{
    check_populations::{check_period_match, check_populations},
    declarations::{field, key_field, relationship, relationship_reads, source},
    error,
    expressions::{children, expression_type, fields_read},
};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn check_sources(r: &Recipe) -> Result<()> {
    for s in &r.sources {
        // The rows of an output, whose columns are checked with it.
        if r.output(&s.id).is_some() {
            continue;
        }
        if !s.projection.each.is_empty() {
            s.projection.check_json_projection()?;
        }
        check_identity(r, s)?;
        for u in &s.unique {
            check_unique_key(r, s, u)?;
        }
    }
    check_populations(r)
}

fn check_identity(r: &Recipe, s: &Source) -> Result<()> {
    if s.identity.is_empty() || s.grain.is_empty() {
        return Err(error(
            "INVALID_IDENTITY",
            "identity and grain must be explicit",
        ));
    }
    for key in s.identity.iter().chain(&s.grain) {
        field(r, &s.id, key)?;
    }
    for key in &s.identity {
        if field(r, &s.id, key)?.nullable {
            return Err(error("INVALID_IDENTITY", "identity cannot be nullable"));
        }
    }
    Ok(())
}

fn check_unique_key(r: &Recipe, s: &Source, u: &UniqueKey) -> Result<()> {
    let invalid = |why: String| {
        error(
            "INVALID_UNIQUE_KEY",
            format!("source {} unique check {} {why}", s.id, u.id),
        )
    };
    if u.keys.is_empty() {
        return Err(invalid("requires at least one key field".into()));
    }
    let mut seen = BTreeSet::new();
    for key in &u.keys {
        if !seen.insert(key.as_str()) {
            return Err(invalid(format!("repeats key field {key:?}")));
        }
        field(r, &s.id, key)?;
    }
    Ok(())
}

pub(super) fn check_relationships(r: &Recipe) -> Result<()> {
    for rel in &r.relationships {
        check_ends(r, rel)?;
        check_period_match(r, rel)?;
        check_keys(r, rel)?;
        for range in &rel.range_keys {
            check_range(r, rel, range)?;
        }
        if let Some(validity) = &rel.validity {
            check_validity(r, rel, validity)?;
        }
    }
    let mut done = BTreeSet::new();
    for rel in &r.relationships {
        check_key_cycle(rel, r, &mut BTreeSet::new(), &mut done)?;
    }
    let mut done = BTreeSet::new();
    for s in &r.sources {
        check_source_cycle(&s.id, r, &mut BTreeSet::new(), &mut done)?;
    }
    Ok(())
}

/// A relationship joins two declared sources.
fn check_ends(r: &Recipe, rel: &Relationship) -> Result<()> {
    for end in [&rel.from, &rel.to] {
        if r.output(end).is_some() {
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
    Ok(())
}

/// The key fields of both ends pair up and have equal types.
fn check_keys(r: &Recipe, rel: &Relationship) -> Result<()> {
    if (rel.from_keys.is_empty() && rel.range_keys.is_empty())
        || rel.from_keys.len() != rel.to_keys.len()
    {
        return Err(error(
            "INVALID_RELATIONSHIP",
            "keys must be nonempty and same length",
        ));
    }
    let ranges = rel.range_keys.iter().map(|range| &range.value);
    let date = rel.validity.iter().map(|validity| &validity.date);
    let period = rel.period.iter().map(|period| &period.key);
    check_key_names(rel, &rel.from_keys, ranges.chain(date).chain(period))?;
    check_key_names(rel, &rel.to_keys, std::iter::empty())?;
    for (a, b) in rel.from_keys.iter().zip(&rel.to_keys) {
        let from = match &a.calculation {
            Some(e) => calculated_key(r, rel, &rel.from, a, e)?,
            None => key_field(r, &rel.from, &a.name)?.data_type.clone(),
        };
        let to = match &b.calculation {
            Some(e) => calculated_key(r, rel, &rel.to, b, e)?,
            None => field(r, &rel.to, &b.name)?.data_type.clone(),
        };
        if from != to {
            return Err(error(
                "TYPE_MISMATCH",
                "relationship keys require equal types",
            ));
        }
    }
    Ok(())
}

/// The values of one side are told apart by name. A calculation can have the name of a
/// field, when it is a feature called the same, and would then be compared in its place.
fn check_key_names<'a>(
    rel: &Relationship,
    keys: &'a [Key],
    fields: impl Iterator<Item = &'a String>,
) -> Result<()> {
    let calculation = |key: &Key| {
        key.calculation
            .as_ref()
            .map(|e| serde_json::to_string(e).expect("an expression is JSON"))
    };
    let mut named: BTreeMap<_, _> = fields.map(|name| (name, None)).collect();
    for key in keys {
        let calculation = calculation(key);
        if *named.entry(&key.name).or_insert(calculation.clone()) != calculation {
            return Err(error(
                "INVALID_RELATIONSHIP",
                format!(
                    "relationship {} has two different keys called {}; give the feature another name",
                    rel.id, key.name
                ),
            ));
        }
    }
    Ok(())
}

/// The type of a key that is calculated from the records of `source`. It reads their
/// own fields and, on the side a relationship starts from, fields of earlier lookups.
fn calculated_key(
    r: &Recipe,
    rel: &Relationship,
    source: &str,
    key: &Key,
    e: &Expr,
) -> Result<Type> {
    let refused = |code, why: &str| {
        Err(error(
            code,
            format!("relationship {} key {}: {why}", rel.id, key.name),
        ))
    };
    if aggregates(e, r, &mut BTreeSet::new()) {
        return refused(
            "GRAIN_VIOLATION",
            "a key is calculated for one record and cannot total others",
        );
    }
    let data_type = expression_type(e, r)?;
    let reads = fields_read(e, r);
    if reads.is_empty() {
        return refused("INVALID_RELATIONSHIP", "a calculated key must read a field");
    }
    for (read, path, _) in reads {
        let starts = match path.first() {
            Some(id) => &relationship(r, id)?.from,
            None => read,
        };
        if starts != source || (source == rel.to && !path.is_empty()) {
            return refused(
                "INVALID_PATH",
                &format!("a key of {source} reads only that record's values"),
            );
        }
    }
    data_type.map_or_else(
        || refused("TYPE_MISMATCH", "the key has no type; it is always null"),
        Ok,
    )
}

/// Whether `e`, or a feature it uses, holds an aggregate.
fn aggregates<'a>(e: &'a Expr, r: &'a Recipe, seen: &mut BTreeSet<&'a str>) -> bool {
    match e {
        Expr::Aggregate { .. } => true,
        Expr::Feature { id } => {
            seen.insert(id) && r.feature(id).is_some_and(|f| aggregates(&f.expr, r, seen))
        }
        _ => children(e).into_iter().any(|e| aggregates(e, r, seen)),
    }
}

/// A value and the bounds it is matched between are all integers or all decimals.
fn check_range(r: &Recipe, rel: &Relationship, range: &RangeKey) -> Result<()> {
    let value = key_field(r, &rel.from, &range.value)?;
    let lower = field(r, &rel.to, &range.lower)?;
    let upper = field(r, &rel.to, &range.upper)?;
    if !matches!(
        (&value.data_type, &lower.data_type, &upper.data_type),
        (Type::Int64, Type::Int64, Type::Int64) | (Type::Decimal, Type::Decimal, Type::Decimal)
    ) {
        return Err(error(
            "TYPE_MISMATCH",
            "range keys require matching numeric types (Int64 or Decimal)",
        ));
    }
    Ok(())
}

/// The fields that say when a record is valid are dates, and only the end may be open.
fn check_validity(r: &Recipe, rel: &Relationship, v: &Validity) -> Result<()> {
    for (s, k) in [
        (&rel.from, &v.date),
        (&rel.to, &v.valid_from),
        (&rel.to, &v.valid_to),
    ] {
        if field(r, s, k)?.data_type != Type::Date {
            return Err(error("TYPE_MISMATCH", "validity fields require Date"));
        }
    }
    if field(r, &rel.from, &v.date)?.nullable || field(r, &rel.to, &v.valid_from)?.nullable {
        return Err(error(
            "INVALID_RELATIONSHIP",
            "invoice date and valid_from are required",
        ));
    }
    Ok(())
}

/// A key read through other relationships must not need this one again. `active` holds
/// the relationships being followed, and `done` those already known to end.
fn check_key_cycle<'a>(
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
    for (path, _) in relationship_reads(r, rel) {
        for id in path {
            check_key_cycle(relationship(r, id)?, r, active, done)?;
        }
    }
    active.remove(rel.id.as_str());
    done.insert(&rel.id);
    Ok(())
}

/// Relationships never lead from a source back to itself.
fn check_source_cycle<'a>(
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
        check_source_cycle(&rel.to, r, active, done)?;
    }
    active.remove(id);
    done.insert(id);
    Ok(())
}
