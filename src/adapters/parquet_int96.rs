//! Check the 96-bit timestamps that old programs write to Parquet files. Such a timestamp has a
//! day and the nanoseconds in it, and the Parquet reader turns it into one number of 64 bits.
//! That number has room for the years 1677 to 2262 only when it counts nanoseconds, and the
//! reader lets any other year come out as a wrong one, so this looks at the values too.
use super::{columnar::invalid, err};
use crate::model::*;
use arrow_schema::{DataType, Schema, TimeUnit};
use bytes::Bytes;
use parquet::basic::Type as Physical;
use parquet::column::page::{Page, PageMetadata, PageReader};
use parquet::column::reader::{ColumnReader, ColumnReaderImpl, get_column_reader};
use parquet::data_type::{Int96, Int96Type};
use parquet::errors::Result as ParquetResult;
use parquet::file::{metadata::ParquetMetaData, serialized_reader::SerializedPageReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{ops::Range, sync::Arc};

const EPOCH_JULIAN_DAY: i128 = 2_440_588;
const NANOS_OF_DAY: i128 = 86_400_000_000_000;

/// The pages of a column chunk, which says when it has no more of them.
struct Pages {
    inner: SerializedPageReader<Bytes>,
    exhausted: Arc<AtomicBool>,
}

impl Iterator for Pages {
    type Item = ParquetResult<Page>;
    fn next(&mut self) -> Option<Self::Item> {
        let page = self.inner.next();
        if page.is_none() {
            self.exhausted.store(true, Ordering::Relaxed);
        }
        page
    }
}

impl PageReader for Pages {
    fn get_next_page(&mut self) -> ParquetResult<Option<Page>> {
        let page = self.inner.get_next_page()?;
        if page.is_none() {
            self.exhausted.store(true, Ordering::Relaxed);
        }
        Ok(page)
    }
    fn peek_next_page(&mut self) -> ParquetResult<Option<PageMetadata>> {
        self.inner.peek_next_page()
    }
    fn skip_next_page(&mut self) -> ParquetResult<()> {
        self.inner.skip_next_page()
    }
    fn at_record_boundary(&mut self) -> ParquetResult<bool> {
        self.inner.at_record_boundary()
    }
}

/// The 96-bit timestamps of one column, which are looked at as its batches are read, so that a
/// fault in an earlier record comes first and no more is decoded than what is read.
pub(super) struct Int96Column {
    file: Arc<Bytes>,
    metadata: Arc<ParquetMetaData>,
    leaf: usize,
    unit: TimeUnit,
    /// The row groups that are still to be opened.
    groups: Range<usize>,
    /// The open row group. It is read to its end, as the Parquet reader does, and not to the
    /// number of records that the metadata gives, which can be wrong.
    reader: Option<ColumnReaderImpl<Int96Type>>,
    /// Whether the pages of the open row group are all read.
    exhausted: Arc<AtomicBool>,
    /// Whether the last read gave fewer records than it was asked for.
    was_short: bool,
    /// How many records were looked at.
    seen: usize,
}

impl Int96Column {
    /// Column number `leaf` in the row groups `groups`, or nothing when it holds something else,
    /// or is not read as timestamps.
    pub(super) fn new(
        file: &Arc<Bytes>,
        metadata: &Arc<ParquetMetaData>,
        schema: &Schema,
        leaf: usize,
        groups: Range<usize>,
    ) -> Option<Self> {
        let column = metadata.file_metadata().schema_descr().column(leaf);
        // Values inside others cannot be projected.
        let [name] = column.path().parts() else {
            return None;
        };
        if column.physical_type() != Physical::INT96 {
            return None;
        }
        let mut fields = schema.fields().iter().filter(|field| field.name() == name);
        let unit = fields.find_map(|field| match field.data_type() {
            DataType::Timestamp(unit, _) => Some(*unit),
            _ => None,
        })?;
        Some(Self {
            file: Arc::clone(file),
            metadata: Arc::clone(metadata),
            leaf,
            unit,
            groups,
            reader: None,
            exhausted: Arc::new(AtomicBool::new(false)),
            was_short: false,
            seen: 0,
        })
    }

    /// Look at the next `records` records. Gives the first of them whose timestamp does not fit
    /// in 64 bits, counted from the first of these, and the error for it.
    pub(super) fn look(&mut self, records: usize) -> Result<Option<(usize, Error)>> {
        let broken = || invalid(Adapter::Parquet);
        let (mut values, mut levels) = (Vec::<Int96>::new(), Vec::new());
        let mut looked = 0;
        while looked < records {
            let Some(reader) = self.reader.as_mut() else {
                self.open_next()?;
                continue;
            };
            values.clear();
            levels.clear();
            let most = records - looked;
            let read = reader.read_records(most, Some(&mut levels), None, &mut values);
            let (read, ..) = read.map_err(|_| broken())?;
            // A page without values stops a read too, and the Parquet reader then tries again.
            // Two such reads after each other end the chunk when no page is left, or else the
            // row group is the last and the reader has to go on to the next page of it.
            let ended = read == 0 && self.was_short;
            self.was_short = read < most;
            let more_groups = self.groups.len() > 0;
            if ended && (more_groups || self.exhausted.load(Ordering::Relaxed)) {
                self.reader = None;
            }
            if read == 0 {
                continue;
            }
            if let Some(at) = values.iter().position(|value| !fits(value, self.unit)) {
                // A record without a value has a level only, and a column that always has one
                // has no levels.
                let mut present = (0..levels.len()).filter(|record| levels[*record] > 0);
                let at = looked + present.nth(at).unwrap_or(at);
                return Ok(Some((at, self.too_far(self.seen + at + 1))));
            }
            looked += read;
        }
        self.seen += records;
        Ok(None)
    }

    fn open_next(&mut self) -> Result<()> {
        let broken = || invalid(Adapter::Parquet);
        let group = self.groups.next().ok_or_else(broken)?;
        let group = self.metadata.row_group(group);
        let records = usize::try_from(group.num_rows()).map_err(|_| broken())?;
        let chunk = group.column(self.leaf);
        let pages = SerializedPageReader::new(Arc::clone(&self.file), chunk, records, None);
        let exhausted = Arc::new(AtomicBool::new(false));
        let pages = Pages {
            inner: pages.map_err(|_| broken())?,
            exhausted: Arc::clone(&exhausted),
        };
        let pages = Box::new(pages);
        let ColumnReader::Int96ColumnReader(reader) =
            get_column_reader(chunk.column_descr_ptr(), pages)
        else {
            return Err(broken());
        };
        self.reader = Some(reader);
        self.exhausted = exhausted;
        self.was_short = false;
        Ok(())
    }

    fn too_far(&self, record: usize) -> Error {
        let descriptor = self.metadata.file_metadata().schema_descr();
        let name = descriptor.column(self.leaf).name().to_owned();
        let (what, remedy) = match self.unit {
            TimeUnit::Nanosecond => (
                "outside the years 1677 to 2262, which a 64-bit count of nanoseconds cannot hold",
                "Write the column with 64-bit timestamps in microseconds. In Spark, set spark.sql.parquet.outputTimestampType to TIMESTAMP_MICROS before writing the file.",
            ),
            _ => (
                "too far from 1970 for a 64-bit count of the unit that the file says it is read in",
                "Correct the timestamp in the program that writes the file.",
            ),
        };
        err(
            "INVALID_TIMESTAMP",
            format!("record {record}, column {name} has an INT96 timestamp {what}"),
        )
        .with_remediation(remedy)
    }
}

/// Whether the reader, which adds in 64 bits and wraps, gives the right count for `value`.
fn fits(value: &Int96, unit: TimeUnit) -> bool {
    let &[low, high, day] = value.data() else {
        return false;
    };
    let nanos_of_unit = match unit {
        TimeUnit::Second => 1_000_000_000,
        TimeUnit::Millisecond => 1_000_000,
        TimeUnit::Microsecond => 1_000,
        TimeUnit::Nanosecond => 1,
    };
    // The reader takes both as signed numbers, and each by itself to its unit.
    let nanos = i128::from((i64::from(high) << 32) + i64::from(low));
    let days = i128::from(day as i32) - EPOCH_JULIAN_DAY;
    i64::try_from(days * (NANOS_OF_DAY / nanos_of_unit) + nanos / nanos_of_unit).is_ok()
}
