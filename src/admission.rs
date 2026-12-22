//! Run admission, resource accounting and bundle delivery.
//!
//! The default profile is one active run per execution context, two execution
//! partitions for engine joins, batches of at most `batch_rows`, and pull-based
//! producers. Adapters produce batches only when pulled and engine repartitioning is
//! disabled, so no producer queues more than [`QUEUED_BATCHES`] batches.
//!
//! Outside the engine a run reads independent sources at the same time and builds
//! output lines and allocation entries on up to `workers` threads: the CPUs the
//! process may use, at most six (`workers` in the manifest; 1 means the run stays
//! on its thread). Each large file being read, and each streamed anchor being
//! decoded, may have one more thread feeding it. At most two chunks of lines per
//! worker wait to be written, each at most 512 lines of one batch. Sources read at
//! the same time share the `input_bytes` and `retained_bytes` budgets, workbooks
//! are expanded one at a time, and results, limits and diagnostics are those of
//! reading and writing in order. Every thread ends before the run returns.
//!
//! These budgets are admission choices, not a process RSS ceiling: the manifest
//! reports tracked engine reservations separately from measured peak RSS.
use crate::{
    cancel::Cancellation,
    engine::{RunReport, RunStatus, failed},
    model::*,
};
use serde_json::{Value as JsonValue, json};
use smol_str::ToSmolStr;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub(crate) const PARTITIONS: usize = 2;
pub(crate) const QUEUED_BATCHES: usize = 2;

/// Atomic memory reservation pool bounded by `limits.engine_bytes`, tracking
/// the run's peak reservation and whether a fallback join spilled to disk.
pub(crate) struct MemoryPool {
    limit: usize,
    used: AtomicUsize,
    peak: AtomicUsize,
    spilled: AtomicBool,
}

impl MemoryPool {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            spilled: AtomicBool::new(false),
        }
    }

    pub(crate) fn reserve(self: &Arc<Self>, consumer: &'static str) -> MemoryReservation {
        MemoryReservation {
            pool: self.clone(),
            consumer,
            size: AtomicUsize::new(0),
        }
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn available(&self) -> usize {
        self.limit.saturating_sub(self.used.load(Ordering::Acquire))
    }

    pub(crate) fn peak_reserved(&self) -> usize {
        self.peak.load(Ordering::Acquire)
    }

    pub(crate) fn mark_spilled(&self) {
        self.spilled.store(true, Ordering::Release);
    }

    pub(crate) fn spilled(&self) -> bool {
        self.spilled.load(Ordering::Acquire)
    }

    fn try_allocate(&self, consumer: &'static str, delta: usize) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let mut current = self.used.load(Ordering::Acquire);
        loop {
            let Some(next) = current.checked_add(delta).filter(|&n| n <= self.limit) else {
                return Err(Error::new(
                    "RESOURCE_LIMIT",
                    Phase::Execution,
                    format!(
                        "{consumer} reservation of {delta} bytes exceeds limits.engine_bytes ({})",
                        self.limit
                    ),
                ));
            };
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.peak.fetch_max(next, Ordering::AcqRel);
                    return Ok(());
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn allocate_unbounded(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let next = self
            .used
            .fetch_add(delta, Ordering::AcqRel)
            .saturating_add(delta);
        self.peak.fetch_max(next, Ordering::AcqRel);
    }

    fn release(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        self.used.fetch_sub(delta, Ordering::AcqRel);
    }
}

/// One consumer's tracked reservation against a [`MemoryPool`], freed on drop.
pub(crate) struct MemoryReservation {
    pool: Arc<MemoryPool>,
    consumer: &'static str,
    size: AtomicUsize,
}

impl MemoryReservation {
    pub(crate) fn try_grow(&self, delta: usize) -> Result<()> {
        self.pool.try_allocate(self.consumer, delta)?;
        self.size.fetch_add(delta, Ordering::AcqRel);
        Ok(())
    }

    pub(crate) fn try_resize(&self, target: usize) -> Result<()> {
        let current = self.size.load(Ordering::Acquire);
        if target > current {
            self.try_grow(target - current)
        } else {
            self.shrink(current - target);
            Ok(())
        }
    }

    pub(crate) fn resize(&self, target: usize) {
        let current = self.size.load(Ordering::Acquire);
        if target > current {
            let delta = target - current;
            self.pool.allocate_unbounded(delta);
            self.size.fetch_add(delta, Ordering::AcqRel);
        } else {
            self.shrink(current - target);
        }
    }

    pub(crate) fn shrink(&self, delta: usize) {
        let actual = delta.min(self.size.load(Ordering::Acquire));
        if actual == 0 {
            return;
        }
        self.size.fetch_sub(actual, Ordering::AcqRel);
        self.pool.release(actual);
    }

    pub(crate) fn free(&self) {
        let held = self.size.swap(0, Ordering::AcqRel);
        self.pool.release(held);
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        self.free();
    }
}

impl<T: Cancellation + ?Sized> Cancellation for &T {
    fn flag(&self) -> &AtomicBool {
        (**self).flag()
    }
    fn entered(&self, phase: crate::cancel::RunPhase) {
        (**self).entered(phase)
    }
}

pub(crate) fn engine_batch_rows(policy: &Policy) -> usize {
    policy.limits.batch_rows.max(1)
}
pub(crate) fn run_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
fn admission(policy: &Policy) -> serde_json::Value {
    json!({"active_runs_per_context":1,"partitions":PARTITIONS,"batch_rows":engine_batch_rows(policy),
        "queued_batches_per_producer":QUEUED_BATCHES,"producer_model":"pull","spill":false,
        "workers":crate::parallel::workers(),
        "line_chunk_rows":engine_batch_rows(policy).min(crate::engine::LINE_CHUNK),
        "queued_chunks_per_worker":crate::parallel::QUEUED_PER_WORKER})
}
/// The report for an attempt refused because the context already has an active run.
pub(crate) fn busy(policy: &Policy) -> RunReport {
    let mut report = failed(
        run_id(),
        Error::new(
            "RUN_BUSY",
            Phase::Admission,
            "execution context already has an active run",
        ),
        std::time::Instant::now(),
    );
    report.manifest["limits"] = json!(policy.limits);
    report.manifest["admission"] = admission(policy);
    report
}

/// Peak resident set size of this process, where the platform reports it.
#[cfg(not(windows))]
fn peak_rss() -> serde_json::Value {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                let kib = line.strip_prefix("VmHWM:")?.trim().strip_suffix("kB")?;
                kib.trim().parse::<u64>().ok()
            })
        })
        .map(|kib| {
            json!({"bytes":kib * 1024,"source":"/proc/self/status VmHWM",
                "scope":"process lifetime high-water mark; includes allocations outside run accounting"})
        })
        .unwrap_or_else(|| json!({"status":"unknown","reason":"peak RSS is not measurable here"}))
}

