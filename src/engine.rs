mod stages;
mod temporal;

use crate::{
    admission::{
        PARTITIONS, QUEUED_BATCHES, RunControl, WORKER_THREAD, busy, engine_batch_rows, run_id,
    },
    cancel::{Cancellation, RunPhase},
    evidence,
    model::*,
    parallel,
    results::{Encoded, Encoder, Record, Results, Retained, Rows},
};
use datafusion::{
    arrow::{
        array::{Decimal128Array, Int64Array, StringArray, UInt64Array},
        datatypes::{DataType, Field as ArrowField, Schema},
        record_batch::RecordBatch,
    },
    common::JoinType,
    execution::{
        context::{SessionConfig, SessionContext},
        disk_manager::{DiskManagerBuilder, DiskManagerMode},
        runtime_env::RuntimeEnvBuilder,
    },
    prelude::col,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use stages::{Finished, FinishedRow};
use std::borrow::Cow;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

pub type Table = Vec<BTreeMap<String, Value>>;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: String,
    pub status: String,
    pub tables: BTreeMap<String, Table>,
    /// Primary evidence: one record per recorded output line. The policy's
    /// evidence level decides which lines are recorded (docs/spec/slice-6.md).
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
    pub diagnostics: Vec<Error>,
    pub manifest: serde_json::Value,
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
        if report.status != "failed" && report.status != "cancelled" {
            let [evidence, candidates, details, allocations] = retained.records;
            report.tables = retained.tables;
            report.evidence = evidence;
            report.candidate_evidence = candidates;
            report.detail_evidence = details;
            report.allocation_evidence = allocations;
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
            // Fail with the failing check's own diagnostic (for example
            // UNSUPPORTED_OPERATION), keeping the full static report as context.
            let mut error = report
                .checks
                .iter()
                .find_map(|c| c.diagnostic.clone())
                .unwrap_or_else(|| {
                    Error::new("INVALID_RECIPE", "validation", "static validation failed")
                });
            error.context = Some(serde_json::to_string(&report).unwrap_or_default());
            return finish_failed(id, error, started, recipe, policy, &progress);
        }
        let usable = crate::validation::check_files_have_sources(recipe, bindings)
            .and_then(|()| crate::sink::check_spill_directory(policy, "validation"));
        if let Err(error) = usable {
            return finish_failed(id, error, started, recipe, policy, &progress);
        }
        progress.pass(
            "static",
            "version, references, types, named paths, grain and capabilities",
        );
        let expanded = crate::validation::expand(recipe);
        match execute(
            recipe,
            &expanded,
            bindings,
            policy,
            cancel,
            &mut progress,
            rows,
        ) {
            Ok(run) => {
                let manifest = success_manifest(&id, recipe, policy, &progress, &run, started);
                RunReport {
                    run_id: id,
                    status: if run.unresolved > 0 {
                        "succeeded_with_unresolved"
                    } else {
                        "succeeded"
                    }
                    .into(),
                    tables: BTreeMap::new(),
                    evidence: vec![],
                    candidate_evidence: vec![],
                    detail_evidence: vec![],
                    allocation_evidence: vec![],
                    diagnostics: finalize(run.diagnostics, recipe),
                    manifest,
                }
            }
            Err(error) => finish_failed(id, error, started, recipe, policy, &progress),
        }
    }
}
pub(crate) fn failed(id: String, error: Error, started: Instant) -> RunReport {
    let status = if error.code == "CANCELLED" {
        "cancelled"
    } else {
        "failed"
    };
    RunReport {
        run_id: id.clone(),
        status: status.into(),
        tables: BTreeMap::new(),
        evidence: vec![],
        candidate_evidence: vec![],
        detail_evidence: vec![],
        allocation_evidence: vec![],
        diagnostics: vec![error],
        manifest: serde_json::json!({"run_id":id,"complete":false,"checks":{"data":"incomplete"},"elapsed_ms":started.elapsed().as_millis()}),
    }
}
fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::new("CANCELLED", "execution", "run cancelled"))
    } else {
        Ok(())
    }
}
fn engine_error(e: impl std::fmt::Display + 'static) -> Error {
    // A stateful operator that cannot reserve within the tracked pool fails; it never spills.
    let exhausted = (&e as &dyn std::any::Any)
        .downcast_ref::<datafusion::error::DataFusionError>()
        .is_some_and(|e| {
            matches!(
                e.find_root(),
                datafusion::error::DataFusionError::ResourcesExhausted(_)
            )
        });
    let code = if exhausted {
        "RESOURCE_LIMIT"
    } else {
        "EXECUTION_ERROR"
    };
    Error::new(code, "execution", e.to_string())
}
fn key(row: &Row, keys: &[String]) -> Result<Option<String>> {
    crate::scalar::canonical_key(
        keys.iter()
            .map(|k| row.fields.get(k).unwrap_or(&Value::Null)),
    )
}
fn group_key<'a>(values: impl IntoIterator<Item = &'a Value>) -> Result<String> {
    crate::scalar::key_with_nulls(values)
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
/// Name the record whose values an expression failed on, unless the error already
/// names one. A failure that no record caused, such as a spent budget, is left
/// as it is.
fn at_record(mut e: Error, reference: &SourceReference) -> Error {
    let caused = matches!(
        e.code.as_str(),
        "DIVISION_BY_ZERO"
            | "ARITHMETIC_OVERFLOW"
            | "PRECISION_OVERFLOW"
            | "INVALID_CAST"
            | "INVALID_VALUE"
            | "INVALID_INTERVAL"
    );
    let place = reference.place();
    if caused && e.samples.is_empty() && !place.is_empty() {
        e.message += &format!(" ({} {place})", reference.source);
        e.samples.push(reference.clone());
    }
    e
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeArrowSpec {
    Int64,
    Decimal128 { precision: u8, scale: u8 },
    ExactBigInt,
}

fn range_arrow_specs(
    recipe: &Recipe,
    rel: &Relationship,
    left: &[Row],
    right: &[Row],
) -> Result<Vec<RangeArrowSpec>> {
    let target = recipe
        .sources
        .iter()
        .find(|s| s.id == rel.to)
        .ok_or_else(|| {
            Error::new(
                "MISSING_REFERENCE",
                "validation",
                format!("source {}", rel.to),
            )
        })?;
    let mut specs = Vec::with_capacity(rel.range_keys.len());
    for rk in &rel.range_keys {
        let val_ty = &crate::validation::key_field(recipe, &rel.from, &rk.value)?.data_type;
        let lo_ty = &target.projection.fields[&rk.lower].data_type;
        let hi_ty = &target.projection.fields[&rk.upper].data_type;
        let spec = match (val_ty, lo_ty, hi_ty) {
            (Type::Int64, Type::Int64, Type::Int64) => RangeArrowSpec::Int64,
            (Type::Decimal, Type::Decimal, Type::Decimal) => {
                let mut max_scale = 0u8;
                let mut max_int_digits = 0u8;
                let mut inspect = |v: Option<&Value>| -> Result<()> {
                    if let Some(Value::Decimal { value }) = v {
                        let d = crate::scalar::Decimal::parse(value)
                            .map_err(|e| Error::new("INVALID_VALUE", "data", e.to_string()))?;
                        max_scale = max_scale.max(d.scale);
                        max_int_digits = max_int_digits.max(d.int_digits());
                    }
                    Ok(())
                };
                for row in left {
                    inspect(row.fields.get(&rk.value))?;
                }
                for row in right {
                    inspect(row.fields.get(&rk.lower))?;
                    inspect(row.fields.get(&rk.upper))?;
                }
                if max_int_digits.saturating_add(max_scale) <= crate::scalar::MAX_PRECISION {
                    RangeArrowSpec::Decimal128 {
                        precision: crate::scalar::MAX_PRECISION,
                        scale: max_scale,
                    }
                } else {
                    RangeArrowSpec::ExactBigInt
                }
            }
            _ => {
                return Err(Error::new(
                    "TYPE_MISMATCH",
                    "execution",
                    "range keys require matching numeric types (Int64 or Decimal)",
                ));
            }
        };
        specs.push(spec);
    }
    Ok(specs)
}

fn int64_opt(v: Option<&Value>) -> Result<Option<i64>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Int64 { value }) => value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| Error::new("INVALID_VALUE", "data", "invalid Int64 range key")),
        _ => Err(Error::new(
            "TYPE_MISMATCH",
            "execution",
            "Int64 range key required",
        )),
    }
}

fn decimal128_rescaled(v: Option<&Value>, target_scale: u8) -> Result<Option<i128>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Decimal { value }) => {
            let d = crate::scalar::Decimal::parse(value)
                .map_err(|e| Error::new("INVALID_VALUE", "data", e.to_string()))?;
            let factor = 10i128.pow(u32::from(target_scale - d.scale));
            let scaled = d.coefficient.checked_mul(factor).ok_or_else(|| {
                Error::new(
                    "ARITHMETIC_OVERFLOW",
                    "execution",
                    "range key decimal rescale overflow",
                )
            })?;
            Ok(Some(scaled))
        }
        _ => Err(Error::new(
            "TYPE_MISMATCH",
            "execution",
            "Decimal range key required",
        )),
    }
}

fn push_range_column(
    fields: &mut Vec<ArrowField>,
    arrays: &mut Vec<Arc<dyn datafusion::arrow::array::Array>>,
    rows: &[Row],
    col_name: String,
    field_name: &str,
    spec: RangeArrowSpec,
) -> Result<()> {
    match spec {
        RangeArrowSpec::Int64 => {
            fields.push(ArrowField::new(col_name, DataType::Int64, true));
            let vals: Vec<Option<i64>> = rows
                .iter()
                .map(|r| int64_opt(r.fields.get(field_name)))
                .collect::<Result<_>>()?;
            arrays.push(Arc::new(Int64Array::from(vals)));
        }
        RangeArrowSpec::Decimal128 { precision, scale } => {
            fields.push(ArrowField::new(
                col_name,
                DataType::Decimal128(precision, scale as i8),
                true,
            ));
            let vals: Vec<Option<i128>> = rows
                .iter()
                .map(|r| decimal128_rescaled(r.fields.get(field_name), scale))
                .collect::<Result<_>>()?;
            let arr = Decimal128Array::from(vals)
                .with_precision_and_scale(precision, scale as i8)
                .map_err(engine_error)?;
            arrays.push(Arc::new(arr));
        }
        RangeArrowSpec::ExactBigInt => {}
    }
    Ok(())
}

fn batch(
    prefix: &str,
    rows: &[Row],
    key_for: impl Fn(usize, &Row) -> Result<Option<String>>,
    dates: [Option<&str>; 3],
    ranges: &[(usize, &RangeKey, RangeArrowSpec)],
    is_left: bool,
) -> Result<RecordBatch> {
    let name = |n: &str| format!("{prefix}{n}");
    let mut fields = vec![
        ArrowField::new(name("key"), DataType::Utf8, true),
        ArrowField::new(name("idx"), DataType::UInt64, false),
        ArrowField::new(name("date"), DataType::Utf8, true),
        ArrowField::new(name("start"), DataType::Utf8, true),
        ArrowField::new(name("end"), DataType::Utf8, true),
    ];
    let mut arrays: Vec<Arc<dyn datafusion::arrow::array::Array>> = vec![
        Arc::new(StringArray::from(
            rows.iter()
                .enumerate()
                .map(|(i, r)| key_for(i, r))
                .collect::<Result<Vec<_>>>()?,
        )),
        Arc::new(UInt64Array::from_iter_values(0..rows.len() as u64)),
    ];
    for field in dates {
        arrays.push(Arc::new(StringArray::from(
            rows.iter()
                .map(|r| {
                    field.and_then(|f| match r.fields.get(f) {
                        Some(Value::Date { value }) => Some(value.clone()),
                        _ => None,
                    })
                })
                .collect::<Vec<_>>(),
        )));
    }
    for &(i, rk, spec) in ranges {
        if is_left {
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("l_rk_{i}"),
                &rk.value,
                spec,
            )?;
        } else {
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("r_rk_{i}_lo"),
                &rk.lower,
                spec,
            )?;
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("r_rk_{i}_hi"),
                &rk.upper,
                spec,
            )?;
        }
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).map_err(engine_error)
}

type Candidates = smallvec::SmallVec<[usize; 2]>;

/// A dotted key borrows the terminal field from the upstream match. Only
/// the target positions vary per anchor, even for a multi-hop path.
struct Bridge<'a> {
    targets: Cow<'a, [Row]>,
    field: &'a str,
    positions: Vec<usize>,
}
impl Bridge<'_> {
    fn value(&self, i: usize) -> &Value {
        self.targets
            .get(self.positions[i])
            .and_then(|row| row.fields.get(self.field))
            .unwrap_or(&Value::Null)
    }
}

#[derive(Default)]
struct Matches {
    has_agreements: bool,
    candidates: BTreeMap<String, Vec<Candidates>>,
    shared_detail: BTreeMap<String, std::collections::BTreeSet<usize>>,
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

/// Records that one batch of anchor lines reads and the executor does not
/// hold: those of spilled sources and population members, by source and
/// position.
type Fetched = BTreeMap<String, BatchRows>;

/// A sequential spill read already has the right layout. Keep the vector
/// and translate source positions by subtraction instead of rebuilding an index.
enum BatchRows {
    Dense { first: usize, rows: Vec<Row> },
    Sparse(BTreeMap<usize, Row>),
}
impl BatchRows {
    fn get(&self, index: usize) -> &Row {
        match self {
            Self::Dense { first, rows } => &rows[index - first],
            Self::Sparse(rows) => &rows[&index],
        }
    }
}

/// Members of one explicit population, derived rather than stored
/// (docs/spec/slice-7.md, phase 7). Member `n` is eligible recipient
/// `n / P` in period `n mod P`, where `P` is the number of periods:
/// recipients in read order, periods in the population's order.
struct Members {
    /// The population, which every member's reference names.
    id: Arc<str>,
    recipients: String,
    /// Positions of the eligible recipients in the recipient source.
    eligible: Vec<usize>,
    periods: Vec<String>,
    /// The period field each member adds to its recipient's fields.
    field: String,
}
impl Members {
    fn len(&self) -> usize {
        self.eligible.len() * self.periods.len()
    }
    /// Position of member `n`'s recipient in the recipient source.
    fn recipient(&self, n: usize) -> usize {
        self.eligible[n / self.periods.len()]
    }
    /// Member `n`'s fields and reference, from its recipient's record: a held
    /// record, or a key record when the recipient source spilled.
    fn key(&self, n: usize, recipient: &Row) -> Row {
        let period = &self.periods[n % self.periods.len()];
        let mut fields = recipient.fields.clone();
        fields.insert(
            self.field.clone(),
            Value::String {
                value: period.clone(),
            },
        );
        Row {
            fields,
            reference: SourceReference {
                source: self.id.clone(),
                binding: recipient.reference.binding.clone(),
                fingerprint: recipient.reference.fingerprint.clone(),
                location: format!("{} {}={period}", recipient.reference.location, self.field),
            },
            raw: crate::record::FieldMap::new(),
        }
    }
    /// Member `n` with its original values (its recipient's reference and
    /// original values, and its period), from its recipient's full record.
    fn build(&self, n: usize, recipient: &Row) -> Row {
        let mut member = self.key(n, recipient);
        member.raw = BTreeMap::from([
            (
                "recipient".to_string(),
                serde_json::json!(recipient.reference),
            ),
            (
                "recipient_original".to_string(),
                serde_json::json!(recipient.raw),
            ),
            (
                self.field.clone(),
                serde_json::json!(self.periods[n % self.periods.len()]),
            ),
        ])
        .into();
        member
    }
}

/// The members of every explicit population of a run, by population.
#[derive(Default)]
struct Populations(BTreeMap<String, Members>);
impl Populations {
    fn get(&self, id: &str) -> Option<&Members> {
        self.0.get(id)
    }
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// The number of records of `id`, or of members when it is a population.
    fn count(&self, sources: &BTreeMap<String, Vec<Row>>, id: &str) -> usize {
        match self.get(id) {
            Some(members) => members.len(),
            None => sources[id].len(),
        }
    }
    /// Every record of `id` as checks over all of them read it: held or key
    /// records, or a population's members, built for the occasion with their
    /// fields and references and kept by no one.
    fn every<'s>(&self, sources: &'s BTreeMap<String, Vec<Row>>, id: &str) -> Cow<'s, [Row]> {
        match self.get(id) {
            None => Cow::Borrowed(sources[id].as_slice()),
            Some(members) => {
                let recipients = &sources[&members.recipients];
                Cow::Owned(
                    (0..members.len())
                        .map(|n| members.key(n, &recipients[members.recipient(n)]))
                        .collect(),
                )
            }
        }
    }
    /// Record `index` of `id`, as [`Populations::every`] gives it.
    fn record<'s>(
        &self,
        sources: &'s BTreeMap<String, Vec<Row>>,
        id: &str,
        index: usize,
    ) -> Cow<'s, Row> {
        match self.get(id) {
            None => Cow::Borrowed(&sources[id][index]),
            Some(members) => Cow::Owned(members.key(
                index,
                &sources[&members.recipients][members.recipient(index)],
            )),
        }
    }
}

/// Whether recipient record `row` passes population `p`'s filter; false and
/// unknown leave it out.
pub(crate) fn recipient_eligible(recipe: &Recipe, p: &Population, row: &Row) -> Result<bool> {
    let Some(filter) = &p.filter else {
        return Ok(true);
    };
    Ok(matches!(
        crate::eval::eval(
            filter,
            recipe,
            &mut |source: &str, field: &str, path: &[String]| {
                if source != p.recipients || !path.is_empty() {
                    return Err(Error::new(
                        "INVALID_PATH",
                        "execution",
                        "a population filter reads recipient fields only",
                    ));
                }
                Ok(row.fields.get(field).cloned().unwrap_or(Value::Null))
            }
        )?,
        Value::Boolean { value: true }
    ))
}

struct CalculationReads<'a> {
    /// Relationships an expression walks, including those providing details.
    relationships: BTreeSet<&'a str>,
    projections: BTreeMap<String, crate::spill::Projection>,
}

/// Plan the typed fields to read from spill files for one calculation. A
/// population reads its fields from the recipient projection and adds its
/// period when the member is built.
fn spill_projections<'a>(
    recipe: &'a Recipe,
    streams: &crate::adapters::Streams,
    expressions: impl IntoIterator<Item = &'a Expr>,
    identity: (&'a str, &'a [String]),
) -> CalculationReads<'a> {
    fn collect<'a>(
        expr: &'a Expr,
        recipe: &'a Recipe,
        fields: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
        relationships: &mut BTreeSet<&'a str>,
        features: &mut BTreeSet<&'a str>,
    ) {
        match expr {
            Expr::Field {
                source,
                field,
                path,
            } => {
                fields.entry(source).or_default().insert(field);
                relationships.extend(path.iter().map(String::as_str));
            }
            Expr::Aggregate {
                relationship,
                field,
                ..
            } => {
                relationships.insert(relationship);
                if let Some(field) = field {
                    let rel = recipe
                        .relationships
                        .iter()
                        .find(|r| r.id == *relationship)
                        .expect("validated detail aggregation");
                    fields.entry(&rel.to).or_default().insert(field);
                }
            }
            Expr::Feature { id } if features.insert(id) => {
                let feature = recipe
                    .features
                    .iter()
                    .find(|feature| feature.id == *id)
                    .expect("validated feature reference");
                collect(&feature.expr, recipe, fields, relationships, features);
            }
            _ => {}
        }
        for child in crate::validation::children(expr) {
            collect(child, recipe, fields, relationships, features);
        }
    }

    let mut fields = BTreeMap::new();
    fields.insert(identity.0, identity.1.iter().map(String::as_str).collect());
    let mut relationships = BTreeSet::new();
    let mut features = BTreeSet::new();
    for expr in expressions {
        collect(expr, recipe, &mut fields, &mut relationships, &mut features);
    }
    for population in &recipe.populations {
        if let Some(read) = fields.remove(population.id.as_str()) {
            fields
                .entry(&population.recipients)
                .or_default()
                .extend(read);
        }
    }
    let projections = recipe
        .sources
        .iter()
        .filter_map(|source| {
            let fields = fields.get(source.id.as_str());
            streams
                .spill_projection(&source.id, |field| {
                    fields.is_some_and(|f| f.contains(field))
                })
                .map(|projection| (source.id.clone(), projection))
        })
        .collect();
    CalculationReads {
        relationships,
        projections,
    }
}

