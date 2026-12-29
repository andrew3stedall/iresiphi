//! Read a Parquet or Arrow file one record after another, which finds what is wrong with it
//! and where. Files with nothing wrong in them are read this way too when they hold values
//! that are not taken over as whole arrays, or when their batches come near a limit.
use super::super::super::{
    budgets::limit,
    check_cancel,
    columnar::{self, decode_arrow_timestamp, format_column, invalid, logical_type, stored},
    formats::{Format, Formats},
    readings::Stored,
};
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::pieces::{Failure, Progress};
use super::super::takes::{Take, boxed};
use super::super::{Checked, GiveUp, Read};
use super::ArrayReader;
use crate::adapters::schemas::UnreadNames;
use crate::columns::{Form, Part};
use crate::model::*;
use arrow_array::{Array, RecordBatch};
use arrow_cast::display::ArrayFormatter;
use arrow_schema::DataType;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The column of a batch that a field reads.
struct Values<'a> {
    array: &'a dyn Array,
    texts: ArrayFormatter<'a>,
    /// Whether each value is missing. Empty when none is.
    missing: Vec<bool>,
    stored: Stored,
    is_timestamp: bool,
}

impl ArrayReader<'_> {
    /// Read the records of a file as `binding` says, up to one after which nothing can be
    /// read. A source may have `most` of them. Fails when the file cannot count anymore.
    pub(in super::super) fn by_record(
        &self,
        (binding, bytes): (&Binding, &[u8]),
        file: usize,
        most: usize,
        progress: &Progress,
    ) -> Read<(Vec<Part>, Option<Failure>, UnreadNames)> {
        let takes = self.fields();
        let takes = takes.map(|(name, field)| Take::new(name, field, self.formats));
        let mut records = OneByOne::new(takes.collect(), (file, 0), progress);
        let mut unread = Default::default();
        let read = || -> Checked<bool> {
            check_cancel(self.cancel).map_err(boxed)?;
            let (source, limits) = (self.source, self.limits);
            let opened = columnar::open(binding, bytes, Some(source), false, limits, self.cancel);
            let (schema, batches) = opened.map_err(boxed)?;
            unread = self.unread_columns(&schema);
            for batch in batches {
                check_cancel(self.cancel).map_err(boxed)?;
                let batch = batch.map_err(boxed)?;
                self.batch_by_record(&batch, binding.adapter, most, &mut records)?;
                if !records.needs_more() {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        if !progress.needs((file, 0)) {
            return Err(GiveUp);
        }
        // The libraries that decode these files panic for some broken ones.
        let (stop, panic) = match catch_unwind(AssertUnwindSafe(read)) {
            Ok(Ok(true)) => (None, None),
            Ok(Ok(false)) => return Err(GiveUp),
            Ok(Err(error)) => (Some(error), None),
            Err(panic) => (Some(boxed(invalid(binding.adapter))), Some(panic)),
        };
        let (parts, failure) = records.finish(stop, panic);
        Ok((parts, failure, unread))
    }

    fn batch_by_record(
        &self,
        batch: &RecordBatch,
        adapter: Adapter,
        most: usize,
        records: &mut OneByOne<'_, '_>,
    ) -> Checked<()> {
        let fits = batch.get_array_memory_size() <= self.limits.engine_bytes;
        limit(fits, "decoded columnar batch bytes").map_err(boxed)?;
        let columns = columnar::columns(&batch.schema(), self.source).map_err(boxed)?;
        let columns = columns
            .into_iter()
            .map(|column| Values::new(batch.column(column).as_ref(), adapter));
        let columns: Vec<_> = columns.collect::<Result<_>>().map_err(boxed)?;
        for index in 0..batch.num_rows() {
            check_cancel(self.cancel).map_err(boxed)?;
            limit(records.rows() < most, "source row count").map_err(boxed)?;
            records.record(After::None, |at, take| {
                let column = &columns[at];
                let text = column.text(index, adapter, self.limits.field_bytes);
                let text = text.map_err(|error| Wrong::Rest(boxed(error)))?;
                let added = column.add(take, index, text.as_deref(), self.formats);
                added.map_err(Wrong::Value)
            })?;
        }
        Ok(())
    }
}

impl<'a> Values<'a> {
    fn new(array: &'a dyn Array, adapter: Adapter) -> Result<Self> {
        let nulls = array.logical_nulls();
        let missing = nulls.map(|nulls| nulls.iter().map(|has| !has).collect());
        Ok(Self {
            array,
            texts: format_column(array, adapter)?,
            missing: missing.unwrap_or_default(),
            stored: stored(array.data_type()),
            is_timestamp: matches!(logical_type(array.data_type()), DataType::Timestamp(..)),
        })
    }

    /// The text of a value, which may have up to `longest` bytes. None when it is missing, or a
    /// timestamp, whose text depends on the binding.
    fn text(&self, index: usize, adapter: Adapter, longest: usize) -> Result<Option<String>> {
        if self.is_timestamp || self.is_missing(index) {
            return Ok(None);
        }
        let text = self.texts.value(index).try_to_string();
        let text = text.map_err(|_| invalid(adapter))?;
        limit(text.len() <= longest, "columnar field bytes")?;
        Ok(Some(text))
    }

    fn is_missing(&self, index: usize) -> bool {
        self.missing.get(index) == Some(&true)
    }

    /// Add the value that `text` says to a column.
    fn add(
        &self,
        take: &mut Take<'_>,
        index: usize,
        text: Option<&str>,
        formats: &Formats,
    ) -> Checked<()> {
        let form = match self.stored {
            Stored::Boolean => Form::Boolean,
            Stored::Number => Form::Number,
            _ => Form::Text,
        };
        match text {
            // Only a text can be written in more than one way.
            Some(text) if self.stored == Stored::Text => take.text(text.as_bytes(), form),
            Some(text) => take.written(text, text, Format::Plain, form),
            None if self.is_missing(index) => take.missing(None),
            None => {
                let timezone = formats.timezone(take.name);
                let read = decode_arrow_timestamp(self.array, index, timezone);
                let (_, text) = read.map_err(boxed)?;
                take.timestamp(&text)
            }
        }
    }
}
