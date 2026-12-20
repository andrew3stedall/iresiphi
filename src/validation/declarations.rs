//! Find what a recipe declares by its ID: sources, fields, relationships, populations
//! and outputs.
use super::{error, expressions::fields_read};
use crate::model::*;

pub(super) fn source<'a>(r: &'a Recipe, id: &str) -> Result<&'a Source> {
    r.source(id)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("source {id}")))
}

/// How an error names what has the rows of `id`: a source, a population or an output.
pub(super) fn rows_subject(r: &Recipe, id: &str) -> String {
    let kind = if r.output(id).is_some() {
        "output"
    } else if r.population(id).is_some() {
        "population"
    } else {
        "source"
    };
    format!("{kind}:{id}")
}

pub(super) fn field<'a>(r: &'a Recipe, s: &str, f: &str) -> Result<&'a Field> {
    source(r, s)?
        .projection
        .fields
        .get(f)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("field {s}.{f}")))
}

pub(super) fn relationship<'a>(r: &'a Recipe, id: &str) -> Result<&'a Relationship> {
    r.relationship(id)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("relationship {id}")))
}

/// Split a lookup key into relationship hops and its terminal projected field.
pub(crate) fn key_path<'a>(r: &Recipe, source: &str, key: &'a str) -> (Vec<&'a str>, &'a str) {
    if field(r, source, key).is_ok() {
        return (Vec::new(), key);
    }
    let mut parts: Vec<_> = key.split('.').collect();
    let terminal = parts.pop().unwrap_or(key);
    (parts, terminal)
}

/// The fields that a key of `source` reads, each with the relationships it is read
/// through. A calculation may read several.
pub(crate) fn key_reads<'a>(
    r: &'a Recipe,
    source: &str,
    key: &'a Key,
) -> Vec<(Vec<&'a str>, &'a str)> {
    let Some(calculation) = &key.calculation else {
        return vec![key_path(r, source, &key.name)];
    };
    let mut reads = Vec::new();
    for (_, path, field) in fields_read(calculation, r) {
        let read = (path.iter().map(String::as_str).collect(), field);
        if !reads.contains(&read) {
            reads.push(read);
        }
    }
    reads
}

/// Every field that the keys and range values of `rel` read from the side it starts
/// from, in the order they are declared.
pub(crate) fn relationship_reads<'a>(
    r: &'a Recipe,
    rel: &'a Relationship,
) -> Vec<(Vec<&'a str>, &'a str)> {
    let equal = rel.from_keys.iter();
    let ranges = rel.range_keys.iter();
    equal
        .flat_map(|key| key_reads(r, &rel.from, key))
        .chain(ranges.map(|range| key_path(r, &rel.from, &range.value)))
        .collect()
}

/// The field a lookup key reads, which other to-one relationships may lead to.
pub(crate) fn key_field<'a>(r: &'a Recipe, source_id: &str, key: &str) -> Result<&'a Field> {
    let (path, terminal) = key_path(r, source_id, key);
    let mut current = source_id;
    for part in path {
        let rel = relationship(r, part)?;
        if rel.from != current || rel.cardinality == Cardinality::OneToMany {
            return Err(error(
                "INVALID_PATH",
                "lookup key must follow named to-one path",
            ));
        }
        current = &rel.to;
    }
    field(r, current, terminal)
}

/// True when `out` anchors at an explicit population.
pub(crate) fn population_output(r: &Recipe, out: &Output) -> bool {
    r.population(&out.anchor).is_some()
}

/// How an error names a part of an output, such as `output:review/column:charge`.
pub(super) fn part_of(out: &Output, kind: &str, name: &str) -> String {
    format!("output:{}/{kind}:{name}", out.id)
}

/// The columns of an output's rows that a later output may read, in result order.
pub(crate) fn finished_columns(out: &Output) -> Vec<&str> {
    if out.aggregates.is_empty() {
        let columns = out.columns.iter().map(|c| c.name.as_str());
        let allocations = out.allocations.iter().map(|a| a.name.as_str());
        columns
            .chain(allocations)
            .chain(out.windows.iter().map(|window| window.name.as_str()))
            .chain(out.graduated.iter().map(|tier| tier.name.as_str()))
            .collect()
    } else {
        let keys = out.group_by.iter().map(String::as_str);
        let measures = out.aggregates.iter().filter(|a| !a.hidden);
        keys.chain(measures.map(|a| a.name.as_str()))
            .chain(out.computed.iter().map(|c| c.name.as_str()))
            .collect()
    }
}

/// The empty-member rule of one activity relationship of a population output,
/// and the statement explain and the run manifest give for it.
pub(crate) fn completeness_rule(out: &Output, rel: &Relationship) -> (&'static str, String) {
    if out.complete.contains(&rel.id) {
        (
            "declared_complete",
            format!(
                "Declared complete: a member with no {} records through {} has sum 0 and count 0. Completeness is a declared assumption, not an observation; the run does not verify it.",
                rel.to, rel.id
            ),
        )
    } else {
        (
            "observed_only",
            format!(
                "Not declared complete: a member with no {} records through {} has a null sum, min and max and a count of 0; an absence of records is never read as zero.",
                rel.to, rel.id
            ),
        )
    }
}

/// One-to-many activity relationships from a population output's anchor.
pub(crate) fn activity<'a>(r: &'a Recipe, out: &Output) -> Vec<&'a Relationship> {
    r.relationships
        .iter()
        .filter(|rel| rel.from == out.anchor && rel.cardinality == Cardinality::OneToMany)
        .collect()
}