#[cfg(windows)]
fn peak_rss() -> serde_json::Value {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters = std::mem::MaybeUninit::<PROCESS_MEMORY_COUNTERS>::zeroed();
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            counters.as_mut_ptr(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok == 0 {
        return json!({"status":"unknown","reason":"peak RSS is not measurable here"});
    }
    let bytes = unsafe { counters.assume_init() }.PeakWorkingSetSize as u64;
    json!({"bytes":bytes,"source":"GetProcessMemoryInfo PeakWorkingSetSize",
        "scope":"process lifetime high-water mark; includes allocations outside run accounting"})
}

/// Byte count of a serialization without materializing it.
struct Counter(usize);
impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Measure serialized transport size without allocating a second copy of it.
pub(crate) fn serialized_size<T: serde::Serialize + ?Sized>(
    value: &T,
) -> serde_json::Result<usize> {
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

/// Compact JSON length of one evidence record, the unit of a Python evidence
/// batch's byte budget: `serde_json::to_string(value)?.len()` without building
/// the text. A record that cannot be measured is an error, never 0 bytes, so
/// the budget always holds. Only the Python binding batches evidence.
#[cfg(any(test, feature = "python"))]
pub(crate) fn evidence_size(value: &serde_json::Value) -> Result<usize> {
    measured(usize::try_from(json_size(value)))
}

/// A batch size, or the named error for a record that could not be measured.
#[cfg(any(test, feature = "python"))]
fn measured<E>(size: std::result::Result<usize, E>) -> Result<usize> {
    size.map_err(|_| {
        Error::new(
            "INTERNAL_ERROR",
            Phase::Python,
            "an evidence record could not be measured for its batch byte limit",
        )
        .with_check("budget")
    })
}

/// Compact JSON length. A tree owns its storage, and encoding expands it by
/// at most a constant factor, so u128 can hold the count even on 64-bit hosts.
#[inline]
fn json_size(value: &serde_json::Value) -> u128 {
    use serde_json::Value;
    match value {
        Value::Null | Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        // With arbitrary_precision, as_str is the text serde_json writes.
        Value::Number(number) => number.as_str().len() as u128,
        Value::String(text) => string_size(text),
        Value::Array(items) => container_size(items.len(), items.iter().map(json_size)),
        Value::Object(fields) => container_size(
            fields.len(),
            fields
                .iter()
                .map(|(key, item)| string_size(key) + 1 + json_size(item)),
        ),
    }
}

// A nonempty container has one fewer comma than children, plus two delimiters.
#[inline(never)]
fn container_size(len: usize, children: impl Iterator<Item = u128>) -> u128 {
    2 + len.saturating_sub(1) as u128 + children.sum::<u128>()
}

/// Extra bytes per encoded byte. This is also the cost table for string keys.
const ESCAPE_EXTRA: [u8; 256] = {
    let mut extra = [0; 256];
    let mut byte = 0;
    while byte < extra.len() {
        extra[byte] = match byte as u8 {
            b'"' | b'\\' | b'\x08' | b'\t' | b'\n' | b'\x0c' | b'\r' => 1,
            0..=0x1f => 5,
            _ => 0,
        };
        byte += 1;
    }
    extra
};

/// Quoted, escaped length of a JSON string as `serde_json` writes it.
#[inline]
pub(crate) fn string_size(text: &str) -> u128 {
    let bytes = text.as_bytes();
    let size = bytes.len() as u128 + 2;
    let Some(last) = bytes.last_chunk::<16>() else {
        return size + escape_extra(bytes) as u128;
    };
    let (blocks, tail) = bytes.as_chunks::<16>();
    let mut extra = 0u128;
    for block in blocks {
        if crate::json_string::escape_mask(block) != 0 {
            extra += escape_extra(block) as u128;
        }
    }
    // The last full block can overlap one already counted. Only its suffix
    // contributes to the tail, even when both blocks contain escapes.
    if !tail.is_empty() && crate::json_string::escape_mask(last) >> (16 - tail.len()) != 0 {
        extra += escape_extra(tail) as u128;
    }
    size + extra
}

/// Sum escape costs for one block or its shorter tail.
fn escape_extra(block: &[u8]) -> usize {
    block
        .iter()
        .map(|&byte| ESCAPE_EXTRA[byte as usize] as usize)
        .sum()
}

pub(crate) fn typed_map_size<'a>(
    len: usize,
    entries: impl Iterator<Item = (&'a String, impl Into<ValueRef<'a>>)>,
) -> u128 {
    container_size(
        len,
        entries.map(|(name, value)| {
            let value = match value.into() {
                ValueRef::Null => br#"{"kind":"null"}"#.len() as u128,
                ValueRef::Boolean(true) => br#"{"kind":"boolean","value":true}"#.len() as u128,
                ValueRef::Boolean(false) => br#"{"kind":"boolean","value":false}"#.len() as u128,
                ValueRef::Int64(value) => {
                    br#"{"kind":"int64","value":}"#.len() as u128 + string_size(value)
                }
                ValueRef::String(value) => {
                    br#"{"kind":"string","value":}"#.len() as u128 + string_size(value)
                }
                ValueRef::Decimal(value) => {
                    br#"{"kind":"decimal","value":}"#.len() as u128 + string_size(value)
                }
                ValueRef::Date(value) => {
                    br#"{"kind":"date","value":}"#.len() as u128 + string_size(value)
                }
                ValueRef::Timestamp(value) => {
                    br#"{"kind":"timestamp","value":}"#.len() as u128 + string_size(value)
                }
            };
            string_size(name) + 1 + value
        }),
    )
}

/// Size of the public JSON row representation, including original evidence.
pub(crate) fn row_json_size(row: &Row) -> usize {
    let raw = container_size(
        row.raw.len(),
        row.raw
            .iter()
            .map(|(name, value)| string_size(name) + 1 + json_size(value)),
    );
    row_json_size_with_originals(row, raw)
}

/// Size of a row whose originals have already been measured.
pub(crate) fn row_json_size_with_originals(row: &Row, raw: u128) -> usize {
    let fields = typed_map_size(row.fields.len(), row.fields.iter());
    let reference = &row.reference;
    let size =
        br#"{"fields":,"reference":{"source":,"binding":,"fingerprint":,"location":},"raw":}"#.len()
            as u128
            + fields
            + raw
            + string_size(&reference.source)
            + string_size(&reference.binding)
            + string_size(&reference.fingerprint)
            + string_size(&reference.location);
    usize::try_from(size).unwrap_or(usize::MAX)
}

/// Size of a typed result row in the public JSON transport.
pub(crate) fn result_row_size(row: &BTreeMap<String, Value>) -> usize {
    usize::try_from(typed_map_size(row.len(), row.iter())).unwrap_or(usize::MAX)
}

/// Typed schema shared by memory results and bundle tables.
/// Typed output columns shared by memory results, the manifest and `schema.json`,
/// including measure ownership and grain metadata from validation.
pub(crate) fn output_schema(recipe: &Recipe) -> serde_json::Map<String, serde_json::Value> {
    match crate::validation::output_schema(recipe) {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    }
}

/// Per-run cancellation and resource tracking passed through the executor.
pub(crate) struct RunControl<'a> {
    cancel: &'a dyn Cancellation,
    pool: Arc<MemoryPool>,
}
impl<'a> RunControl<'a> {
    pub(crate) fn new(cancel: &'a dyn Cancellation, policy: &Policy) -> Self {
        Self {
            cancel,
            pool: Arc::new(MemoryPool::new(policy.limits.engine_bytes)),
        }
    }
    pub(crate) fn cancel(&self) -> &dyn Cancellation {
        self.cancel
    }
    pub(crate) fn entered(&self, phase: crate::cancel::RunPhase) {
        self.cancel.entered(phase)
    }
    /// The run's engine pool: a tracked reservation budget shared by lookup
    /// indexes, temporal sweeps and the disk-backed fallback join.
    pub(crate) fn memory_pool(&self) -> Arc<MemoryPool> {
        self.pool.clone()
    }
    /// Record admission choices, budgets, tracked reservations and measured RSS.
    pub(crate) fn record(&self, report: &mut RunReport, recipe: &Recipe, policy: &Policy) {
        let manifest = &mut report.manifest;
        manifest["limits"] = json!(policy.limits);
        manifest["admission"] = admission(policy);
        manifest["engine_peak_reservation"] = json!({"peak_bytes":self.pool.peak_reserved(),
            "limit_bytes":self.pool.limit(),"spill":self.pool.spilled(),
            "scope":"tracked engine pool reservations; some engine allocations are untracked"});
        manifest["peak_rss"] = peak_rss();
        let rss_measured = manifest["peak_rss"].get("bytes").is_some();
        if let Some(unknown) = manifest["unknown_measurements"].as_array_mut() {
            unknown
                .retain(|m| m != "engine_peak_reservation" && (m != "peak_rss" || !rss_measured));
        }
        if report.status.finished() {
            manifest["schema"] = serde_json::Value::Object(output_schema(recipe));
        }
    }
}
impl std::ops::Deref for RunControl<'_> {
    type Target = AtomicBool;
    fn deref(&self) -> &AtomicBool {
        self.cancel.flag()
    }
}