/// Read the records that anchor lines `lines` of `anchor` read and the
/// executor does not hold (docs/spec/slice-7.md, phases 4 to 7): the lines'
/// own records when the anchor spilled or is a population, and those the
/// lines reach through any chain of relationships, one-to-many details
/// included. A member is built from its recipient's record, which a spilled
/// recipient source reads first. Outputs, evidence and aggregates read other
/// records only along those chains.
fn fetch_batch(
    recipe: &Recipe,
    sources: &BTreeMap<String, Vec<Row>>,
    matches: &Matches,
    streams: &crate::adapters::Streams,
    populations: &Populations,
    (anchor, projection): (&str, Option<&CalculationReads<'_>>),
    lines: std::ops::Range<usize>,
    cancel: &AtomicBool,
) -> Result<Fetched> {
    let mut fetched = Fetched::new();
    if !streams.spills() && populations.is_empty() {
        return Ok(fetched);
    }
    let lines: Vec<usize> = lines.collect();
    let mut wanted: BTreeMap<&str, std::collections::BTreeSet<usize>> =
        BTreeMap::from([(anchor, lines.iter().copied().collect())]);
    let mut next: Vec<(&str, Vec<usize>)> = vec![(anchor, lines)];
    while let Some((source, positions)) = next.pop() {
        for rel in recipe.relationships.iter().filter(|r| {
            r.from == source
                && projection.is_none_or(|reads| reads.relationships.contains(r.id.as_str()))
        }) {
            let Some(found) = matches.candidates.get(&rel.id) else {
                continue;
            };
            let reached = wanted.entry(rel.to.as_str()).or_default();
            let new: Vec<usize> = positions
                .iter()
                .flat_map(|&p| found[p].iter().copied())
                .filter(|&t| reached.insert(t))
                .collect();
            if !new.is_empty() {
                next.push((rel.to.as_str(), new));
            }
        }
    }
    // Members reached, and the records of their recipients that a spilled
    // recipient source reads again.
    let members: Vec<(&Members, Vec<usize>)> = wanted
        .iter()
        .filter_map(|(source, positions)| {
            populations
                .get(source)
                .map(|found| (found, positions.iter().copied().collect()))
        })
        .collect();
    for (found, positions) in &members {
        if streams.spilled(&found.recipients) {
            wanted
                .entry(found.recipients.as_str())
                .or_default()
                .extend(positions.iter().map(|&n| found.recipient(n)));
        }
    }
    for (source, positions) in wanted {
        if !streams.spilled(source) || positions.is_empty() {
            continue;
        }
        let positions: Vec<usize> = positions.into_iter().collect();
        let rows = streams
            .fetch(
                source,
                &sources[source],
                &positions,
                projection.and_then(|reads| reads.projections.get(source)),
                cancel,
            )
            .map_err(|e| {
                // Cancellation noticed while reading is the run's cancellation.
                if e.code == "CANCELLED" {
                    Error::new("CANCELLED", "execution", "run cancelled")
                } else {
                    e
                }
            })?;
        let rows = if positions[positions.len() - 1] - positions[0] == positions.len() - 1 {
            BatchRows::Dense {
                first: positions[0],
                rows,
            }
        } else {
            BatchRows::Sparse(positions.into_iter().zip(rows).collect())
        };
        fetched.insert(source.to_owned(), rows);
    }
    for (found, positions) in members {
        let held = &sources[&found.recipients];
        let spilled = fetched.get(&found.recipients);
        let built: BTreeMap<usize, Row> = positions
            .into_iter()
            .map(|n| {
                let at = found.recipient(n);
                let recipient = match spilled {
                    Some(rows) => rows.get(at),
                    None => &held[at],
                };
                let member = if projection.is_some() {
                    found.key(n, recipient)
                } else {
                    found.build(n, recipient)
                };
                (n, member)
            })
            .collect();
        fetched.insert(found.id.to_string(), BatchRows::Sparse(built));
    }
    Ok(fetched)
}

/// Records an output line can read: held records, the current batch of a
/// streamed anchor, which stands in for that anchor's key records, and the
/// records of spilled sources that batch reads.
#[derive(Clone, Copy)]
struct View<'a> {
    held: &'a BTreeMap<String, Vec<Row>>,
    /// Streamed anchor, position of the batch's first record, its records.
    batch: Option<(&'a str, usize, &'a [Row])>,
    fetched: &'a Fetched,
}
impl<'a> View<'a> {
    fn row(&self, source: &str, index: usize) -> &'a Row {
        let held = self.held;
        match self.batch {
            Some((anchor, first, rows)) if anchor == source => &rows[index - first],
            _ => match self.fetched.get(source) {
                Some(rows) => rows.get(index),
                None => &held[source][index],
            },
        }
    }
}
fn range_interval_valid(rk: &RangeKey, row: &Row) -> Result<bool> {
    let lo = row.fields.get(&rk.lower).unwrap_or(&Value::Null);
    let hi = row.fields.get(&rk.upper).unwrap_or(&Value::Null);
    if matches!(lo, Value::Null) || matches!(hi, Value::Null) {
        return Ok(true);
    }
    let ord = crate::eval::compare(lo, hi)?;
    Ok(match rk.bounds {
        RangeBounds::Inclusive => ord != Some(std::cmp::Ordering::Greater),
        RangeBounds::HalfOpen | RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
            ord == Some(std::cmp::Ordering::Less)
        }
    })
}

fn range_matches(rk: &RangeKey, left: &Row, right: &Row) -> Result<bool> {
    let val = left.fields.get(&rk.value).unwrap_or(&Value::Null);
    if matches!(val, Value::Null) {
        return Ok(false);
    }
    let lo = right.fields.get(&rk.lower).unwrap_or(&Value::Null);
    let lower_ok = match lo {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(val, lo)?) {
            (
                RangeBounds::HalfOpen | RangeBounds::Inclusive,
                Some(std::cmp::Ordering::Equal | std::cmp::Ordering::Greater),
            ) => true,
            (
                RangeBounds::UpperInclusive | RangeBounds::Exclusive,
                Some(std::cmp::Ordering::Greater),
            ) => true,
            _ => false,
        },
    };
    if !lower_ok {
        return Ok(false);
    }
    let hi = right.fields.get(&rk.upper).unwrap_or(&Value::Null);
    let upper_ok = match hi {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(val, hi)?) {
            (
                RangeBounds::Inclusive | RangeBounds::UpperInclusive,
                Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal),
            ) => true,
            (RangeBounds::HalfOpen | RangeBounds::Exclusive, Some(std::cmp::Ordering::Less)) => {
                true
            }
            _ => false,
        },
    };
    Ok(upper_ok)
}

fn date_key<'a>(row: &'a Row, name: &str) -> Result<&'a str> {
    match row.fields.get(name) {
        Some(Value::Date { value }) => Ok(value),
        _ => Err(Error::new(
            "INVALID_DATE",
            "data",
            format!("required date {name}"),
        )),
    }
}

fn qualified(rel: &Relationship, left: &Row, right: &Row) -> Result<bool> {
    if let Some(v) = &rel.validity {
        let d = date_key(left, &v.date)?;
        let start = date_key(right, &v.valid_from)?;
        let end = match right.fields.get(&v.valid_to) {
            Some(Value::Null) => None,
            _ => Some(date_key(right, &v.valid_to)?),
        };
        if end.is_some_and(|e| e <= start) {
            return Err(Error::new(
                "INVALID_INTERVAL",
                "data",
                "rate interval must have start < end",
            ));
        }
        if !(d >= start && end.is_none_or(|e| d < e)) {
            return Ok(false);
        }
    }
    ranges_qualified(rel, left, right)
}

fn ranges_qualified(rel: &Relationship, left: &Row, right: &Row) -> Result<bool> {
    for rk in &rel.range_keys {
        if !range_matches(rk, left, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}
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
struct Progress {
    checks: Vec<(String, String)>,
    reads: BTreeMap<String, crate::adapters::SourceRead>,
    nodes: Vec<String>,
    timings: BTreeMap<&'static str, u128>,
    /// Workload phases in microseconds: static and data validation, source access,
    /// parsing, Arrow conversion, planning, execution and evidence.
    phases: BTreeMap<&'static str, u64>,
}
impl Progress {
    /// Add the time since `started` to `phase`.
    fn time(&mut self, phase: &'static str, started: Instant) {
        *self.phases.entry(phase).or_default() += crate::adapters::micros(started);
    }
    fn pass(&mut self, id: &str, coverage: impl Into<String>) {
        self.checks.push((id.into(), coverage.into()));
    }
    fn results(&self, failure: Option<&Error>) -> Vec<serde_json::Value> {
        let failed = failure.map(|e| {
            e.check
                .clone()
                .unwrap_or_else(|| default_check(&e.code, &e.phase))
        });
        let mut results: Vec<_> = RUN_CHECKS
            .iter()
            .map(|id| match self.checks.iter().find(|(c, _)| c == id) {
                Some((_, coverage)) => {
                    serde_json::json!({"id":id,"status":"passed","coverage":coverage})
                }
                None if failed.as_deref() == Some(*id) => serde_json::json!({"id":id,"status":"failed","coverage":"incomplete; the run stopped at this check"}),
                None => serde_json::json!({"id":id,"status":"not-run","coverage":"incomplete; the run stopped before this check"}),
            })
            .collect();
        // Checks only some recipes need (populations, allocations), in run order.
        for (id, coverage) in self
            .checks
            .iter()
            .filter(|(c, _)| !RUN_CHECKS.contains(&c.as_str()))
        {
            results.push(serde_json::json!({"id":id,"status":"passed","coverage":coverage}));
        }
        if let Some(id) = failed.filter(|id| !RUN_CHECKS.contains(&id.as_str())) {
            results.push(serde_json::json!({"id":id,"status":"failed","coverage":"incomplete; the run stopped at this check"}));
        }
        results
    }
}

/// Status of one anchor's to-one lookup, decided after counting every qualified
/// candidate. Only `matched` selects a value.
#[derive(Clone, Debug)]
struct Outcome {
    status: &'static str,
    reason: Option<String>,
    /// Unresolved because a key component comes from an unresolved earlier lookup.
    inherited: bool,
    /// Matched through more than one qualified candidate that agreed on every
    /// field the recipe reads from the relationship.
    agreed_duplicates: bool,
}
impl Outcome {
    fn new(rel: &Relationship, status: &'static str, detail: Option<String>) -> Self {
        Self {
            status,
            reason: detail.map(|d| format!("{} {status}: {d}", rel.id)),
            inherited: false,
            agreed_duplicates: false,
        }
    }
}
type Outcomes = BTreeMap<String, Vec<Outcome>>;

/// Direct fields of `rel.from` that `rel` reads to compute its keys, range
/// values, validity date, and period key (following any dotted bridge key to
/// its starting hop on `rel.from`).
fn rel_direct_inputs(
    recipe: &Recipe,
    rel_id: &str,
    visited: &mut std::collections::BTreeSet<String>,
    out: &mut std::collections::BTreeSet<String>,
) {
    let Some(rel) = recipe.relationships.iter().find(|r| r.id == rel_id) else {
        return;
    };
    for key_name in rel
        .from_keys
        .iter()
        .chain(rel.range_keys.iter().map(|rk| &rk.value))
    {
        let (path, field) = crate::validation::key_path(recipe, &rel.from, key_name);
        if path.is_empty() {
            out.insert(field.to_owned());
        } else if visited.insert(path[0].to_owned()) {
            rel_direct_inputs(recipe, path[0], visited, out);
        }
    }
    if let Some(v) = &rel.validity {
        out.insert(v.date.clone());
    }
    if let Some(pm) = &rel.period {
        out.insert(pm.key.clone());
    }
}

fn record_path_reads(
    recipe: &Recipe,
    path: &[&str],
    field: &str,
    read_fields: &mut BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    let Some(&last_id) = path.last() else {
        return;
    };
    let last_fields = read_fields.entry(last_id.to_owned()).or_default();
    last_fields.insert(field.to_owned());
    for pair in path.windows(2) {
        let mut visited = std::collections::BTreeSet::new();
        rel_direct_inputs(
            recipe,
            pair[1],
            &mut visited,
            read_fields.entry(pair[0].to_owned()).or_default(),
        );
    }
}

fn collect_expr_reads(
    expr: &Expr,
    recipe: &Recipe,
    seen_features: &mut std::collections::BTreeSet<String>,
    read_fields: &mut BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    match expr {
        Expr::Field { field, path, .. } if !path.is_empty() => {
            let hops: Vec<&str> = path.iter().map(String::as_str).collect();
            record_path_reads(recipe, &hops, field, read_fields);
        }
        Expr::Feature { id } => {
            if seen_features.insert(id.clone()) {
                if let Some(f) = recipe.features.iter().find(|f| f.id == *id) {
                    collect_expr_reads(&f.expr, recipe, seen_features, read_fields);
                }
            }
        }
        _ => {
            for child in crate::validation::children(expr) {
                collect_expr_reads(child, recipe, seen_features, read_fields);
            }
        }
    }
}

/// For each relationship, the set of target fields the recipe reads through it:
/// fields referenced by expressions, fields read by downstream hops in
/// multi-hop paths or dotted keys, and allocation quantity/partition fields.
fn read_fields_by_relationship(
    recipe: &Recipe,
) -> BTreeMap<String, std::collections::BTreeSet<String>> {
    let mut read_fields: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    let mut seen_features = std::collections::BTreeSet::new();
    for output in &recipe.outputs {
        if let Some(e) = &output.eligibility {
            collect_expr_reads(e, recipe, &mut seen_features, &mut read_fields);
        }
        for column in &output.columns {
            collect_expr_reads(&column.expr, recipe, &mut seen_features, &mut read_fields);
        }
        if let Some(e) = &output.filter {
            collect_expr_reads(e, recipe, &mut seen_features, &mut read_fields);
        }
        for agg in &output.aggregates {
            collect_expr_reads(&agg.expr, recipe, &mut seen_features, &mut read_fields);
            if let Some(f) = &agg.filter {
                collect_expr_reads(f, recipe, &mut seen_features, &mut read_fields);
            }
        }
        for a in &output.allocations {
            collect_expr_reads(&a.weight, recipe, &mut seen_features, &mut read_fields);
            if let Some(f) = &a.recipient_filter {
                collect_expr_reads(f, recipe, &mut seen_features, &mut read_fields);
            }
            let via_fields = read_fields.entry(a.via.clone()).or_default();
            via_fields.insert(a.quantity.field.clone());
            via_fields.extend(a.partition.iter().cloned());
        }
    }
    for rel in &recipe.relationships {
        for key_name in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            let (path, field) = crate::validation::key_path(recipe, &rel.from, key_name);
            if !path.is_empty() {
                record_path_reads(recipe, &path, field, &mut read_fields);
            }
        }
    }
    read_fields
}

fn values_agree(a: &Value, b: &Value) -> Result<bool> {
    match (a, b) {
        (Value::Null, Value::Null) => Ok(true),
        (Value::Null, _) | (_, Value::Null) => Ok(false),
        _ => Ok(crate::eval::compare(a, b)? == Some(std::cmp::Ordering::Equal)),
    }
}

fn rows_agree_on_fields(
    rows: &[&Row],
    fields: &std::collections::BTreeSet<String>,
) -> Result<bool> {
    let Some((first, rest)) = rows.split_first() else {
        return Ok(true);
    };
    for field in fields {
        let expected = first.fields.get(field).unwrap_or(&Value::Null);
        for other in rest {
            let actual = other.fields.get(field).unwrap_or(&Value::Null);
            if !values_agree(expected, actual)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// For each anchor line `l`, whether `rel` has more than one non-shared
/// candidate and every candidate agrees on all fields the recipe reads from
/// `rel`. Fetches only the duplicate candidates when `rel.to` (or its
/// population recipient source) was spilled.
#[allow(clippy::too_many_arguments)]
fn candidates_agree_for_rel(
    rel: &Relationship,
    found: &[Candidates],
    shared: &[bool],
    read_fields: &std::collections::BTreeSet<String>,
    sources: &BTreeMap<String, Vec<Row>>,
    right: &[Row],
    streams: &crate::adapters::Streams,
    populations: &Populations,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<bool>> {
    let mut agreed = vec![false; found.len()];
    if rel.cardinality == Cardinality::OneToMany {
        return Ok(agreed);
    }
    let multi: Vec<usize> = (0..found.len())
        .filter(|&l| !shared[l] && found[l].len() > 1)
        .collect();
    if multi.is_empty() {
        return Ok(agreed);
    }
    if read_fields.is_empty() {
        for l in multi {
            agreed[l] = true;
        }
        return Ok(agreed);
    }
    let pop = populations.get(&rel.to);
    let spilled_target = match pop {
        Some(members) => streams.spilled(&members.recipients),
        None => streams.spilled(&rel.to),
    };
    if !spilled_target {
        for l in multi {
            let candidates: Vec<&Row> = found[l].iter().map(|&c| &right[c]).collect();
            agreed[l] = rows_agree_on_fields(&candidates, read_fields)?;
        }
        return Ok(agreed);
    }
    let source = pop.map_or(rel.to.as_str(), |members| members.recipients.as_str());
    let projection = streams.spill_projection(source, |field| read_fields.contains(field));
    let batch_size = policy.limits.batch_rows.max(1);
    for chunk in multi.chunks(batch_size) {
        check(cancel)?;
        match pop {
            None => {
                let positions: Vec<usize> = chunk
                    .iter()
                    .flat_map(|&l| found[l].iter().copied())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let fetched_rows = streams
                    .fetch(
                        &rel.to,
                        &sources[&rel.to],
                        &positions,
                        projection.as_ref(),
                        cancel,
                    )
                    .map_err(|e| {
                        if e.code == "CANCELLED" {
                            Error::new("CANCELLED", "execution", "run cancelled")
                        } else {
                            e
                        }
                    })?;
                let by_pos: BTreeMap<usize, Row> =
                    positions.into_iter().zip(fetched_rows).collect();
                for &l in chunk {
                    let candidates: Vec<&Row> = found[l].iter().map(|c| &by_pos[c]).collect();
                    agreed[l] = rows_agree_on_fields(&candidates, read_fields)?;
                }
            }
            Some(members) => {
                let recipient_positions: Vec<usize> = chunk
                    .iter()
                    .flat_map(|&l| found[l].iter().map(|&c| members.recipient(c)))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let fetched_rows = streams
                    .fetch(
                        &members.recipients,
                        &sources[&members.recipients],
                        &recipient_positions,
                        projection.as_ref(),
                        cancel,
                    )
                    .map_err(|e| {
                        if e.code == "CANCELLED" {
                            Error::new("CANCELLED", "execution", "run cancelled")
                        } else {
                            e
                        }
                    })?;
                let recipients_by_pos: BTreeMap<usize, Row> =
                    recipient_positions.into_iter().zip(fetched_rows).collect();
                for &l in chunk {
                    let built: Vec<Row> = found[l]
                        .iter()
                        .map(|&c| members.key(c, &recipients_by_pos[&members.recipient(c)]))
                        .collect();
                    let refs: Vec<&Row> = built.iter().collect();
                    agreed[l] = rows_agree_on_fields(&refs, read_fields)?;
                }
            }
        }
    }
    Ok(agreed)
}

struct Execution {
    /// Records per evidence table, in [`Record`] order.
    records: [usize; 4],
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
    Error::new("RESOURCE_LIMIT", "evidence", message)
        .with_check("budget.evidence")
        .with_remediation(
            "Raise limits.candidate_pairs or limits.output_bytes explicitly, or narrow the selected population; evidence is never truncated.",
        )
}

/// Key components of a lookup as plain JSON, for opted-in diagnostic values.
fn key_values(row: &Row, keys: &[String]) -> serde_json::Value {
    serde_json::Value::Object(
        keys.iter()
            .map(|k| {
                (
                    k.clone(),
                    crate::adapters::plain_value(row.fields.get(k).unwrap_or(&Value::Null)),
                )
            })
            .collect(),
    )
}

/// Every validity interval and range interval of a lookup target must be
/// non-empty and non-inverted (or have a null open bound), whether or not any
/// line selects it.
fn check_intervals(rel: &Relationship, rows: &[Row], policy: &Policy) -> Result<()> {
    if let Some(v) = &rel.validity {
        let bad: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| match row.fields.get(&v.valid_from) {
                Some(Value::Date { value: start }) => !matches!(
                    row.fields.get(&v.valid_to),
                    Some(Value::Null) | None
                ) && !matches!(row.fields.get(&v.valid_to), Some(Value::Date { value: end }) if end > start),
                _ => true,
            })
            .map(|(i, _)| i)
            .collect();
        if !bad.is_empty() {
            let values = bad
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| key_values(&rows[i], &[v.valid_from.clone(), v.valid_to.clone()]))
                .collect();
            return Err(Error::new(
                "INVALID_INTERVAL",
                "data",
                format!(
                    "{} {} records have an empty or inverted validity interval; valid_from must be before valid_to, or valid_to null for an open upper bound",
                    bad.len(),
                    rel.to
                ),
            )
            .with_subject(format!("source:{}", rel.to))
            .with_check("data.rate_validity")
            .with_affected(bad.len(), bad.iter().map(|&i| &rows[i].reference))
            .with_values(policy.diagnostic_values, values));
        }
    }
    for rk in &rel.range_keys {
        let mut bad = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if !range_interval_valid(rk, row)? {
                bad.push(i);
            }
        }
        if !bad.is_empty() {
            let values = bad
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| key_values(&rows[i], &[rk.lower.clone(), rk.upper.clone()]))
                .collect();
            let rule = match rk.bounds {
                RangeBounds::Inclusive => format!("{} <= {}", rk.lower, rk.upper),
                RangeBounds::HalfOpen | RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
                    format!("{} < {}", rk.lower, rk.upper)
                }
            };
            return Err(Error::new(
                "INVALID_INTERVAL",
                "data",
                format!(
                    "{} {} records have an empty or inverted range interval; {rule}, or null for an open bound",
                    bad.len(),
                    rel.to
                ),
            )
            .with_subject(format!("source:{}", rel.to))
            .with_check("data.rate_validity")
            .with_affected(bad.len(), bad.iter().map(|&i| &rows[i].reference))
            .with_values(policy.diagnostic_values, values));
        }
    }
    Ok(())
}

/// Parent lines of each detail record: every one-to-many relationship into the
/// detail source that matched it.
fn detail_parents<'a>(
    recipe: &'a Recipe,
    sources: &BTreeMap<String, Vec<Row>>,
    matches: &Matches,
    detail: &str,
) -> Vec<Vec<(&'a Relationship, usize)>> {
    let mut parents = vec![vec![]; sources[detail].len()];
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| r.to == detail && r.cardinality == Cardinality::OneToMany)
    {
        for (parent, found) in matches.candidates[&rel.id].iter().enumerate() {
            for &child in found {
                parents[child].push((rel, parent));
            }
        }
    }
    parents
}

/// One clashing uniqueness check that a source record participates in.
#[derive(Clone)]
struct DuplicateClash {
    check_id: String,
    keys: Vec<String>,
    /// All record positions in the clashing group, in source read order (`len >= 2`).
    group: Arc<Vec<usize>>,
}
type Uniqueness = BTreeMap<String, Vec<Vec<DuplicateClash>>>;

