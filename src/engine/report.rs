//! The run report and its manifest, from what a run produced or how it failed.
use super::{Execution, RunReport, RunStatus, progress::Progress};
use crate::model::*;
use std::collections::BTreeMap;
use std::time::Instant;

pub(crate) fn failed(id: String, error: Error, started: Instant) -> RunReport {
    let status = if error.code == "CANCELLED" {
        RunStatus::Cancelled
    } else {
        RunStatus::Failed
    };
    RunReport {
        run_id: id.clone(),
        status,
        tables: BTreeMap::new(),
        evidence: vec![],
        candidate_evidence: vec![],
        detail_evidence: vec![],
        allocation_evidence: vec![],
        diagnostics: vec![error],
        manifest: serde_json::json!({"run_id":id,"complete":false,"checks":{"data":"incomplete"},"elapsed_ms":started.elapsed().as_millis()}),
    }
}

/// Outputs that read a source: anchored at it or reaching it through relationships.
fn outputs_reading(recipe: &Recipe, source: &str) -> Vec<String> {
    recipe
        .outputs
        .iter()
        .filter(|output| {
            // An output of other outputs, its anchor and those it stacks, reads what
            // they read.
            let mut anchors = std::collections::BTreeSet::new();
            let mut reading: Vec<&Output> = vec![output];
            while let Some(out) = reading.pop() {
                for id in std::iter::once(&out.anchor).chain(&out.stack) {
                    match recipe.output(id) {
                        Some(read) => reading.push(read),
                        None => {
                            anchors.insert(id.as_str());
                        }
                    }
                }
            }
            let mut seen = anchors.clone();
            let mut frontier: Vec<&str> = anchors.into_iter().collect();
            while let Some(current) = frontier.pop() {
                for rel in recipe.relationships.iter().filter(|r| r.from == current) {
                    if seen.insert(rel.to.as_str()) {
                        frontier.push(rel.to.as_str());
                    }
                }
            }
            seen.contains(source)
        })
        .map(|o| o.id.clone())
        .collect()
}

/// Complete every published diagnostic: affected outputs from its subject, check
/// ID and remediation from its code.
pub(crate) fn finalize(diagnostics: Vec<Error>, recipe: &Recipe) -> Vec<Error> {
    diagnostics
        .into_iter()
        .map(|mut d| {
            if d.affected_outputs.is_empty() {
                d.affected_outputs = match d.subject.as_deref().and_then(|s| s.split_once(':')) {
                    Some(("source", id)) => {
                        outputs_reading(recipe, id.split('/').next().unwrap_or(id))
                    }
                    Some(("relationship", id)) => recipe
                        .relationship(id)
                        .map(|r| outputs_reading(recipe, &r.from))
                        .unwrap_or_default(),
                    Some(("output", id)) => vec![id.split('/').next().unwrap_or(id).to_owned()],
                    Some(("population", id)) => recipe
                        .outputs
                        .iter()
                        .filter(|o| o.anchor == id)
                        .map(|o| o.id.clone())
                        .collect(),
                    _ => vec![],
                };
            }
            d.completed()
        })
        .collect()
}

fn manifest_base(
    id: &str,
    recipe: &Recipe,
    policy: &Policy,
    progress: &Progress,
    started: Instant,
) -> serde_json::Value {
    let bytes_read: usize = progress.reads.values().map(|r| r.bytes_read).sum();
    let mut timings: serde_json::Map<_, _> = progress
        .timings
        .iter()
        .map(|(k, v)| ((*k).to_string(), serde_json::json!(*v as u64)))
        .collect();
    timings.insert(
        "total".into(),
        serde_json::json!(started.elapsed().as_millis() as u64),
    );
    let mut phases: serde_json::Map<_, _> = progress
        .phases
        .iter()
        .map(|(k, v)| ((*k).to_string(), serde_json::json!(v)))
        .collect();
    phases.insert(
        "total".into(),
        serde_json::json!(crate::adapters::micros(started)),
    );
    serde_json::json!({
        "run_id": id,
        "format_version": "0.1",
        "package_version": env!("CARGO_PKG_VERSION"),
        "recipe_hash": recipe.hash().ok(),
        "policy": policy,
        "diagnostic_values": policy.diagnostic_values,
        "data_checks": "full",
        "sources": progress.reads,
        "bytes_read": bytes_read,
        "executed_nodes": progress.nodes,
        "elapsed_ms": started.elapsed().as_millis(),
        "timings_ms": timings,
        "phases_us": phases,
        "peak_rss": null,
        "engine_peak_reservation": null,
        "bytes_written": null,
        "unknown_measurements": ["peak_rss", "engine_peak_reservation", "bytes_written"],
    })
}

