//! Rows and evidence that a worker made for an output, ready to be written.
//!
//! A worker does everything a row needs but the writing: it encodes the row for its
//! destination and for the outputs that read it. One thread then writes what the
//! workers made, in order, and counts it against the limits.
use super::{
    engine_error,
    finished_rows::{Finished, FinishedRow},
    reasons::Causes,
    status::RowStatus,
};
use crate::{
    evidence,
    model::*,
    record::FieldNames,
    results::{Encoded, Encoder, Record, Results},
};
use std::{collections::BTreeMap, sync::Arc};

/// One row of an output, with its `_status` and `_reason` among its values.
pub(super) struct OutputRow {
    pub(super) values: BTreeMap<String, Value>,
    pub(super) status: RowStatus,
    /// What its `_reason` is made from, for an output that reads this one.
    pub(super) causes: Causes,
}

/// What making the rows of one output needs.
pub(super) struct RowMaker<'a> {
    output: &'a Output,
    /// The table's columns when its destination takes encoded rows.
    columns: Option<Arc<[String]>>,
    /// The columns a later output reads.
    kept: Option<FieldNames>,
    /// What the references of the output's groups share. A group is made from many
    /// records, so it has no file of its own.
    group: SourceReference,
}

/// Some rows of an output that follow each other, and their evidence.
pub(super) struct MadeRows {
    /// Rows and evidence records in the order they were made.
    items: Vec<Encoded>,
    encoder: Encoder,
    /// The same rows for a later output that reads them.
    kept: Vec<FinishedRow>,
    pub(super) rows: usize,
}

impl<'a> RowMaker<'a> {
    pub(super) fn new(output: &'a Output, results: &Results<'_>, finished: &Finished<'_>) -> Self {
        let id: Arc<str> = output.id.as_str().into();
        Self {
            output,
            columns: results.columns(&output.id).map(Arc::from),
            kept: finished.names(&output.id),
            group: SourceReference {
                source: id.clone(),
                binding: id,
                fingerprint: "".into(),
                location: String::new(),
            },
        }
    }

    /// No rows yet.
    pub(super) fn start(&self) -> MadeRows {
        MadeRows {
            items: Vec::new(),
            encoder: Encoder::new(self.columns.clone()),
            kept: Vec::new(),
            rows: 0,
        }
    }

    /// Add `row` to `made`. `reference` says what it was made from, when a later output
    /// reads it.
    pub(super) fn row(
        &self,
        made: &mut MadeRows,
        row: OutputRow,
        reference: impl FnOnce(&OutputRow) -> Result<SourceReference>,
    ) -> Result<()> {
        if let Some(names) = &self.kept {
            let reference = reference(&row)?;
            let causes = row.causes;
            let kept = FinishedRow::new(names, &row.values, row.status, causes, reference)?;
            made.kept.push(kept);
        }
        made.items.push(made.encoder.row(row.values)?);
        made.rows += 1;
        Ok(())
    }

    /// Add the row of a group to `made`.
    pub(super) fn group(&self, made: &mut MadeRows, row: OutputRow) -> Result<()> {
        self.row(made, row, |row| {
            let names = self.output.group_by.iter();
            let keys: BTreeMap<&str, serde_json::Value> = names
                .map(|name| {
                    let value = crate::adapters::plain_value(&row.values[name]);
                    (name.as_str(), value)
                })
                .collect();
            Ok(SourceReference {
                location: serde_json::to_string(&keys).map_err(engine_error)?,
                ..self.group.clone()
            })
        })
    }
}

impl MadeRows {
    pub(super) fn items(&self) -> &[Encoded] {
        &self.items
    }

    pub(super) fn record(&mut self, record: &evidence::Primary<'_>) -> Result<()> {
        self.items
            .push(self.encoder.record(Record::Primary, record)?);
        Ok(())
    }

    /// Write the rows and evidence of `output`, and keep the rows a later output reads.
    pub(super) fn write(
        self,
        output: &str,
        results: &mut Results<'_>,
        finished: &mut Finished<'_>,
    ) -> Result<()> {
        results.encoded_chunk(output, self.items.into_iter().map(Ok), &self.encoder)?;
        self.kept
            .into_iter()
            .try_for_each(|row| finished.keep(output, row))
    }
}
