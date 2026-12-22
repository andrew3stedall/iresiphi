//! Checks of the document as a whole: its version, the capabilities it names and its
//! IDs.
use super::{
    declarations::rows_subject,
    error,
    faults::{Faults, cycles},
    loading::machine_paths,
};
use crate::model::*;
use std::collections::BTreeSet;

/// The version of the document format that this build reads.
pub(super) const FORMAT_VERSION: &str = "0.1";

pub(super) fn format_version(version: &str) -> Result<()> {
    if version != FORMAT_VERSION {
        return Err(error(
            "UNSUPPORTED_VERSION",
            format!(
                "format_version {version:?} is not accepted; this build reads exactly {FORMAT_VERSION:?}"
            ),
        ));
    }
    Ok(())
}

pub(super) fn check_format(r: &Recipe, faults: &mut Faults) {
    if !faults.check("format_version", format_version(&r.format_version)) {
        return;
    }
    let annotations = serde_json::to_value(&r.annotations).expect("annotations serialize");
    for fault in machine_paths(&annotations, "annotations") {
        faults.fail("annotations", fault);
    }
}

pub(super) fn check_capabilities(r: &Recipe, faults: &mut Faults) {
    const SUBJECT: &str = "required_capabilities";
    const SUPPORTED: [&str; 18] = [
        "sqlite",
        "postgres",
        "population",
        "allocation",
        "local",
        "json",
        "ndjson",
        "parquet",
        "arrow",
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
            faults.fail(SUBJECT, error("UNSUPPORTED_CAPABILITY", cap));
        }
    }
    // Populations, completeness and allocation name the capability they need,
    // so a document says what it requires before any of its declarations are
    // read.
    let declared = |cap: &str| r.required_capabilities.iter().any(|c| c == cap);
    if !r.populations.is_empty() && !declared("population") {
        let fault = error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares populations; add \"population\" to required_capabilities",
        );
        faults.fail(SUBJECT, fault);
    }
    if r.outputs.iter().any(|o| !o.allocations.is_empty()) && !declared("allocation") {
        let fault = error(
            "UNDECLARED_CAPABILITY",
            "the recipe declares allocations; add \"allocation\" to required_capabilities",
        );
        faults.fail(SUBJECT, fault);
    }
}

/// Names that a result directory uses for its own files.
const RESERVED_OUTPUTS: [&str; 6] = [
    "_evidence",
    "_candidate_evidence",
    "_detail_evidence",
    "_reconciliation",
    "_allocation_evidence",
    "_duplicate_evidence",
];

pub(super) fn check_identifiers(r: &Recipe, faults: &mut Faults) {
    check_declaration_ids(r, faults);
    for s in &r.sources {
        let mut unique_ids = BTreeSet::new();
        for u in &s.unique {
            if u.id.is_empty() || !unique_ids.insert(u.id.as_str()) {
                let message = format!("source {} unique check {:?}", s.id, u.id);
                faults.fail(&format!("source:{}", s.id), error("DUPLICATE_ID", message));
            }
        }
    }
    for out in &r.outputs {
        check_output_names(out, faults);
    }
    check_output_order(r, faults);
}

/// No two declarations share an ID.
fn check_declaration_ids(r: &Recipe, faults: &mut Faults) {
    // An output that another one reads is among the sources already.
    let read: BTreeSet<&String> = r
        .outputs
        .iter()
        .flat_map(|o| std::iter::once(&o.anchor).chain(&o.stack))
        .collect();
    let outputs = r.outputs.iter().map(|o| &o.id);
    let rows = r.sources.iter().map(|s| &s.id);
    let mut ids = BTreeSet::new();
    for (id, subject) in rows
        .map(|id| (id, rows_subject(r, id)))
        .chain(
            r.relationships
                .iter()
                .map(|x| (&x.id, format!("relationship:{}", x.id))),
        )
        .chain(
            r.features
                .iter()
                .map(|f| (&f.id, format!("feature:{}", f.id))),
        )
        .chain(
            outputs
                .filter(|id| !read.contains(id))
                .map(|id| (id, format!("output:{id}"))),
        )
    {
        if id.is_empty() || !ids.insert(id) {
            let message = format!("declaration ID {id:?}");
            faults.fail(&subject, error("DUPLICATE_ID", message));
            faults.breaks(id);
        }
    }
}

