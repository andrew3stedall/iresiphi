//! Where decoded records go. A reader pushes each record into a sink, and the sink
//! decides what the run keeps of it.
use super::{
    budgets::{charge, limit},
    err,
};
use crate::model::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

/// Where an adapter delivers the records it decodes, in source order.
pub(crate) trait RowSink {
    fn push(&mut self, row: Row) -> Result<()>;
    /// [`RowSink::push`] of a record a worker has done this sink's share of
    /// work on.
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        match ready.row {
            Some(row) => self.push(row),
            None => Err(err("INTERNAL_ERROR", "a decoded record was not kept")),
        }
    }
    /// Whether [`RowSink::push_ready`] reads the whole record. Once false it
    /// stays false, and workers drop the records they have worked on.
    fn takes_rows(&self) -> bool {
        true
    }
}

/// A record a worker decoded, with what it worked out so that the thread
/// collecting the records in source order only has to count and keep them.
/// Whatever is absent the collector works out itself.
pub(crate) struct Ready<'a> {
    /// The record, unless the collector no longer takes whole records.
    pub(super) row: Option<Row>,
    /// Serialized size of the record.
    pub(super) size: Option<usize>,
    /// Its key record, and that record's serialized size.
    pub(super) kept: Option<(Row, usize)>,
    /// Its serialized form, as a spill file holds it.
    pub(super) text: Option<&'a [u8]>,
    /// Whether it has passed typed conversion.
    pub(super) converted: bool,
}

impl Ready<'_> {
    /// A record nothing has been worked out about.
    pub(super) fn only(row: Row) -> Self {
        Self {
            row: Some(row),
            size: None,
            kept: None,
            text: None,
            converted: false,
        }
    }
}

/// What decoding workers do for the collector of one speculative read. Such a
/// read is repeated in order when it fails, so which error a worker returns
/// does not matter, only that it fails when the read in order would.
pub(super) struct Prepare<'a> {
    pub(super) fields: Vec<(String, Field)>,
    /// The fields of the key records the collector keeps, if it keeps any.
    pub(super) keep: Option<crate::record::FieldNames>,
    /// Whether the collector writes records to a spill file.
    pub(super) text: bool,
    /// Whether the collector discards records, which must be converted first.
    pub(super) convert: bool,
    /// [`RowSink::takes_rows`] of the collector.
    pub(super) takes_rows: AtomicBool,
    /// Bytes of decoded records the sources being read at the same time hold,
    /// those still waiting for their collector included.
    pub(super) held: &'a AtomicUsize,
    pub(super) max: usize,
    pub(super) conversion_us: AtomicU64,
}

/// Holds every admitted record of a source.
pub(super) struct RowCollector<'a> {
    pub(super) rows: Vec<Row>,
    pub(super) bytes: usize,
    pub(super) batch_bytes: usize,
    pub(super) policy: &'a Policy,
    pub(super) meter: Option<&'a AtomicUsize>,
}

impl<'a> RowCollector<'a> {
    pub(super) fn new(policy: &'a Policy) -> Self {
        Self {
            rows: Vec::new(),
            bytes: 0,
            batch_bytes: 0,
            policy,
            meter: None,
        }
    }
}

impl RowSink for RowCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let Some(row) = ready.row else {
            return Err(err("INTERNAL_ERROR", "a decoded record was not kept"));
        };
        limit(
            self.rows.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(&row),
        };
        if self.rows.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        self.rows.push(row);
        Ok(())
    }
}

/// A later read of a streamed anchor: records reach `each` in batches, with the
/// position of each batch's first record.
pub(super) struct Batches<'a> {
    pub(super) rows: Vec<Row>,
    pub(super) size: usize,
    pub(super) first: usize,
    pub(super) each: &'a mut dyn FnMut(usize, Vec<Row>) -> Result<()>,
}

impl Batches<'_> {
    pub(super) fn flush(&mut self) -> Result<()> {
        if !self.rows.is_empty() {
            let rows = std::mem::replace(&mut self.rows, Vec::with_capacity(self.size));
            let read = rows.len();
            (self.each)(self.first, rows)?;
            self.first += read;
        }
        Ok(())
    }
}

impl RowSink for Batches<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.rows.push(row);
        if self.rows.len() >= self.size {
            self.flush()?;
        }
        Ok(())
    }
}
