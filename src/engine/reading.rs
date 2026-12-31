//! Read the sources of a run, and say what reading them checked.
use super::progress::Progress;
use crate::admission::RunControl;
use crate::held::HeldRows;
use crate::model::*;
use crate::placement::{ScanAt, scan_at};
use std::collections::BTreeMap;
use std::time::Instant;

/// Read every source of `declared`, and report what the reading established.
pub(super) fn read_sources(
    declared: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
) -> Result<BTreeMap<String, HeldRows>> {
    let started = Instant::now();
    let kept = crate::adapters::read_for_run(declared, bindings, policy, cancel)?;
    share_reading_time(&kept.reads, started, progress);
    progress.reads = kept.reads;
    progress.late = kept.late;
    Ok(kept.rows)
}

/// Add what the reads took to the phases of the run. Sources read at the same time
/// each time their own read, so together they can exceed the wall time since
/// `started`. The phases then share that time.
fn share_reading_time(
    reads: &BTreeMap<String, crate::adapters::SourceRead>,
    started: Instant,
    progress: &mut Progress,
) {
    let wall = crate::adapters::micros(started);
    let mut phases = [("source_access", 0), ("parse", 0)];
    for read in reads.values() {
        phases[0].1 += read.access_us;
        phases[1].1 += read.parse_us;
    }
    let summed: u64 = phases.iter().map(|(_, us)| us).sum();
    for (phase, us) in phases {
        let us = if summed > wall {
            (u128::from(us) * u128::from(wall) / u128::from(summed)) as u64
        } else {
            us
        };
        *progress.phases.entry(phase).or_default() += us;
    }
}

/// What reading every source checked, for the manifest.
pub(super) fn report_reading(rows_read: usize, progress: &mut Progress) {
    progress.pass(
        "access",
        format!(
            "{} bound sources opened under the read policy",
            progress.reads.len()
        ),
    );
    // A source that applied a condition itself kept the other records.
    let pushed = pushed_scans(progress).count();
    let note = if pushed == 0 {
        String::new()
    } else {
        format!(
            "; {pushed} sources evaluated an eligibility predicate or relationship target reduction, so text checks (date text, decimal text, and valid UTF-8) cover their scanned records only"
        )
    };
    progress.pass(
        "data.types",
        format!(
            "full: every projected field of every record read; {rows_read} source records{note}"
        ),
    );
}

/// What the checks of lookups say when a source applied an output's eligibility
/// predicate itself.
pub(super) fn pushed_eligibility_note(progress: &Progress) -> String {
    let filtered = pushed_scans(progress)
        .filter(|placement| {
            placement["operation"]
                .as_str()
                .is_some_and(|stage| stage.starts_with("output:"))
        })
        .count();
    if filtered == 0 {
        String::new()
    } else {
        format!(
            "; {filtered} sources evaluated an eligibility predicate, so lookups cover their scanned records only"
        )
    }
}

/// A capped label can be read successfully, but the caller needs to check the omitted lines.
pub(super) fn truncated_pdf_labels(progress: &Progress) -> impl Iterator<Item = Error> + '_ {
    progress.reads.iter().flat_map(|(source, read)| {
        read.labels.iter().flat_map(|labels| &labels.0).filter_map(move |(name, read)| {
            let omitted = read.more_lines;
            (omitted > 0).then(|| {
                Error::new(
                    "PDF_LABEL_TRUNCATED",
                    Phase::Source,
                    format!("PDF label {name} has {omitted} more text lines than the binding reads"),
                )
                .with_subject(format!("source:{source}"))
                .with_remediation("Inspect the page and increase lines, or set stop_at if the following text begins another field.")
                .warning()
            })
        })
    })
}

/// The placements of the scans that a source carried out with a condition.
fn pushed_scans(progress: &Progress) -> impl Iterator<Item = &serde_json::Value> {
    progress
        .reads
        .values()
        .filter_map(|read| read.placement.as_ref())
        .filter(|placement| scan_at(placement) == Some(ScanAt::Source))
}