const RECONCILIATION_COUNTS: [&str; 4] = [
    "population_rows",
    "resolved_rows",
    "unresolved_rows",
    "null_rows",
];
const RECONCILIATION_TOTALS: [&str; 3] =
    ["population_total", "comparable_total", "unresolved_total"];

/// Typed columns of the bundle's reconciliation table. Totals are exact decimal or
/// integer text, because one table holds columns of different scales.
fn reconciliation_schema() -> serde_json::Value {
    let mut columns = vec![
        json!({"name":"scope","type":{"kind":"string"}}),
        json!({"name":"column","type":{"kind":"string"}}),
    ];
    columns.extend(
        RECONCILIATION_COUNTS
            .iter()
            .map(|n| json!({"name":n,"type":{"kind":"int64"}})),
    );
    columns.extend(
        RECONCILIATION_TOTALS
            .iter()
            .map(|n| json!({"name":n,"type":{"kind":"string"},"nullable":true})),
    );
    json!({"columns": columns})
}

enum ReconciliationScope<'a> {
    Output(&'a str),
    Combined,
}

fn manifest_count(value: &JsonValue, path: impl FnOnce() -> String) -> Result<Value> {
    let number = value.as_u64().ok_or_else(|| {
        Error::new(
            "INTERNAL_ERROR",
            Phase::Delivery,
            format!("manifest count {} must be an unsigned integer", path()),
        )
    })?;
    Ok(Value::Int64 {
        value: number.to_smolstr(),
    })
}

