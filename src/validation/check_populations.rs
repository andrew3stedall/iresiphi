//! Checks of populations, of the outputs made from them, and of allocations. The
//! contract is in docs/spec/slice-2.md.
use super::{
    check_outputs::check_output_paths,
    declarations::{field, part_of, population_output, relationship, source},
    error,
    expressions::{check_scale, children, expression_type},
    faults::{Faults, Place},
};
use crate::model::*;
use std::collections::BTreeSet;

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
                if let Some(f) = r.feature(id) {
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
pub(super) fn check_populations(r: &Recipe, faults: &mut Faults) {
    for p in r.populations_by_id() {
        let subject = &format!("population:{}", p.id);
        let recipients = check_recipients(r, p, subject, faults);
        if recipients.is_none() {
            faults.breaks(&p.id);
        }
        // A member has the identity of its recipient, which is reported with the source.
        for key in recipients
            .iter()
            .flat_map(|s| s.identity.iter().chain(&s.grain))
        {
            if field(r, &p.recipients, key).is_err() {
                faults.breaks_field(&p.id, key);
            }
        }
        let name = &p.period.field;
        if name.is_empty() || recipients.is_some_and(|s| s.projection.fields.contains_key(name)) {
            let fault = invalid_population(format!(
                "period field {name:?} of population {} must be a new name, not a field of {}",
                p.id, p.recipients
            ));
            faults.fail(subject, fault);
            faults.breaks_field(&p.id, name);
        }
        match (p.period.calendar, &p.period.from, &p.period.boundaries) {
            (Calendar::Custom, Some(from), Some(bounds)) => {
                for name in [&bounds.start, &bounds.end] {
                    if !faults.relies_on_field(&from.source, name)
                        && let Some(declared) = faults.value(subject, field(r, &from.source, name))
                        && declared.data_type != Type::Date
                    {
                        faults.fail(
                            subject,
                            error("TYPE_MISMATCH", "custom period boundaries must be dates"),
                        );
                    }
                }
            }
            (Calendar::Custom, _, _) => faults.fail(
                subject,
                invalid_population(
                    "a custom calendar requires a period source with start and end date fields",
                ),
            ),
            (_, _, Some(_)) => faults.fail(
                subject,
                invalid_population("period boundaries apply only to a custom calendar"),
            ),
            _ => {}
        }
        match (&p.period.values, &p.period.from) {
            (Some(values), None) => check_listed_periods(p, values, subject, faults),
            (None, Some(from)) => check_period_source(r, p, from, subject, faults),
            _ => {
                let fault = invalid_population(format!(
                    "population {} declares its periods either as listed values or from a named source field, exactly one of the two; nothing infers them",
                    p.id
                ));
                faults.fail(subject, fault);
            }
        }
        if let Some(filter) = &p.filter {
            let subject = &format!("population:{}/filter", p.id);
            faults.predicate(subject, filter, Place::Alone, &|e| expression_type(e, r));
            faults.expression(subject, filter, Place::Alone, &|e| {
                recipient_predicate(e, r, &p.recipients, &mut BTreeSet::new())
            });
        }
    }
}

/// The source that the population crosses with its periods. None when it has none that
/// can be relied on.
fn check_recipients<'a>(
    r: &'a Recipe,
    p: &Population,
    subject: &str,
    faults: &mut Faults,
) -> Option<&'a Source> {
    let id = &p.recipients;
    if faults.relies_on(id) {
        return None;
    }
    if r.output(id).is_some() {
        faults.fail(subject, reads_output(p, id));
        return None;
    }
    if r.population(id).is_some() {
        let fault = invalid_population(format!(
            "population {} must cross a declared source, not another population",
            p.id
        ));
        faults.fail(subject, fault);
        return None;
    }
    faults.value(subject, source(r, id))
}

fn reads_output(p: &Population, id: &str) -> Error {
    invalid_population(format!(
        "population {} must read a declared source, not output {id}",
        p.id
    ))
}