/// Check every declared business-key uniqueness rule on every source. Records
/// sharing a non-null key tuple are collected into clashing groups and reported
/// as warnings without failing the run; records with any null key component do
/// not clash.
fn check_uniqueness(
    declared: &Recipe,
    sources: &BTreeMap<String, Vec<Row>>,
    policy: &Policy,
    cancel: &AtomicBool,
    progress: &mut Progress,
    diagnostics: &mut Vec<Error>,
) -> Result<Uniqueness> {
    let mut uniqueness = Uniqueness::new();
    let mut total_checks = 0usize;
    let mut checked_rows = 0usize;
    let mut clashing_records = 0usize;
    for source in declared.sources.iter().filter(|s| !s.unique.is_empty()) {
        let rows = &sources[&source.id];
        checked_rows += rows.len();
        let mut per_row: Vec<Vec<DuplicateClash>> = vec![vec![]; rows.len()];
        let mut source_clashed = vec![false; rows.len()];
        for u in &source.unique {
            total_checks += 1;
            let mut groups: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                if i % 1024 == 0 {
                    check(cancel)?;
                }
                if let Some(k) = key(row, &u.keys)? {
                    groups.entry(k).or_default().push(i);
                }
            }
            let mut affected_flags = vec![false; rows.len()];
            for indices in groups.into_values() {
                if indices.len() <= 1 {
                    continue;
                }
                let group = Arc::new(indices);
                for &idx in group.iter() {
                    affected_flags[idx] = true;
                    source_clashed[idx] = true;
                    per_row[idx].push(DuplicateClash {
                        check_id: u.id.clone(),
                        keys: u.keys.clone(),
                        group: group.clone(),
                    });
                }
            }
            let affected: Vec<usize> = affected_flags
                .iter()
                .enumerate()
                .filter_map(|(i, &hit)| hit.then_some(i))
                .collect();
            if !affected.is_empty() {
                let sample_values: Vec<serde_json::Value> = affected
                    .iter()
                    .take(Error::SAMPLE_CAP)
                    .map(|&i| key_values(&rows[i], &u.keys))
                    .collect();
                diagnostics.push(
                    Error::new(
                        "DUPLICATE_BUSINESS_KEY",
                        "source",
                        format!(
                            "{} {} records share duplicate values for declared unique key {} ({}); each affected anchor line is marked duplicate",
                            affected.len(),
                            source.id,
                            u.id,
                            u.keys.join(", ")
                        ),
                    )
                    .warning()
                    .with_subject(format!("source:{}/unique:{}", source.id, u.id))
                    .with_check("source.uniqueness")
                    .with_affected(affected.len(), affected.iter().map(|&i| &rows[i].reference))
                    .with_values(policy.diagnostic_values, sample_values),
                );
            }
        }
        clashing_records += source_clashed.into_iter().filter(|&b| b).count();
        uniqueness.insert(source.id.clone(), per_row);
    }
    if total_checks > 0 {
        progress.pass(
            "source.uniqueness",
            format!(
                "full: {total_checks} declared uniqueness checks across {checked_rows} source records; {clashing_records} records in clashing groups"
            ),
        );
    }
    Ok(uniqueness)
}

/// Anchor lines, or allocation members, one worker takes at a time: a part of
/// one batch of `limits.batch_rows`.
pub(crate) const LINE_CHUNK: usize = 512;

/// One chunk of an anchor's lines for a worker.
struct LineJob {
    /// A streamed anchor's current batch: the position of its first record and
    /// its records.
    batch: Option<(usize, Arc<Vec<Row>>)>,
    lines: std::ops::Range<usize>,
    /// Every line of the batch this chunk is part of.
    whole: std::ops::Range<usize>,
}

/// A thread decoding one streamed anchor's records into batches, at most
/// [`QUEUED_BATCHES`] ahead of the lines.
struct Decoder<'scope> {
    batches: mpsc::Receiver<(usize, Vec<Row>)>,
    thread: std::thread::ScopedJoinHandle<'scope, Result<()>>,
}
impl<'scope> Decoder<'scope> {
    /// `None` when the system refuses a thread; the caller then decodes.
    fn start<'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        streams: &'env crate::adapters::Streams,
        anchor: &'env str,
        batch_rows: usize,
        cancel: &'env AtomicBool,
    ) -> Option<Self> {
        let (send, batches) = mpsc::sync_channel(QUEUED_BATCHES);
        let thread = parallel::spawn(scope, move || {
            streams.read(anchor, batch_rows, cancel, &mut |first, rows| {
                // Nobody receives once the run has failed.
                send.send((first, rows))
                    .map_err(|_| Error::new("CANCELLED", "execution", "run cancelled"))
            })
        })?;
        Some(Self { batches, thread })
    }
    /// Give each batch to `each`, then the decoding's own result.
    fn drain(self, mut each: impl FnMut(usize, Vec<Row>) -> Result<()>) -> Result<()> {
        let taken = self
            .batches
            .iter()
            .try_for_each(|(first, rows)| each(first, rows));
        // Closing the channel stops a decoder whose batches are not wanted.
        drop(self.batches);
        let decoded = match self.thread.join() {
            Ok(decoded) => decoded,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        taken.and(decoded)
    }
}

