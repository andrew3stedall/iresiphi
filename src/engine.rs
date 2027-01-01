//! Run a recipe. [`ExecutionContext::run`] keeps the results in memory and
//! [`ExecutionContext::run_bundle`] writes them to a new directory; both check the
//! recipe, then call `execute`, whose body lists the steps of a run in order.
//! Each step has a module of its own below. docs/code-map.md follows one run
//! through them.
mod agreement;
mod allocation_entries;
mod by_column;
mod calculated_keys;
mod checks;
mod column_pairs;
mod expressions;
mod finished_rows;
mod groups;
mod key_links;
mod key_partitions;
mod line;
mod line_evidence;
mod lines;
mod lookups;
mod matched;
mod outputs;
mod pairs;
mod periods;
mod populations;
mod progress;
mod qualify;
mod reading;
mod reasons;
mod records;
mod report;
mod status;
mod summaries;
mod temporal;
mod tiers;
mod totals;
mod unwritten;

use crate::admission::{RunControl, busy, run_id};
use crate::cancel::{Cancellation, RunPhase};
use crate::held::{Held, HeldRows};
use crate::model::*;
use crate::names::names;
use crate::results::{Record, Retained, Rows};
use checks::{
    check_every_interval, check_partitions, check_uniqueness, orphan_details, report_details,
};
use lines::Inputs;
use lookups::{key_paths, match_relationships, matching_order};
use outputs::write_outputs;
use populations::materialize_populations;
use progress::Progress;
use reading::{read_sources, report_reading};
use records::Records;
pub(crate) use report::{finalize, finalize_one};
use report::{finish_failed, success_manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
pub(crate) use {report::failed, status::RowStatus};

/// Records that a worker reads between two looks at whether the run was cancelled.
pub(crate) const LINE_CHUNK: usize = 512;

pub type Table = Vec<BTreeMap<String, Value>>;
names! {
    /// How a run ended.
    pub enum RunStatus {
        /// Every selected row resolved.
        Succeeded = "succeeded",
        /// The run finished, and some rows say in `_status` that they did not resolve.
        SucceededWithUnresolved = "succeeded_with_unresolved",
        Failed = "failed",
        Cancelled = "cancelled",
    }
}
impl RunStatus {
    /// Whether the run got to its end and has results.
    pub(crate) fn finished(self) -> bool {
        match self {
            Self::Succeeded | Self::SucceededWithUnresolved => true,
            Self::Failed | Self::Cancelled => false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: String,
    pub status: RunStatus,
    pub tables: BTreeMap<String, Table>,
    /// Primary evidence: one record per recorded output line. The policy's
    /// evidence level decides which lines are recorded.
    pub evidence: Vec<serde_json::Value>,
    /// One record per qualified to-one lookup candidate of an output line.
    #[serde(default)]
    pub candidate_evidence: Vec<serde_json::Value>,
    /// One record per observed detail record linked to an output line.
    #[serde(default)]
    pub detail_evidence: Vec<serde_json::Value>,
    /// One record per partition of each allocation: quantity, recipient count,
    /// weight sum, assigned sum, residual and policy. Absent when nothing allocates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allocation_evidence: Vec<serde_json::Value>,
    /// One record per group of records that share a key of a `unique` check, with every
    /// record of the group. Absent when nothing clashes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_evidence: Vec<serde_json::Value>,
    pub diagnostics: Vec<Error>,
    pub manifest: serde_json::Value,
}
impl RunReport {
    /// The rows of one output.
    pub fn table(&self, name: &str) -> Result<&Table> {
        self.tables
            .get(name)
            .ok_or_else(|| missing_table(name, &self.manifest))
    }
    /// The evidence records of one kind: `primary`, `candidate`, `detail`,
    /// `allocation` or `duplicate`.
    pub fn evidence_of(&self, kind: &str) -> Result<&[serde_json::Value]> {
        check_evidence(kind, &self.manifest)?;
        Ok(self.records(evidence_kind(kind)?))
    }
    /// How many evidence records of one kind the run made, wherever it put them.
    pub fn evidence_count(&self, kind: &str) -> Result<usize> {
        let record = evidence_kind(kind)?;
        Ok(written_evidence(record, &self.manifest).unwrap_or(self.records(record).len()))
    }
    fn records(&self, record: Record) -> &[serde_json::Value] {
        match record {
            Record::Primary => &self.evidence,
            Record::Candidate => &self.candidate_evidence,
            Record::Detail => &self.detail_evidence,
            Record::Allocation => &self.allocation_evidence,
            Record::Duplicate => &self.duplicate_evidence,
        }
    }
}

fn evidence_kind(kind: &str) -> Result<Record> {
    let known = Record::named(kind);
    known.ok_or_else(|| {
        Error::new(
            "INVALID_ARGUMENT",
            Phase::Result,
            format!(
                "evidence kind {kind:?} is not primary, candidate, detail, allocation or duplicate"
            ),
        )
    })
}

/// How many records of this kind are in the run's destination. `None` when they are in
/// the result, for allocation evidence of a recipe that allocates nothing, and for
/// duplicate evidence of a recipe that declares no `unique` check.
fn written_evidence(record: Record, manifest: &serde_json::Value) -> Option<usize> {
    let written = manifest["delivery"]["committed"] == true;
    let rows = &manifest["evidence"][format!("{}_rows", record.as_str())];
    rows.as_u64().filter(|_| written).map(|rows| rows as usize)
}

/// Fail when a run with this manifest has no evidence of this kind in its result,
/// because there is no such kind or because it is in the run's destination. That holds
/// for a run that made no such record too, so that a caller meets it on the first run.
pub fn check_evidence(kind: &str, manifest: &serde_json::Value) -> Result<()> {
    let record = evidence_kind(kind)?;
    if written_evidence(record, manifest).is_none() {
        return Ok(());
    }
    let table = record.table();
    Err(Error::new(
        "OUTPUT_WRITTEN",
        Phase::Result,
        format!("the {kind} evidence is in the run's destination and not in its result"),
    )
    .with_subject(format!("output:{table}"))
    .with_remediation(format!("Read the table {table} from that directory, with read_bundle in Python or readBundle in TypeScript. To have the evidence in the result, run without a destination.")))
}

/// Why a run with this manifest holds no rows of the output `name`: it wrote them to
/// its destination, it has no such output, or it did not finish.
pub fn missing_table(name: &str, manifest: &serde_json::Value) -> Error {
    let outputs: Vec<&str> = manifest["schema"]
        .as_object()
        .map(|schema| schema.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let error = |code: &str, message: String, remediation: &str| {
        Error::new(code, Phase::Result, message)
            .with_subject(format!("output:{name}"))
            .with_remediation(remediation)
    };
    if outputs.is_empty() {
        return error(
            "UNKNOWN_OUTPUT",
            format!("the run did not finish, so it has no rows of {name}"),
            "Read the diagnostics to see why the run stopped, and run again.",
        );
    }
    if !outputs.contains(&name) {
        let hint = crate::validation::known_names(name, &outputs);
        return error(
            "UNKNOWN_OUTPUT",
            format!("the run has no output {name}; {hint}"),
            "Give the name of an output of the recipe.",
        );
    }
    error(
        "OUTPUT_WRITTEN",
        format!("the rows of {name} are in the run's destination and not in its result"),
        "Read them from that directory, with read_bundle in Python or readBundle in TypeScript. To have them in the result, run without a destination.",
    )
}

#[derive(Default)]
pub struct ExecutionContext {
    busy: AtomicBool,
}
pub(crate) struct Busy<'a>(&'a AtomicBool);
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
impl ExecutionContext {
    /// Run `recipe` to memory results. `cancel` is any [`Cancellation`] source:
    /// `&AtomicBool`, `&Arc<AtomicBool>` or a [`crate::CancellationToken`].
    pub fn run<C: Cancellation + ?Sized>(
        &self,
        recipe: &Recipe,
        bindings: &Bindings,
        policy: &Policy,
        cancel: &C,
    ) -> RunReport {
        let Some(_busy) = self.admit() else {
            return busy(policy);
        };
        let control = RunControl::new(&cancel, policy);
        let mut retained = Retained::default();
        let mut report = self.run_admitted(recipe, bindings, policy, &control, &mut retained);
        if report.status.finished() {
            let [evidence, candidates, details, allocations, duplicates] = retained.records;
            report.tables = retained.tables;
            report.evidence = evidence;
            report.candidate_evidence = candidates;
            report.detail_evidence = details;
            report.allocation_evidence = allocations;
            report.duplicate_evidence = duplicates;
        }
        control.record(&mut report, recipe, policy);
        report
    }
    /// Admission: one active run per execution context.
    fn admit(&self) -> Option<Busy<'_>> {
        if self.busy.swap(true, Ordering::AcqRel) {
            None
        } else {
            Some(Busy(&self.busy))
        }
    }
    fn run_admitted(
        &self,
        recipe: &Recipe,
        bindings: &Bindings,
        policy: &Policy,
        cancel: &RunControl<'_>,
        rows: &mut dyn Rows,
    ) -> RunReport {
        let id = run_id();
        let started = Instant::now();
        let mut progress = Progress::default();
        let validating = Instant::now();
        let report = crate::validation::validate(recipe);
        progress.time("static_validation", validating);
        if !report.valid {
            // Fail with the faults themselves (for example UNSUPPORTED_OPERATION),
            // keeping the full static report as context.
            let mut error = report.error().unwrap_or_else(|| {
                Error::new(
                    "INVALID_RECIPE",
                    Phase::Validation,
                    "static validation failed",
                )
            });
            error.context = Some(serde_json::to_string(&report).unwrap_or_default());
            return finish_failed(id, error, started, recipe, policy, &progress);
        }
        if let Err(error) = crate::validation::check_files_have_sources(recipe, bindings) {
            return finish_failed(id, error, started, recipe, policy, &progress);
        }
        progress.pass(
            "static",
            "version, references, types, named paths, grain and capabilities",
        );
        let warnings = report.warnings;
        // Checked again where the bindings say that some fields repeat.
        let bound = match crate::validation::as_bound(recipe, bindings) {
            Ok(bound) => bound,
            Err(error) => return finish_failed(id, error, started, recipe, policy, &progress),
        };
        let expanded = crate::validation::expand(&bound);
        let ran = execute(
            &bound,
            &expanded,
            bindings,
            policy,
            cancel,
            &mut progress,
            rows,
        );
        progress.settle();
        match ran {
            Ok(mut run) => {
                run.diagnostics.splice(0..0, warnings);
                let manifest = success_manifest(&id, recipe, policy, &progress, &run, started);
                RunReport {
                    run_id: id,
                    status: if run.unresolved > 0 {
                        RunStatus::SucceededWithUnresolved
                    } else {
                        RunStatus::Succeeded
                    }
                    .into(),
                    tables: BTreeMap::new(),
                    evidence: vec![],
                    candidate_evidence: vec![],
                    detail_evidence: vec![],
                    allocation_evidence: vec![],
                    duplicate_evidence: vec![],
                    diagnostics: finalize(run.diagnostics, recipe),
                    manifest,
                }
            }
            Err(error) => finish_failed(id, error, started, recipe, policy, &progress),
        }
    }
}
/// The relationship `id` of a validated recipe.
fn relationship<'a>(recipe: &'a Recipe, id: &str) -> &'a Relationship {
    recipe
        .relationship(id)
        .expect("validation resolved every relationship name")
}
/// Something that a validated recipe and the values of its sources rule out.
fn internal_error(message: impl Into<String>) -> Error {
    Error::new("INTERNAL_ERROR", Phase::Execution, message)
}
/// Why something was not made: the run was cancelled, or else what [`internal_error`] is for.
fn unmade(cancel: &AtomicBool, message: impl Into<String>) -> Error {
    let cancelled = check(cancel).err();
    cancelled.unwrap_or_else(|| internal_error(message))
}
fn engine_error(error: impl std::fmt::Display) -> Error {
    Error::new("EXECUTION_ERROR", Phase::Execution, error.to_string())
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::new("CANCELLED", Phase::Execution, "run cancelled"))
    } else {
        Ok(())
    }
}
fn key(row: Held<'_>, keys: &[String]) -> Result<Option<String>> {
    crate::scalar::canonical_key(keys.iter().map(|k| row.value(k)))
}
fn tag_expr(mut e: Error, subject: String, label: &str) -> Error {
    if e.subject.is_none() {
        e.subject = Some(subject);
    }
    if !e.message.contains(label) {
        e.message = format!("{label}: {}", e.message);
    }
    e
}
/// Say that `e` came from calculating a measure of `output`.
fn tag_measure(e: Error, output: &Output, measure: &GroupAggregate) -> Error {
    tag_expr(e, measure_subject(output, measure), &measure.name)
}
/// Say that `e` came from the filter of a measure of `output`.
fn tag_measure_filter(e: Error, output: &Output, measure: &GroupAggregate) -> Error {
    let label = format!("{} filter", measure.name);
    tag_expr(e, measure_subject(output, measure), &label)
}
fn measure_subject(output: &Output, measure: &GroupAggregate) -> String {
    format!("output:{}/aggregate:{}", output.id, measure.name)
}
/// Say that `e` came from the final filter of `output`.
fn tag_filter(e: Error, output: &Output) -> Error {
    tag_expr(e, format!("output:{}/filter", output.id), "filter")
}
/// Whether an error with this code comes from the values an expression read, and not
/// from the recipe or the run itself.
pub(super) fn caused_by_record(code: &str) -> bool {
    matches!(
        code,
        "DIVISION_BY_ZERO"
            | "ARITHMETIC_OVERFLOW"
            | "PRECISION_OVERFLOW"
            | "INVALID_CAST"
            | "INVALID_VALUE"
            | "INVALID_INTERVAL"
            | "INVALID_TIMESTAMP"
            | "TEXT_TOO_LONG"
            | "DATE_OUT_OF_RANGE"
    )
}
/// Name the record whose values an expression failed on, unless the error already
/// names one. A failure that no record caused, such as a spent budget, is left
/// as it is.
fn at_record(mut e: Error, reference: &SourceReference) -> Error {
    let place = reference.place();
    if caused_by_record(&e.code) && e.samples.is_empty() && !place.is_empty() {
        e.message += &format!(" ({} {place})", reference.source);
        e.samples.push(reference.clone());
    }
    e
}

