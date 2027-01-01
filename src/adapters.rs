//! Read the files a recipe's sources are bound to, and keep where every record came
//! from. `by_column` reads what large files mostly are straight into columns. For anything
//! else `files` opens a file, `json`, `ndjson`, `csv`, `xlsx`, `sqlite` and `columnar` decode
//! it one record at a time, and `column_rows` puts the records into columns.
mod bindings;
mod budgets;
mod by_column;
pub(crate) mod cloud_auth;
pub(crate) mod cloud_store;
mod column_rows;
mod columnar;
mod columnar_ipc;
mod contents;
mod contents_pages;
mod contents_table;
mod csv;
mod csv_settings;
mod encodings;
mod files;
mod formats;
mod identities;
mod json;
mod label_settings;
mod leave_out;
mod loading;
mod materialize;
mod ndjson;
mod page_area;
mod parquet_int96;
mod pdf_settings;
mod postgres;
#[cfg(test)]
mod reader_cases;
mod readings;
mod schemas;
mod snapshots;
#[cfg(feature = "snowflake")]
mod snowflake;
mod sqlite;
mod table_settings;
mod values;
mod xlsx;
mod xlsx_package;
mod xlsx_place;
mod xlsx_settings;
mod xlsx_values;

#[cfg(test)]
pub(crate) use column_rows::in_columns;
pub use contents::{Contents, inspect, inspect_with_cancel, inspect_with_layout};
pub use contents_pages::{
    BoxKind, LayoutBox, LayoutPage, PageContent, PageGroup, PdfLayout, PdfPages, ProposedLabel,
};
pub use contents_table::{ColumnContents, DrawnTable, KeyContents, Note, TableContents};
pub use materialize::{read_sources, read_sources_observed};
pub(crate) use pdf_settings::{check_pdf_binding, with_repeated_labels};
pub use readings::{Nearly, Reading, Stored};
pub use schemas::{inspect_schemas, inspect_schemas_with_cancel};
pub use values::plain_value;
pub(crate) use {
    bindings::{adapter_capabilities, declared_format, declared_format_in_words},
    files::{own_root, unreadable},
    materialize::{Late, read_for_run},
    snapshots::{document_keys, nested_owners},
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
    /// Distinct input column names that no declared field reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_columns: Option<UnreadColumns>,
    /// The tables of PDF files, when their rows are the records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tables: Option<TablesRead>,
    /// The labels of PDF files that are read, for each document or for the rows of its tables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<LabelsRead>,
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
    /// Connector-specific remote metadata (e.g., query IDs, Delta table versions,
    /// cloud object ETags, or Time Travel timestamps), never containing credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<serde_json::Value>,
}

/// Column coverage over the files read for one source.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UnreadColumns {
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    /// The count is a lower bound when the bounded name collection filled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// How many tables of PDF files were read.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct TablesRead {
    pub read: usize,
    /// Those that do not have the columns that are read, and are not as wide as those that do.
    pub passed_over: usize,
    /// The lines of text below tables without lines between their rows, which are not read. Not
    /// given for other tables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_below: Option<usize>,
    /// How many documents there are, and how many of them without a row that is read. Only given
    /// where the rows have the labels of their document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents_without_rows: Option<usize>,
    /// How many parts on later pages were joined to the tables that they go on with. This and
    /// the three after it are only given where the binding joins tables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_parts: Option<usize>,
    /// How many of those parts had the column names again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeated_headers: Option<usize>,
    /// How many rows had the rest of their text on the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_rows: Option<usize>,
    /// The lines of text above parts without column names, which are not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_above: Option<usize>,
    /// How many tables ended where the binding says, and how many rows from there on were not
    /// read. Only given where the binding says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_rows: Option<usize>,
}

impl TablesRead {
    pub(crate) fn and(self, other: Self) -> Self {
        let sum = |own: Option<usize>, other: Option<usize>| match (own, other) {
            (None, None) => None,
            _ => Some(own.unwrap_or(0) + other.unwrap_or(0)),
        };
        Self {
            read: self.read + other.read,
            passed_over: self.passed_over + other.passed_over,
            lines_below: sum(self.lines_below, other.lines_below),
            documents: sum(self.documents, other.documents),
            documents_without_rows: sum(self.documents_without_rows, other.documents_without_rows),
            continued_parts: sum(self.continued_parts, other.continued_parts),
            repeated_headers: sum(self.repeated_headers, other.repeated_headers),
            joined_rows: sum(self.joined_rows, other.joined_rows),
            lines_above: sum(self.lines_above, other.lines_above),
            stopped: sum(self.stopped, other.stopped),
            stopped_rows: sum(self.stopped_rows, other.stopped_rows),
        }
    }
}

/// What was found of each label that a source reads, by its name.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct LabelsRead(pub std::collections::BTreeMap<String, LabelRead>);

/// How often a label was found.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct LabelRead {
    pub found: usize,
    /// How many documents do not have it.
    pub missing: usize,
    /// How many of those found have no value.
    pub without_value: usize,
    /// Texts that start with the label and go on like a sentence, in documents where it is set
    /// off from its value elsewhere. They are not read.
    pub passed_over: usize,
    /// The lines that go on below or above the values, and are not read.
    pub more_lines: usize,
}

impl LabelsRead {
    pub(crate) fn and(mut self, other: Self) -> Self {
        for (name, other) in other.0 {
            let own = self.0.entry(name).or_default();
            *own = LabelRead {
                found: own.found + other.found,
                missing: own.missing + other.missing,
                without_value: own.without_value + other.without_value,
                passed_over: own.passed_over + other.passed_over,
                more_lines: own.more_lines + other.more_lines,
            };
        }
        self
    }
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
