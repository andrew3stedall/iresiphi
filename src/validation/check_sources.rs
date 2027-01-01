//! Checks of sources and of the relationships between them.
use super::{
    check_populations::{check_period_match, check_populations},
    declarations::{field, key_field, relationship, relationship_reads, rows_subject, source},
    error,
    expressions::{children, expression_type, fields_read},
    faults::{Faults, Place, cycles},
};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn check_sources(r: &Recipe, faults: &mut Faults) {
    for s in &r.sources {
        // The rows of an output or of a population, which are checked with it. A name
        // that two sources share finds the fields of only one.
        if r.output(&s.id).is_some() || r.population(&s.id).is_some() || faults.relies_on(&s.id) {
            continue;
        }
        let subject = format!("source:{}", s.id);
        let mut inherited = s.projection.each.iter().flat_map(|step| &step.inherit);
        if !s.projection.each.is_empty()
            && !inherited.any(|name| faults.relies_on_field(&s.id, name))
        {
            faults.check(&subject, s.projection.check_json_projection());
        }
        check_identity(r, s, &subject, faults);
        for u in &s.unique {
            check_unique_key(r, s, u, &subject, faults);
        }
    }
    check_populations(r, faults);
}

fn check_identity(r: &Recipe, s: &Source, subject: &str, faults: &mut Faults) {
    if s.identity.is_empty() || s.grain.is_empty() {
        let why = "identity and grain must be explicit";
        faults.fail(subject, error("INVALID_IDENTITY", why));
    }
    for key in s.identity.iter().chain(&s.grain) {
        if !faults.relies_on_field(&s.id, key) {
            faults.check(subject, field(r, &s.id, key));
        }
    }
    let nullable = |key: &String| field(r, &s.id, key).is_ok_and(|field| field.nullable);
    if s.identity.iter().any(nullable) {
        faults.fail(
            subject,
            error("INVALID_IDENTITY", "identity cannot be nullable"),
        );
    }
}

fn check_unique_key(r: &Recipe, s: &Source, u: &UniqueKey, subject: &str, faults: &mut Faults) {
    let invalid = |why: String| {
        error(
            "INVALID_UNIQUE_KEY",
            format!("source {} unique check {} {why}", s.id, u.id),
        )
    };
    if u.keys.is_empty() {
        faults.fail(subject, invalid("requires at least one key field".into()));
    }
    let mut seen = BTreeSet::new();
    for key in &u.keys {
        if !seen.insert(key.as_str()) {
            faults.fail(subject, invalid(format!("repeats key field {key:?}")));
        } else if !faults.relies_on_field(&s.id, key) {
            faults.check(subject, field(r, &s.id, key));
        }
    }
}

pub(super) fn check_relationships(r: &Recipe, faults: &mut Faults) {
    for rel in &r.relationships {
        let subject = &format!("relationship:{}", rel.id);
        if !check_ends(r, rel, subject, faults) {
            faults.breaks(&rel.id);
            continue;
        }
        check_period_match(r, rel, subject, faults);
        check_keys(r, rel, subject, faults);
        for range in &rel.range_keys {
            check_range(r, rel, range, subject, faults);
        }
        if let Some(validity) = &rel.validity {
            check_validity(r, rel, validity, subject, faults);
        }
    }
    // A key read through other relationships must not need this one again.
    let reads = |id| {
        let read = r.relationship(id).map(|rel| relationship_reads(r, rel));
        let paths = read.into_iter().flatten().flat_map(|(path, _)| path);
        paths.collect()
    };
    for id in cycles(r.relationships.iter().map(|rel| rel.id.as_str()), &reads) {
        let subject = format!("relationship:{id}");
        faults.fail(&subject, error("CYCLIC_DEPENDENCY", id));
    }
    // Relationships never lead from a source back to itself.
    let leads = |id| {
        let from = r.relationships.iter().filter(|rel| rel.from == id);
        from.map(|rel| rel.to.as_str()).collect()
    };
    for id in cycles(r.sources.iter().map(|s| s.id.as_str()), &leads) {
        faults.fail(&rows_subject(r, id), error("CYCLIC_DEPENDENCY", id));
    }
}

/// A relationship joins two declared sources. True when it does.
fn check_ends(r: &Recipe, rel: &Relationship, subject: &str, faults: &mut Faults) -> bool {
    let mut sound = true;
    for end in [&rel.from, &rel.to] {
        if faults.relies_on(end) {
            continue;
        }
        if r.output(end).is_some() {
            let message = format!(
                "relationship {} joins output {end}, but relationships join sources; a later output reads {end} by anchoring at it",
                rel.id
            );
            faults.fail(subject, error("INVALID_RELATIONSHIP", message));
            sound = false;
        } else {
            sound &= faults.check(subject, source(r, end));
        }
    }
    sound
}

/// The key fields of both ends pair up and have equal types.
fn check_keys(r: &Recipe, rel: &Relationship, subject: &str, faults: &mut Faults) {
    if (rel.from_keys.is_empty() && rel.range_keys.is_empty() && rel.validity.is_none())
        || rel.from_keys.len() != rel.to_keys.len()
    {
        let why = "keys must be nonempty and same length";
        faults.fail(subject, error("INVALID_RELATIONSHIP", why));
        return;
    }
    let period = rel.period.iter().map(|period| &period.key);
    let names = check_key_names(rel, rel.matching_inputs(), period);
    faults.check(subject, names);
    let names = check_key_names(rel, rel.to_keys.iter(), std::iter::empty());
    faults.check(subject, names);
    for (a, b) in rel.from_keys.iter().zip(&rel.to_keys) {
        let from = key_type(r, rel, &rel.from, a, subject, faults);
        let to = key_type(r, rel, &rel.to, b, subject, faults);
        if let (Some(from), Some(to)) = (from, to)
            && from != to
        {
            let why = "relationship keys require equal types";
            faults.fail(subject, error("TYPE_MISMATCH", why));
        }
    }
}