struct Execution {
    /// Records per evidence table, in [`crate::results::Record`] order.
    records: [usize; crate::results::Record::COUNT],
    /// Exact serialized size of the result and evidence tables.
    result_bytes: usize,
    /// Per population output: members, periods, activity coverage and the
    /// empty-member rule.
    populations: BTreeMap<String, serde_json::Value>,
    /// Per output and allocation: policy, conservation check and partitions.
    allocations: BTreeMap<String, serde_json::Value>,
    diagnostics: Vec<Error>,
    counts: serde_json::Map<String, serde_json::Value>,
    totals: serde_json::Value,
    resolved: usize,
    unresolved: usize,
}

pub(crate) fn evidence_budget(message: impl Into<String>) -> Error {
    Error::new("RESOURCE_LIMIT", Phase::Evidence, message)
        .with_check("budget.evidence")
        .with_remediation("Narrow the selected population; evidence is never truncated.")
        .with_loosening("Raise limits.candidate_pairs or limits.output_bytes explicitly.")
}

/// Key components of a lookup as plain JSON, for opted-in diagnostic values.
fn key_values(row: Held<'_>, keys: &[String]) -> serde_json::Value {
    serde_json::Value::Object(
        keys.iter()
            .map(|k| {
                let value = row.value(k).to_value();
                (k.clone(), crate::adapters::plain_value(&value))
            })
            .collect(),
    )
}