fn check_listed_periods(p: &Population, values: &[String], subject: &str, faults: &mut Faults) {
    if values.is_empty() {
        let fault = invalid_population(format!("population {} lists no periods", p.id));
        faults.fail(subject, fault);
    }
    let mut seen = BTreeSet::new();
    for value in values {
        if !p.period.calendar.valid_key(value) {
            let message = format!(
                "period {value:?} of population {} is not a valid {}",
                p.id,
                p.period.calendar.key_description()
            );
            faults.fail(subject, error("INVALID_PERIOD", message));
        }
        if !seen.insert(value) {
            let message = format!("population {} lists period {value} twice", p.id);
            faults.fail(subject, invalid_population(message));
        }
    }
}

fn check_period_source(
    r: &Recipe,
    p: &Population,
    from: &FieldRef,
    subject: &str,
    faults: &mut Faults,
) {
    if faults.relies_on(&from.source) {
        return;
    }
    if r.output(&from.source).is_some() {
        faults.fail(subject, reads_output(p, &from.source));
    } else if r.population(&from.source).is_some() {
        let fault = invalid_population("a period set is read from a declared source");
        faults.fail(subject, fault);
    } else if !faults.relies_on_field(&from.source, &from.field)
        && let Some(read) = faults.value(subject, field(r, &from.source, &from.field))
        && read.data_type != Type::String
    {
        let message = format!(
            "period set of population {} reads {}.{}, which must be period text (string)",
            p.id, from.source, from.field
        );
        faults.fail(subject, error("TYPE_MISMATCH", message));
    }
}

/// A period-derived key joins finer records to a population by the calendar
/// period of a target date.
pub(super) fn check_period_match(
    r: &Recipe,
    rel: &Relationship,
    subject: &str,
    faults: &mut Faults,
) {
    let Some(pm) = &rel.period else {
        return;
    };
    let invalid = |message: String| error("INVALID_RELATIONSHIP", message);
    match r.population(&rel.from) {
        Some(p) if pm.key != p.period.field => {
            let message = format!(
                "relationship {} must match the period field {} of population {}",
                rel.id, p.period.field, p.id
            );
            faults.fail(subject, invalid(message));
        }
        Some(p) if pm.calendar != p.period.calendar => {
            faults.fail(
                subject,
                invalid(format!(
                    "relationship {} must use the calendar of population {}",
                    rel.id, p.id
                )),
            );
        }
        Some(_) => {}
        None if faults.relies_on(&rel.from) => {}
        None => {
            let message = format!(
                "relationship {} derives a period key but starts at {}, which is not a population",
                rel.id, rel.from
            );
            faults.fail(subject, invalid(message));
        }
    }
    if rel.validity.is_some() {
        let message = format!(
            "relationship {} declares both validity and a period key",
            rel.id
        );
        faults.fail(subject, invalid(message));
    }
    if !faults.relies_on_field(&rel.to, &pm.date)
        && let Some(date) = faults.value(subject, field(r, &rel.to, &pm.date))
        && date.data_type != Type::Date
    {
        let message = format!(
            "period derivation of {} requires {}.{} to be a date",
            rel.id, rel.to, pm.date
        );
        faults.fail(subject, error("TYPE_MISMATCH", message));
    }
}

