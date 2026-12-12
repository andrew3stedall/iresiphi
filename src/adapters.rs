//! Read the files a recipe's sources are bound to, and keep where every record came
//! from. `files` opens a file, `json`, `csv`, `xlsx` and `sqlite` decode it, and
//! `rows`, `key_records` and `targets` hold what the run keeps of it.
mod batches;
mod bindings;
mod budgets;
mod collector;
mod csv;
mod decimal_text;
mod decode;
mod files;
mod identities;
mod inspect;
mod json;
mod json_records;
mod key_records;
mod loading;
mod materialize;
mod rows;
mod snapshots;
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

pub use batches::{AdapterBatch, SourceBatches, read_batches};
pub use inspect::{inspect_schemas, inspect_schemas_with_cancel};
pub use materialize::{read_sources, read_sources_observed};
pub use values::plain_value;
pub(crate) use {
    bindings::adapter_capabilities,
    files::unreadable,
    materialize::{Retention, read_for_run},
    snapshots::nested_owners,
    streams::Streams,
    values::{blank_row, projected_names},
};

use crate::model::{Error, Result};
use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
};

fn err(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, "source", message)
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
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
    pub adapter: String,
    #[serde(default)]
    pub capabilities: serde_json::Value,
    pub binding: String,
    pub fingerprint: String,
    pub bytes_read: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_read: Vec<String>,
    /// Records in the source. Under a pushed predicate this still counts every
    /// record of the table; `scanned_rows` counts those that were read.
    pub rows: usize,
    /// Records that crossed into the executor, when a predicate was planned
    /// for this source's scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_rows: Option<usize>,
    /// Where the planned predicate ran, and what the source-side checks covered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<serde_json::Value>,
    /// Opening, reading and fingerprinting the bytes, in microseconds.
    #[serde(default)]
    pub access_us: u64,
    /// Decoding the bytes into typed, identity-checked observations.
    #[serde(default)]
    pub parse_us: u64,
    /// Converting the observations to typed Arrow batches and back.
    #[serde(default)]
    pub conversion_us: u64,
    /// Present when the executor streamed this source as an output anchor: the
    /// fields it held of each record and how many times it read the source
    /// (docs/spec/slice-7.md, phase 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<serde_json::Value>,
    /// Present when this relationship target exceeded `limits.target_bytes`: the
    /// fields it held of each record and where its records were read again
    /// (docs/spec/slice-7.md, phase 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spilled: Option<serde_json::Value>,
    /// Present when the source was read only for a population's periods: the
    /// number of distinct periods each field gave (docs/spec/slice-7.md,
    /// phase 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub periods: Option<serde_json::Value>,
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