fn write_scope_rows(
    emit: &mut impl FnMut(&BTreeMap<String, Value>) -> Result<()>,
    scope: ReconciliationScope<'_>,
    totals: &JsonValue,
) -> Result<()> {
    let Some(columns) = totals["columns"].as_object() else {
        return Ok(());
    };
    let scope_name = match scope {
        ReconciliationScope::Output(name) => name,
        ReconciliationScope::Combined => "combined",
    };
    let scope_path = || match scope {
        ReconciliationScope::Output(name) => format!("totals.by_output[{}]", json!(name)),
        ReconciliationScope::Combined => "totals.combined".into(),
    };
    let counts = &totals["rows"];
    let population_rows = manifest_count(&counts["population"], || {
        format!("{}.rows.population", scope_path())
    })?;
    let resolved_rows = manifest_count(&counts["resolved"], || {
        format!("{}.rows.resolved", scope_path())
    })?;
    let unresolved_rows = manifest_count(&counts["unresolved"], || {
        format!("{}.rows.unresolved", scope_path())
    })?;

    let text = |value: &JsonValue| match value {
        JsonValue::String(text) => Value::String { value: text.into() },
        _ => Value::Null,
    };
    let mut row = BTreeMap::from([
        (
            "scope".into(),
            Value::String {
                value: scope_name.into(),
            },
        ),
        ("population_rows".into(), population_rows),
        ("resolved_rows".into(), resolved_rows),
        ("unresolved_rows".into(), unresolved_rows),
    ]);
    for (column, sums) in columns {
        let null_rows = manifest_count(&sums["null_rows"], || {
            format!("{}.columns[{}].null_rows", scope_path(), json!(column))
        })?;
        row.insert(
            "column".into(),
            Value::String {
                value: column.into(),
            },
        );
        row.insert("null_rows".into(), null_rows);
        row.insert("population_total".into(), text(&sums["population"]));
        row.insert("comparable_total".into(), text(&sums["comparable"]));
        row.insert("unresolved_total".into(), text(&sums["unresolved"]));
        emit(&row)?;
    }
    Ok(())
}

/// One row per scope (an output, or `combined`) and numeric output column:
/// the manifest's full-population, comparable and unresolved totals as a table.
/// A null total means some line's value was null, so no complete total exists.
fn write_reconciliation(
    manifest: &JsonValue,
    mut emit: impl FnMut(&BTreeMap<String, Value>) -> Result<()>,
) -> Result<()> {
    if let Some(outputs) = manifest["totals"]["by_output"].as_object() {
        for (scope, totals) in outputs {
            write_scope_rows(&mut emit, ReconciliationScope::Output(scope), totals)?;
        }
    }
    write_scope_rows(
        &mut emit,
        ReconciliationScope::Combined,
        &manifest["totals"]["combined"],
    )
}

/// Record on a failed bundle run that nothing was published, and what cleanup did.
pub(crate) fn undelivered(
    report: &mut RunReport,
    cleanup: crate::sink::DeliveryCleanup,
    format: crate::sink::BundleFormat,
) {
    report.manifest["complete"] = json!(false);
    report.manifest["delivery"] = json!({"kind":"directory_bundle","encoding":format,
        "schema":"schema.json","status":report.status,"committed":false});
    report.manifest["cleanup"] = json!(cleanup);
}

/// Commit a successful run's staged bundle: the reconciliation table, the schema
/// and the complete-marker manifest. On failure the report records the delivery
/// outcome and cleanup evidence.
pub(crate) fn deliver(
    report: &mut RunReport,
    recipe: &Recipe,
    bundled: crate::results::Bundled<'_>,
    destination: &std::path::Path,
    control: &RunControl<'_>,
) {
    let delivering = std::time::Instant::now();
    let mut staged = bundled.staged;
    let mut schema = output_schema(recipe);
    for &kind in crate::results::Record::ALL {
        // Allocation and duplicate evidence exist only when a record does.
        if staged.tables.has(kind.table()) {
            schema.insert(kind.table().into(), crate::results::record_schema());
        }
    }
    schema.insert("_reconciliation".into(), reconciliation_schema());
    let schema = serde_json::Value::Object(schema);
    let reconciled = (|| -> Result<()> {
        let table = "_reconciliation";
        staged.begin(table, &schema)?;
        write_reconciliation(&report.manifest, |row| staged.tables.row(table, row))
    })();
    // A bundle cannot record its own size: bytes_written is added to the run
    // report only after commit, so it is neither present nor "unknown" inside.
    if let Some(manifest) = report.manifest.as_object_mut() {
        manifest.remove("bytes_written");
    }
    if let Some(unknown) = report.manifest["unknown_measurements"].as_array_mut() {
        unknown.retain(|m| m != "bytes_written");
    }
    let format = staged.tables.format;
    report.manifest["delivery"] = json!({"kind":"directory_bundle","encoding":format,
        "schema":"schema.json","status":"committed","committed":true});
    let published = match reconciled {
        Ok(()) => staged.commit(&schema, &report.manifest),
        Err(error) => Err(staged.fail(error)),
    };
    match published {
        Ok(published) => {
            // Like bytes_written, publication time is known only after commit,
            // so it is a separate key of the run report, absent from the bundle.
            report.manifest["delivery_us"] = json!(crate::adapters::micros(delivering));
            report.manifest["bytes_written"] = json!(published.bytes);
            report.manifest["bundle"] = json!(destination);
            report.manifest["cleanup"] = json!(published.cleanup);
            if control.load(std::sync::atomic::Ordering::Acquire) {
                report.manifest["post_commit"] = json!({"cancel_requested":true,
                    "effect":"none; the bundle was already committed"});
            }
        }
        Err(failure) => {
            report.status = if failure.error.code == "CANCELLED" {
                RunStatus::Cancelled
            } else {
                RunStatus::Failed
            }
            .into();
            undelivered(report, failure.cleanup, format);
            report.diagnostics.insert(0, failure.error);
        }
    }
}

