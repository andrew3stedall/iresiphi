//! Checks of populations, of the outputs made from them, and of allocations. The
//! contract is in docs/spec/slice-2.md.
use super::{
    check_outputs::check_output_paths,
    declarations::{declared_output, field, population, population_output, relationship, source},
    error,
    expressions::{boolean, check_scale, children, expression_type},
};
use crate::model::*;
use std::collections::BTreeSet;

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
pub(super) fn check_populations(r: &Recipe) -> Result<()> {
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
        let name = &p.period.field;
        if name.is_empty() || recipients.projection.fields.contains_key(name) {
            return Err(invalid_population(format!(
                "period field {name:?} of population {} must be a new name, not a field of {}",
                p.id, p.recipients
            )));
        }
        match (&p.period.values, &p.period.from) {
            (Some(values), None) => check_listed_periods(p, values)?,
            (None, Some(from)) => check_period_source(r, p, from)?,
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

fn check_listed_periods(p: &Population, values: &[String]) -> Result<()> {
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
    Ok(())
}

fn check_period_source(r: &Recipe, p: &Population, from: &FieldRef) -> Result<()> {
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
    Ok(())
}

/// A period-derived key joins finer records to a population by the calendar
/// period of a target date.
pub(super) fn check_period_match(r: &Recipe, rel: &Relationship) -> Result<()> {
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
pub(super) fn check_allocation_types(r: &Recipe, out: &Output) -> Result<()> {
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
pub(super) fn check_population_output(r: &Recipe, out: &Output) -> Result<()> {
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
        check_allocation(r, out, a)?;
    }
    Ok(())
}

/// An allocation shares out each amount within its own partition: one record of the
/// quantity source, and the members that a plain lookup assigns to it.
fn check_allocation(r: &Recipe, out: &Output, a: &Allocation) -> Result<()> {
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
    check_output_paths(&a.weight, r, &out.anchor)?;
    if let Some(filter) = &a.recipient_filter {
        check_output_paths(filter, r, &out.anchor)?;
    }
    Ok(())
}
