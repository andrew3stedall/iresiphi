//! What a run has established so far: the checks that passed, what was read, and
//! how long each phase took. It goes to the manifest, also when the run fails.
use crate::model::*;
use crate::validation::CheckStatus;
use std::collections::BTreeMap;
use std::time::Instant;

/// Checks every actual run performs, in execution order. A failed run reports the
/// checks it completed, the one that failed and the rest as not-run.
const RUN_CHECKS: [&str; 11] = [
    "static",
    "access",
    "data.types",
    "data.identity",
    "data.rate_validity",
    "data.relationships",
    "lookup.cardinality",
    "lookup.coverage",
    "detail.parent",
    "output.population",
    "evidence",
];

/// What a run has established so far; retained on failure for the manifest.
#[derive(Default)]
pub(super) struct Progress {
    pub(super) checks: Vec<(String, String)>,
    pub(super) reads: BTreeMap<String, crate::adapters::SourceRead>,
    /// What `reads` does not say yet.
    pub(super) late: crate::adapters::Late,
    pub(super) nodes: Vec<String>,
    pub(super) timings: BTreeMap<&'static str, u128>,
    /// Workload phases in microseconds: static and data validation, source access,
    /// parsing, planning, execution and evidence.
    pub(super) phases: BTreeMap<&'static str, u64>,
}

impl Progress {
    /// Add the time since `started` to `phase`.
    pub(super) fn time(&mut self, phase: &'static str, started: Instant) {
        *self.phases.entry(phase).or_default() += crate::adapters::micros(started);
    }
    /// Record how long `step` took, in milliseconds since `started`.
    pub(super) fn took(&mut self, step: &'static str, started: Instant) {
        self.timings.insert(step, started.elapsed().as_millis());
    }
    /// Wait until `reads` says everything that the manifest does.
    pub(super) fn settle(&mut self) {
        let late = std::mem::take(&mut self.late);
        if !late.is_empty() {
            let started = Instant::now();
            late.settle(&mut self.reads);
            self.time("source_access", started);
        }
    }
    /// Record a check that held, and what it covered.
    pub(super) fn pass(&mut self, id: &str, coverage: impl Into<String>) {
        self.checks.push((id.into(), coverage.into()));
    }
    pub(super) fn results(&self, failure: Option<&Error>) -> Vec<serde_json::Value> {
        let failed = failure.map(|e| {
            e.check
                .clone()
                .unwrap_or_else(|| default_check(&e.code, e.phase))
        });
        let mut results: Vec<_> = RUN_CHECKS
            .iter()
            .map(|id| match self.checks.iter().find(|(c, _)| c == id) {
                Some((_, coverage)) => {
                    serde_json::json!({"id":id,"status":CheckStatus::Passed,"coverage":coverage})
                }
                None if failed.as_deref() == Some(*id) => serde_json::json!({"id":id,"status":CheckStatus::Failed,"coverage":"incomplete; the run stopped at this check"}),
                None => serde_json::json!({"id":id,"status":CheckStatus::NotRun,"coverage":"incomplete; the run stopped before this check"}),
            })
            .collect();
        // Checks only some recipes need (populations, allocations), in run order.
        for (id, coverage) in self
            .checks
            .iter()
            .filter(|(c, _)| !RUN_CHECKS.contains(&c.as_str()))
        {
            results.push(
                serde_json::json!({"id":id,"status":CheckStatus::Passed,"coverage":coverage}),
            );
        }
        if let Some(id) = failed.filter(|id| !RUN_CHECKS.contains(&id.as_str())) {
            results.push(serde_json::json!({"id":id,"status":CheckStatus::Failed,"coverage":"incomplete; the run stopped at this check"}));
        }
        results
    }
}
