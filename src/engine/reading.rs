//! Which sources a run holds in memory, streams or may spill, and reading them.
use super::progress::Progress;
use crate::admission::RunControl;
use crate::model::*;
use std::collections::BTreeMap;
use std::time::Instant;

/// Read every source of `declared`, and report what the reading established.
///
/// A source that only anchors outputs is streamed: its key records are held, and
/// each output reads its records again. A source that lookups reach is spilled when
/// it exceeds `limits.target_bytes`, and each batch of lines reads the records it
/// needs back.
pub(super) fn read_sources(
    declared: &Recipe,
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
) -> Result<(BTreeMap<String, Vec<Row>>, crate::adapters::Streams)> {
    let started = Instant::now();
    let retention = crate::adapters::Retention {
        streamed: streamed_anchors(declared),
        spillable: spillable_targets(declared)
            .intersection(&spillable_targets(recipe))
            .cloned()
            .collect(),
        periods_only: period_sources(declared),
    };
    let (sources, reads, streams) =
        crate::adapters::read_for_run(declared, bindings, policy, cancel, &retention)?;
    share_reading_time(&reads, started, progress);
    progress.reads = reads;
    Ok((sources, streams))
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
    let mut phases = [("source_access", 0), ("parse", 0), ("conversion", 0)];
    for read in reads.values() {
        phases[0].1 += read.access_us;
        phases[1].1 += read.parse_us;
        phases[2].1 += read.conversion_us;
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

/// The placements of the scans that a source carried out with a condition.
fn pushed_scans(progress: &Progress) -> impl Iterator<Item = &serde_json::Value> {
    progress
        .reads
        .values()
        .filter_map(|read| read.placement.as_ref())
        .filter(|placement| placement["scan"] == "source")
}

/// Sources read only as the anchor of line or grouped outputs
/// (docs/spec/slice-7.md, phase 3). The executor holds their key records:
/// identity, relationship keys and references, which is all that lookups,
/// identity checks, transfers and detail parents read. Each output anchored at
/// one reads its records again in batches. Every other source is held.
fn streamed_anchors(recipe: &Recipe) -> std::collections::BTreeSet<String> {
    recipe
        .sources
        .iter()
        .map(|s| s.id.as_str())
        .filter(|id| {
            recipe.outputs.iter().any(|o| o.anchor == *id)
                && recipe
                    .outputs
                    .iter()
                    .filter(|o| o.anchor == *id)
                    .all(|o| !o.detail && o.allocations.is_empty())
                && !recipe.relationships.iter().any(|r| r.to == *id)
                && !recipe.populations.iter().any(|p| p.recipients == *id)
                && !recipe
                    .outputs
                    .iter()
                    .flat_map(|o| &o.allocations)
                    .any(|a| a.quantity.source == *id)
        })
        .map(str::to_owned)
        .collect()
}

/// Sources that may be spilled when they exceed `limits.target_bytes`
/// (docs/spec/slice-7.md, phases 4 to 7): to-one lookup targets, one-to-many
/// details and a population's recipients. Every output reads such a source
/// only within a batch of its anchor lines, including an output anchored at
/// it, and an allocation only within a batch of population members, which
/// read their recipients' records first. An allocation quantity is held.
fn spillable_targets(recipe: &Recipe) -> std::collections::BTreeSet<String> {
    recipe
        .sources
        .iter()
        .map(|s| s.id.as_str())
        .filter(|id| {
            (recipe.relationships.iter().any(|r| r.to == *id)
                || recipe.populations.iter().any(|p| p.recipients == *id))
                && !recipe
                    .outputs
                    .iter()
                    .flat_map(|o| &o.allocations)
                    .any(|a| a.quantity.source == *id)
        })
        .map(str::to_owned)
        .collect()
}

/// Sources read only for a population's periods (docs/spec/slice-7.md,
/// phase 6): no output anchors at them, no relationship starts or ends at
/// them, and no population or allocation takes recipients or a quantity from
/// them. Their first read takes the distinct periods and keeps nothing else.
fn period_sources(recipe: &Recipe) -> std::collections::BTreeSet<String> {
    recipe
        .populations
        .iter()
        .filter_map(|p| p.period.from.as_ref())
        .map(|from| from.source.as_str())
        .filter(|id| {
            recipe
                .sources
                .iter()
                .find(|s| s.id == *id)
                .is_none_or(|s| s.unique.is_empty())
                && !recipe.outputs.iter().any(|o| o.anchor == *id)
                && !recipe
                    .relationships
                    .iter()
                    .any(|r| r.from == *id || r.to == *id)
                && !recipe.populations.iter().any(|p| p.recipients == *id)
                && !recipe
                    .outputs
                    .iter()
                    .flat_map(|o| &o.allocations)
                    .any(|a| a.quantity.source == *id)
        })
        .map(str::to_owned)
        .collect()
}