/// What a chunk of anchor lines produced, applied to the run in line order.
struct Lines {
    /// Rows and evidence records in the order the lines made them.
    items: Vec<Encoded>,
    encoder: Encoder,
    /// The error that ended the chunk, after everything in `items`.
    failure: Option<Error>,
    /// Whether `failure` came from reading the chunk's spilled records.
    fetch_failed: bool,
    /// Every line of the chunk's batch, and whether this is its last chunk.
    whole: std::ops::Range<usize>,
    last: bool,
    eligible: usize,
    selected: usize,
    /// Selected lines whose evidence the policy does not ask for.
    unrecorded: usize,
    agreed_duplicate_recorded: usize,
    statuses: BTreeMap<&'static str, usize>,
    /// Each selected line of a primary output, and whether it resolved.
    resolved: Vec<(usize, bool)>,
    /// The source location of each selected line.
    locations: Vec<String>,
    members: Vec<Member>,
    totals: ScopeTotals,
    /// Rows that a later output reads.
    finished: Vec<FinishedRow>,
    /// Lines the final filter left out that did not resolve, and the evidence
    /// records of every line it left out.
    excluded_unresolved: usize,
    excluded_recorded: usize,
    recording: std::time::Duration,
}
impl Lines {
    fn new(columns: Option<Arc<[String]>>, job: &LineJob) -> Self {
        Self {
            items: Vec::new(),
            encoder: Encoder::new(columns),
            failure: None,
            fetch_failed: false,
            whole: job.whole.clone(),
            last: job.lines.end == job.whole.end,
            eligible: 0,
            selected: 0,
            unrecorded: 0,
            agreed_duplicate_recorded: 0,
            statuses: BTreeMap::new(),
            resolved: Vec::new(),
            locations: Vec::new(),
            members: Vec::new(),
            totals: ScopeTotals::default(),
            finished: Vec::new(),
            excluded_unresolved: 0,
            excluded_recorded: 0,
            recording: std::time::Duration::ZERO,
        }
    }
    fn row(&mut self, row: BTreeMap<String, Value>) -> Result<()> {
        let item = self.encoder.row(row)?;
        self.items.push(item);
        Ok(())
    }
    fn record(&mut self, kind: Record, record: impl Serialize) -> Result<()> {
        let item = self.encoder.record(kind, &record)?;
        self.items.push(item);
        Ok(())
    }
}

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
    let phase = Instant::now();
    // Workers see the run's cancellation flag; phases stay on this thread.
    let flag: &AtomicBool = cancel;
    // Anchors read only as anchors are streamed: `sources` holds their key
    // records, and `streams` reads their records again for each output.
    // Relationship targets over limits.target_bytes, lookup targets and
    // details alike, hold their key records, and each batch of anchor lines
    // reads the records it needs (phases 4 and 5).
    let spillable: std::collections::BTreeSet<String> = spillable_targets(declared)
        .intersection(&spillable_targets(recipe))
        .cloned()
        .collect();
    let (sources, reads, streams) = crate::adapters::read_for_run(
        declared,
        bindings,
        policy,
        cancel,
        &streamed_anchors(declared),
        &spillable,
        &period_sources(declared),
    )?;
    for read in reads.values() {
        for (phase, us) in [
            ("source_access", read.access_us),
            ("parse", read.parse_us),
            ("conversion", read.conversion_us),
        ] {
            *progress.phases.entry(phase).or_default() += us;
        }
    }
    progress.reads = reads;
    // Sources read at the same time each time their own read, so together they
    // can exceed the wall time of reading them; the phases share that time.
    let read_wall = crate::adapters::micros(phase);
    let read_phases = ["source_access", "parse", "conversion"];
    let summed: u64 = read_phases
        .iter()
        .filter_map(|name| progress.phases.get(name))
        .sum();
    if summed > read_wall {
        for name in read_phases {
            if let Some(us) = progress.phases.get_mut(name) {
                *us = (u128::from(*us) * u128::from(read_wall) / u128::from(summed)) as u64;
            }
        }
    }
    let validating = Instant::now();
    let rows_read: usize = sources.values().map(Vec::len).sum::<usize>() + streams.period_records();
    // Checks over anchor records cover what was scanned; say so when a source
    // evaluated an eligibility predicate and kept the other records.
    let pushed_sources = progress
        .reads
        .values()
        .filter(|read| {
            read.scanned_rows.is_some()
                && read
                    .placement
                    .as_ref()
                    .is_some_and(|p| p["scan"] == "source")
        })
        .count();
    let text_note = if pushed_sources == 0 {
        String::new()
    } else {
        format!(
            "; {pushed_sources} sources evaluated an eligibility predicate or relationship target reduction, so text checks (date text, decimal text, and valid UTF-8) cover their scanned records only"
        )
    };
    let anchor_filters = progress
        .reads
        .values()
        .filter(|read| {
            read.placement.as_ref().is_some_and(|p| {
                p["scan"] == "source"
                    && p["operation"]
                        .as_str()
                        .is_some_and(|stage| stage.starts_with("output:"))
            })
        })
        .count();
    let lookup_note = if anchor_filters == 0 {
        String::new()
    } else {
        format!(
            "; {anchor_filters} sources evaluated an eligibility predicate, so lookups cover their scanned records only"
        )
    };
    progress.pass(
        "access",
        format!(
            "{} bound sources opened under the read policy",
            sources.len()
        ),
    );
    progress.pass(
        "data.types",
        format!("full: every projected field of every record read; {rows_read} source records{text_note}"),
    );
    // The source loader has already checked every identity in recipe order.
    progress.nodes.extend(
        declared
            .sources
            .iter()
            .map(|source| format!("source:{}", source.id)),
    );
    check_partitions(recipe, &sources)?;
    progress.pass(
        "data.identity",
        format!("full: declared identity of every record; {rows_read} source records"),
    );
    let mut diagnostics = vec![];
    let uniqueness = check_uniqueness(
        declared,
        &sources,
        policy,
        cancel,
        progress,
        &mut diagnostics,
    )?;
    progress.time("data_validation", validating);
    progress.timings.insert("read", phase.elapsed().as_millis());
    // Source bytes retained so far; allocation entries count on top. Members
    // are derived, not stored (phase 7).
    let (population_info, population_retained, populations) =
        materialize_populations(recipe, &sources, &streams, policy, cancel, progress)?;
    let phase = Instant::now();
    let validating = Instant::now();
    let mut validated = 0;
    let has_range_keys = recipe
        .relationships
        .iter()
        .any(|r| !r.range_keys.is_empty());
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| r.validity.is_some() || !r.range_keys.is_empty())
    {
        let targets = populations.every(&sources, &rel.to);
        check_intervals(rel, &targets, policy)?;
        validated += targets.len();
    }
    progress.pass(
        "data.rate_validity",
        if has_range_keys {
            format!("full: every validity and range interval of every qualified lookup target; {validated} interval records")
        } else {
            format!("full: every validity interval of every date-qualified lookup target; {validated} interval records")
        },
    );
    progress.time("data_validation", validating);
    let planning = Instant::now();
    let runtime = RuntimeEnvBuilder::new()
        .with_memory_pool(cancel.memory_pool())
        .with_disk_manager_builder(
            DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled),
        )
        .build_arc()
        .map_err(engine_error)?;
    let ctx = SessionContext::new_with_config_rt(
        SessionConfig::new()
            .with_target_partitions(PARTITIONS)
            .with_batch_size(engine_batch_rows(policy))
            .with_repartition_joins(false)
            .with_round_robin_repartition(false),
        runtime,
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(PARTITIONS)
        .thread_name(WORKER_THREAD)
        .enable_all()
        .build()
        .map_err(engine_error)?;
    let mut matches = Matches::default();
    let mut outcomes = Outcomes::new();
    let mut total = 0;
    let mut quarantined = 0;
    let mut agreed_duplicate_anchors = 0;
    let mut unmatched_anchors = 0;
    let read_fields_map = read_fields_by_relationship(recipe);
    let empty_fields = std::collections::BTreeSet::new();
    let mut ordered = vec![];
    let mut pending: Vec<_> = recipe.relationships.iter().collect();
    pending.sort_by_key(|r| &r.id);
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|rel| {
            let ready = rel
                .from_keys
                .iter()
                .chain(rel.range_keys.iter().map(|rk| &rk.value))
                .flat_map(|k| crate::validation::key_path(recipe, &rel.from, k).0)
                .all(|id| ordered.iter().any(|r: &&Relationship| r.id == id));
            if ready {
                ordered.push(*rel);
                false
            } else {
                true
            }
        });
        if pending.len() == before {
            return Err(Error::new(
                "DEPENDENCY_CYCLE",
                "validation",
                "relationship key dependencies",
            ));
        }
    }
    progress.time("planning", planning);
    let executing = Instant::now();
    for rel in ordered {
        check(cancel)?;
        progress.nodes.push(format!("relationship:{}", rel.id));
        let subject = format!("relationship:{}", rel.id);
        // A period-derived key joins on one more component: the member's period
        // against the calendar period of the target's date.
        let extended;
        let period_rows;
        // Members on either side are built for this join only (phase 7).
        let targets = populations.every(&sources, &rel.to);
        let (rel, right): (&Relationship, &[Row]) = match &rel.period {
            Some(pm) => {
                extended = Relationship {
                    from_keys: [rel.from_keys.clone(), vec![pm.key.clone()]].concat(),
                    to_keys: [rel.to_keys.clone(), vec![DERIVED_PERIOD.into()]].concat(),
                    ..rel.clone()
                };
                period_rows = with_periods(&targets, &pm.date);
                (&extended, &period_rows[..])
            }
            None => (rel, &targets[..]),
        };
        let mut effective_left = populations.every(&sources, &rel.from);
        let mut bridges = BTreeMap::new();
        let mut blocked: Vec<Option<Outcome>> = Vec::new();
        let mut resolved_bridge_keys = std::collections::BTreeSet::new();
        for key_name in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            if !resolved_bridge_keys.insert(key_name.as_str()) {
                continue;
            }
            let (path, field) = crate::validation::key_path(recipe, &rel.from, key_name);
            if !path.is_empty() {
                let hops: Vec<_> = path
                    .iter()
                    .map(|id| {
                        recipe
                            .relationships
                            .iter()
                            .find(|r| r.id == *id)
                            .expect("validated key path")
                    })
                    .collect();
                let last_targets =
                    populations.every(&sources, &hops.last().expect("non-empty path").to);
                let mut positions = Vec::with_capacity(effective_left.len());
                let lookups: Vec<_> = hops
                    .iter()
                    .map(|r| (&outcomes[&r.id], &matches.candidates[&r.id], &r.id))
                    .collect();
                for i in 0..effective_left.len() {
                    if i % LINE_CHUNK == 0 {
                        check(cancel)?;
                    }
                    let mut position = i;
                    for &(prior, candidates, dependency) in &lookups {
                        let outcome = &prior[position];
                        if outcome.status != "matched" {
                            if blocked.is_empty() {
                                blocked.resize(effective_left.len(), None);
                            }
                            blocked[i].get_or_insert_with(|| Outcome {
                                status: outcome.status,
                                reason: Some(format!(
                                    "{} {}: requires {dependency} ({})",
                                    rel.id,
                                    outcome.status,
                                    outcome.reason.as_deref().unwrap_or(outcome.status)
                                )),
                                inherited: true,
                                agreed_duplicates: false,
                            });
                            position = usize::MAX;
                            break;
                        }
                        position = candidates[position][0];
                    }
                    positions.push(position);
                }
                bridges.insert(
                    key_name.as_str(),
                    Bridge {
                        targets: last_targets,
                        field,
                        positions,
                    },
                );
            }
        }
        // Range evaluation also needs dotted fields in the row itself.
        if !bridges.is_empty() && !rel.range_keys.is_empty() {
            let mut fields = BTreeSet::new();
            fields.extend(rel.from_keys.iter().cloned());
            fields.extend(rel.range_keys.iter().map(|rk| rk.value.clone()));
            fields.extend(rel.validity.as_ref().map(|v| v.date.clone()));
            let fields: crate::record::FieldNames = Arc::new(fields.into_iter().collect());
            effective_left = Cow::Owned(
                effective_left
                    .iter()
                    .enumerate()
                    .map(|(i, row)| Row {
                        fields: crate::record::FieldMap::from_values(
                            fields.clone(),
                            fields
                                .iter()
                                .map(|name| {
                                    bridges
                                        .get(name.as_str())
                                        .map(|b| b.value(i))
                                        .or_else(|| row.fields.get(name))
                                        .cloned()
                                        .unwrap_or(Value::Null)
                                })
                                .collect(),
                        ),
                        raw: crate::record::FieldMap::new(),
                        reference: row.reference.clone(),
                    })
                    .collect(),
            );
            bridges.clear();
        }
        let left = &effective_left;
        cancel.entered(RunPhase::Join);
        check(cancel)?;
        let mut index_by_key =
            std::collections::HashMap::<_, Candidates, _>::with_hasher(ahash::RandomState::new());
        for (i, row) in right.iter().enumerate() {
            if i % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            if let Some(k) = crate::scalar::match_key(row, &rel.to_keys)? {
                index_by_key.entry(k).or_default().push(i);
            }
        }
        let reservation =
            datafusion::execution::memory_pool::MemoryConsumer::new("local relationship index")
                .register(&cancel.memory_pool());
        let largest_bucket = index_by_key
            .values()
            .map(|rows| rows.len())
            .max()
            .unwrap_or(0);
        let pair_bound = left.len().saturating_mul(largest_bucket);
        let pair_limit = policy.limits.candidate_pairs.saturating_sub(total);
        let pair_limit_error = || {
            evidence_budget(format!(
                "qualified lookup candidates exceed limits.candidate_pairs ({}); candidate evidence would be incomplete",
                policy.limits.candidate_pairs
            ))
            .with_subject(subject.clone())
        };
        let index_bytes = || {
            index_by_key
                .capacity()
                .saturating_mul(
                    std::mem::size_of::<(crate::scalar::MatchKey<'_>, Candidates)>() + 2,
                )
                .saturating_add(
                    index_by_key
                        .iter()
                        .map(|(k, v)| {
                            k.allocated_bytes().saturating_add(if v.spilled() {
                                v.capacity().saturating_mul(std::mem::size_of::<usize>())
                            } else {
                                0
                            })
                        })
                        .sum::<usize>(),
                )
        };
        let key_value = |i: usize, name: &str| {
            bridges
                .get(name)
                .map(|b| b.value(i))
                .or_else(|| left[i].fields.get(name))
                .unwrap_or(&Value::Null)
        };
        let candidates_for = |i: usize| {
            let key = if bridges.is_empty() {
                crate::scalar::match_key(&left[i], &rel.from_keys)?
            } else {
                crate::scalar::match_values(rel.from_keys.iter().map(|name| key_value(i, name)))?
            };
            Ok::<_, Error>(key.and_then(|key| index_by_key.get(&key)))
        };
        let swept = match &rel.validity {
            Some(validity)
                if largest_bucket >= temporal::MIN_HISTORY
                    && left.len() >= temporal::MIN_HISTORY
                    && (rel.range_keys.is_empty() || populations.get(&rel.to).is_none())
                    && temporal::reaches_long_history(
                        left.len(),
                        |i| candidates_for(i).map(|bucket| bucket.map(|rows| rows.len())),
                        cancel,
                    )?
                    && reservation.try_grow(index_bytes()).is_ok() =>
            {
                let result = temporal::sweep(
                    (rel, validity),
                    (left, right),
                    |i| candidates_for(i),
                    temporal::Budget {
                        remaining: pair_limit,
                        reservation: &reservation,
                        pair_limit_error: &pair_limit_error,
                    },
                    cancel,
                )?;
                if result.is_none() {
                    reservation.free();
                }
                result
            }
            _ => None,
        };
        // Reuse pairs from the ordered scan for large joins without range keys
        // when the upper bound fits the pool. The engine join can make smaller
        // reservations when it does not fit.
        let local = swept.is_none()
            && rel.range_keys.is_empty()
            && left.len().max(right.len()) >= LINE_CHUNK
            && {
                let max_pairs = pair_limit.min(pair_bound);
                let result_bytes = left
                    .len()
                    .saturating_mul(std::mem::size_of::<Candidates>())
                    .saturating_add(max_pairs.saturating_mul(4 * std::mem::size_of::<usize>()));
                reservation
                    .try_grow(index_bytes().saturating_add(result_bytes).max(1))
                    .is_ok()
            };
        let (local_pairs, key_candidates) = if let Some(swept) = swept {
            total += swept.count;
            (Some(swept.pairs), swept.key_counts)
        } else if local && pair_bound <= pair_limit && left.len() > 8192 {
            // The upper bound fits the reservation and remaining pair budget.
            let mut pairs = Vec::with_capacity(left.len());
            let mut key_candidates = Vec::with_capacity(left.len());
            parallel::ordered(
                parallel::workers(),
                |chunk: std::ops::Range<usize>| {
                    check(flag)?;
                    chunk
                        .map(|i| {
                            let row = &left[i];
                            let mut pairs = Candidates::new();
                            let candidates = candidates_for(i)?;
                            if let Some(candidates) = candidates {
                                for &candidate in candidates {
                                    if qualified(rel, row, &right[candidate])? {
                                        pairs.push(candidate);
                                    }
                                }
                            }
                            Ok((pairs, candidates.map_or(0, |rows| rows.len())))
                        })
                        .collect::<Result<Vec<_>>>()
                },
                |submit| {
                    (0..left.len())
                        .step_by(LINE_CHUNK)
                        .try_for_each(|i| submit(i..(i + LINE_CHUNK).min(left.len())))
                },
                |chunk| {
                    for (row, count) in chunk? {
                        total += row.len();
                        pairs.push(row);
                        key_candidates.push(count);
                    }
                    Ok(())
                },
            )?;
            (Some(pairs), key_candidates)
        } else {
            let mut local_pairs = local.then(|| vec![Candidates::new(); left.len()]);
            let mut key_candidates = vec![0usize; left.len()];
            for (l, row) in left.iter().enumerate() {
                if l % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                if let Some(candidates) = candidates_for(l)? {
                    key_candidates[l] = candidates.len();
                    for candidate in candidates {
                        if qualified(rel, row, &right[*candidate])? {
                            total += 1;
                            if total > policy.limits.candidate_pairs {
                                return Err(pair_limit_error());
                            }
                            if let Some(pairs) = &mut local_pairs {
                                pairs[l].push(*candidate);
                            }
                        }
                    }
                }
            }
            (local_pairs, key_candidates)
        };
        drop(index_by_key);
        let found = if let Some(pairs) = local_pairs {
            check(cancel)?;
            pairs
        } else {
            // Candidate pairs come from an engine equi-join; ISO dates compare correctly as text,
            // and numeric range keys compare as Arrow Int64 or rescaled Decimal128.
            let range_specs = range_arrow_specs(recipe, rel, left, right)?;
            let range_cols: Vec<(usize, &RangeKey, RangeArrowSpec)> = rel
                .range_keys
                .iter()
                .zip(range_specs.iter().copied())
                .enumerate()
                .map(|(i, (rk, spec))| (i, rk, spec))
                .collect();
            let needs_bigint_fallback = range_specs
                .iter()
                .any(|s| *s == RangeArrowSpec::ExactBigInt);
            let left_frame = ctx
                .read_batch(batch(
                    "l_",
                    left,
                    |i, _| {
                        crate::scalar::canonical_key(
                            rel.from_keys.iter().map(|name| key_value(i, name)),
                        )
                    },
                    [rel.validity.as_ref().map(|v| v.date.as_str()), None, None],
                    &range_cols,
                    true,
                )?)
                .map_err(engine_error)?;
            let right_frame = ctx
                .read_batch(batch(
                    "r_",
                    right,
                    |_, row| key(row, &rel.to_keys),
                    [
                        None,
                        rel.validity.as_ref().map(|v| v.valid_from.as_str()),
                        rel.validity.as_ref().map(|v| v.valid_to.as_str()),
                    ],
                    &range_cols,
                    false,
                )?)
                .map_err(engine_error)?;
            let mut join_filter = rel.validity.as_ref().map(|_| {
                col("l_date")
                    .gt_eq(col("r_start"))
                    .and(col("r_end").is_null().or(col("l_date").lt(col("r_end"))))
            });
            for &(i, rk, spec) in &range_cols {
                if spec == RangeArrowSpec::ExactBigInt {
                    continue;
                }
                let l_col = format!("l_rk_{i}");
                let lo_col = format!("r_rk_{i}_lo");
                let hi_col = format!("r_rk_{i}_hi");
                let lo_cmp = match rk.bounds {
                    RangeBounds::HalfOpen | RangeBounds::Inclusive => {
                        col(&l_col).gt_eq(col(&lo_col))
                    }
                    RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
                        col(&l_col).gt(col(&lo_col))
                    }
                };
                let hi_cmp = match rk.bounds {
                    RangeBounds::Inclusive | RangeBounds::UpperInclusive => {
                        col(&l_col).lt_eq(col(&hi_col))
                    }
                    RangeBounds::HalfOpen | RangeBounds::Exclusive => col(&l_col).lt(col(&hi_col)),
                };
                let pred = col(&l_col)
                    .is_not_null()
                    .and(col(&lo_col).is_null().or(lo_cmp))
                    .and(col(&hi_col).is_null().or(hi_cmp));
                join_filter = Some(match join_filter {
                    Some(prev) => prev.and(pred),
                    None => pred,
                });
            }
            check(cancel)?;
            let mut found = vec![Candidates::new(); left.len()];
            rt.block_on(async {
            let work = async {
                let frame = left_frame.join(right_frame, JoinType::Inner,
                    &["l_key"], &["r_key"], join_filter)?.select_columns(&["l_idx", "r_idx"])?;
                let mut stream = frame.execute_stream().await?;
                while let Some(batch) = stream.next().await {
                    let batch = batch?;
                    if cancel.load(Ordering::Acquire) {
                        return Err(datafusion::error::DataFusionError::Execution("run cancelled".into()));
                    }
                    let li = batch.column(0).as_any().downcast_ref::<UInt64Array>().unwrap();
                    let ri = batch.column(1).as_any().downcast_ref::<UInt64Array>().unwrap();
                    for n in 0..batch.num_rows() {
                        let l_idx = li.value(n) as usize;
                        let r_idx = ri.value(n) as usize;
                        if needs_bigint_fallback {
                            match qualified(rel, &left[l_idx], &right[r_idx]) {
                                Ok(true) => found[l_idx].push(r_idx),
                                Ok(false) => {}
                                Err(e) => {
                                    return Err(datafusion::error::DataFusionError::Execution(
                                        e.message,
                                    ));
                                }
                            }
                        } else {
                            found[l_idx].push(r_idx);
                        }
                    }
                    // Drop this batch before pulling the next. The engine
                    // join already applies key, temporal and range qualification.
                }
                Ok::<_, datafusion::error::DataFusionError>(())
            };
            tokio::pin!(work);
            loop {
                tokio::select! {
                    result = &mut work => break result,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {
                        if cancel.load(Ordering::Acquire) {
                            break Err(datafusion::error::DataFusionError::Execution("run cancelled".into()));
                        }
                    }
                }
            }
        }).map_err(|e| if cancel.load(Ordering::Acquire) {
            Error::new("CANCELLED", "execution", "run cancelled")
        } else { engine_error(e) })?;
            for candidates in &mut found {
                candidates.sort_unstable();
            }
            found
        };
        drop(reservation);
        // One-to-one and one-to-many targets belong to at most one anchor.
        let mut uses = Vec::new();
        if rel.cardinality != Cardinality::ManyToOne {
            uses.resize(right.len(), 0usize);
            for &r in found.iter().flatten() {
                uses[r] += 1;
            }
        }
        let shared: Vec<bool> = found
            .iter()
            .map(|f| rel.cardinality != Cardinality::ManyToOne && f.iter().any(|&r| uses[r] > 1))
            .collect();
        let to_one = rel.cardinality != Cardinality::OneToMany;
        let violating: Vec<usize> = (0..left.len())
            .filter(|&l| shared[l] || (to_one && found[l].len() > 1))
            .collect();
        let sample_values = |rows: &[usize]| -> Vec<serde_json::Value> {
            let mut keys = rel.from_keys.clone();
            keys.extend(rel.range_keys.iter().map(|rk| rk.value.clone()));
            rows.iter()
                .take(Error::SAMPLE_CAP)
                .map(|&l| {
                    serde_json::Value::Object(
                        keys.iter()
                            .map(|name| {
                                (
                                    name.clone(),
                                    crate::adapters::plain_value(key_value(l, name)),
                                )
                            })
                            .collect(),
                    )
                })
                .collect()
        };
        if rel.strict && !violating.is_empty() {
            return Err(Error::new(
                "CARDINALITY_VIOLATION",
                "lookup",
                format!(
                    "{} {} records violate the declared {:?} cardinality of strict lookup {}",
                    violating.len(),
                    rel.from,
                    rel.cardinality,
                    rel.id
                ),
            )
            .with_subject(subject.clone())
            .with_check("data.relationships")
            .with_affected(
                violating.len(),
                violating.iter().map(|&l| &left[l].reference),
            )
            .with_values(policy.diagnostic_values, sample_values(&violating)));
        }
        let agreed = candidates_agree_for_rel(
            rel,
            &found,
            &shared,
            read_fields_map.get(&rel.id).unwrap_or(&empty_fields),
            &sources,
            right,
            &streams,
            &populations,
            policy,
            cancel,
        )?;
        let mut results = Vec::with_capacity(left.len());
        for l in 0..left.len() {
            let n = found[l].len();
            let outcome = if !to_one {
                Outcome::new(rel, if n > 0 { "matched" } else { "unmatched" }, None)
            } else if shared[l] {
                Outcome::new(
                    rel,
                    "ambiguous",
                    Some("one_to_one target record is also matched by another anchor".into()),
                )
            } else if n == 1 {
                Outcome::new(rel, "matched", None)
            } else if n > 1 && agreed[l] {
                Outcome {
                    status: "matched",
                    reason: Some(format!("{} matched: {n} agreeing candidates", rel.id)),
                    inherited: false,
                    agreed_duplicates: true,
                }
            } else if n > 1 {
                Outcome::new(rel, "ambiguous", Some(format!("{n} qualified candidates")))
            } else if let Some(inherited) = blocked.get_mut(l).and_then(Option::take) {
                inherited
            } else if let Some(k) = rel
                .from_keys
                .iter()
                .find(|k| matches!(key_value(l, k), Value::Null))
            {
                Outcome::new(rel, "unmatched", Some(format!("null key component {k}")))
            } else if let Some(rk) = rel
                .range_keys
                .iter()
                .find(|rk| matches!(left[l].fields.get(&rk.value), None | Some(Value::Null)))
            {
                Outcome::new(
                    rel,
                    "unmatched",
                    Some(format!("null range key {}", rk.value)),
                )
            } else if key_candidates[l] > 0
                && (rel.validity.is_some() || !rel.range_keys.is_empty())
            {
                let range_names = rel
                    .range_keys
                    .iter()
                    .map(|rk| rk.value.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let detail = match (
                    &rel.validity,
                    rel.range_keys.is_empty(),
                    rel.from_keys.is_empty(),
                ) {
                    (Some(v), true, _) => format!(
                        "{} key candidates, none valid on {}",
                        key_candidates[l], v.date
                    ),
                    (None, false, true) => format!("no candidate matched range {range_names}"),
                    (None, false, false) => format!(
                        "{} key candidates, none matched range {range_names}",
                        key_candidates[l]
                    ),
                    (Some(v), false, true) => format!(
                        "no candidate matched range {range_names} and valid on {}",
                        v.date
                    ),
                    (Some(v), false, false) => format!(
                        "{} key candidates, none matched range {range_names} and valid on {}",
                        key_candidates[l], v.date
                    ),
                    (None, true, _) => "no candidate with an equal key".into(),
                };
                Outcome::new(rel, "unmatched", Some(detail))
            } else if rel.from_keys.is_empty() && !rel.range_keys.is_empty() {
                let range_names = rel
                    .range_keys
                    .iter()
                    .map(|rk| rk.value.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Outcome::new(
                    rel,
                    "unmatched",
                    Some(format!("no candidate matched range {range_names}")),
                )
            } else {
                Outcome::new(
                    rel,
                    "unmatched",
                    Some("no candidate with an equal key".into()),
                )
            };
            results.push(outcome);
        }
        if to_one {
            for (code, status, check_id, what) in [
                (
                    "LOOKUP_AMBIGUOUS",
                    "ambiguous",
                    "lookup.cardinality",
                    "more than one qualified candidate",
                ),
                (
                    "LOOKUP_UNMATCHED",
                    "unmatched",
                    "lookup.coverage",
                    "no qualified candidate",
                ),
            ] {
                let affected: Vec<usize> = (0..left.len())
                    .filter(|&l| !results[l].inherited && results[l].status == status)
                    .collect();
                if affected.is_empty() {
                    continue;
                }
                if status == "ambiguous" {
                    quarantined += affected.len();
                } else {
                    unmatched_anchors += affected.len();
                }
                diagnostics.push(
                    Error::new(
                        code,
                        "lookup",
                        format!(
                            "{} {} records have {what} in {}; each is kept with null dependent values and status {status}",
                            affected.len(),
                            rel.from,
                            rel.id
                        ),
                    )
                    .warning()
                    .with_subject(subject.clone())
                    .with_check(check_id)
                    .with_affected(affected.len(), affected.iter().map(|&l| &left[l].reference))
                    .with_values(policy.diagnostic_values, sample_values(&affected)),
                );
            }
            let duplicate_matched: Vec<usize> = (0..left.len())
                .filter(|&l| !results[l].inherited && results[l].agreed_duplicates)
                .collect();
            if !duplicate_matched.is_empty() {
                matches.has_agreements = true;
                agreed_duplicate_anchors += duplicate_matched.len();
                diagnostics.push(
                    Error::new(
                        "LOOKUP_DUPLICATE_CANDIDATES",
                        "lookup",
                        format!(
                            "{} {} records have multiple qualified candidates in {} that agree on all read fields; each resolved with status matched",
                            duplicate_matched.len(),
                            rel.from,
                            rel.id
                        ),
                    )
                    .warning()
                    .with_subject(subject.clone())
                    .with_check("lookup.cardinality")
                    .with_affected(
                        duplicate_matched.len(),
                        duplicate_matched.iter().map(|&l| &left[l].reference),
                    )
                    .with_values(policy.diagnostic_values, sample_values(&duplicate_matched)),
                );
            }
        } else if !violating.is_empty() {
            diagnostics.push(
                Error::new(
                    "DETAIL_MULTIPLE_PARENTS",
                    "lookup",
                    format!(
                        "{} {} records share detail records through {}; shared detail has no single parent",
                        violating.len(),
                        rel.from,
                        rel.id
                    ),
                )
                .warning()
                .with_subject(subject.clone())
                .with_check("detail.parent")
                .with_affected(violating.len(), violating.iter().map(|&l| &left[l].reference))
                .with_values(policy.diagnostic_values, sample_values(&violating)),
            );
        }
        if !to_one && !violating.is_empty() {
            let shared_children = uses
                .iter()
                .enumerate()
                .filter_map(|(child, &count)| (count > 1).then_some(child))
                .collect();
            matches
                .shared_detail
                .insert(rel.id.clone(), shared_children);
        }
        matches.candidates.insert(rel.id.clone(), found);
        outcomes.insert(rel.id.clone(), results);
    }
    progress.pass(
        "data.relationships",
        format!("full: declared cardinality of every lookup over every anchor record; no strict lookup was violated{lookup_note}"),
    );
    progress.pass(
        "lookup.cardinality",
        if agreed_duplicate_anchors == 0 {
            format!("full: qualified candidates counted before selection for every anchor record; {quarantined} anchor records quarantined as ambiguous")
        } else {
            format!("full: qualified candidates counted before selection for every anchor record; {quarantined} anchor records quarantined as ambiguous; {agreed_duplicate_anchors} resolved through agreeing duplicate candidates")
        },
    );
    progress.pass(
        "lookup.coverage",
        format!("full: every anchor record of every lookup; {unmatched_anchors} anchor records unmatched{lookup_note}"),
    );
    diagnostics.extend(orphan_details(recipe, &sources, &populations, &matches));
    progress.pass(
        "detail.parent",
        "full: every detail record checked for a parent line",
    );
    if !recipe.populations.is_empty() {
        progress.pass(
            "population.coverage",
            "full: every finer record of every population activity joined one member or was counted as unmatched; unmatched records never widen a population",
        );
    }
    progress
        .timings
        .insert("lookups", phase.elapsed().as_millis());
    let phase = Instant::now();
    // Rows and evidence go to their destination as they are produced; only
    // counts, sizes and totals stay here.
    let mut results = Results::new(rows, policy);
    results.start()?;
    let mut totals = ReviewTotals::new(recipe);
    let mut counts = serde_json::Map::new();
    let mut allocation_summaries: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut population_reports: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    // Distinct anchor lines of primary outputs, resolved only if resolved in every
    // output that selects them; a line read by several outputs is counted once.
    let mut lines: BTreeMap<&str, Vec<Option<bool>>> = BTreeMap::new();
    let mut evidence_time = std::time::Duration::ZERO;
    let mut asserted_lines = 0usize;
    let mut agreed_duplicate_recorded = 0usize;
    let mut finished = Finished::new(recipe, population_retained, policy);
    // Outputs of another output's rows, and the evidence records that are not of
    // a line its output selected.
    let mut summaries = 0usize;
    let mut other_evidence = 0usize;
    let full_evidence = policy.evidence == crate::model::Evidence::Full;
    let evidence_paths: BTreeMap<&str, Vec<Vec<&Relationship>>> = recipe
        .relationships
        .iter()
        .map(|rel| {
            let paths = rel
                .from_keys
                .iter()
                .chain(rel.range_keys.iter().map(|key| &key.value))
                .filter_map(|key| {
                    let (path, _) = crate::validation::key_path(recipe, &rel.from, key);
                    (!path.is_empty()).then(|| {
                        path.into_iter()
                            .map(|id| {
                                recipe
                                    .relationships
                                    .iter()
                                    .find(|hop| hop.id == id)
                                    .expect("validated key path")
                            })
                            .collect()
                    })
                })
                .collect();
            (rel.id.as_str(), paths)
        })
        .collect();
    // A streamed anchor is decoded on a thread of its own, started while the
    // output before it still runs.
    std::thread::scope(|scope| -> Result<()> {
        let mut ahead: Option<(usize, Decoder<'_>)> = None;
        for (position, output) in recipe.outputs.iter().enumerate() {
            progress.nodes.push(format!("output:{}", output.id));
            if crate::validation::declared_output(recipe, &output.anchor).is_some() {
                results.begin(&output.id)?;
                let (count, recorded) =
                    stages::summarise(recipe, output, &mut finished, &mut results, policy, flag)?;
                counts.insert(output.id.clone(), count);
                other_evidence += recorded;
                summaries += 1;
                continue;
            }
            let anchor_relationships: Vec<_> = recipe
                .relationships
                .iter()
                .filter(|rel| rel.from == output.anchor)
                .collect();
            let parents = output
                .detail
                .then(|| detail_parents(recipe, &sources, &matches, &output.anchor));
            // A streamed anchor's key records stand one for one for its records,
            // and a population counts its members.
            let anchor_records = populations.count(&sources, &output.anchor);
            let mut resolved_lines = (!output.detail).then(|| {
                lines
                    .entry(output.anchor.as_str())
                    .or_insert_with(|| vec![None; anchor_records])
            });
            // Under a pushed eligibility the source holds more records than were scanned.
            let anchor_source_rows = progress
                .reads
                .get(&output.anchor)
                .map_or(anchor_records, |read| read.rows);
            let grouped = !output.aggregates.is_empty();
            results.begin(&output.id)?;
            let columns: Option<Arc<[String]>> = results.columns(&output.id).map(Arc::from);
            let kinds = totals.kinds(&output.id);
            // Ordinary bundle lines can go straight from the expression slots
            // to the encoder. Grouping, filters and allocations need named values.
            let kept_names = finished.names(&output.id);
            let kept_names = kept_names.as_ref();
            let ordered_columns = !grouped
                && kept_names.is_none()
                && !output.detail
                && output.filter.is_none()
                && output.allocations.is_empty()
                && columns.as_ref().is_some_and(|names| {
                    names.iter().map(String::as_str).eq(output
                        .columns
                        .iter()
                        .map(|c| c.name.as_str())
                        .chain(["_status", "_reason"]))
                });
            let numeric_slots: Vec<_> = kinds
                .iter()
                .flat_map(|k| k.keys())
                .filter_map(|name| output.columns.iter().position(|c| &c.name == name))
                .collect();
            let mut members: Vec<Member> = vec![];
            let mut eligible = 0usize;
            let mut statuses: BTreeMap<&'static str, usize> = BTreeMap::new();
            let evidence_before = results.count(Record::Primary);
            // Selected lines whose evidence the policy does not ask for.
            let mut unrecorded = 0usize;
            let mut selected = 0usize;
            let mut excluded_unresolved = 0usize;
            let mut excluded_recorded = 0usize;
            // Selected lines whose source location was already selected.
            let mut repeated = 0usize;
            // Every JSON array index is visited once and duplicate object keys
            // are rejected. The same pointer cannot occur at two positions.
            let unique_pointers = bindings
                .get(&output.anchor)
                .is_some_and(|b| b.adapter == "json")
                && populations.get(&output.anchor).is_none();
            let mut locations = std::collections::HashSet::new();
            // Allocation runs over every member before any row is selected, so the
            // output filter never changes a denominator.
            let mut allocations = vec![];
            // Every allocation of this output keeps its entries until its lines
            // are produced; they count toward limits.retained_bytes (phase 6).
            let before_entries = finished.retained;
            for a in &output.allocations {
                check(cancel)?;
                let (members, weight_reasons, entry_bytes) = allocation_members(
                    recipe,
                    (&sources, &streams, &populations),
                    &matches,
                    &outcomes,
                    (output, a),
                    policy,
                    &mut finished.retained,
                    cancel,
                )?;
                let mut outcome = crate::allocation::allocate(
                    output,
                    a,
                    &sources[&a.quantity.source],
                    &members,
                    policy,
                    cancel,
                )?;
                outcome.summary["entries"] = members.len().into();
                outcome.summary["entry_bytes"] = entry_bytes.into();
                diagnostics.append(&mut outcome.warnings);
                for partition in std::mem::take(&mut outcome.partitions) {
                    results.record(Record::Allocation, partition)?;
                }
                allocation_summaries
                    .entry(output.id.clone())
                    .or_insert_with(|| serde_json::json!({}))[a.name.as_str()] =
                    outcome.summary.clone();
                allocations.push((a, outcome, weight_reasons));
            }
            let entry_bytes = finished.retained - before_entries;
            let member_identity = crate::validation::population_output(recipe, output)
                .then(|| {
                    recipe
                        .sources
                        .iter()
                        .find(|s| s.id == output.anchor)
                        .map(|s| s.identity.clone())
                })
                .flatten();
            let features: BTreeMap<_, _> = recipe
                .features
                .iter()
                .map(|feature| (feature.id.as_str(), &feature.expr))
                .collect();
            let mut prepared_columns: Vec<_> = output
                .columns
                .iter()
                .map(|column| OutputExpression::new(&column.expr, recipe, output, &features))
                .collect();
            // The same reduction often supplies both a displayed sum and
            // its variance. Assign shared slots once, in evaluation order.
            let mut slots = BTreeMap::new();
            let mut next_slot = 0;
            for column in &mut prepared_columns {
                for (_, aggregate, slot) in &mut column.aggregates {
                    let key = (&aggregate.rel.id, aggregate.function, aggregate.field);
                    *slot = if aggregate.filter.is_none() && aggregate.calculation.is_none() {
                        *slots.entry(key).or_insert_with(|| {
                            next_slot += 1;
                            next_slot - 1
                        })
                    } else {
                        next_slot += 1;
                        next_slot - 1
                    };
                }
            }
            let projections = (!full_evidence && (streams.spills() || !populations.is_empty()))
                .then(|| {
                    let expressions = output
                        .columns
                        .iter()
                        .map(|column| &column.expr)
                        .chain(output.eligibility.iter())
                        .chain(output.filter.iter())
                        .chain(output.aggregates.iter().flat_map(|aggregate| {
                            std::iter::once(&aggregate.expr).chain(aggregate.filter.iter())
                        }));
                    spill_projections(recipe, &streams, expressions, (&output.anchor, &[]))
                })
                .filter(|reads| !reads.projections.is_empty() || !populations.is_empty());
            let projections = projections.as_ref();
            // One anchor line. A streamed anchor's line reads its record from the
            // current batch (docs/spec/slice-7.md, phase 3). Lines share nothing:
            // what one produces goes to its chunk, and chunks are applied in order.
            let line = |row_index: usize,
                        batch: Option<(usize, &[Row])>,
                        fetched: &Fetched,
                        (chunk, evidence_records): (
                &std::ops::Range<usize>,
                &mut Option<Fetched>,
            ),
                        out: &mut Lines|
             -> Result<()> {
                let view = View {
                    held: &sources,
                    batch: batch.map(|(first, rows)| (output.anchor.as_str(), first, rows)),
                    fetched,
                };
                check(flag)?;
                let mut reasons: Vec<Outcome> = vec![];
                let mut extra_hops: Vec<(String, usize)> = vec![];
                let mut resolve = |reasons: &mut Vec<Outcome>,
                                   source: &str,
                                   field: &str,
                                   path: &[String]|
                 -> Result<Value> {
                    resolve_path(
                        recipe,
                        &view,
                        &matches,
                        &outcomes,
                        (&output.anchor, row_index),
                        reasons,
                        &mut extra_hops,
                        (source, field, path),
                    )
                };
                // Selection predicates read lookups but do not redefine the line's status.
                let select = |predicate: &Expr, values: &BTreeMap<String, Value>| -> Result<bool> {
                    let bound = bind_line(
                        predicate, recipe, &view, &matches, output, row_index, values,
                    )?;
                    let mut ignored_hops = vec![];
                    Ok(matches!(
                        crate::eval::eval(
                            &bound,
                            recipe,
                            &mut |s: &str, f: &str, p: &[String]| {
                                resolve_path(
                                    recipe,
                                    &view,
                                    &matches,
                                    &outcomes,
                                    (&output.anchor, row_index),
                                    &mut vec![],
                                    &mut ignored_hops,
                                    (s, f, p),
                                )
                            }
                        )?,
                        Value::Boolean { value: true }
                    ))
                };
                if let Some(predicate) = &output.eligibility {
                    if !matches!(
                        crate::eval::eval_validated(
                            predicate,
                            recipe,
                            &mut |s: &str, f: &str, p: &[String]| {
                                resolve(&mut reasons, s, f, p)
                            }
                        )
                        .map_err(|e| {
                            tag_expr(
                                e,
                                format!("output:{}/eligibility", output.id),
                                "eligibility",
                            )
                        })?,
                        Value::Boolean { value: true }
                    ) {
                        return Ok(());
                    }
                }
                out.eligible += 1;
                let mut values = BTreeMap::new();
                let mut ordered = smallvec::SmallVec::<[Cow<'_, Value>; 16]>::new();
                let mut aggregate_values = Vec::new();
                for (column, prepared) in output.columns.iter().zip(&prepared_columns) {
                    if ordered_columns
                        && let Expr::Field {
                            source,
                            field,
                            path,
                        } = &column.expr
                        && path.is_empty()
                        && source == &output.anchor
                    {
                        ordered.push(Cow::Borrowed(
                            view.row(source, row_index)
                                .fields
                                .get(field)
                                .unwrap_or(&Value::Null),
                        ));
                        continue;
                    }
                    let value = prepared
                        .evaluate(
                            recipe,
                            &features,
                            (&view, &matches, row_index),
                            &mut aggregate_values,
                            &mut |s, f, p| resolve(&mut reasons, s, f, p),
                        )
                        .map_err(|e| {
                            tag_expr(
                                e,
                                format!("output:{}/column:{}", output.id, column.name),
                                &column.name,
                            )
                        })?;
                    if ordered_columns {
                        ordered.push(Cow::Owned(value));
                    } else {
                        values.insert(column.name.clone(), value);
                    }
                }
                // Measure inputs at line grain; the lookups they read are part of the
                // line's status.
                let mut inputs = Vec::with_capacity(output.aggregates.len());
                for aggregate in &output.aggregates {
                    let bound = bind_line(
                        &aggregate.expr,
                        recipe,
                        &view,
                        &matches,
                        output,
                        row_index,
                        &values,
                    )
                    .map_err(|e| {
                        tag_expr(
                            e,
                            format!("output:{}/aggregate:{}", output.id, aggregate.name),
                            &aggregate.name,
                        )
                    })?;
                    inputs.push(Some(
                        crate::eval::eval(&bound, recipe, &mut |s: &str, f: &str, p: &[String]| {
                            resolve(&mut reasons, s, f, p)
                        })
                        .map_err(|e| {
                            tag_expr(
                                e,
                                format!("output:{}/aggregate:{}", output.id, aggregate.name),
                                &aggregate.name,
                            )
                        })?,
                    ));
                }
                let mut parent_reference = None;
                if let Some(parents) = &parents {
                    let found = &parents[row_index];
                    let (status, detail) = match found.len() {
                        1 => ("matched", None),
                        0 => ("unmatched", Some("no parent line".to_string())),
                        n => ("ambiguous", Some(format!("{n} parent lines"))),
                    };
                    reasons.insert(
                        0,
                        Outcome {
                            status,
                            reason: detail.map(|d| format!("parent {status}: {d}")),
                            inherited: false,
                            agreed_duplicates: false,
                        },
                    );
                    let parent = match found.as_slice() {
                        [(rel, index)] => {
                            let parent_source = recipe.sources.iter().find(|s| s.id == rel.from);
                            let row = populations.record(&sources, &rel.from, *index);
                            parent_reference = Some(row.reference.clone());
                            let identity = parent_source
                                .map(|s| key_values(&row, &s.identity))
                                .unwrap_or_default();
                            Value::String {
                            value: serde_json::json!({"relationship":rel.id,"source":rel.from,"identity":identity}).to_string(),
                        }
                        }
                        _ => Value::Null,
                    };
                    values.insert("_parent".into(), parent);
                }
                for (a, outcome, weight_reasons) in &allocations {
                    let assignment = &outcome.members[row_index];
                    values.insert(a.name.clone(), assignment.value.clone());
                    reasons.extend(weight_reasons[row_index].iter().cloned());
                    if let Some(reason) = &assignment.unresolved {
                        reasons.push(Outcome {
                            status: "unmatched",
                            reason: Some(reason.clone()),
                            inherited: false,
                            agreed_duplicates: false,
                        });
                    }
                }
                let (dup_source_id, dup_row_index) = match populations.get(&output.anchor) {
                    Some(m) => (m.recipients.as_str(), m.recipient(row_index)),
                    None => (output.anchor.as_str(), row_index),
                };
                let clashes: &[DuplicateClash] = uniqueness
                    .get(dup_source_id)
                    .map(|rows| rows[dup_row_index].as_slice())
                    .unwrap_or(&[]);
                for clash in clashes {
                    let others = clash.group.len() - 1;
                    let word = if others == 1 { "record" } else { "records" };
                    reasons.push(Outcome {
                        status: "duplicate",
                        reason: Some(format!(
                            "{} duplicate: shares key with {others} other {word}",
                            clash.check_id
                        )),
                        inherited: false,
                        agreed_duplicates: false,
                    });
                }
                reasons.retain(|o| o.status != "matched" || o.agreed_duplicates);
                let has_agreed_duplicates = reasons.iter().any(|o| o.agreed_duplicates);
                let status = if reasons.iter().any(|o| o.status == "duplicate") {
                    "duplicate"
                } else if reasons.iter().any(|o| o.status == "ambiguous") {
                    "ambiguous"
                } else if reasons.iter().any(|o| o.status == "unmatched") {
                    "unmatched"
                } else {
                    "matched"
                };
                let mut texts: Vec<String> = vec![];
                for text in reasons.iter().filter_map(|o| o.reason.clone()) {
                    if !texts.contains(&text) {
                        texts.push(text);
                    }
                }
                let status_value = Value::String {
                    value: status.into(),
                };
                let reason_value = if texts.is_empty() {
                    Value::Null
                } else {
                    Value::String {
                        value: texts.join("; "),
                    }
                };
                if ordered_columns {
                    ordered.push(Cow::Owned(status_value));
                    ordered.push(Cow::Owned(reason_value.clone()));
                } else {
                    values.insert("_status".into(), status_value);
                    values.insert("_reason".into(), reason_value.clone());
                }
                if grouped {
                    // Aggregate input predicates apply before grouping, per measure.
                    for (input, aggregate) in inputs.iter_mut().zip(&output.aggregates) {
                        if let Some(predicate) = &aggregate.filter {
                            if !select(predicate, &values)? {
                                *input = None;
                            }
                        }
                    }
                }
                // Final selection of lines. A summary of the selected lines does not
                // show the others, so one that did not resolve is still counted and
                // recorded.
                let excluded = match &output.filter {
                    Some(predicate) if !grouped => !select(predicate, &values)?,
                    _ => false,
                };
                if excluded {
                    let unresolved = status != "matched";
                    if kept_names.is_none() || !(unresolved || full_evidence) {
                        return Ok(());
                    }
                    out.excluded_unresolved += usize::from(unresolved);
                    out.excluded_recorded += 1;
                } else {
                    *out.statuses.entry(status).or_default() += 1;
                }
                if !output.detail && !(excluded && status == "matched") {
                    out.resolved.push((row_index, status == "matched"));
                }
                let recording = Instant::now();
                // Resolved lines are counted, not recorded, unless the policy asks
                // for full evidence (docs/spec/slice-6.md) or the line resolved
                // through agreeing duplicate lookup candidates.
                let record_line = full_evidence || status != "matched" || has_agreed_duplicates;
                // Fetch complete rows once for a chunk that records evidence.
                // Its lines often share candidates, so keep the reads batched.
                if record_line && projections.is_some() && evidence_records.is_none() {
                    *evidence_records = Some(fetch_batch(
                        recipe,
                        &sources,
                        &matches,
                        &streams,
                        &populations,
                        (&output.anchor, None),
                        chunk.clone(),
                        flag,
                    )?);
                }
                let view = View {
                    fetched: evidence_records.as_ref().unwrap_or(fetched),
                    ..view
                };
                let row = view.row(&output.anchor, row_index);
                if !full_evidence && !excluded && status == "matched" && has_agreed_duplicates {
                    out.agreed_duplicate_recorded += 1;
                }
                let mut lookups = smallvec::SmallVec::new();
                let mut steps = smallvec::SmallVec::<[(&Relationship, usize); 8]>::new();
                if record_line {
                    steps.extend(anchor_relationships.iter().map(|&rel| (rel, row_index)));
                    for (hop_id, hop_pos) in &extra_hops {
                        if let Some(hop) = recipe.relationships.iter().find(|r| &r.id == hop_id) {
                            steps.push((hop, *hop_pos));
                        }
                    }
                }
                let mut recorded = BTreeSet::new();
                let mut step = 0;
                while step < steps.len() {
                    let (rel, position) = steps[step];
                    step += 1;
                    if !recorded.insert((rel.id.as_str(), position)) {
                        continue;
                    }
                    for path in &evidence_paths[rel.id.as_str()] {
                        let mut source_row = position;
                        for &hop in path {
                            steps.push((hop, source_row));
                            if outcomes[&hop.id][source_row].status != "matched" {
                                break;
                            }
                            source_row = matches.candidates[&hop.id][source_row][0];
                        }
                    }
                    let found = &matches.candidates[&rel.id][position];
                    let outcome = &outcomes[&rel.id][position];
                    let to_one = rel.cardinality != Cardinality::OneToMany;
                    let references = || {
                        found
                            .iter()
                            .map(|i| (&view.row(&rel.to, *i).reference).into())
                            .collect()
                    };
                    for &candidate in found {
                        let target = view.row(&rel.to, candidate);
                        if to_one {
                            out.record(
                                Record::Candidate,
                                evidence::Candidate {
                                    agreed: outcome.agreed_duplicates.then_some(true),
                                    anchor: (&row.reference).into(),
                                    candidate: (&target.reference).into(),
                                    candidate_count: found.len(),
                                    original: &target.raw,
                                    output: &output.id,
                                    relationship: &rel.id,
                                    selected: outcome.status == "matched",
                                    status: outcome.status,
                                },
                            )?;
                        } else {
                            out.record(
                                Record::Detail,
                                evidence::Detail {
                                    detail: (&target.reference).into(),
                                    original: &target.raw,
                                    output: &output.id,
                                    parent: (&row.reference).into(),
                                    relationship: &rel.id,
                                },
                            )?;
                        }
                    }
                    lookups.push(evidence::Lookup {
                        agreed_references: (to_one && outcome.agreed_duplicates).then(references),
                        ambiguous_references: if to_one && outcome.status == "ambiguous" {
                            references()
                        } else {
                            vec![]
                        },
                        candidate_count: found.len(),
                        candidates: found.iter().map(|i| view.row(&rel.to, *i).into()).collect(),
                        cardinality: &rel.cardinality,
                        reason: outcome.reason.as_deref(),
                        relationship: &rel.id,
                        selected: (to_one && outcome.status == "matched")
                            .then(|| (&view.row(&rel.to, found[0]).reference).into()),
                        status: outcome.status,
                    });
                }
                let duplicates = if record_line && !clashes.is_empty() {
                    let dup_source = declared.sources.iter().find(|s| s.id == dup_source_id);
                    let dup_rows = &sources[dup_source_id];
                    clashes
                        .iter()
                        .map(|clash| {
                            let others: Vec<serde_json::Value> = clash
                                .group
                                .iter()
                                .copied()
                                .filter(|&idx| idx != dup_row_index)
                                .map(|idx| {
                                    let sibling = &dup_rows[idx];
                                    let identity = dup_source
                                        .map(|s| key_values(sibling, &s.identity))
                                        .unwrap_or(serde_json::Value::Null);
                                    serde_json::json!({
                                        "reference": sibling.reference,
                                        "identity": identity,
                                    })
                                })
                                .collect();
                            serde_json::json!({
                                "check": clash.check_id,
                                "keys": clash.keys,
                                "group_size": clash.group.len(),
                                "other_records": others,
                            })
                        })
                        .collect()
                } else {
                    vec![]
                };
                let member = member_identity.as_ref().filter(|_| record_line);
                let member_values = member.map(|identity| key_values(row, identity));
                let allocation_values = (member.is_some() && !allocations.is_empty()).then(|| {
                    allocations
                        .iter()
                        .map(|(a, outcome, _)| {
                            (a.name.as_str(), &outcome.members[row_index].evidence)
                        })
                        .collect()
                });
                let reason = record_line.then(|| reason_value.clone());
                let mut group = None;
                let mut aggregate_inputs = None;
                if grouped {
                    let keys: BTreeMap<String, Value> = output
                        .group_by
                        .iter()
                        .map(|k| (k.clone(), values.get(k).cloned().unwrap_or(Value::Null)))
                        .collect();
                    if record_line {
                        group = Some(
                            keys.iter()
                                .map(|(k, v)| (k.clone(), crate::adapters::plain_value(v)))
                                .collect(),
                        );
                        aggregate_inputs = Some(
                            output
                                .aggregates
                                .iter()
                                .zip(&inputs)
                                .map(|(a, input)| (a.name.as_str(), input.is_some()))
                                .collect(),
                        );
                    }
                    out.members.push(Member {
                        key: group_key(keys.values())?,
                        keys,
                        standing: Standing::named(status),
                        inputs,
                        reference: row.reference.clone(),
                    });
                } else if !excluded {
                    if let Some(kinds) = &kinds {
                        out.totals.add(
                            kinds,
                            |i, name| {
                                if ordered_columns {
                                    ordered[numeric_slots[i]].as_ref()
                                } else {
                                    &values[name]
                                }
                            },
                            status == "matched",
                        )?;
                    }
                    if ordered_columns {
                        out.items.push(out.encoder.ordered_row(&ordered));
                    } else {
                        if let Some(names) = kept_names {
                            let reference = SourceReference {
                                source: output.id.as_str().into(),
                                ..row.reference.clone()
                            };
                            out.finished.push(FinishedRow::new(
                                names,
                                &values,
                                status,
                                reason_value.clone(),
                                reference,
                            )?);
                        }
                        out.row(values)?;
                    }
                }
                if let Some(reason) = reason {
                    out.record(
                        Record::Primary,
                        evidence::Primary {
                            aggregate_inputs,
                            allocations: allocation_values,
                            duplicates,
                            excluded: excluded.then_some(true),
                            group,
                            member: member_values,
                            original: &row.raw,
                            output: &output.id,
                            parent: output
                                .detail
                                .then(|| parent_reference.as_ref().map(Into::into)),
                            reason,
                            relationships: lookups,
                            source: (&row.reference).into(),
                            status,
                        },
                    )?;
                } else {
                    out.unrecorded += 1;
                }
                if !excluded {
                    out.selected += 1;
                    if !unique_pointers {
                        out.locations.push(row.reference.location.clone());
                    }
                }
                out.recording += recording.elapsed();
                Ok(())
            };
            // Lines run in batches of limits.batch_rows, each batch in chunks that
            // workers take. A chunk first fetches the spilled records and builds
            // the members its lines read (phases 4 to 7). This thread decodes a
            // streamed anchor and writes what the chunks made, in line order.
            let work = |job: LineJob| -> Lines {
                let mut out = Lines::new(columns.clone(), &job);
                let batch = job
                    .batch
                    .as_ref()
                    .map(|(first, rows)| (*first, rows.as_slice()));
                match fetch_batch(
                    recipe,
                    &sources,
                    &matches,
                    &streams,
                    &populations,
                    (&output.anchor, projections),
                    job.lines.clone(),
                    flag,
                ) {
                    Ok(fetched) => {
                        let mut evidence_records = None;
                        out.failure = job
                            .lines
                            .clone()
                            .try_for_each(|row_index| {
                                line(
                                    row_index,
                                    batch,
                                    &fetched,
                                    (&job.lines, &mut evidence_records),
                                    &mut out,
                                )
                                .map_err(|e| {
                                    let view = View {
                                        held: &sources,
                                        batch: batch.map(|(first, rows)| {
                                            (output.anchor.as_str(), first, rows)
                                        }),
                                        fetched: &fetched,
                                    };
                                    at_record(e, &view.row(&output.anchor, row_index).reference)
                                })
                            })
                            .err();
                    }
                    Err(error) => {
                        out.fetch_failed = true;
                        out.failure = Some(error);
                    }
                }
                out
            };
            let size = policy.limits.batch_rows.max(1);
            // Full evidence chunks produce more bytes per line than ordinary
            // output. Smaller jobs keep the queued buffers and the work at the
            // end of each batch smaller.
            let chunk = size.min(if full_evidence && columns.is_some() {
                LINE_CHUNK / 2
            } else {
                LINE_CHUNK
            });
            // A handful of parents can reach hundreds of thousands of details.
            // Bound the average detail work per job as well as the parent count.
            let chunk = anchor_relationships
                .iter()
                .filter(|r| r.cardinality == Cardinality::OneToMany)
                .fold(chunk, |limit, rel| {
                    let children: usize = matches.candidates[&rel.id]
                        .iter()
                        .map(|rows| rows.len())
                        .sum();
                    let per_parent = children.div_ceil(anchor_records.max(1)).max(1);
                    limit.min((8192 / per_parent).max(1))
                });
            let threads = if anchor_records > chunk {
                parallel::workers()
            } else {
                1
            };
            let mut recorded_by_workers = std::time::Duration::ZERO;
            let mut decoder = None;
            if threads > 1 {
                let start = |anchor| {
                    Decoder::start(scope, &streams, anchor, policy.limits.batch_rows, flag)
                };
                decoder = match ahead.take_if(|(at, _)| *at == position) {
                    Some((_, started)) => Some(started),
                    None if streams.contains(&output.anchor) => start(&output.anchor),
                    None => None,
                };
                if ahead.is_none() {
                    ahead = recipe
                        .outputs
                        .iter()
                        .enumerate()
                        .skip(position + 1)
                        .find(|(_, next)| {
                            streams.contains(&next.anchor) && sources[&next.anchor].len() > chunk
                        })
                        .and_then(|(at, next)| Some((at, start(&next.anchor)?)));
                }
            }
            parallel::ordered(
                threads,
                work,
                |submit| {
                    if streams.contains(&output.anchor) {
                        let mut each = |first: usize, rows: Vec<Row>| -> Result<()> {
                            let end = first + rows.len();
                            let rows = Arc::new(rows);
                            (first..end).step_by(chunk).try_for_each(|from| {
                                submit(LineJob {
                                    batch: Some((first, rows.clone())),
                                    lines: from..end.min(from + chunk),
                                    whole: first..end,
                                })
                            })
                        };
                        return match decoder {
                            Some(decoder) => decoder.drain(each),
                            None => streams.read(
                                &output.anchor,
                                policy.limits.batch_rows,
                                flag,
                                &mut each,
                            ),
                        };
                    }
                    let mut first = 0;
                    while first < anchor_records {
                        let end = anchor_records.min(first + size);
                        for from in (first..end).step_by(chunk) {
                            submit(LineJob {
                                batch: None,
                                lines: from..end.min(from + chunk),
                                whole: first..end,
                            })?;
                        }
                        first = end;
                    }
                    Ok(())
                },
                {
                    // The sequential run reads a whole batch's spilled records
                    // before its first line, so a failed read outranks every
                    // line error and budget of that batch. Chunks are applied
                    // as they come; an error is held until the batch's last
                    // chunk shows that none of its reads failed.
                    let (sources, matches, streams, populations) =
                        (&sources, &matches, &streams, &populations);
                    let mut held: Option<Error> = None;
                    let mut apply = |made: Lines| -> Result<()> {
                        check(flag)?;
                        let recording = Instant::now();
                        let items = made.items.into_iter().enumerate().map(|(n, item)| {
                            if n % LINE_CHUNK == LINE_CHUNK - 1 {
                                check(flag)?;
                            }
                            Ok(item)
                        });
                        results.encoded_chunk(&output.id, items, &made.encoder)?;
                        if let Some(error) = made.failure {
                            return Err(error);
                        }
                        eligible += made.eligible;
                        selected += made.selected;
                        unrecorded += made.unrecorded;
                        agreed_duplicate_recorded += made.agreed_duplicate_recorded;
                        for (status, count) in made.statuses {
                            *statuses.entry(status).or_default() += count;
                        }
                        if let Some(lines) = &mut resolved_lines {
                            for (row_index, matched) in made.resolved {
                                *lines[row_index].get_or_insert(true) &= matched;
                            }
                        }
                        for location in made.locations {
                            if !locations.insert(location) {
                                repeated += 1;
                            }
                        }
                        members.extend(made.members);
                        for row in made.finished {
                            finished.keep(&output.id, row)?;
                        }
                        excluded_unresolved += made.excluded_unresolved;
                        excluded_recorded += made.excluded_recorded;
                        totals.merge(&output.id, made.totals);
                        recorded_by_workers += made.recording;
                        evidence_time += recording.elapsed();
                        Ok(())
                    };
                    move |made: Lines| -> Result<()> {
                        check(flag)?;
                        if made.fetch_failed {
                            fetch_batch(
                                recipe,
                                sources,
                                matches,
                                streams,
                                populations,
                                (&output.anchor, projections),
                                made.whole.clone(),
                                flag,
                            )?;
                            // Only this chunk's own read failed; report it.
                            return Err(made.failure.expect("the read's error"));
                        }
                        let last = made.last;
                        if held.is_none() {
                            held = apply(made).err();
                        }
                        match held.take() {
                            Some(error) if last => Err(error),
                            error => {
                                held = error;
                                Ok(())
                            }
                        }
                    }
                },
            )?;
            // Workers record at the same time; their share of the wall time.
            evidence_time += recorded_by_workers / threads.max(1) as u32;
            check_population(
                output,
                anchor_records,
                selected,
                repeated,
                eligible,
                results.count(Record::Primary) - evidence_before - excluded_recorded + unrecorded,
                if grouped {
                    members.len()
                } else {
                    results.rows_in(&output.id)
                },
            )?;
            asserted_lines += selected;
            other_evidence += excluded_recorded;
            finished.retained -= entry_bytes;

            let tally = |s: &str| statuses.get(s).copied().unwrap_or(0);
            let anchor_dup_source = populations
                .get(&output.anchor)
                .map(|m| m.recipients.as_str())
                .unwrap_or(output.anchor.as_str());
            let has_unique = uniqueness.contains_key(anchor_dup_source);
            let mut count = if grouped {
                let grouping = group(recipe, output, &members, policy)?;
                let count = serde_json::json!({
                    "source_rows": anchor_source_rows,
                    "eligible_rows": eligible,
                    "output_rows": grouping.rows.len(),
                    "group_rows": grouping.groups,
                    "resolved_rows": tally("matched"),
                    "unresolved_rows": members.len() - tally("matched"),
                    "aggregate_null_inputs": &grouping.null_inputs,
                });
                stages::write_groups(output, grouping, &mut results, &mut finished)?;
                count
            } else {
                let output_rows = results.rows_in(&output.id);
                let mut count = serde_json::json!({"source_rows":anchor_source_rows,"eligible_rows":eligible,"output_rows":output_rows});
                if output.detail {
                    count["parented_rows"] = tally("matched").into();
                    count["orphan_rows"] = tally("unmatched").into();
                    count["ambiguous_parent_rows"] = tally("ambiguous").into();
                } else {
                    count["resolved_rows"] = tally("matched").into();
                    count["unresolved_rows"] = (output_rows - tally("matched")).into();
                }
                count
            };
            if kept_names.is_some() && !grouped && output.filter.is_some() {
                count["excluded_unresolved_rows"] = excluded_unresolved.into();
            }
            if has_unique {
                count["duplicate_rows"] = tally("duplicate").into();
            }
            counts.insert(output.id.clone(), count);
            if let Some(p) = crate::validation::population(recipe, &output.anchor) {
                let mut report = population_info[&p.id].clone();
                report["activity"] =
                    population_activity(recipe, output, &sources, &populations, &matches);
                population_reports.insert(output.id.clone(), report);
            }
        }
        Ok(())
    })?;
    progress.pass(
        "output.population",
        format!(
            "full: {asserted_lines} anchor lines across {} outputs each appear once in their output{}; no line was added, dropped or repeated by lookups or detail{}",
            recipe.outputs.len() - summaries,
            if full_evidence { " and evidence" } else { "" },
            if summaries == 0 {
                String::new()
            } else {
                format!("; {summaries} outputs each read every row of another output once")
            }
        ),
    );
    let (resolved, unresolved) =
        lines
            .values()
            .flatten()
            .flatten()
            .fold((0, 0), |(resolved, unresolved), &matched| {
                (
                    resolved + usize::from(matched),
                    unresolved + usize::from(!matched),
                )
            });
    if !allocation_summaries.is_empty() {
        let partitions = results.count(Record::Allocation);
        progress.pass(
            "allocation.conservation",
            format!("full: {partitions} allocation partitions; assigned sum plus residual equals the source quantity exactly in each"),
        );
    }
    let totals = totals.finish(recipe, &allocation_summaries)?;
    let budgeting = Instant::now();
    let result_bytes = results.finish()?;
    evidence_time += budgeting.elapsed();
    let evidence_us = u64::try_from(evidence_time.as_micros())
        .unwrap_or(u64::MAX)
        .min(crate::adapters::micros(executing));
    *progress.phases.entry("evidence").or_default() += evidence_us;
    *progress.phases.entry("execution").or_default() +=
        crate::adapters::micros(executing).saturating_sub(evidence_us);
    progress.pass(
        "evidence",
        format!(
            "{}: {} primary, {} candidate and {} detail evidence records within the declared bounds",
            if full_evidence {
                "complete".to_string()
            } else if agreed_duplicate_recorded == 0 {
                format!(
                    "problems only: {} of {asserted_lines} selected lines did not resolve and are recorded; resolved lines are counted, not recorded (policy evidence: problems)",
                    results.count(Record::Primary) - other_evidence
                )
            } else {
                format!(
                    "problems only: {} of {asserted_lines} selected lines did not resolve or resolved through agreeing duplicate candidates and are recorded; clean resolved lines are counted, not recorded (policy evidence: problems)",
                    results.count(Record::Primary) - other_evidence
                )
            },
            results.count(Record::Primary),
            results.count(Record::Candidate),
            results.count(Record::Detail)
        ),
    );
    progress
        .timings
        .insert("outputs", phase.elapsed().as_millis());
    Ok(Execution {
        records: Record::ALL.map(|kind| results.count(kind)),
        result_bytes,
        populations: population_reports,
        allocations: allocation_summaries,
        diagnostics,
        counts,
        totals,
        resolved,
        unresolved,
    })
}

/// Exact sum of one numeric column over a subset of lines. A subset containing a
/// null has no total: the total is reported as null with the null count beside it.
#[derive(Default, Clone)]
struct Sum {
    value: num_bigint::BigInt,
    scale: u8,
    nulls: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Numeric {
    Int,
    Decimal,
}
#[derive(Default, Clone)]
struct ColumnTotals {
    population: Sum,
    comparable: Sum,
    unresolved: Sum,
}
#[derive(Default, Clone)]
struct ScopeTotals {
    rows: [usize; 3],
    columns: BTreeMap<String, ColumnTotals>,
}
impl ScopeTotals {
    /// Add one output row; `matched` rows are comparable.
    fn add<'a>(
        &mut self,
        names: &BTreeMap<String, Numeric>,
        value: impl Fn(usize, &str) -> &'a Value,
        matched: bool,
    ) -> Result<()> {
        self.rows[0] += 1;
        self.rows[if matched { 1 } else { 2 }] += 1;
        for (i, (name, &kind)) in names.iter().enumerate() {
            if !self.columns.contains_key(name) {
                self.columns.insert(name.clone(), ColumnTotals::default());
            }
            let column = self.columns.get_mut(name).expect("just inserted");
            let subset = if matched {
                &mut column.comparable
            } else {
                &mut column.unresolved
            };
            match (value(i, name), kind) {
                (Value::Null, Numeric::Int) => {
                    add_int(&mut column.population, None);
                    add_int(subset, None);
                }
                (Value::Null, Numeric::Decimal) => {
                    add_decimal(&mut column.population, None);
                    add_decimal(subset, None);
                }
                (Value::Int64 { value }, Numeric::Int) => {
                    let v = value.parse::<i128>().map_err(engine_error)?;
                    add_int(&mut column.population, Some(v));
                    add_int(subset, Some(v));
                }
                (Value::Decimal { value }, Numeric::Decimal) => {
                    let d = crate::scalar::Decimal::parse(value).map_err(engine_error)?;
                    let v = (d.coefficient, d.scale);
                    add_decimal(&mut column.population, Some(v));
                    add_decimal(subset, Some(v));
                }
                _ => return Err(engine_error("numeric column holds a non-numeric value")),
            }
        }
        Ok(())
    }
    /// Add the totals of other rows of the same columns. Sums are exact, so
    /// the grouping of rows does not change them.
    fn merge(&mut self, other: &ScopeTotals) {
        for (total, rows) in self.rows.iter_mut().zip(other.rows) {
            *total += rows;
        }
        for (name, column) in &other.columns {
            let total = self.columns.entry(name.clone()).or_default();
            total.population.merge(&column.population);
            total.comparable.merge(&column.comparable);
            total.unresolved.merge(&column.unresolved);
        }
    }
}
impl Sum {
    fn merge(&mut self, other: &Sum) {
        let ten = |digits: u8| num_bigint::BigInt::from(10).pow(u32::from(digits));
        self.nulls += other.nulls;
        if other.scale > self.scale {
            self.value *= ten(other.scale - self.scale);
            self.scale = other.scale;
        }
        if other.scale == self.scale {
            self.value += &other.value;
        } else {
            self.value += &other.value * ten(self.scale - other.scale);
        }
    }
}
fn add_int(sum: &mut Sum, value: Option<i128>) {
    match value {
        None => sum.nulls += 1,
        Some(v) => sum.value += v,
    }
}
fn add_decimal(sum: &mut Sum, value: Option<(i128, u8)>) {
    match value {
        None => sum.nulls += 1,
        // The common case: the scale the sum already has.
        Some((coeff, scale)) if scale == sum.scale => sum.value += coeff,
        Some((coeff, scale)) => {
            if scale > sum.scale {
                let factor = num_bigint::BigInt::from(10).pow(u32::from(scale - sum.scale));
                sum.value *= factor;
                sum.scale = scale;
                sum.value += coeff;
            } else {
                let factor = num_bigint::BigInt::from(10).pow(u32::from(sum.scale - scale));
                sum.value += num_bigint::BigInt::from(coeff) * factor;
            }
        }
    }
}
fn render(
    sum: &Sum,
    kind: Numeric,
    subject: Option<String>,
    label: &str,
) -> Result<serde_json::Value> {
    if sum.nulls > 0 {
        return Ok(serde_json::Value::Null);
    }
    Ok(match kind {
        Numeric::Int => serde_json::json!(sum.value.to_string()),
        Numeric::Decimal => {
            let d =
                crate::scalar::Decimal::from_big(sum.value.clone(), sum.scale).map_err(|_| {
                    let mut err = Error::new(
                        "ARITHMETIC_OVERFLOW",
                        "report",
                        format!("review total for {label} exceeds decimal precision 38"),
                    );
                    if let Some(s) = subject {
                        err = err.with_subject(s);
                    }
                    err
                })?;
            serde_json::json!(d.to_string())
        }
    })
}
fn scope_totals_json(
    scope: Option<&str>,
    totals: &ScopeTotals,
    kinds: &BTreeMap<String, Numeric>,
) -> Result<serde_json::Value> {
    let mut columns = serde_json::Map::new();
    for (name, t) in &totals.columns {
        let kind = kinds[name];
        let subject = scope.map(|o| format!("output:{o}/column:{name}"));
        columns.insert(
            name.clone(),
            serde_json::json!({
                "population": render(&t.population, kind, subject.clone(), name)?,
                "comparable": render(&t.comparable, kind, subject.clone(), name)?,
                "unresolved": render(&t.unresolved, kind, subject, name)?,
                "null_rows": t.population.nulls,
            }),
        );
    }
    Ok(
        serde_json::json!({"rows":{"population":totals.rows[0],"resolved":totals.rows[1],"unresolved":totals.rows[2]},"columns":columns}),
    )
}
/// Totals of one line-grain primary output.
struct OutputTotals {
    /// A population output: totals only additive member-grain columns.
    members: bool,
    kinds: BTreeMap<String, Numeric>,
    excluded: serde_json::Map<String, serde_json::Value>,
    totals: ScopeTotals,
}

/// Full-population, comparable (resolved) and unresolved totals of numeric
/// columns. Rows are added as they are produced, so no output table is needed.
struct ReviewTotals {
    disjoint_anchors: bool,
    outputs: BTreeMap<String, OutputTotals>,
    combined: ScopeTotals,
    combined_kinds: BTreeMap<String, Option<Numeric>>,
}
impl ReviewTotals {
    /// Every line-grain output that is not a detail output is totalled.
    fn new(recipe: &Recipe) -> Self {
        let mut outputs = BTreeMap::new();
        let mut anchors = std::collections::BTreeSet::new();
        let mut disjoint_anchors = true;
        let mut combined_kinds: BTreeMap<String, Option<Numeric>> = BTreeMap::new();
        for output in recipe
            .outputs
            .iter()
            .filter(|o| o.aggregates.is_empty() && !o.detail)
        {
            // Population outputs total only what is additive at member grain: owned
            // measures and allocated columns. Broadcast context is excluded, and
            // population outputs stay out of the combined review totals.
            let members = crate::validation::population_output(recipe, output);
            if !members && !anchors.insert(&output.anchor) {
                disjoint_anchors = false;
            }
            let mut excluded = serde_json::Map::new();
            let mut kinds = BTreeMap::new();
            for column in &output.columns {
                let kind = match crate::validation::expression_type(&column.expr, recipe) {
                    Ok(Some(Type::Int64)) => Numeric::Int,
                    Ok(Some(Type::Decimal)) => Numeric::Decimal,
                    _ => continue,
                };
                if members && !crate::validation::additive(recipe, output, column) {
                    let broadcast =
                        matches!(&column.expr, Expr::Field { path, .. } if !path.is_empty());
                    excluded.insert(
                        column.name.clone(),
                        serde_json::json!({
                            "transition": if broadcast { "broadcast" } else { "not_owned" },
                            "reason": "context repeated on each member; summing it would count one coarse value once per member",
                        }),
                    );
                    continue;
                }
                kinds.insert(column.name.clone(), kind);
                if !members {
                    let entry = combined_kinds
                        .entry(column.name.clone())
                        .or_insert(Some(kind));
                    if *entry != Some(kind) {
                        *entry = None;
                    }
                }
            }
            if members {
                for a in &output.allocations {
                    kinds.insert(a.name.clone(), Numeric::Decimal);
                }
            }
            outputs.insert(
                output.id.clone(),
                OutputTotals {
                    members,
                    kinds,
                    excluded,
                    totals: ScopeTotals::default(),
                },
            );
        }
        Self {
            outputs,
            disjoint_anchors,
            combined: ScopeTotals::default(),
            combined_kinds,
        }
    }
    /// The columns totalled for `output`, if it is totalled.
    fn kinds(&self, output: &str) -> Option<BTreeMap<String, Numeric>> {
        self.outputs.get(output).map(|totals| totals.kinds.clone())
    }
    /// Add the totals of a chunk of `output`'s rows.
    fn merge(&mut self, output: &str, chunk: ScopeTotals) {
        let Some(totals) = self.outputs.get_mut(output) else {
            return;
        };
        totals.totals.merge(&chunk);
        if self.disjoint_anchors && !totals.members {
            self.combined.merge(&chunk);
        }
    }
    fn finish(
        self,
        recipe: &Recipe,
        allocations: &BTreeMap<String, serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let allocation_summary = |output: &Output, a: &Allocation| {
            let summary = &allocations[&output.id][a.name.as_str()];
            serde_json::json!({
                "source": summary["quantity"],
                "source_total": summary["source_total"],
                "assigned_total": summary["assigned_total"],
                "residual_total": summary["residual_total"],
                "conserved": summary["conserved"],
                "scope": "every partition of the quantity source, including members the output filter removed",
            })
        };
        let mut by_output = serde_json::Map::new();
        for (id, totals) in &self.outputs {
            let output = recipe
                .outputs
                .iter()
                .find(|o| &o.id == id)
                .expect("totalled output is declared");
            let entry = if totals.totals.rows[0] == 0 {
                serde_json::json!({})
            } else {
                let mut json = scope_totals_json(Some(id), &totals.totals, &totals.kinds)?;
                if totals.members || !totals.excluded.is_empty() {
                    json["excluded"] = totals.excluded.clone().into();
                }
                if totals.members {
                    for a in &output.allocations {
                        if totals.kinds.contains_key(&a.name) {
                            json["columns"][a.name.as_str()]["allocation"] =
                                allocation_summary(output, a);
                        }
                    }
                }
                json
            };
            by_output.insert(id.clone(), entry);
        }
        let kinds: BTreeMap<String, Numeric> = self
            .combined_kinds
            .into_iter()
            .filter_map(|(name, kind)| kind.map(|k| (name, k)))
            .collect();
        let all = if self.disjoint_anchors && self.combined.rows[0] > 0 {
            let mut combined = self.combined;
            combined.columns.retain(|name, _| kinds.contains_key(name));
            scope_totals_json(None, &combined, &kinds)?
        } else {
            serde_json::json!({})
        };
        let mut totals = serde_json::json!({"by_output":by_output,"combined":all});
        if !self.disjoint_anchors {
            totals["combined_withheld_reason"] = "shared_output_anchor".into();
        }
        Ok(totals)
    }
}

/// Outputs that read a source: anchored at it or reaching it through relationships.
fn outputs_reading(recipe: &Recipe, source: &str) -> Vec<String> {
    recipe
        .outputs
        .iter()
        .filter(|output| {
            // An output of another output reads what that one read.
            let mut anchor = output.anchor.as_str();
            for _ in &recipe.outputs {
                match crate::validation::declared_output(recipe, anchor) {
                    Some(read) => anchor = &read.anchor,
                    None => break,
                }
            }
            let mut seen = std::collections::BTreeSet::from([anchor]);
            let mut frontier = vec![anchor];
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
fn finalize(diagnostics: Vec<Error>, recipe: &Recipe) -> Vec<Error> {
    diagnostics
        .into_iter()
        .map(|mut d| {
            if d.affected_outputs.is_empty() {
                d.affected_outputs = match d.subject.as_deref().and_then(|s| s.split_once(':')) {
                    Some(("source", id)) => {
                        outputs_reading(recipe, id.split('/').next().unwrap_or(id))
                    }
                    Some(("relationship", id)) => recipe
                        .relationships
                        .iter()
                        .find(|r| r.id == id)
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

fn success_manifest(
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
    // Slice-2 sections appear only for recipes that declare them.
    if !run.populations.is_empty() {
        manifest["populations"] = serde_json::json!(run.populations);
    }
    if !run.allocations.is_empty() {
        manifest["allocations"] = serde_json::json!(run.allocations);
        manifest["evidence"]["allocation_rows"] = run.records[3].into();
    }
    manifest
}

fn finish_failed(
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

/// Population and identity invariants of one output, asserted after execution
/// (decision #11): every selected anchor line appears exactly once, in both the
/// output (or its group members) and the evidence, and a line-grain output without
/// a final filter keeps every eligible line.
fn check_population(
    output: &Output,
    anchor_records: usize,
    selected: usize,
    repeated: usize,
    eligible: usize,
    evidence_rows: usize,
    output_lines: usize,
) -> Result<()> {
    let kept_all = output.filter.is_some() || !output.aggregates.is_empty() || selected == eligible;
    if repeated == 0
        && evidence_rows == selected
        && output_lines == selected
        && eligible <= anchor_records
        && kept_all
    {
        return Ok(());
    }
    Err(Error::new(
        "POPULATION_INVARIANT",
        "execution",
        format!(
            "output {} broke its population: {anchor_records} anchor records, {eligible} eligible, {selected} selected, {output_lines} output lines, {evidence_rows} evidence records, {repeated} repeated",
            output.id
        ),
    )
    .with_subject(format!("output:{}", output.id))
    .with_check("output.population"))
}

/// Detail records that no one-to-many relationship attaches to any parent are reported
/// as source diagnostics (bounded reference samples, no values); they never become lines.
fn orphan_details(
    recipe: &Recipe,
    sources: &BTreeMap<String, Vec<Row>>,
    populations: &Populations,
    matches: &Matches,
) -> Vec<Error> {
    let mut attached: BTreeMap<&str, Vec<bool>> = BTreeMap::new();
    for rel in &recipe.relationships {
        if rel.cardinality != Cardinality::OneToMany {
            continue;
        }
        let seen = attached
            .entry(rel.to.as_str())
            .or_insert_with(|| vec![false; populations.count(sources, &rel.to)]);
        for &child in matches.candidates[&rel.id].iter().flatten() {
            seen[child] = true;
        }
    }
    attached
        .into_iter()
        .filter_map(|(detail, seen)| {
            let records = populations.every(sources, detail);
            let orphans: Vec<_> = seen
                .iter()
                .enumerate()
                .filter(|(_, attached)| !**attached)
                .map(|(i, _)| &records[i].reference)
                .collect();
            if orphans.is_empty() {
                return None;
            }
            // Finer records of a population's activity that match no member.
            let activity = recipe.relationships.iter().any(|r| {
                r.to == detail
                    && r.cardinality == Cardinality::OneToMany
                    && crate::validation::population(recipe, &r.from).is_some()
            });
            let (code, phase, check, message) = if activity {
                (
                    "POPULATION_UNMATCHED",
                    "population",
                    "population.coverage",
                    format!(
                        "{} {detail} records match no member of the explicit population; they are counted here and never widen it",
                        orphans.len()
                    ),
                )
            } else {
                (
                    "ORPHAN_DETAIL",
                    "source",
                    "detail.parent",
                    format!(
                        "{} {detail} detail records have no parent line; they are not output lines",
                        orphans.len()
                    ),
                )
            };
            let mut diagnostic = Error::new(code, phase, message)
                .warning()
                .with_subject(format!("source:{detail}"))
                .with_check(check)
                .with_affected(orphans.len(), orphans.iter().copied());
            diagnostic.context = Some(
                serde_json::json!({"severity":"warning","source":detail,"count":orphans.len(),"samples":orphans.iter().take(Error::SAMPLE_CAP).collect::<Vec<_>>(),"truncated":orphans.len() > Error::SAMPLE_CAP})
                    .to_string(),
            );
            Some(diagnostic)
        })
        .collect()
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
        let Some(_busy) = self.admit() else {
            return busy(policy);
        };
        let control = RunControl::new(&cancel, policy);
        let staged = match crate::sink::Staged::open(destination, policy, control.cancel()) {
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
                crate::admission::undelivered(&mut report, Default::default());
                return report;
            }
        };
        let schema = serde_json::Value::Object(crate::admission::output_schema(recipe));
        let mut bundled = crate::results::Bundled::new(staged, schema);
        let mut report = self.run_admitted(recipe, bindings, policy, &control, &mut bundled);
        control.record(&mut report, recipe, policy);
        if report.status == "failed" || report.status == "cancelled" {
            // Rows already staged are removed; the cleanup is evidence only if
            // staging was created.
            if bundled.staged.started() {
                let cleanup = bundled.staged.abort();
                if !cleanup.leftovers.is_empty() {
                    if let Some(error) = report.diagnostics.first_mut() {
                        error.context = Some(crate::sink::leftover_context(&cleanup));
                    }
                }
                crate::admission::undelivered(&mut report, cleanup);
            }
            return report;
        }
        crate::admission::deliver(&mut report, recipe, bundled, destination, &control);
        report
    }
}
/// One eligible anchor line of a grouped output.
struct Member {
    /// Canonical text of the group key values.
    key: String,
    keys: BTreeMap<String, Value>,
    standing: Standing,
    /// Per measure: the line's input value, or `None` when the aggregate input
    /// predicate excluded the line from that measure.
    inputs: Vec<Option<Value>>,
    reference: SourceReference,
}
/// How far a group can be trusted, from its least certain line.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    Matched,
    /// A measure skipped a null input.
    Incomplete,
    Unresolved,
}
impl Standing {
    /// The standing of a row with this `_status`.
    fn named(status: &str) -> Self {
        match status {
            "matched" => Standing::Matched,
            "incomplete" => Standing::Incomplete,
            _ => Standing::Unresolved,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Standing::Matched => "matched",
            Standing::Incomplete => "incomplete",
            Standing::Unresolved => "unresolved",
        }
    }
}
struct Grouping {
    rows: Table,
    groups: usize,
    null_inputs: BTreeMap<String, usize>,
}
/// Reduce eligible lines to one row per present group (decision #7). Groups are
/// never manufactured; measure input predicates have already been applied; the
/// final predicate selects group rows afterwards and changes no measure.
fn group(
    recipe: &Recipe,
    output: &Output,
    members: &[Member],
    policy: &Policy,
) -> Result<Grouping> {
    let mut groups: BTreeMap<&str, Vec<&Member>> = BTreeMap::new();
    for member in members {
        groups.entry(member.key.as_str()).or_default().push(member);
    }
    let mut null_inputs = BTreeMap::new();
    let mut rows = vec![];
    for lines in groups.values() {
        let mut result = lines[0].keys.clone();
        let mut skipped_nulls = false;
        for (i, aggregate) in output.aggregates.iter().enumerate() {
            let values: Vec<Value> = lines.iter().filter_map(|m| m.inputs[i].clone()).collect();
            if ["sum", "min", "max"].contains(&aggregate.function.as_str()) {
                let nulls = values.iter().filter(|v| **v == Value::Null).count();
                if nulls > 0 {
                    skipped_nulls = true;
                    *null_inputs.entry(aggregate.name.clone()).or_default() += nulls;
                }
            }
            if aggregate.context {
                check_context(output, aggregate, lines, i, &values, policy)?;
            }
            result.insert(
                aggregate.name.clone(),
                reduce(values.iter(), &aggregate.function).map_err(|e| {
                    tag_expr(
                        e,
                        format!("output:{}/aggregate:{}", output.id, aggregate.name),
                        &aggregate.name,
                    )
                })?,
            );
        }
        // A measure that skipped null inputs is never labelled complete.
        let skipped = if skipped_nulls {
            Standing::Incomplete
        } else {
            Standing::Matched
        };
        let status = lines.iter().map(|m| m.standing).fold(skipped, Ord::max);
        result.insert(
            "_status".into(),
            Value::String {
                value: status.name().into(),
            },
        );
        // Computed columns and the final predicate read the group row itself.
        let finished = |expr: &Expr, row: &BTreeMap<String, Value>| {
            crate::eval::eval_validated(
                expr,
                recipe,
                &mut |source: &str, name: &str, _: &[String]| {
                    if source != output.id {
                        return Err(Error::new(
                            "GRAIN_VIOLATION",
                            "execution",
                            format!("{source} has no single value after grouping"),
                        ));
                    }
                    Ok(row.get(name).cloned().unwrap_or(Value::Null))
                },
            )
        };
        for column in &output.computed {
            let value = finished(&column.expr, &result).map_err(|e| {
                tag_expr(
                    e,
                    format!("output:{}/computed:{}", output.id, column.name),
                    &column.name,
                )
            })?;
            result.insert(column.name.clone(), value);
        }
        if let Some(predicate) = &output.filter {
            if finished(predicate, &result)? != (Value::Boolean { value: true }) {
                continue;
            }
        }
        for measure in output.aggregates.iter().filter(|a| a.hidden) {
            result.remove(&measure.name);
        }
        rows.push(result);
    }
    Ok(Grouping {
        rows,
        groups: groups.len(),
        null_inputs,
    })
}
/// A named context reduction is valid only when every non-null value of the
/// broadcast context in the group is equal.
fn check_context(
    output: &Output,
    aggregate: &GroupAggregate,
    lines: &[&Member],
    index: usize,
    values: &[Value],
    policy: &Policy,
) -> Result<()> {
    let present: Vec<&Value> = values.iter().filter(|v| **v != Value::Null).collect();
    let mut distinct: Vec<&Value> = vec![];
    for value in &present {
        if !distinct.iter().any(|d| {
            crate::eval::compare(d, value).ok().flatten() == Some(std::cmp::Ordering::Equal)
        }) {
            distinct.push(value);
        }
    }
    if distinct.len() <= 1 {
        return Ok(());
    }
    let affected: Vec<&Member> = lines
        .iter()
        .copied()
        .filter(|m| m.inputs[index].is_some())
        .collect();
    Err(Error::new(
        "CONTEXT_NOT_CONSTANT",
        "aggregate",
        format!(
            "context reduction {} of output {} found {} different values in one group of {} lines; broadcast context is not additive and has no single value here",
            aggregate.name,
            output.id,
            distinct.len(),
            affected.len()
        ),
    )
    .with_subject(format!("output:{}/aggregate:{}", output.id, aggregate.name))
    .with_check("aggregate.context")
    .with_outputs(vec![output.id.clone()])
    .with_affected(affected.len(), affected.iter().map(|m| &m.reference))
    .with_values(
        policy.diagnostic_values,
        distinct
            .iter()
            .take(Error::SAMPLE_CAP)
            .map(|v| crate::adapters::plain_value(v))
            .collect(),
    ))
}
/// Bind an output's own column references to this line's values, then resolve
/// per-line detail aggregates and features.
fn bind_line(
    expr: &Expr,
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    output: &Output,
    row_index: usize,
    values: &BTreeMap<String, Value>,
) -> Result<Expr> {
    let bound = crate::validation::rewrite_output_refs(expr, &output.id, &mut |name| {
        if let Some(column) = output.columns.iter().find(|column| column.name == name) {
            return Ok(column.expr.clone());
        }
        let value = values.get(name).cloned().unwrap_or(Value::Null);
        if value == Value::Null && output.allocations.iter().any(|a| a.name == name) {
            return Ok(crate::validation::typed_null(Some(Type::Decimal)));
        }
        Ok(Expr::Literal { value })
    })?;
    prepare(
        Cow::Owned(bound),
        recipe,
        sources,
        matches,
        &output.anchor,
        row_index,
        &output.complete,
    )
    .map(Cow::into_owned)
}
fn reduce<'a>(values: impl ExactSizeIterator<Item = &'a Value>, function: &str) -> Result<Value> {
    if function == "count_records" {
        return Ok(Value::Int64 {
            value: values.len().to_string(),
        });
    }
    let mut values = values.filter(|v| **v != Value::Null).peekable();
    if function == "count_non_null" {
        return Ok(Value::Int64 {
            value: values.count().to_string(),
        });
    }
    let Some(first) = values.peek() else {
        return Ok(Value::Null);
    };
    match function {
        "min" | "max" => {
            let mut chosen = *first;
            for value in values.skip(1) {
                let cmp = crate::eval::compare(value, chosen)?;
                if (function == "min" && cmp == Some(std::cmp::Ordering::Less))
                    || (function == "max" && cmp == Some(std::cmp::Ordering::Greater))
                {
                    chosen = value;
                }
            }
            Ok(chosen.clone())
        }
        "sum" => match first {
            Value::Int64 { .. } => {
                let mut sum = 0i64;
                for value in values {
                    if let Value::Int64 { value } = value {
                        sum = sum
                            .checked_add(value.parse().map_err(engine_error)?)
                            .ok_or_else(|| {
                                Error::new("ARITHMETIC_OVERFLOW", "aggregate", "Int64 sum")
                            })?;
                    } else {
                        return Err(Error::new("TYPE_MISMATCH", "aggregate", "mixed sum types"));
                    }
                }
                Ok(Value::Int64 {
                    value: sum.to_string(),
                })
            }
            Value::Decimal { .. } => {
                // Accumulate ordinary fixed-scale amounts in a register. If a
                // partial sum outgrows a decimal, keep exact wide arithmetic
                // until the end: later terms can cancel the excess.
                let mut narrow = crate::scalar::Decimal {
                    coefficient: 0,
                    scale: 0,
                };
                let mut wide = None;
                for value in values {
                    let Value::Decimal { value } = value else {
                        return Err(Error::new("TYPE_MISMATCH", "aggregate", "mixed sum types"));
                    };
                    let d = crate::scalar::Decimal::parse(value).map_err(engine_error)?;
                    if wide.is_none()
                        && let Ok(total) = narrow.checked_add(d)
                    {
                        narrow = total;
                        continue;
                    }
                    let sum = wide.get_or_insert_with(|| Sum {
                        value: narrow.coefficient.into(),
                        scale: narrow.scale,
                        nulls: 0,
                    });
                    add_decimal(sum, Some((d.coefficient, d.scale)));
                }
                let d = match wide {
                    None => narrow,
                    Some(sum) => {
                        crate::scalar::Decimal::from_big(sum.value, sum.scale).map_err(|e| {
                            Error::new("ARITHMETIC_OVERFLOW", "aggregate", e.to_string())
                        })?
                    }
                };
                Ok(Value::Decimal {
                    value: d.to_string(),
                })
            }
            _ => Err(Error::new(
                "TYPE_MISMATCH",
                "aggregate",
                "sum requires numeric values",
            )),
        },
        _ => Err(Error::new(
            "UNSUPPORTED_OPERATION",
            "aggregate",
            function.to_string(),
        )),
    }
}
fn prepare<'a>(
    expr: Cow<'a, Expr>,
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    anchor: &str,
    row_index: usize,
    complete: &[String],
) -> Result<Cow<'a, Expr>> {
    if matches!(expr.as_ref(), Expr::Field { .. } | Expr::Literal { .. }) {
        return Ok(expr);
    }
    let mut value = serde_json::to_value(expr.as_ref()).map_err(engine_error)?;
    fn visit(
        value: &mut serde_json::Value,
        recipe: &Recipe,
        sources: &View<'_>,
        matches: &Matches,
        anchor: &str,
        row_index: usize,
        complete: &[String],
    ) -> Result<()> {
        if value.get("op").and_then(|x| x.as_str()) == Some("aggregate") {
            let expr: Expr = serde_json::from_value(value.clone()).map_err(engine_error)?;
            if let Expr::Aggregate {
                relationship,
                function,
                field,
                expr: calculation,
                filter,
            } = &expr
            {
                let rel = recipe
                    .relationships
                    .iter()
                    .find(|r| r.id == *relationship)
                    .unwrap();
                if rel.from != anchor {
                    return Err(Error::new(
                        "INVALID_PATH",
                        "aggregate",
                        "aggregate must start at anchor",
                    ));
                }
                let reduced = DetailAggregate::new(
                    recipe,
                    rel,
                    function,
                    (field.as_deref(), calculation.as_deref()),
                    filter.as_deref(),
                    complete,
                )
                .evaluate(recipe, sources, matches, row_index)?;
                let replacement = if reduced == Value::Null {
                    crate::validation::typed_null(crate::validation::expression_type(
                        &expr, recipe,
                    )?)
                } else {
                    Expr::Literal { value: reduced }
                };
                *value = serde_json::to_value(replacement).map_err(engine_error)?;
                return Ok(());
            }
        }
        if value.get("op").and_then(|x| x.as_str()) == Some("feature") {
            let id = value["id"].as_str().unwrap();
            let feature = recipe.features.iter().find(|f| f.id == id).unwrap();
            *value = serde_json::to_value(&feature.expr).map_err(engine_error)?;
            return visit(value, recipe, sources, matches, anchor, row_index, complete);
        }
        match value {
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    visit(child, recipe, sources, matches, anchor, row_index, complete)?;
                }
            }
            serde_json::Value::Array(array) => {
                for child in array {
                    visit(child, recipe, sources, matches, anchor, row_index, complete)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    visit(
        &mut value, recipe, sources, matches, anchor, row_index, complete,
    )?;
    serde_json::from_value(value)
        .map(Cow::Owned)
        .map_err(engine_error)
}

struct DetailAggregate<'a> {
    rel: &'a Relationship,
    function: &'a str,
    field: Option<&'a str>,
    /// Reduced instead of `field`.
    calculation: Option<&'a Expr>,
    filter: Option<&'a Expr>,
    empty_sum: Option<Value>,
}

impl<'a> DetailAggregate<'a> {
    fn new(
        recipe: &Recipe,
        rel: &'a Relationship,
        function: &'a str,
        (field, calculation): (Option<&'a str>, Option<&'a Expr>),
        filter: Option<&'a Expr>,
        complete: &[String],
    ) -> Self {
        let empty_sum = (function == "sum" && complete.contains(&rel.id))
            .then(|| zero_sum(recipe, rel, field, calculation));
        Self {
            rel,
            function,
            field,
            calculation,
            filter,
            empty_sum,
        }
    }

    fn evaluate(
        &self,
        recipe: &Recipe,
        sources: &View<'_>,
        matches: &Matches,
        row_index: usize,
    ) -> Result<Value> {
        let Self {
            rel,
            function,
            field,
            calculation,
            filter,
            empty_sum,
        } = self;
        let relationship = &rel.id;
        let candidates = &matches.candidates[relationship][row_index];
        let shared = matches.shared_detail.get(relationship);
        if *function == "count_records" && filter.is_none() && shared.is_none() {
            return Ok(Value::Int64 {
                value: candidates.len().to_string(),
            });
        }
        let mut values = smallvec::SmallVec::<[Cow<'_, Value>; 4]>::new();
        for candidate in candidates {
            let row = sources.row(&rel.to, *candidate);
            let read = |e: &Expr| {
                crate::eval::eval_validated(e, recipe, &mut |source, f, path| {
                    if source != rel.to || !path.is_empty() {
                        return Err(Error::new(
                            "INVALID_PATH",
                            "aggregate",
                            "an aggregate must read its detail source",
                        ));
                    }
                    Ok(row.fields.get(f).cloned().unwrap_or(Value::Null))
                })
                .map_err(|e| at_record(e, &row.reference))
            };
            if let Some(p) = filter {
                if read(p)? != (Value::Boolean { value: true }) {
                    continue;
                }
            }
            if shared.is_some_and(|children| children.contains(candidate)) {
                let mut error = Error::new(
                    "DETAIL_MULTIPLE_PARENTS",
                    "aggregate",
                    "cannot aggregate a detail record claimed by multiple parents",
                )
                .with_subject(format!("relationship:{relationship}"))
                .with_check("aggregate.detail_parent");
                error.samples.push(row.reference.clone());
                return Err(error);
            }
            values.push(match calculation {
                Some(e) => Cow::Owned(read(e)?),
                None => Cow::Borrowed(
                    field
                        .and_then(|f| row.fields.get(f))
                        .unwrap_or(&Value::Null),
                ),
            });
        }
        // No observed records in declared-complete activity means zero.
        if values.is_empty()
            && let Some(zero) = empty_sum
        {
            return Ok(zero.clone());
        }
        let value = reduce(values.iter().map(AsRef::as_ref), function)?;
        // The numeric reducers build canonical text themselves. An extremum
        // comes directly from the source, so normalize it as a literal would.
        if matches!(*function, "min" | "max") {
            crate::validation::canonical_value(&value)
        } else {
            Ok(value)
        }
    }
}

/// The detail aggregates a column needs, in the order preparation checks them.
struct OutputExpression<'a> {
    expr: &'a Expr,
    aggregates: Vec<(&'a Expr, DetailAggregate<'a>, usize)>,
}

impl<'a> OutputExpression<'a> {
    fn new(
        expr: &'a Expr,
        recipe: &'a Recipe,
        output: &Output,
        features: &BTreeMap<&'a str, &'a Expr>,
    ) -> Self {
        let mut plan = Self {
            expr,
            aggregates: Vec::new(),
        };
        plan.collect_aggregates(expr, recipe, output, features, &mut BTreeSet::new());
        plan
    }

    fn collect_aggregates(
        &mut self,
        expr: &'a Expr,
        recipe: &'a Recipe,
        output: &Output,
        features: &BTreeMap<&'a str, &'a Expr>,
        seen_features: &mut BTreeSet<&'a str>,
    ) {
        match expr {
            Expr::Feature { id } => {
                if seen_features.insert(id) {
                    self.collect_aggregates(
                        features[id.as_str()],
                        recipe,
                        output,
                        features,
                        seen_features,
                    );
                }
            }
            Expr::Aggregate {
                relationship,
                function,
                field,
                expr: calculation,
                filter,
            } => {
                let rel = recipe
                    .relationships
                    .iter()
                    .find(|r| r.id == *relationship)
                    .unwrap();
                let aggregate = DetailAggregate::new(
                    recipe,
                    rel,
                    function,
                    (field.as_deref(), calculation.as_deref()),
                    filter.as_deref(),
                    &output.complete,
                );
                self.aggregates.push((expr, aggregate, 0));
            }
            Expr::Case {
                condition,
                then,
                otherwise,
            } => {
                // Preparation used sorted JSON object keys to order competing failures.
                for child in [condition, otherwise, then] {
                    self.collect_aggregates(child, recipe, output, features, seen_features);
                }
            }
            _ => {
                for child in crate::validation::children(expr) {
                    self.collect_aggregates(child, recipe, output, features, seen_features);
                }
            }
        }
    }

    fn evaluate(
        &self,
        recipe: &Recipe,
        features: &BTreeMap<&str, &Expr>,
        (sources, matches, row_index): (&View<'_>, &Matches, usize),
        values: &mut Vec<Value>,
        resolver: &mut impl FnMut(&str, &str, &[String]) -> Result<Value>,
    ) -> Result<Value> {
        // Check reductions even in branches CASE and COALESCE might skip.
        for (_, aggregate, slot) in &self.aggregates {
            if *slot == values.len() {
                values.push(aggregate.evaluate(recipe, sources, matches, row_index)?);
            }
        }
        crate::eval::eval_bound(
            self.expr,
            &|id| features.get(id).copied(),
            resolver,
            &mut |expr| {
                let (_, _, slot) = self
                    .aggregates
                    .iter()
                    .find(|(node, _, _)| std::ptr::eq(*node, expr))
                    .expect("every aggregate evaluated by this expression has a slot");
                Ok(values[*slot].clone())
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Slice 2: explicit populations and allocation (docs/spec/slice-2.md).

/// Field name under which a target record carries its derived period. It cannot
/// collide with a projected field: projection names never contain U+001F.
const DERIVED_PERIOD: &str = "\u{1f}period";

/// Target records with their calendar month (`YYYY-MM`) added under
/// [`DERIVED_PERIOD`]. Dates are business-local: the month is read from the date
/// as recorded, with no time zone conversion. A null date has no period.
fn with_periods(rows: &[Row], date: &str) -> Vec<Row> {
    rows.iter()
        .map(|row| {
            let mut row = row.clone();
            let period = match row.fields.get(date) {
                Some(Value::Date { value }) => Value::String {
                    value: value[..7].to_string(),
                },
                _ => Value::Null,
            };
            row.fields.insert(DERIVED_PERIOD.into(), period);
            row
        })
        .collect()
}

/// Allocation partitions are the quantity source's grain keys. Like any identity
/// they must be present and unique, whatever the source's declared identity.
fn check_partitions(recipe: &Recipe, sources: &BTreeMap<String, Vec<Row>>) -> Result<()> {
    for output in &recipe.outputs {
        for a in &output.allocations {
            let rows = &sources[&a.quantity.source];
            let mut seen = std::collections::HashSet::new();
            let (mut nulls, mut repeated) = (vec![], vec![]);
            for row in rows {
                match key(row, &a.partition)? {
                    None => nulls.push(&row.reference),
                    Some(k) => {
                        if !seen.insert(k) {
                            repeated.push(&row.reference);
                        }
                    }
                }
            }
            for (code, references, what) in [
                ("NULL_IDENTITY", nulls, "have a null partition key"),
                (
                    "DUPLICATE_IDENTITY",
                    repeated,
                    "repeat the partition keys of an earlier record",
                ),
            ] {
                if !references.is_empty() {
                    return Err(Error::new(
                        code,
                        "data",
                        format!(
                            "{} {} records {what} {:?} of allocation {}; each partition must be exactly one record",
                            references.len(),
                            a.quantity.source,
                            a.partition,
                            a.name
                        ),
                    )
                    .with_subject(format!("source:{}", a.quantity.source))
                    .with_check("data.identity")
                    .with_affected(references.len(), references));
                }
            }
        }
    }
    Ok(())
}

/// Declare every population's members: recipient records that pass the
/// filter, crossed with the declared periods. The member count is checked
/// against `limits.anchor_rows` before any member is read. Members are
/// derived, not stored (docs/spec/slice-7.md, phase 7): each batch builds the
/// ones it reads. Also returns the bytes of the retained source records,
/// which allocation entries count on top of.
fn materialize_populations(
    recipe: &Recipe,
    sources: &BTreeMap<String, Vec<Row>>,
    streams: &crate::adapters::Streams,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
) -> Result<(BTreeMap<String, serde_json::Value>, usize, Populations)> {
    let mut info = BTreeMap::new();
    let mut populations = Populations::default();
    let mut total = 0usize;
    // Allocation entries and kept output rows continue the sources' `retained_bytes` count,
    // measured the same way (serialized record size).
    let mut retained = 0usize;
    let keeps_rows = |o: &Output| crate::validation::declared_output(recipe, &o.anchor).is_some();
    if recipe
        .outputs
        .iter()
        .any(|o| !o.allocations.is_empty() || keeps_rows(o))
    {
        for (index, row) in sources.values().flatten().enumerate() {
            if index % 1024 == 0 {
                check(cancel)?;
            }
            retained = retained.saturating_add(
                crate::admission::serialized_size(row)
                    .map_err(|e| Error::new("SOURCE_ACCESS", "execution", e.to_string()))?,
            );
        }
    }
    for p in &recipe.populations {
        check(cancel)?;
        let subject = format!("population:{}", p.id);
        let recipients = &sources[&p.recipients];
        // A recipient source read as a possible spill evaluated the filter on
        // every full record in its first read (phase 7).
        let eligible = match streams.eligible(&p.id) {
            Some(found) => found.clone()?,
            None => {
                let mut eligible = vec![];
                for (position, row) in recipients.iter().enumerate() {
                    if recipient_eligible(recipe, p, row)? {
                        eligible.push(position);
                    }
                }
                eligible
            }
        };
        let (periods, period_source) = match (&p.period.values, &p.period.from) {
            (Some(values), _) => (values.clone(), "listed".to_string()),
            (_, Some(from)) => {
                // The source's first read took its periods (phase 6).
                let found = streams
                    .periods(&from.source, &from.field)
                    .expect("every period source's first read took its periods");
                if found.invalid > 0 {
                    return Err(Error::new(
                        "INVALID_PERIOD",
                        "data",
                        format!(
                            "{} {} records hold a {} that is not a calendar month YYYY-MM; the period set of population {} is never guessed",
                            found.invalid,
                            from.source,
                            from.field,
                            p.id
                        ),
                    )
                    .with_subject(format!("source:{}", from.source))
                    .with_check("population.periods")
                    .with_affected(found.invalid, &found.samples));
                }
                (
                    found.distinct.iter().cloned().collect::<Vec<_>>(),
                    format!("source:{}/field:{}", from.source, from.field),
                )
            }
            _ => {
                return Err(Error::new(
                    "INVALID_POPULATION",
                    "execution",
                    format!("population {} declares no period set", p.id),
                ));
            }
        };
        let members = eligible
            .len()
            .checked_mul(periods.len())
            .filter(|n| *n <= policy.limits.anchor_rows)
            .ok_or_else(|| {
                Error::new(
                    "RESOURCE_LIMIT",
                    "execution",
                    format!(
                        "population {} has {} recipients × {} periods = {} members, more than limits.anchor_rows ({}); counted before any member was read",
                        p.id,
                        eligible.len(),
                        periods.len(),
                        eligible.len().saturating_mul(periods.len()),
                        policy.limits.anchor_rows
                    ),
                )
                .with_subject(subject.clone())
                .with_check("budget")
            })?;
        total += members;
        info.insert(
            p.id.clone(),
            serde_json::json!({
                "population": subject,
                "recipients_source": format!("source:{}", p.recipients),
                "recipient_records": recipients.len(),
                "recipient_filter": p.filter.is_some(),
                "recipients": eligible.len(),
                "period_field": p.period.field,
                "periods": periods,
                "period_source": period_source,
                "members": members,
                "limit": {"name": "anchor_rows", "value": policy.limits.anchor_rows,
                    "counted": "before any member is read"},
                "derived": {
                    "stored": false,
                    "statement": "Members are derived, not stored: member n is eligible recipient n / P in period n mod P, where P is the number of periods, recipients in read order and periods in the order listed here. Each batch of lines or allocation entries builds the members it reads from their recipients' records. Members add nothing to limits.retained_bytes.",
                },
                "inference": "none: the declared recipients crossed with the declared periods",
            }),
        );
        populations.0.insert(
            p.id.clone(),
            Members {
                id: p.id.as_str().into(),
                recipients: p.recipients.clone(),
                eligible,
                periods,
                field: p.period.field.clone(),
            },
        );
        progress.nodes.push(subject);
    }
    if !recipe.populations.is_empty() {
        progress.pass(
            "population.members",
            format!(
                "full: {total} members across {} populations, each population counted against limits.anchor_rows before any member is read; members are derived from their recipient and period, never stored, and no member is inferred from activity",
                recipe.populations.len(),
            ),
        );
    }
    Ok((info, retained, populations))
}

/// Collect any agreeing-duplicate outcomes on upstream dotted-key hops of `rel`
/// starting from `position`, so duplication on bridge keys stays visible on the
/// output line even when the line reads only the downstream relationship.
fn collect_upstream_agreed(
    recipe: &Recipe,
    matches: &Matches,
    outcomes: &Outcomes,
    rel: &Relationship,
    position: usize,
    reasons: &mut Vec<Outcome>,
) {
    for key in rel
        .from_keys
        .iter()
        .chain(rel.range_keys.iter().map(|rk| &rk.value))
    {
        let (path, _) = crate::validation::key_path(recipe, &rel.from, key);
        let mut source_row = position;
        for id in path {
            let outcome = &outcomes[id][source_row];
            if outcome.agreed_duplicates {
                reasons.push(outcome.clone());
            }
            if outcome.status != "matched" || matches.candidates[id][source_row].is_empty() {
                break;
            }
            if let Some(hop) = recipe.relationships.iter().find(|r| r.id == id) {
                collect_upstream_agreed(recipe, matches, outcomes, hop, source_row, reasons);
            }
            source_row = matches.candidates[id][source_row][0];
        }
    }
}

/// Value of `source.field` reached from anchor record `row` along the named
/// to-one `path`. An unresolved lookup yields null and records its outcome.
#[allow(clippy::too_many_arguments)]
fn resolve_path(
    recipe: &Recipe,
    sources: &View<'_>,
    matches: &Matches,
    outcomes: &Outcomes,
    (anchor, row): (&str, usize),
    reasons: &mut Vec<Outcome>,
    extra_hops: &mut Vec<(String, usize)>,
    (source, field, path): (&str, &str, &[String]),
) -> Result<Value> {
    let mut current = anchor;
    let mut position = row;
    for rel_id in path {
        let rel = recipe
            .relationships
            .iter()
            .find(|r| &r.id == rel_id)
            .ok_or_else(|| Error::new("UNKNOWN_PATH", "execution", rel_id.clone()))?;
        if rel.from != current {
            return Err(Error::new("INVALID_PATH", "execution", rel.id.clone()));
        }
        if current != anchor {
            extra_hops.push((rel.id.clone(), position));
        }
        let outcome = &outcomes[&rel.id][position];
        if outcome.status != "matched" || matches.candidates[&rel.id][position].is_empty() {
            reasons.push(outcome.clone());
            return Ok(Value::Null);
        }
        if outcome.agreed_duplicates {
            reasons.push(outcome.clone());
        }
        if matches.has_agreements {
            collect_upstream_agreed(recipe, matches, outcomes, rel, position, reasons);
        }
        position = matches.candidates[&rel.id][position][0];
        current = &rel.to;
    }
    if current != source {
        return Err(Error::new("INVALID_PATH", "execution", source.to_string()));
    }
    Ok(sources
        .row(current, position)
        .fields
        .get(field)
        .cloned()
        .unwrap_or(Value::Null))
}

/// Every member of `output`'s population as allocation `a` sees it: recipient
/// filter result, weight and partition. Also returns, per member, the
/// lookups its weight read that did not resolve; they become part of a
/// recipient's row status. Members are read in batches of `limits.batch_rows`,
/// each first reading the spilled records it reaches (docs/spec/slice-7.md,
/// phase 6) and building its members (phase 7). Each entry's serialized bytes
/// are added to `retained` and returned in total.
fn allocation_members(
    recipe: &Recipe,
    (sources, streams, populations): (
        &BTreeMap<String, Vec<Row>>,
        &crate::adapters::Streams,
        &Populations,
    ),
    matches: &Matches,
    outcomes: &Outcomes,
    (output, a): (&Output, &Allocation),
    policy: &Policy,
    retained: &mut usize,
    cancel: &AtomicBool,
) -> Result<(Vec<crate::allocation::Member>, Vec<Vec<Outcome>>, usize)> {
    let count = populations.count(sources, &output.anchor);
    let identity = recipe
        .sources
        .iter()
        .find(|s| s.id == output.anchor)
        .map(|s| s.identity.clone())
        .unwrap_or_default();
    let projections = spill_projections(
        recipe,
        streams,
        std::iter::once(&a.weight).chain(a.recipient_filter.iter()),
        (&output.anchor, &identity),
    );
    let mut members = Vec::with_capacity(count);
    let mut weight_reasons = Vec::with_capacity(count);
    let mut entry_bytes = 0usize;
    let size = policy.limits.batch_rows.max(1);
    let chunk = size.min(LINE_CHUNK);
    // Entries of a chunk in member order, and the error that ended it.
    type Entry = (crate::allocation::Member, Vec<Outcome>, usize);
    struct Made {
        entries: Vec<Entry>,
        failure: Option<Error>,
        /// Whether `failure` came from reading the chunk's spilled records.
        fetch_failed: bool,
        /// Every member of the chunk's batch, and whether this is its last chunk.
        whole: std::ops::Range<usize>,
        last: bool,
    }
    let work = |(range, whole): (std::ops::Range<usize>, std::ops::Range<usize>)| -> Made {
        let mut entries = Vec::with_capacity(range.len());
        let last = range.end == whole.end;
        let mut fetch_failed = false;
        let outcome = fetch_batch(
            recipe,
            sources,
            matches,
            streams,
            populations,
            (&output.anchor, Some(&projections)),
            range.clone(),
            cancel,
        )
        .inspect_err(|_| fetch_failed = true)
        .and_then(|fetched| {
            let view = View {
                held: sources,
                batch: None,
                fetched: &fetched,
            };
            for index in range {
                if index % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                let row = view.row(&output.anchor, index);
                let (member, reasons) = allocation_member(
                    recipe,
                    &view,
                    matches,
                    outcomes,
                    (output, a),
                    (index, row),
                    identity.as_slice(),
                )?;
                let bytes = entry_size(&member, &reasons)?;
                entries.push((member, reasons, bytes));
            }
            Ok(())
        });
        Made {
            entries,
            failure: outcome.err(),
            fetch_failed,
            whole,
            last,
        }
    };
    // The sequential run reads a whole batch's spilled records before its
    // first member, so a failed read outranks every member error and budget of
    // that batch. Chunks are applied as they come; an error is held until the
    // batch's last chunk shows that none of its reads failed.
    let mut held: Option<Error> = None;
    parallel::ordered(
        if count > chunk {
            parallel::workers()
        } else {
            1
        },
        work,
        |submit| {
            let mut first = 0;
            while first < count {
                let end = count.min(first + size);
                for from in (first..end).step_by(chunk) {
                    submit((from..end.min(from + chunk), first..end))?;
                }
                first = end;
            }
            Ok(())
        },
        |made: Made| {
            check(cancel)?;
            if made.fetch_failed {
                fetch_batch(
                    recipe,
                    sources,
                    matches,
                    streams,
                    populations,
                    (&output.anchor, Some(&projections)),
                    made.whole.clone(),
                    cancel,
                )?;
                // Only this chunk's own read failed; report it.
                return Err(made.failure.expect("the read's error"));
            }
            let Made {
                entries,
                failure,
                last,
                ..
            } = made;
            if held.is_none() {
                held = (|| -> Result<()> {
                    for (member, reasons, bytes) in entries {
                        entry_bytes = entry_bytes.saturating_add(bytes);
                        *retained = retained.saturating_add(bytes);
                        if *retained > policy.limits.retained_bytes {
                            return Err(Error::new(
                            "RESOURCE_LIMIT",
                            "execution",
                            format!(
                                "entries of allocation {} bring retained source and allocation bytes to {}, more than limits.retained_bytes ({}); {} entries were created",
                                a.name,
                                *retained,
                                policy.limits.retained_bytes,
                                members.len()
                            ),
                        )
                        .with_subject(format!("output:{}/allocation:{}", output.id, a.name))
                        .with_check("budget"));
                        }
                        members.push(member);
                        weight_reasons.push(reasons);
                    }
                    failure.map_or(Ok(()), Err)
                })()
                .err();
            }
            match held.take() {
                Some(error) if last => Err(error),
                error => {
                    held = error;
                    Ok(())
                }
            }
        },
    )?;
    Ok((members, weight_reasons, entry_bytes))
}

/// The serialized bytes of one allocation entry: what allocation keeps of a
/// member until every partition is assigned (docs/spec/slice-7.md, phase 6).
fn entry_size(member: &crate::allocation::Member, reasons: &[Outcome]) -> Result<usize> {
    let reasons: Vec<(&str, &Option<String>)> =
        reasons.iter().map(|o| (o.status, &o.reason)).collect();
    crate::admission::serialized_size(&(
        &member.identity,
        member.recipient,
        &member.weight,
        member.partition,
        &member.via,
        reasons,
    ))
    .map_err(engine_error)
}

/// One member as allocation `a` sees it, and the lookups its weight read that
/// did not resolve.
fn allocation_member(
    recipe: &Recipe,
    view: &View<'_>,
    matches: &Matches,
    outcomes: &Outcomes,
    (output, a): (&Output, &Allocation),
    (index, row): (usize, &Row),
    identity: &[String],
) -> Result<(crate::allocation::Member, Vec<Outcome>)> {
    let evaluate = |expr: &Expr, reasons: &mut Vec<Outcome>| -> Result<Value> {
        let prepared = prepare(
            Cow::Borrowed(expr),
            recipe,
            view,
            matches,
            &output.anchor,
            index,
            &output.complete,
        )?;
        let mut ignored_hops = vec![];
        crate::eval::eval(&prepared, recipe, &mut |s: &str, f: &str, p: &[String]| {
            resolve_path(
                recipe,
                view,
                matches,
                outcomes,
                (&output.anchor, index),
                reasons,
                &mut ignored_hops,
                (s, f, p),
            )
        })
    };
    // Recipient filter: before normalization; false and unknown exclude.
    let recipient = match &a.recipient_filter {
        None => true,
        Some(filter) => evaluate(filter, &mut vec![])? == (Value::Boolean { value: true }),
    };
    let mut reasons = vec![];
    let weight = if recipient {
        evaluate(&a.weight, &mut reasons)?
    } else {
        Value::Null
    };
    reasons.retain(|o| o.status != "matched" || o.agreed_duplicates);
    let outcome = &outcomes[&a.via][index];
    let partition = (outcome.status == "matched" && matches.candidates[&a.via][index].len() == 1)
        .then(|| matches.candidates[&a.via][index][0]);
    let member = crate::allocation::Member {
        reference: row.reference.clone(),
        identity: identity
            .iter()
            .map(|k| row.fields.get(k).cloned().unwrap_or(Value::Null))
            .collect(),
        recipient,
        weight,
        partition,
        via: partition.is_none().then(|| {
            outcome
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} {}", a.via, outcome.status))
        }),
    };
    Ok((member, if recipient { reasons } else { vec![] }))
}

/// Coverage of each activity relationship of a population output: matched and
/// unmatched finer records (unmatched ones never widen the population) and the
/// rule applied to members without records.
fn population_activity(
    recipe: &Recipe,
    output: &Output,
    sources: &BTreeMap<String, Vec<Row>>,
    populations: &Populations,
    matches: &Matches,
) -> serde_json::Value {
    let mut activity = serde_json::Map::new();
    for rel in crate::validation::activity(recipe, output) {
        let records = populations.every(sources, &rel.to);
        let mut attached = vec![false; records.len()];
        for &child in matches.candidates[&rel.id].iter().flatten() {
            attached[child] = true;
        }
        let unmatched: Vec<&SourceReference> = attached
            .iter()
            .enumerate()
            .filter(|(_, a)| !**a)
            .map(|(i, _)| &records[i].reference)
            .collect();
        let empty = matches.candidates[&rel.id]
            .iter()
            .filter(|m| m.is_empty())
            .count();
        let (rule, statement) = crate::validation::completeness_rule(recipe, output, rel);
        activity.insert(
            rel.id.clone(),
            serde_json::json!({
                "relationship": format!("relationship:{}", rel.id),
                "source": format!("source:{}", rel.to),
                "period": rel.period.as_ref().map(|pm| serde_json::json!({"key": pm.key, "date": pm.date, "derive": "calendar_month"})),
                "records": records.len(),
                "matched_records": records.len() - unmatched.len(),
                "unmatched_records": unmatched.len(),
                "unmatched_samples": unmatched.iter().take(Error::SAMPLE_CAP).collect::<Vec<_>>(),
                "unmatched_samples_truncated": unmatched.len() > Error::SAMPLE_CAP,
                "empty_members": empty,
                "empty_member_rule": rule,
                "statement": statement,
            }),
        );
    }
    activity.into()
}

/// The sum of no records of a declared-complete activity, typed as the sum of
/// `field` would be.
fn zero_sum(
    recipe: &Recipe,
    rel: &Relationship,
    field: Option<&str>,
    calculation: Option<&Expr>,
) -> Value {
    let data_type = match calculation {
        Some(e) => crate::validation::expression_type(e, recipe).ok().flatten(),
        None => recipe
            .sources
            .iter()
            .find(|s| s.id == rel.to)
            .and_then(|s| field.and_then(|f| s.projection.fields.get(f)))
            .map(|f| f.data_type.clone()),
    };
    match data_type {
        Some(Type::Decimal) => Value::Decimal { value: "0".into() },
        _ => Value::Int64 { value: "0".into() },
    }
}

#[cfg(test)]
mod group_key_tests {
    use super::group_key;
    use crate::model::Value;

    fn decimal(text: &str) -> Value {
        Value::Decimal { value: text.into() }
    }

    #[test]
    fn unparseable_decimal_group_key_is_a_named_error_without_its_text() {
        let error = group_key([&Value::String { value: "x".into() }, &decimal("abcq")])
            .expect_err("an unparseable decimal must not become a group key");
        assert!(!error.code.is_empty());
        assert!(!error.message.contains("abcq"), "{}", error.message);
        assert!(!error.context.unwrap_or_default().contains("abcq"));
    }

    #[test]
    fn equal_decimals_share_a_group_key() {
        assert_eq!(
            group_key([&decimal("1.50")]).unwrap(),
            group_key([&decimal("1.5")]).unwrap()
        );
        assert_ne!(
            group_key([&decimal("1.50")]).unwrap(),
            group_key([&decimal("1.51")]).unwrap()
        );
        // Nulls stay part of a group key.
        assert_ne!(
            group_key([&Value::Null]).unwrap(),
            group_key([&decimal("0")]).unwrap()
        );
    }

    /// Run: cargo test --release --lib council_bench_group_key -- --ignored --nocapture
    #[test]
    #[ignore]
    fn council_bench_group_key() {
        let keys: Vec<[Value; 3]> = (0..1_000_000u64)
            .map(|i| {
                [
                    Value::String {
                        value: format!("customer-{:06}", i % 50_000),
                    },
                    decimal(&format!("{}.{:02}00", i % 9_973, i % 100)),
                    if i % 10 == 0 {
                        Value::Null
                    } else {
                        Value::Int64 {
                            value: (i % 12).to_string(),
                        }
                    },
                ]
            })
            .collect();
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = keys
                .iter()
                .map(|k| group_key(k.iter()).unwrap().len())
                .sum();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH group_key_mixed_1m {best:.3} ms");
    }
}