/// An output and its columns have names that a result can use.
fn check_output_names(out: &Output, faults: &mut Faults) {
    let subject = format!("output:{}", out.id);
    if RESERVED_OUTPUTS.contains(&out.id.as_str()) {
        let message = format!("output {} is reserved for bundle metadata", out.id);
        faults.fail(&subject, error("DUPLICATE_ID", message));
    }
    let columns = out.columns.iter().map(|c| &c.name);
    let allocations = out.allocations.iter().map(|a| &a.name);
    let graduated = out.graduated.iter().map(|tier| &tier.name);
    for name in repeated_names(
        out,
        columns.chain(allocations).chain(graduated),
        &subject,
        faults,
    ) {
        faults.breaks_column(out, name);
    }
    // A group row holds its keys, measures and computed columns. Those may share
    // the name of another line column: they are never read at the same grain.
    let measures = out.aggregates.iter().map(|a| &a.name);
    let computed = out.computed.iter().map(|c| &c.name);
    let names = out.group_by.iter().chain(measures).chain(computed);
    for name in repeated_names(out, names, &subject, faults) {
        faults.breaks_group(out, name);
    }
}

/// Report the names that no column can have. Gives those used more than once.
fn repeated_names<'a>(
    out: &Output,
    names: impl Iterator<Item = &'a String>,
    subject: &str,
    faults: &mut Faults,
) -> Vec<&'a str> {
    let mut seen = BTreeSet::new();
    let mut repeated = Vec::new();
    for name in names {
        let first = seen.insert(name);
        if !first {
            repeated.push(name.as_str());
        }
        if name.is_empty() || !first || ["_status", "_reason", "_parent"].contains(&name.as_str()) {
            let message = format!("output {} column {name:?}", out.id);
            faults.fail(subject, error("DUPLICATE_ID", message));
        }
    }
    repeated
}

/// An output that summarises another one is declared after it.
fn check_output_order(r: &Recipe, faults: &mut Faults) {
    let anchor = |id: &str| r.output(id).map(|out| out.anchor.as_str());
    let anchored = |id| {
        let read = anchor(id).filter(|anchor| r.output(anchor).is_some());
        read.into_iter().collect()
    };
    let mut in_cycle = BTreeSet::new();
    let mut found = Vec::new();
    for id in cycles(r.outputs.iter().map(|out| out.id.as_str()), &anchored) {
        // Each output reads one anchor, so following them returns here through every
        // output of the cycle.
        let mut cycle = vec![id];
        let mut next = anchor(id);
        while let Some(read) = next.filter(|read| *read != id) {
            cycle.push(read);
            next = anchor(read);
        }
        in_cycle.extend(cycle.iter().copied());
        // Two declarations that share an ID may only look like a cycle.
        if cycle.iter().any(|id| faults.relies_on(id)) {
            continue;
        }
        cycle.push(id);
        let message = format!(
            "outputs summarise each other in a cycle: {}",
            cycle.join(" reads ")
        );
        found.push((format!("output:{id}"), error("DEPENDENCY_CYCLE", message)));
    }
    let mut declared = BTreeSet::new();
    for out in &r.outputs {
        declared.insert(out.id.as_str());
        let read = out.anchor.as_str();
        if r.output(read).is_none()
            || declared.contains(read)
            || in_cycle.contains(out.id.as_str())
            || faults.relies_on(read)
        {
            continue;
        }
        let message = format!(
            "output {} reads output {read}, which is declared after it; declare {read} first",
            out.id
        );
        faults.fail(
            &format!("output:{}", out.id),
            error("FORWARD_REFERENCE", message),
        );
        // Its columns have no types yet where a later output reads them.
        faults.breaks(&out.id);
    }
    for (subject, fault) in found {
        faults.fail(&subject, fault);
    }
    in_cycle.into_iter().for_each(|id| faults.breaks(id));
}
