//! Checks of the document as a whole: its version, the capabilities it names and its
//! IDs.
use super::{error, loading::no_machine_paths};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn check_format(r: &Recipe) -> Result<()> {
    if r.format_version != "0.1" {
        return Err(error(
            "UNSUPPORTED_VERSION",
            format!(
                "format_version {:?} is not accepted; this build reads exactly \"0.1\"",
                r.format_version
            ),
        ));
    }
    no_machine_paths(
        &serde_json::to_value(&r.annotations).expect("annotations serialize"),
        "annotations",
    )
}

pub(super) fn check_capabilities(r: &Recipe) -> Result<()> {
    const SUPPORTED: [&str; 15] = [
        "sqlite",
        "population",
        "allocation",
        "local",
        "json",
        "ndjson",
        "csv",
        "xlsx",
        "exact_decimal",
        "date",
        "lookup",
        "aggregate",
        "broadcast",
        "memory",
        "bundle",
    ];
    for cap in &r.required_capabilities {
        if !SUPPORTED.contains(&cap.as_str()) {
            return Err(error("UNSUPPORTED_CAPABILITY", cap));
        }
    }
    // Populations, completeness and allocation name the capability they need,
    // so a document says what it requires before any of its declarations are
    // read.
    let declared = |cap: &str| r.required_capabilities.iter().any(|c| c == cap);
    if !r.populations.is_empty() && !declared("population") {
        return Err(error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares populations; add \"population\" to required_capabilities",
        ));
    }
    if r.outputs.iter().any(|o| !o.allocations.is_empty()) && !declared("allocation") {
        return Err(error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares allocations; add \"allocation\" to required_capabilities",
        ));
    }
    Ok(())
}

/// Names that a result directory uses for its own files.
const RESERVED_OUTPUTS: [&str; 5] = [
    "_evidence",
    "_candidate_evidence",
    "_detail_evidence",
    "_reconciliation",
    "_allocation_evidence",
];

pub(super) fn check_identifiers(r: &Recipe) -> Result<()> {
    check_declaration_ids(r)?;
    for s in &r.sources {
        let mut unique_ids = BTreeSet::new();
        for u in &s.unique {
            if u.id.is_empty() || !unique_ids.insert(u.id.as_str()) {
                return Err(error(
                    "DUPLICATE_ID",
                    format!("source {} unique check {:?}", s.id, u.id),
                ));
            }
        }
    }
    for out in &r.outputs {
        check_output_names(out)?;
    }
    check_output_order(r)
}

/// No two declarations share an ID.
fn check_declaration_ids(r: &Recipe) -> Result<()> {
    // An output that another one reads is among the sources already.
    let read: BTreeSet<&String> = r.outputs.iter().map(|o| &o.anchor).collect();
    let outputs = r.outputs.iter().map(|o| &o.id);
    let mut ids = BTreeSet::new();
    for id in r
        .sources
        .iter()
        .map(|s| &s.id)
        .chain(r.relationships.iter().map(|x| &x.id))
        .chain(r.features.iter().map(|f| &f.id))
        .chain(outputs.filter(|id| !read.contains(id)))
    {
        if id.is_empty() || !ids.insert(id) {
            return Err(error("DUPLICATE_ID", format!("declaration ID {id:?}")));
        }
    }
    Ok(())
}

/// An output and its columns have names that a result can use.
fn check_output_names(out: &Output) -> Result<()> {
    if RESERVED_OUTPUTS.contains(&out.id.as_str()) {
        return Err(error(
            "DUPLICATE_ID",
            format!("output {} is reserved for bundle metadata", out.id),
        ));
    }
    let columns = out.columns.iter().map(|c| &c.name);
    let allocations = out.allocations.iter().map(|a| &a.name);
    unique_names(out, columns.chain(allocations))?;
    // A group row holds its keys, measures and computed columns. Those may share
    // the name of another line column: they are never read at the same grain.
    let measures = out.aggregates.iter().map(|a| &a.name);
    let computed = out.computed.iter().map(|c| &c.name);
    unique_names(out, out.group_by.iter().chain(measures).chain(computed))
}

/// An output that summarises another one is declared after it.
fn check_output_order(r: &Recipe) -> Result<()> {
    let positions: BTreeMap<&str, usize> = r
        .outputs
        .iter()
        .enumerate()
        .map(|(position, out)| (out.id.as_str(), position))
        .collect();
    for (position, out) in r.outputs.iter().enumerate() {
        let Some(&read) = positions.get(out.anchor.as_str()) else {
            continue;
        };
        if read < position {
            continue;
        }
        // Each output reads one anchor, so following them either ends at a source
        // or returns to this output through every output of the cycle.
        let mut cycle = vec![out.id.as_str()];
        let mut next = read;
        while next != position && cycle.len() <= r.outputs.len() {
            cycle.push(&r.outputs[next].id);
            match positions.get(r.outputs[next].anchor.as_str()) {
                Some(&anchor) => next = anchor,
                None => break,
            }
        }
        return Err(if next == position {
            cycle.push(&out.id);
            error(
                "DEPENDENCY_CYCLE",
                format!(
                    "outputs summarise each other in a cycle: {}",
                    cycle.join(" reads ")
                ),
            )
        } else {
            error(
                "FORWARD_REFERENCE",
                format!(
                    "output {} reads output {}, which is declared after it; declare {} first",
                    out.id, out.anchor, out.anchor
                ),
            )
        }
        .with_subject(format!("output:{}", out.id)));
    }
    Ok(())
}

fn unique_names<'a>(out: &Output, names: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        if name.is_empty()
            || !seen.insert(name)
            || ["_status", "_reason", "_parent"].contains(&name.as_str())
        {
            return Err(error(
                "DUPLICATE_ID",
                format!("output {} column {name:?}", out.id),
            ));
        }
    }
    Ok(())
}