/// An evidence record's batch size is its compact JSON length, measured by
/// `evidence_size` without building the text.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn samples() -> Vec<serde_json::Value> {
        let mut values = vec![
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(-1),
            json!(u64::MAX),
            json!(i64::MIN),
            json!(1.5),
            json!(-0.0),
            json!(1e300),
            json!(2.2250738585072014e-308),
            json!(0.1),
            json!(""),
            json!("plain"),
            json!("quote \" backslash \\ slash /"),
            json!("controls \u{0} \u{1} \u{8} \u{9} \u{a} \u{c} \u{d} \u{1f} \u{7f}"),
            json!("unicode é 漢字 🦀 \u{2028} \u{2029}"),
            json!([]),
            json!({}),
            json!([1, "a", [null, {}], {"k": []}]),
            json!({"": "", "a\"b": {"c\n": [1.25, -7, "x"]}}),
        ];
        values.push(json!({
            "original": {"amount": "0.00", "id": "00000"},
            "output": "lines_out",
            "reason": {"kind": "null"},
            "relationships": [],
            "source": {
                "binding": "binding:3470f8e8e7d4934d14553586cea450fe",
                "fingerprint": "94288a6353f170de718789f81be660cc9be6a3cd5f6cb1e8e9a010ca3164cdc5",
                "location": "/lines/0",
                "source": "lines"
            },
            "status": "matched"
        }));
        let long: String = (0..5000u32)
            .map(|i| {
                char::from_u32(if i % 7 == 0 { i % 32 } else { 32 + i % 90000 }).unwrap_or('?')
            })
            .collect();
        values.push(json!({ "long": long }));
        values
    }

    #[test]
    fn evidence_size_is_the_compact_json_length() {
        for value in samples() {
            let expected = serde_json::to_string(&value).unwrap().len();
            assert_eq!(evidence_size(&value).unwrap(), expected, "{value}");
        }
    }

    /// Time sizing evidence-shaped records (ignored; timing only).
    #[test]
    #[ignore]
    fn council_bench_evidence_size() {
        let records: Vec<serde_json::Value> = (0..200_000)
            .map(|i| {
                json!({
                    "original": {"amount": format!("{}.{:02}", i, i % 100), "id": format!("{i:05}"), "note": if i % 5 == 0 { "tab\there \"q\"" } else { "plain text value" }},
                    "output": "lines_out",
                    "reason": if i % 3 == 0 { json!({"kind": "null"}) } else { json!({"kind": "unmatched", "count": i, "share": 0.25 * f64::from(i % 9)}) },
                    "relationships": [{"id": "rel", "matched": i % 2 == 0, "keys": [format!("k{i}"), "x"]}],
                    "source": {
                        "binding": "binding:3470f8e8e7d4934d14553586cea450fe",
                        "fingerprint": "94288a6353f170de718789f81be660cc9be6a3cd5f6cb1e8e9a010ca3164cdc5",
                        "location": format!("/lines/{i}"),
                        "source": "lines"
                    },
                    "status": "matched"
                })
            })
            .collect();
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = records.iter().map(|r| evidence_size(r).unwrap()).sum();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH evidence_size_200k {best:.3} ms");
    }

    /// Every ASCII byte, alone and inside a run long enough to vectorize.
    #[test]
    fn evidence_size_escapes_every_ascii_byte() {
        for byte in 0..=0x7fu8 {
            let alone = char::from(byte).to_string();
            let run = format!("{}{alone}{}", "a".repeat(40), "é".repeat(20));
            for value in [json!(alone), json!({ run.clone(): [run] })] {
                let expected = serde_json::to_string(&value).unwrap().len();
                assert_eq!(evidence_size(&value).unwrap(), expected, "{byte:#x}");
            }
        }
    }

    #[test]
    fn evidence_size_matches_serde_json_at_each_byte_position() {
        const TEXT_LEN: usize = 47;
        for byte in 0..=u8::MAX {
            for position in 0..16 {
                let mut block = [b'a'; 16];
                block[position] = byte;
                assert_eq!(
                    crate::json_string::escape_mask(&block) != 0,
                    byte < 0x20 || byte == b'"' || byte == b'\\',
                    "byte {byte:#x} at block position {position}",
                );
            }

            // Embed each byte in a valid UTF-8 sequence where possible.
            let (encoded, width, offset) = match byte {
                0x00..=0x7f => ([byte, 0, 0, 0], 1, 0),
                0x80..=0xbf => ([0xc2, byte, 0, 0], 2, 1),
                0xc2..=0xdf => ([byte, 0x80, 0, 0], 2, 0),
                0xe0 => ([byte, 0xa0, 0x80, 0], 3, 0),
                0xe1..=0xef => ([byte, 0x80, 0x80, 0], 3, 0),
                0xf0 => ([byte, 0x90, 0x80, 0x80], 4, 0),
                0xf1..=0xf4 => ([byte, 0x80, 0x80, 0x80], 4, 0),
                _ => continue,
            };
            for start in 0..=TEXT_LEN - width {
                let mut bytes = [b'a'; TEXT_LEN];
                bytes[start..start + width].copy_from_slice(&encoded[..width]);
                let text = std::str::from_utf8(&bytes).unwrap();
                for value in [json!(text), json!({ text: null })] {
                    let expected = serde_json::to_string(&value).unwrap().len();
                    assert_eq!(
                        evidence_size(&value).unwrap(),
                        expected,
                        "byte {byte:#x} at position {} in {value}",
                        start + offset,
                    );
                }
            }
        }
    }

    #[test]
    fn evidence_size_preserves_arbitrary_precision_numbers() {
        let value: serde_json::Value = serde_json::from_str(
            "[-0.000,1E05432,12.34e-56789,343412345678910111213141516171819202122232425262728293034]",
        )
        .unwrap();
        assert_eq!(
            evidence_size(&value).unwrap(),
            serde_json::to_string(&value).unwrap().len(),
        );
    }

    /// A record whose serialization fails is a named error without its data,
    /// never a size of 0 that would slip past the batch byte limit.
    #[test]
    fn unmeasurable_record_is_an_error() {
        struct Refuses;
        impl serde::Serialize for Refuses {
            fn serialize<S: serde::Serializer>(
                &self,
                _: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                Err(<S::Error as serde::ser::Error>::custom("secret-value"))
            }
        }
        let error = measured(serialized_size(&Refuses)).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.phase.as_str()),
            ("INTERNAL_ERROR", "python")
        );
        assert!(!error.message.contains("secret-value"));
    }

    fn time_sizes(
        name: &str,
        records: &[serde_json::Value],
        size: &dyn Fn(&serde_json::Value) -> usize,
    ) {
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = records.iter().map(size).sum();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH {name} {best:.3} ms");
    }

    #[test]
    #[ignore]
    fn council_bench_evidence_size_extra() {
        let numbers: Vec<serde_json::Value> = (0..200_000u64)
            .map(|i| {
                let values: Vec<serde_json::Value> = (0..40u64)
                    .map(|j| {
                        if j % 2 == 0 {
                            json!((i * 40 + j) as f64 * 1.2345e-7)
                        } else {
                            json!(-((i * j) as i64))
                        }
                    })
                    .collect();
                json!({"id": i, "values": values, "s": "short"})
            })
            .collect();
        time_sizes("number_heavy_200k", &numbers, &|r| {
            evidence_size(r).unwrap()
        });
        let text: String = (0..2048).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let quote: String = (0..500).map(|i| (b'A' + (i % 26) as u8) as char).collect();
        let escapes: Vec<serde_json::Value> = (0..200_000usize)
            .map(|i| {
                let mut k = text.clone();
                k.replace_range((i * 7) % 2048..(i * 7) % 2048 + 1, "\n");
                let mut q = quote.clone();
                q.replace_range((i * 13) % 500..(i * 13) % 500 + 1, "\"");
                json!({"k": k, "q": q})
            })
            .collect();
        time_sizes("long_one_escape_200k", &escapes, &|r| {
            evidence_size(r).unwrap()
        });
        let rows: Vec<serde_json::Value> = (0..400_000usize)
            .map(|i| json!({"id": format!("{i:06}"), "amount": format!("{}.{:02}", i, i % 100), "supplier": "ACME", "qty": "3"}))
            .collect();
        time_sizes("adapter_serialized_size_400k", &rows, &|r| {
            serialized_size(r).unwrap()
        });
    }

    fn reconciliation(manifest: &JsonValue) -> Result<crate::engine::Table> {
        let mut rows = Vec::new();
        write_reconciliation(manifest, |row| {
            rows.push(row.clone());
            Ok(())
        })?;
        Ok(rows)
    }

    fn count_reconciliation_rows(manifest: &JsonValue) -> usize {
        let mut count = 0;
        write_reconciliation(manifest, |row| {
            std::hint::black_box(row);
            count += 1;
            Ok(())
        })
        .unwrap();
        count
    }

    /// A manifest with two scopes and two numeric columns each.
    fn reconciliation_manifest() -> serde_json::Value {
        let scope = json!({
            "rows": {"population": 3, "resolved": 2, "unresolved": 1},
            "columns": {
                "count": {"population": "-21", "comparable": "-14", "unresolved": "-7", "null_rows": 0},
                "expected": {"population": null, "comparable": "4.50", "unresolved": null, "null_rows": 1}
            }
        });
        json!({"totals": {"by_output": {"review": scope.clone()}, "combined": scope}})
    }

    #[test]
    fn reconciliation_copies_manifest_counts() {
        let rows = reconciliation(&reconciliation_manifest()).unwrap();
        assert_eq!(rows.len(), 4);
        let count = |row: &BTreeMap<String, Value>, key: &str| match &row[key] {
            Value::Int64 { value } => value.clone(),
            other => panic!("{key}: {other:?}"),
        };
        for row in &rows {
            assert_eq!(count(row, "population_rows"), "3");
            assert_eq!(count(row, "resolved_rows"), "2");
            assert_eq!(count(row, "unresolved_rows"), "1");
        }
        let expected = rows
            .iter()
            .find(|r| {
                r["column"]
                    == Value::String {
                        value: "expected".into(),
                    }
            })
            .unwrap();
        assert_eq!(count(expected, "null_rows"), "1");
        assert_eq!(expected["population_total"], Value::Null);
    }

    #[test]
    fn missing_or_malformed_manifest_count_is_a_named_error() {
        let fields: [(&[&str], &str); 4] = [
            (&["totals", "combined", "rows", "population"], "population"),
            (
                &["totals", "by_output", "review", "rows", "resolved"],
                "resolved",
            ),
            (&["totals", "combined", "rows", "unresolved"], "unresolved"),
            (
                &[
                    "totals",
                    "by_output",
                    "review",
                    "columns",
                    "count",
                    "null_rows",
                ],
                "null_rows",
            ),
        ];
        let corruptions = [
            None,
            Some(json!(null)),
            Some(json!("2")),
            Some(json!(-1)),
            Some(json!(1.5)),
        ];
        for (path, field) in fields {
            for corruption in &corruptions {
                let mut manifest = reconciliation_manifest();
                let (last, parents) = path.split_last().unwrap();
                let mut parent = &mut manifest;
                for key in parents {
                    parent = &mut parent[*key];
                }
                let parent = parent.as_object_mut().unwrap();
                match corruption {
                    None => {
                        parent.remove(*last);
                    }
                    Some(value) => {
                        parent.insert(last.to_string(), value.clone());
                    }
                }
                let error = reconciliation(&manifest).expect_err(&format!(
                    "{path:?} = {corruption:?} must not become a count"
                ));
                assert!(!error.code.is_empty());
                assert!(
                    error.message.contains(field),
                    "{path:?} = {corruption:?}: {}",
                    error.message
                );
            }
        }
    }

    /// Valid manifests keep producing exactly these rows, in this order.
    #[test]
    fn reconciliation_rows_follow_manifest_order() {
        let rows = reconciliation(&reconciliation_manifest()).unwrap();
        let text = |value: &str| Value::String {
            value: value.into(),
        };
        let int = |value: &str| Value::Int64 {
            value: value.into(),
        };
        let row = |scope: &str, column: &str, null_rows: &str, totals: [Value; 3]| {
            let [population, comparable, unresolved] = totals;
            BTreeMap::from([
                ("scope".to_string(), text(scope)),
                ("column".into(), text(column)),
                ("population_rows".into(), int("3")),
                ("resolved_rows".into(), int("2")),
                ("unresolved_rows".into(), int("1")),
                ("null_rows".into(), int(null_rows)),
                ("population_total".into(), population),
                ("comparable_total".into(), comparable),
                ("unresolved_total".into(), unresolved),
            ])
        };
        let count = || [text("-21"), text("-14"), text("-7")];
        let expected = || [Value::Null, text("4.50"), Value::Null];
        assert_eq!(
            rows,
            vec![
                row("review", "count", "0", count()),
                row("review", "expected", "1", expected()),
                row("combined", "count", "0", count()),
                row("combined", "expected", "1", expected()),
            ]
        );
    }

    #[test]
    fn reconciliation_count_path_quotes_names_as_json() {
        let column = "amount\"\n\\\u{1f}";
        let scope = json!({
            "rows": {"population": 3, "resolved": 2, "unresolved": 1},
            "columns": {(column): {"null_rows": "private count"}}
        });
        for (totals, path) in [
            (
                json!({"by_output": {"combined": scope}}),
                r#"totals.by_output["combined"].columns["amount\"\n\\\u001f"].null_rows"#,
            ),
            (
                json!({"combined": scope}),
                r#"totals.combined.columns["amount\"\n\\\u001f"].null_rows"#,
            ),
            (
                json!({"by_output": {"review\u{8}": scope}}),
                r#"totals.by_output["review\b"].columns["amount\"\n\\\u001f"].null_rows"#,
            ),
        ] {
            let error = reconciliation(&json!({"totals": totals})).unwrap_err();
            assert_eq!(error.code, "INTERNAL_ERROR");
            assert_eq!(error.phase, Phase::Delivery);
            assert_eq!(
                error.message,
                format!("manifest count {path} must be an unsigned integer")
            );
        }
    }

    #[test]
    fn reconciliation_count_error_aborts_bundle_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("bundle");
        let policy: Policy = serde_json::from_value(json!({
            "allowed_read_roots": [], "allowed_output_roots": [dir.path()]
        }))
        .unwrap();
        let recipe: Recipe = serde_json::from_value(json!({
            "format_version": "0.1", "name": "delivery test", "sources": [], "outputs": []
        }))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let staged = crate::sink::Staged::open(&destination, &policy, control.cancel()).unwrap();
        let bundled = crate::results::Bundled::new(staged, json!({}));
        let mut report = RunReport {
            run_id: "reconciliation-test".into(),
            status: RunStatus::Succeeded,
            tables: BTreeMap::new(),
            evidence: vec![],
            candidate_evidence: vec![],
            detail_evidence: vec![],
            allocation_evidence: vec![],
            duplicate_evidence: vec![],
            diagnostics: vec![],
            manifest: reconciliation_manifest(),
        };
        report.manifest["totals"]["by_output"]["review"]["columns"]["count"]["null_rows"] =
            json!("private");

        deliver(&mut report, &recipe, bundled, &destination, &control);

        assert_eq!(report.status, RunStatus::Failed);
        assert_eq!(report.manifest["delivery"]["committed"], false);
        assert_eq!(report.manifest["complete"], false);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        let error = &report.diagnostics[0];
        assert_eq!(error.code, "INTERNAL_ERROR");
        assert_eq!(error.phase, Phase::Delivery);
        assert_eq!(
            error.message,
            r#"manifest count totals.by_output["review"].columns["count"].null_rows must be an unsigned integer"#
        );
    }

    /// Run: cargo test --release --lib council_bench_reconciliation -- --ignored --nocapture
    #[test]
    #[ignore]
    fn council_bench_reconciliation() {
        let columns: serde_json::Map<String, serde_json::Value> = (0..40)
            .map(|c| {
                (
                    format!("amount_{c:02}"),
                    json!({"population": format!("{c}12345.67"), "comparable": "100.5", "unresolved": null, "null_rows": c}),
                )
            })
            .collect();
        let scope = json!({"rows": {"population": 1_000_000, "resolved": 999_000, "unresolved": 1_000}, "columns": columns});
        let by_output: serde_json::Map<String, serde_json::Value> = (0..50)
            .map(|o| (format!("output_{o:02}"), scope.clone()))
            .collect();
        let manifest = json!({"totals": {"by_output": by_output, "combined": scope}});
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            for _ in 0..100 {
                total += count_reconciliation_rows(&manifest);
            }
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH reconciliation_51x40_x100 {best:.3} ms");
    }

    #[test]
    #[ignore]
    fn council_bench_reconciliation_extra() {
        let shape = |scopes: usize, columns: usize| {
            let cols: serde_json::Map<String, serde_json::Value> = (0..columns)
                .map(|c| (format!("amount_{c:05}"), json!({"population": "1.5", "comparable": "1", "unresolved": null, "null_rows": c})))
                .collect();
            let scope = json!({"rows": {"population": 10, "resolved": 9, "unresolved": 1}, "columns": cols});
            let by_output: serde_json::Map<String, serde_json::Value> = (0..scopes)
                .map(|o| (format!("output_{o:05}"), scope.clone()))
                .collect();
            json!({"totals": {"by_output": by_output, "combined": scope}})
        };
        for (name, manifest) in [
            ("one_scope_10k_columns_x20", shape(0, 10_000)),
            ("5k_scopes_one_column_x20", shape(5_000, 1)),
        ] {
            let mut best = f64::INFINITY;
            let mut total = 0usize;
            for _ in 0..5 {
                let t = std::time::Instant::now();
                for _ in 0..20 {
                    total += count_reconciliation_rows(&manifest);
                }
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            assert!(total > 0);
            println!("COUNCIL_BENCH {name} {best:.3} ms");
        }
    }

    #[test]
    fn evidence_size_matches_serde_json_across_boundaries() {
        let check_all = |value: &serde_json::Value, label: &str| {
            let expected = serde_json::to_string(value).unwrap().len();
            assert_eq!(evidence_size(value).unwrap(), expected, "{label}");
        };

        for value in samples() {
            check_all(&value, "sample");
        }

        // Every length 0..=260 with plain ASCII, all-quote, all-control, and escapes at edges.
        let special_bytes = [b'"', b'\\', b'\n', b'\t', b'\x00', b'\x0b', b'\x1f'];
        for len in 0..=260usize {
            let plain = "a".repeat(len);
            check_all(&json!(plain), &format!("plain len={len}"));
            check_all(
                &json!({ plain.clone(): plain }),
                &format!("plain_obj len={len}"),
            );

            let dense: String = (0..len)
                .map(|i| char::from(special_bytes[i % special_bytes.len()]))
                .collect();
            check_all(&json!(dense), &format!("dense len={len}"));

            let controls: String = (0..len).map(|i| char::from((i % 32) as u8)).collect();
            check_all(&json!(controls), &format!("controls len={len}"));

            if len > 0 {
                for &esc in &special_bytes {
                    for pos in [0, len / 2, len - 1] {
                        let mut bytes = vec![b'x'; len];
                        bytes[pos] = esc;
                        let s = std::str::from_utf8(&bytes).unwrap();
                        check_all(&json!(s), &format!("one esc={esc:#x} len={len} pos={pos}"));
                    }
                }
            }
        }

        // Long strings with dense escapes and multibyte UTF-8.
        for len in [1600, 1631, 1632, 1633, 3500] {
            let controls: String = (0..len).map(|i| char::from((i % 32) as u8)).collect();
            check_all(&json!({"ctrl": controls}), &format!("long_ctrl len={len}"));
            let zeros = "\0".repeat(len);
            check_all(&json!({"zeros": zeros}), &format!("long_zeros len={len}"));
            let cjk: String = "日本語漢字中文".chars().cycle().take(len / 3 + 1).collect();
            check_all(&json!({"cjk": cjk}), &format!("long_cjk len={len}"));
        }
    }

    #[test]
    fn reconciliation_handles_u64_boundaries_and_nonstandard_objects() {
        let u64_max_manifest: JsonValue = serde_json::from_str(
            r#"{
                "totals": {
                    "extra": true,
                    "by_output": {
                        "skipped_missing_columns": {"rows": {"population": "ignored"}},
                        "empty_columns": {
                            "extra": 1,
                            "rows": {"population": 0, "resolved": 9, "unresolved": 10, "extra": 2},
                            "columns": {}
                        },
                        "boundaries": {
                            "extra": 1,
                            "rows": {
                                "population": 9999999999999999999,
                                "resolved": 10000000000000000000,
                                "unresolved": 18446744073709551615,
                                "extra": 2
                            },
                            "columns": {
                                "wide": {
                                    "null_rows": 18446744073709551615,
                                    "population": "100.00",
                                    "comparable": 42,
                                    "unresolved": "-5.25",
                                    "extra": "ignored"
                                },
                                "sparse": {
                                    "null_rows": 0
                                }
                            }
                        }
                    },
                    "combined": {
                        "rows": {"population": 1, "resolved": 1, "unresolved": 0},
                        "columns": {
                            "only": {"null_rows": 0, "population": "1", "comparable": "1", "unresolved": "0"}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let rows = reconciliation(&u64_max_manifest).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0]["scope"],
            Value::String {
                value: "boundaries".into()
            }
        );
        assert_eq!(
            rows[0]["column"],
            Value::String {
                value: "sparse".into()
            }
        );
        assert_eq!(
            rows[0]["population_rows"],
            Value::Int64 {
                value: "9999999999999999999".into()
            }
        );
        assert_eq!(
            rows[0]["resolved_rows"],
            Value::Int64 {
                value: "10000000000000000000".into()
            }
        );
        assert_eq!(
            rows[0]["unresolved_rows"],
            Value::Int64 {
                value: "18446744073709551615".into()
            }
        );
        assert_eq!(rows[0]["null_rows"], Value::Int64 { value: "0".into() });
        assert_eq!(rows[0]["population_total"], Value::Null);
        assert_eq!(rows[0]["comparable_total"], Value::Null);
        assert_eq!(rows[0]["unresolved_total"], Value::Null);

        assert_eq!(
            rows[1]["column"],
            Value::String {
                value: "wide".into()
            }
        );
        assert_eq!(
            rows[1]["null_rows"],
            Value::Int64 {
                value: "18446744073709551615".into()
            }
        );
        assert_eq!(
            rows[1]["population_total"],
            Value::String {
                value: "100.00".into()
            }
        );
        assert_eq!(rows[1]["comparable_total"], Value::Null);
        assert_eq!(
            rows[1]["unresolved_total"],
            Value::String {
                value: "-5.25".into()
            }
        );

        assert_eq!(
            rows[2]["scope"],
            Value::String {
                value: "combined".into()
            }
        );
        assert_eq!(
            rows[2]["unresolved_total"],
            Value::String { value: "0".into() }
        );

        // u64::MAX + 1 must fail with INTERNAL_ERROR and must not leak the bad value.
        let overflow: JsonValue = serde_json::from_str(
            r#"{
                "totals": {
                    "combined": {
                        "rows": {"population": 18446744073709551616, "resolved": 0, "unresolved": 0},
                        "columns": {"c": {"null_rows": 0}}
                    }
                }
            }"#,
        )
        .unwrap();
        let err = reconciliation(&overflow).unwrap_err();
        assert_eq!(err.code, "INTERNAL_ERROR");
        assert_eq!(err.phase, Phase::Delivery);
        assert_eq!(
            err.message,
            "manifest count totals.combined.rows.population must be an unsigned integer"
        );

        // Empty columns object still validates row counts.
        let bad_empty_cols = json!({
            "totals": {
                "combined": {
                    "rows": {"population": "bad", "resolved": 0, "unresolved": 0},
                    "columns": {}
                }
            }
        });
        let err = reconciliation(&bad_empty_cols).unwrap_err();
        assert_eq!(
            err.message,
            "manifest count totals.combined.rows.population must be an unsigned integer"
        );

        // Non-object column summary fails on null_rows.
        let bad_sums = json!({
            "totals": {
                "combined": {
                    "rows": {"population": 1, "resolved": 1, "unresolved": 0},
                    "columns": {"c": null}
                }
            }
        });
        let err = reconciliation(&bad_sums).unwrap_err();
        assert_eq!(
            err.message,
            r#"manifest count totals.combined.columns["c"].null_rows must be an unsigned integer"#
        );
    }
}