/// Run a validated recipe: read its sources, match its relationships, and then
/// calculate and write its outputs.
///
/// `declared` is the recipe as written. `recipe` also declares its populations, and
/// the outputs that others read, as sources.
fn execute(
    declared: &Recipe,
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
    rows: &mut dyn Rows,
) -> Result<Execution> {
    check(cancel)?;
    cancel.entered(RunPhase::Parse);
    let mut diagnostics = vec![];

    let reading = Instant::now();
    let sources = read_sources(declared, bindings, policy, cancel, progress)?;
    diagnostics.extend(reading::truncated_pdf_labels(progress));
    let validating = Instant::now();
    let rows_read = sources.values().map(HeldRows::len).sum::<usize>();
    report_reading(rows_read, progress);
    let sources_read = declared.sources.iter();
    let nodes = sources_read.map(|source| format!("source:{}", source.id));
    progress.nodes.extend(nodes);
    check_partitions(recipe, &sources)?;
    progress.pass(
        "data.identity",
        format!("full: declared identity of every record; {rows_read} source records"),
    );
    let uniqueness = check_uniqueness(
        declared,
        &sources,
        policy,
        cancel,
        progress,
        &mut diagnostics,
    )?;
    progress.time("data_validation", validating);
    progress.took("read", reading);

    let materialized = materialize_populations(recipe, &sources, policy, cancel, progress)?;
    let records = Records {
        recipe,
        sources: &sources,
        populations: &materialized.populations,
    };

    let matching = Instant::now();
    check_every_interval(records, policy, progress)?;
    let planning = Instant::now();
    let order = matching_order(recipe)?;
    progress.time("planning", planning);
    let executing = Instant::now();
    let matches = match_relationships(records, order, policy, cancel, progress, &mut diagnostics)?;
    diagnostics.extend(orphan_details(records, &matches));
    report_details(recipe, progress);
    progress.took("lookups", matching);

    let inputs = Inputs {
        declared,
        records,
        matches: &matches,
        uniqueness: &uniqueness,
        key_paths: &key_paths(recipe),
        policy,
        cancel,
    };
    write_outputs(
        inputs,
        &materialized,
        rows,
        diagnostics,
        executing,
        progress,
    )
}
impl ExecutionContext {
    /// Run `recipe` and deliver one local directory bundle at a NEW `destination`.
    /// The destination is approved before any source is read, and rows are written
    /// to run-owned staging as they are produced, so the report keeps no tables or
    /// evidence. The context stays busy until delivery finishes; after the atomic
    /// commit the run cannot be cancelled.
    pub fn run_bundle<C: Cancellation + ?Sized>(
        &self,
        recipe: &Recipe,
        bindings: &Bindings,
        policy: &Policy,
        destination: &std::path::Path,
        cancel: &C,
    ) -> RunReport {
        self.run_bundle_with_format(
            recipe,
            bindings,
            policy,
            destination,
            crate::sink::BundleFormat::Csv,
            cancel,
        )
    }