/// The type of a key of `end`, which is one of the two sources. None when it has a
/// fault or relies on one.
fn key_type(
    r: &Recipe,
    rel: &Relationship,
    end: &str,
    key: &Key,
    subject: &str,
    faults: &mut Faults,
) -> Option<Type> {
    if let Some(e) = &key.calculation {
        return calculated_type(r, rel, end, key, e, (subject, faults), end == rel.to);
    }
    if end == rel.from {
        return lookup_field(r, end, &key.name, subject, faults).map(|f| f.data_type.clone());
    }
    own_field(r, end, &key.name, subject, faults).map(|f| f.data_type.clone())
}

fn calculated_type(
    r: &Recipe,
    rel: &Relationship,
    source: &str,
    key: &Key,
    expr: &Expr,
    (subject, faults): (&str, &mut Faults),
    own_fields: bool,
) -> Option<Type> {
    let typed = |e: &Expr| expression_type(e, r).map(drop);
    if !faults.expression(subject, expr, Place::Alone, &typed) {
        return None;
    }
    faults.value(
        subject,
        calculated_key(r, rel, source, key, expr, own_fields),
    )
}

/// A field that a lookup reads from where it starts, which may follow other lookups.
fn lookup_field<'a>(
    r: &'a Recipe,
    source: &str,
    name: &str,
    subject: &str,
    faults: &mut Faults,
) -> Option<&'a Field> {
    if faults.relies_on_key(source, name) {
        return None;
    }
    faults.value(subject, key_field(r, source, name))
}

fn own_field<'a>(
    r: &'a Recipe,
    source: &str,
    name: &str,
    subject: &str,
    faults: &mut Faults,
) -> Option<&'a Field> {
    if faults.relies_on_field(source, name) {
        return None;
    }
    faults.value(subject, field(r, source, name))
}

/// The values of one side are told apart by name. A calculation can have the name of a
/// field, when it is a feature called the same, and would then be compared in its place.
fn check_key_names<'a>(
    rel: &Relationship,
    keys: impl Iterator<Item = &'a Key>,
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
    own_fields: bool,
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
        if starts != source || (own_fields && !path.is_empty()) {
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

/// A value and the bounds it is matched between are all matching comparable types
/// (Int64, Decimal, Date or Timestamp).
fn check_range(
    r: &Recipe,
    rel: &Relationship,
    range: &RangeKey,
    subject: &str,
    faults: &mut Faults,
) {
    let value = match &range.value.calculation {
        Some(expr) => calculated_type(
            r,
            rel,
            &rel.from,
            &range.value,
            expr,
            (subject, faults),
            true,
        ),
        None => lookup_field(r, &rel.from, &range.value.name, subject, faults)
            .map(|field| field.data_type.clone()),
    };
    let lower = own_field(r, &rel.to, &range.lower, subject, faults);
    let upper = own_field(r, &rel.to, &range.upper, subject, faults);
    let (Some(value), Some(lower), Some(upper)) = (value, lower, upper) else {
        return;
    };
    if !matches!(
        (&value, &lower.data_type, &upper.data_type),
        (Type::Int64, Type::Int64, Type::Int64)
            | (Type::Decimal, Type::Decimal, Type::Decimal)
            | (Type::Date, Type::Date, Type::Date)
            | (Type::Timestamp, Type::Timestamp, Type::Timestamp)
    ) {
        let why = "range keys require matching ordered types (Int64, Decimal, Date or Timestamp)";
        faults.fail(subject, error("TYPE_MISMATCH", why));
    }
}

/// The fields that say when a record is valid are all Dates or all Timestamps,
/// and only the end may be open.
fn check_validity(
    r: &Recipe,
    rel: &Relationship,
    v: &Validity,
    subject: &str,
    faults: &mut Faults,
) {
    let field = v
        .date
        .calculation
        .is_none()
        .then(|| own_field(r, &rel.from, &v.date.name, subject, faults))
        .flatten();
    let date = match &v.date.calculation {
        Some(expr) => calculated_type(r, rel, &rel.from, &v.date, expr, (subject, faults), true),
        None => field.map(|field| field.data_type.clone()),
    };
    let from = own_field(r, &rel.to, &v.valid_from, subject, faults);
    let to = own_field(r, &rel.to, &v.valid_to, subject, faults);
    let mut domain: Option<&Type> = None;
    let mut bad_type = false;
    let bounds = [from, to]
        .into_iter()
        .flatten()
        .map(|field| &field.data_type);
    for kind in date.iter().chain(bounds) {
        match kind {
            t @ (Type::Date | Type::Timestamp) => {
                if domain.is_some_and(|prev| prev != t) {
                    bad_type = true;
                }
                domain = Some(t);
            }
            _ => bad_type = true,
        }
    }
    if bad_type {
        let why = "validity fields require all Date or all Timestamp";
        faults.fail(subject, error("TYPE_MISMATCH", why));
    }
    let mut required = [field, from].into_iter().flatten();
    if required.any(|field| field.nullable) {
        let why = "invoice date and valid_from are required";
        faults.fail(subject, error("INVALID_RELATIONSHIP", why));
    }
}
