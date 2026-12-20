//! What a result directory is on every platform: the names of its files, the text of a
//! value, the limit on its size, and what a delivery reports. `sink.rs` and
//! `sink_windows.rs` create the directory, and `bundle_reader.rs` reads it.
use crate::{
    cancel::Cancellation,
    model::{Error, Phase, Policy, Result, Value},
    sink::Staged,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub(crate) const SCHEMA_FILE: &str = "schema.json";
pub(crate) const MANIFEST_FILE: &str = "manifest.json";

pub(crate) fn fail(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, Phase::Delivery, message)
}

pub(crate) fn io_error(error: std::io::Error) -> Error {
    fail("OUTPUT_IO", error.to_string())
}

/// Whether `directory` is absolute and has no `.` or `..` in it.
pub(crate) fn lexical(directory: &Path) -> bool {
    directory.is_absolute()
        && !directory
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

/// Whether the policy lets a run write below `directory`.
pub(crate) fn under_output_root(directory: &Path, policy: &Policy) -> bool {
    policy.allowed_output_roots.iter().any(|root| {
        root.is_absolute()
            && directory.starts_with(root)
            && !root.components().any(|c| matches!(c, Component::ParentDir))
    })
}

/// Only files a stage itself creates; anything else marks a directory as not ours.
/// A table is written as `part-<n>.csv` and named `table-<n>.csv` at commit.
pub(crate) fn bundle_file_name(bytes: &[u8]) -> bool {
    bytes == SCHEMA_FILE.as_bytes()
        || bytes == MANIFEST_FILE.as_bytes()
        || [&b"table-"[..], &b"part-"[..]].iter().any(|prefix| {
            bytes
                .strip_prefix(*prefix)
                .and_then(|name| {
                    [b".csv".as_slice(), b".parquet", b".arrow"]
                        .iter()
                        .find_map(|suffix| name.strip_suffix(*suffix))
                })
                .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
        })
}

/// A path that could not be removed, with the operating-system error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Leftover {
    pub path: PathBuf,
    pub error: String,
}

/// Cleanup evidence for one delivery attempt, recorded in the run manifest.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DeliveryCleanup {
    /// The run-owned staging directory, if one was created.
    pub staging: Option<PathBuf>,
    /// The staging directory became the committed bundle.
    pub committed: bool,
    /// Owned paths that could not be removed after failure or cancellation.
    pub leftovers: Vec<Leftover>,
}

#[derive(Debug, Clone)]
pub struct Published {
    pub bytes: usize,
    pub cleanup: DeliveryCleanup,
}

#[derive(Debug, Clone)]
pub struct DeliveryFailure {
    pub error: Error,
    pub cleanup: DeliveryCleanup,
}

/// Every file of one bundle shares `limits.output_bytes`. Evidence rows move
/// from pending to written as their chunk reaches the file.
pub(crate) struct BudgetWriter<'a> {
    pub(crate) file: File,
    pub(crate) total: Arc<AtomicUsize>,
    pub(crate) pending_evidence: Arc<AtomicUsize>,
    pub(crate) limit: usize,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) evidence: bool,
}

impl Write for BudgetWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(std::io::Error::other("CANCELLED"));
        }
        let total = self.total.load(Ordering::Relaxed);
        let pending = self.pending_evidence.load(Ordering::Relaxed);
        let remaining = if self.evidence {
            pending.min(self.limit.saturating_sub(total))
        } else {
            self.limit.saturating_sub(total).saturating_sub(pending)
        };
        if bytes.len() > remaining {
            return Err(std::io::Error::other("RESOURCE_LIMIT"));
        }
        let count = self.file.write(bytes)?;
        self.total.store(total + count, Ordering::Relaxed);
        if self.evidence {
            self.pending_evidence
                .store(pending - count, Ordering::Relaxed);
        }
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

pub(crate) fn writer_error(message: String) -> Error {
    let code = if message.contains("CANCELLED") {
        "CANCELLED"
    } else if message.contains("RESOURCE_LIMIT") {
        "RESOURCE_LIMIT"
    } else {
        "OUTPUT_IO"
    };
    fail(code, message)
}

/// CSV text for one value: `\N` is null and a leading backslash on any non-null
/// representation is doubled, so empty text and literal `\N` stay distinct.
pub(crate) fn csv_text(value: &Value) -> String {
    let mut text = Vec::new();
    push_csv_text(&mut text, value);
    String::from_utf8(text).expect("CSV text of a value is UTF-8")
}

/// Append [`csv_text`] of `value` to `into`.
pub(crate) fn push_csv_text(into: &mut Vec<u8>, value: &Value) {
    let text = match value {
        Value::Null => return into.extend_from_slice(b"\\N"),
        Value::Boolean { value: true } => "true",
        Value::Boolean { value: false } => "false",
        Value::Int64 { value }
        | Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Date { value }
        | Value::Timestamp { value } => value,
    };
    if text.starts_with('\\') {
        into.push(b'\\');
    }
    into.extend_from_slice(text.as_bytes());
}

pub(crate) fn schema_columns(schema: &serde_json::Value, table: &str) -> Result<Vec<String>> {
    schema
        .get(table)
        .and_then(|table| table.get("columns"))
        .and_then(|columns| columns.as_array())
        .ok_or_else(|| {
            fail(
                "INVALID_SCHEMA",
                format!("missing columns for output {table}"),
            )
        })?
        .iter()
        .map(|column| {
            column
                .get("name")
                .and_then(|name| name.as_str())
                .map(str::to_owned)
                .ok_or_else(|| fail("INVALID_SCHEMA", "column lacks a name"))
        })
        .collect()
}

/// Diagnostic context naming the staging paths cleanup could not remove.
pub(crate) fn leftover_context(cleanup: &DeliveryCleanup) -> String {
    format!(
        "cleanup left: {}",
        cleanup
            .leftovers
            .iter()
            .map(|l| format!("{} ({})", l.path.display(), l.error))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

/// Publishes escaped CSV tables, the caller-provided complete type schema and a
/// complete-marker manifest as one bundle at a NEW `destination`.
///
/// Cancellation is honoured until the no-replace rename. After a successful rename
/// the run is committed: no cancellation check follows, and a failure while
/// reporting (including a panic in [`Cancellation::entered`]) leaves the complete
/// bundle, whose manifest carries the run ID.
pub fn publish_bundle(
    destination: &Path,
    policy: &Policy,
    tables: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    schema: &serde_json::Value,
    manifest: &serde_json::Value,
    cancel: &dyn Cancellation,
) -> std::result::Result<Published, DeliveryFailure> {
    let mut staged =
        Staged::open(destination, policy, cancel).map_err(|error| DeliveryFailure {
            error,
            cleanup: DeliveryCleanup::default(),
        })?;
    let written = (|| -> Result<()> {
        staged.start()?;
        for (table, rows) in tables {
            staged.begin(table, schema)?;
            for row in rows {
                staged.row(table, row)?;
            }
        }
        Ok(())
    })();
    match written {
        Ok(()) => staged.commit(schema, manifest),
        Err(error) => Err(staged.fail(error)),
    }
}

/// A staging-shaped entry that explicit cleanup left in place, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StagingCleanup {
    pub removed: Vec<PathBuf>,
    pub skipped: Vec<Skipped>,
    pub leftovers: Vec<Leftover>,
}
