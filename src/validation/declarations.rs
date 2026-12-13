//! Find what a recipe declares by its ID: sources, fields, relationships, populations
//! and outputs.
use super::error;
use crate::model::*;

pub(super) fn source<'a>(r: &'a Recipe, id: &str) -> Result<&'a Source> {
    r.sources
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("source {id}")))
}

pub(super) fn field<'a>(r: &'a Recipe, s: &str, f: &str) -> Result<&'a Field> {
    source(r, s)?
        .projection
        .fields
        .get(f)
        .ok_or_else(|| error("MISSING_REFERENCE", format!("field {s}.{f}")))
}

pub(super) fn relationship<'a>(r: &'a Recipe, id: &str) -> Result<&'a Relationship> {
    r.relationships
        .iter()
        .find(|x| x.id == id)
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

/// The population declared with `id`, if any.
pub(crate) fn population<'a>(r: &'a Recipe, id: &str) -> Option<&'a Population> {
    r.populations.iter().find(|p| p.id == id)
}

/// True when `out` anchors at an explicit population.
pub(crate) fn population_output(r: &Recipe, out: &Output) -> bool {
    population(r, &out.anchor).is_some()
}

/// The output declared with `id`, if any.
pub(crate) fn declared_output<'a>(r: &'a Recipe, id: &str) -> Option<&'a Output> {
    r.outputs.iter().find(|o| o.id == id)
}

/// The columns of an output's rows that a later output may read, in result order.
pub(crate) fn finished_columns(out: &Output) -> Vec<&str> {
    if out.aggregates.is_empty() {
        let columns = out.columns.iter().map(|c| c.name.as_str());
        let allocations = out.allocations.iter().map(|a| a.name.as_str());
        columns.chain(allocations).collect()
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
