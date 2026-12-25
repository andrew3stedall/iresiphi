//! Read the files a recipe's sources are bound to, and keep where every record came
//! from. `files` opens a file, `json`, `ndjson`, `csv`, `xlsx`, `sqlite` and `columnar` decode it, and
//! `rows`, `key_records` and `targets` hold what the run keeps of it.
mod bindings;
mod budgets;
mod by_column;
pub(crate) mod cloud_auth;
pub(crate) mod cloud_store;
mod collector;
mod columnar;
mod columnar_ipc;
mod contents;
mod contents_table;
mod csv;
mod csv_settings;
mod decode;
mod encodings;
mod files;
mod formats;
mod identities;
mod json;
mod json_records;
mod key_records;
pub(crate) use key_records::PeriodInterval;
mod leave_out;
mod loading;
mod materialize;
mod ndjson;
mod postgres;
mod readings;
mod rows;
mod schemas;
mod snapshots;
#[cfg(feature = "snowflake")]
mod snowflake;
mod sqlite;
mod store;
mod streams;
mod targets;
mod values;
mod xlsx;
mod xlsx_inline;
mod xlsx_package;
mod xlsx_settings;
mod xlsx_values;

pub use contents::{Contents, inspect, inspect_with_cancel};
pub use contents_table::{ColumnContents, KeyContents, Note, TableContents};
pub use materialize::{read_sources, read_sources_observed};
pub use readings::{Nearly, Reading, Stored};
pub use schemas::{inspect_schemas, inspect_schemas_with_cancel};
pub(crate) use store::{read_exact_at, spill_directory, spill_file, spill_write_error};
pub use values::plain_value;
pub(crate) use {
    bindings::{adapter_capabilities, declared_format, declared_format_in_words},
    files::{own_root, unreadable},
    materialize::{Late, Retention, read_for_run},
    snapshots::{document_keys, nested_owners},
    streams::Streams,
    values::{blank_row, projected_names},
};

use crate::model::{Adapter, Error, Phase, Result};
use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
};

fn err(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, Phase::Source, message)
}
pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(err("CANCELLED", "source read cancelled"))
    } else {
        Ok(())
    }
}
fn io_error(e: impl fmt::Display) -> Error {
    err("SOURCE_ACCESS", e.to_string())
}

/// What one run actually read for a source: its safe (path-free) binding identity,
/// the fingerprint of the bytes read, the byte count and the admitted row count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SourceRead {
    pub adapter: Adapter,
    #[serde(default)]
    pub capabilities: serde_json::Value,
    pub binding: String,
    /// How the file is written, where its binding says so: the format of each date and
    /// number field, and of a CSV file what its settings declare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<serde_json::Value>,
    /// SHA-256 of the file. Of several files it is taken over their fingerprints, one
    /// after another, and `files` has each.
    pub fingerprint: String,
    pub bytes_read: usize,
    /// Each file of a source that has several, in the order of its binding. The
    /// location of a record names the file by its place here, counted from 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRead>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_read: Vec<String>,
    /// Records in the source. Under a pushed predicate this still counts every
    /// record of the table; `scanned_rows` counts those that were read.
    pub rows: usize,
    /// Rows that were not read as records, when the binding declares any to leave out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<usize>,
    /// Records that crossed into the executor, when a predicate was planned
    /// for this source's scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_rows: Option<usize>,
    /// Where the planned predicate ran, and what the source-side checks covered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<serde_json::Value>,
    /// Opening, reading and fingerprinting the bytes, in microseconds. A large file is
    /// fingerprinted while the run goes on, which is not part of this.
    #[serde(default)]
    pub access_us: u64,
    /// Decoding the bytes into typed, identity-checked observations.
    #[serde(default)]
    pub parse_us: u64,
    /// Present when the executor streamed this source as an output anchor: the
    /// fields it held of each record and how many times it read the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<serde_json::Value>,
    /// Present when this relationship target exceeded `limits.target_bytes`:
    /// the fields it held of each record and where its records were read again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spilled: Option<serde_json::Value>,
    /// Present when the source is held by column: every record, decoded once. It is then
    /// neither streamed nor spilled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_column: Option<serde_json::Value>,
    /// Present when the source was read only for a population's periods: the
    /// number of distinct periods each field gave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub periods: Option<serde_json::Value>,
    /// Connector-specific remote metadata (e.g., query IDs, Delta table versions,
    /// cloud object ETags, or Time Travel timestamps), never containing credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<serde_json::Value>,
}

/// What was read of one file of a source that has several.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileRead {
    pub fingerprint: String,
    pub bytes_read: usize,
    pub rows: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<usize>,
}

/// Microseconds elapsed since `started`, saturating.
pub(crate) fn micros(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Attribute a diagnostic to the source being read unless it already names one.
fn tag_source(mut e: Error, source: &str) -> Error {
    if e.subject.is_none() {
        e.subject = Some(format!("source:{source}"));
    }
    e
}