/// Typing of allocation declarations.
pub(super) fn check_allocation_types(r: &Recipe, out: &Output, faults: &mut Faults) {
    for a in &out.allocations {
        let subject = &part_of(out, "allocation", &a.name);
        let (from, name) = (&a.quantity.source, &a.quantity.field);
        if !faults.relies_on_field(from, name)
            && let Some(quantity) = faults.value(subject, field(r, from, name))
            && quantity.data_type != Type::Decimal
        {
            let message = format!(
                "allocation {} quantity {from}.{name} must be a decimal",
                a.name
            );
            faults.fail(subject, error("TYPE_MISMATCH", message));
        }
        faults.check(subject, check_scale(a.scale));
        let type_of = |e: &Expr| expression_type(e, r);
        let typed = |e: &Expr| type_of(e).map(drop);
        if faults.expression(subject, &a.weight, Place::Alone, &typed)
            && !faults.relies_on_column(out, &a.name)
            && !matches!(type_of(&a.weight), Ok(Some(Type::Int64 | Type::Decimal)))
        {
            let message = format!("allocation {} weight must be Int64 or decimal", a.name);
            faults.fail(subject, error("TYPE_MISMATCH", message));
        }
        if let Some(filter) = &a.recipient_filter
            && faults.expression(subject, filter, Place::Alone, &typed)
            && !faults.relies_on_column(out, &a.name)
            && !matches!(type_of(filter), Ok(Some(Type::Boolean)))
        {
            let message = format!("recipient filter of allocation {} must be Boolean", a.name);
            faults.fail(subject, error("TYPE_MISMATCH", message));
        }
    }
}

/// Shape of a population output, its completeness declaration and allocations.
pub(super) fn check_population_output(r: &Recipe, out: &Output, faults: &mut Faults) {
    let subject = &format!("output:{}", out.id);
    if !population_output(r, out) {
        if !out.complete.is_empty() {
            let fault = invalid_population(format!(
                "output {} declares complete activity, which applies to members of an explicit population only",
                out.id
            ));
            faults.fail(subject, fault);
        }
        if !out.allocations.is_empty() {
            let fault = invalid_allocation(format!(
                "output {} allocates, but allocation needs an explicit population as the output anchor",
                out.id
            ));
            faults.fail(subject, fault);
        }
        return;
    }
    if out.eligibility.is_some() {
        let fault = invalid_population(format!(
            "output {} anchors at population {}; declare the recipient subset in the population's filter",
            out.id, out.anchor
        ));
        faults.fail(subject, fault);
    }
    if out.detail || !out.aggregates.is_empty() || !out.group_by.is_empty() {
        let fault = invalid_population(format!(
            "output {} keeps one row per member of population {}; it is neither a detail output nor regrouped",
            out.id, out.anchor
        ));
        faults.fail(subject, fault);
    }
    for id in &out.complete {
        if !faults.relies_on(id)
            && let Some(rel) = faults.value(subject, relationship(r, id))
            && (rel.from != out.anchor || rel.cardinality != Cardinality::OneToMany)
        {
            let fault = invalid_population(format!(
                "complete activity {id} must be a one_to_many relationship from population {}",
                out.anchor
            ));
            faults.fail(subject, fault);
        }
    }
    for a in &out.allocations {
        let subject = &part_of(out, "allocation", &a.name);
        // Typing the allocation reported a quantity that is not declared.
        if field(r, &a.quantity.source, &a.quantity.field).is_ok()
            && !faults.relies_on(&a.via)
            && !faults.relies_on(&a.quantity.source)
            && !faults.relies_on_sound(&format!("relationship:{}", a.via))
            && !faults.relies_on_sound(&format!("source:{}", a.quantity.source))
        {
            faults.check(subject, check_partition(r, out, a));
        }
        for e in std::iter::once(&a.weight).chain(&a.recipient_filter) {
            faults.expression(subject, e, Place::Alone, &|e| {
                check_output_paths(e, r, &out.anchor)
            });
        }
    }
}

/// An allocation shares out each amount within its own partition: one record of the
/// quantity source, and the members that a plain lookup assigns to it.
fn check_partition(r: &Recipe, out: &Output, a: &Allocation) -> Result<()> {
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
        || set(&a.partition) != via.to_keys.iter().map(|key| key.name.clone()).collect()
    {
        return Err(invalid_allocation(format!(
            "allocation {} partition {:?} must be the grain {:?} of {} and the target keys of {}",
            a.name, a.partition, coarse.grain, coarse.id, via.id
        )));
    }
    Ok(())
}