    /// Deliver a bundle with the selected table encoding.
    pub fn run_bundle_with_format<C: Cancellation + ?Sized>(
        &self,
        recipe: &Recipe,
        bindings: &Bindings,
        policy: &Policy,
        destination: &std::path::Path,
        format: crate::sink::BundleFormat,
        cancel: &C,
    ) -> RunReport {
        let Some(_busy) = self.admit() else {
            return busy(policy);
        };
        let control = RunControl::new(&cancel, policy);
        let mut staged = match crate::sink::Staged::open(destination, policy, control.cancel()) {
            Ok(staged) => staged,
            Err(error) => {
                let mut report = finish_failed(
                    run_id(),
                    error,
                    Instant::now(),
                    recipe,
                    policy,
                    &Progress::default(),
                );
                control.record(&mut report, recipe, policy);
                crate::admission::undelivered(&mut report, Default::default(), format);
                return report;
            }
        };
        staged.tables.format = format;
        let schema = serde_json::Value::Object(crate::admission::output_schema(recipe));
        let mut bundled = crate::results::Bundled::new(staged, schema);
        let mut report = self.run_admitted(recipe, bindings, policy, &control, &mut bundled);
        control.record(&mut report, recipe, policy);
        if !report.status.finished() {
            // Rows already staged are removed; the cleanup is evidence only if
            // staging was created.
            if bundled.staged.started() {
                let cleanup = bundled.staged.abort();
                if !cleanup.leftovers.is_empty() {
                    if let Some(error) = report.diagnostics.first_mut() {
                        error.context = Some(crate::sink::leftover_context(&cleanup));
                    }
                }
                crate::admission::undelivered(&mut report, cleanup, format);
            }
            return report;
        }
        crate::admission::deliver(&mut report, recipe, bundled, destination, &control);
        report
    }
}

#[cfg(test)]
mod tests {
    use super::caused_by_record;

    #[test]
    fn only_errors_in_values_are_caused_by_a_record() {
        for code in [
            "DIVISION_BY_ZERO",
            "ARITHMETIC_OVERFLOW",
            "PRECISION_OVERFLOW",
            "INVALID_CAST",
            "INVALID_VALUE",
            "INVALID_INTERVAL",
            "INVALID_TIMESTAMP",
            "TEXT_TOO_LONG",
            "DATE_OUT_OF_RANGE",
        ] {
            assert!(caused_by_record(code), "{code}");
        }
        for code in [
            "CANCELLED",
            "RESOURCE_LIMIT",
            "INTERNAL_ERROR",
            "EXECUTION_ERROR",
            "DETAIL_MULTIPLE_PARENTS",
            "INVALID_PATH",
            "MISSING_REFERENCE",
            "UNSUPPORTED_OPERATION",
            "TYPE_MISMATCH",
            "INVALID_REGEX",
            "INVALID_TIMEZONE",
        ] {
            assert!(!caused_by_record(code), "{code}");
        }
    }
}