pub(super) fn success_manifest(
    id: &str,
    recipe: &Recipe,
    policy: &Policy,
    progress: &Progress,
    run: &Execution,
    started: Instant,
) -> serde_json::Value {
    let mut manifest = manifest_base(id, recipe, policy, progress, started);
    let lines = run.resolved + run.unresolved;
    let reconciliation = if lines == 0 {
        serde_json::json!({"status":"empty","statement":"The selected population is empty; nothing about excluded inputs is claimed."})
    } else if run.unresolved == 0 {
        serde_json::json!({"status":"complete","statement":"Every selected line resolved; comparable and full-population totals coincide."})
    } else {
        serde_json::json!({"status":"partial","statement":format!("Comparable totals cover {} resolved lines only; {} unresolved lines are reported separately.", run.resolved, run.unresolved)})
    };
    let mut reconciliation = reconciliation;
    reconciliation["resolved_rows"] = run.resolved.into();
    reconciliation["unresolved_rows"] = run.unresolved.into();
    let fields = serde_json::json!({
        "source_rows": progress.reads.iter().map(|(k, r)| (k.clone(), r.rows)).collect::<BTreeMap<_, _>>(),
        "counts": run.counts,
        "resolved_rows": run.resolved,
        "unresolved_rows": run.unresolved,
        "totals": run.totals,
        "reconciliation": reconciliation,
        "output_schema": crate::validation::output_schema(recipe),
        "evidence": {
            "level": policy.evidence,
            "primary_rows": run.records[0],
            "candidate_rows": run.records[1],
            "detail_rows": run.records[2],
            "complete": true,
            "bounds": {"candidate_pairs": policy.limits.candidate_pairs, "output_bytes": policy.limits.output_bytes},
        },
        "checks": {"static": "passed", "data": "passed"},
        "check_results": progress.results(None),
        "complete": true,
        "retained_result_bytes": run.result_bytes,
    });
    if let (Some(target), serde_json::Value::Object(fields)) = (manifest.as_object_mut(), fields) {
        target.extend(fields);
    }
    // Sections for populations, completeness and allocation appear only in runs
    // of recipes that declare them.
    if !run.populations.is_empty() {
        manifest["populations"] = serde_json::json!(run.populations);
    }
    if !run.allocations.is_empty() {
        manifest["allocations"] = serde_json::json!(run.allocations);
        manifest["evidence"]["allocation_rows"] = run.records[3].into();
    }
    manifest
}

pub(super) fn finish_failed(
    id: String,
    error: Error,
    started: Instant,
    recipe: &Recipe,
    policy: &Policy,
    progress: &Progress,
) -> RunReport {
    let error = finalize(vec![error], recipe).remove(0);
    let mut manifest = manifest_base(&id, recipe, policy, progress, started);
    let fields = serde_json::json!({
        "source_rows": "incomplete",
        "counts": "incomplete",
        "totals": "incomplete",
        "reconciliation": "incomplete",
        "evidence": "incomplete",
        "checks": {"data": "incomplete"},
        "check_results": progress.results(Some(&error)),
        "complete": false,
    });
    if let (Some(target), serde_json::Value::Object(fields)) = (manifest.as_object_mut(), fields) {
        target.extend(fields);
    }
    let mut report = failed(id, error, started);
    report.manifest = manifest;
    report
}
