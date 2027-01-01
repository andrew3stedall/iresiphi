//! Read Parquet and Arrow files into columns. Such a file holds the values of a column one
//! after another already, so a thread takes one column of many records at a time: numbers
//! as whole arrays, and a text that the file holds once for many records only once.
//!
//! This takes files with nothing wrong in them. Any other file is then read from its start by
//! [`by_record`], one record after another. That limits the memory of its own small batches,
//! so a file goes there too when one of them could come near the limit.
mod by_record;

use super::super::{
    check_cancel,
    columnar::{
        self, CHUNK_ROWS, check_row_groups, check_types, decode_arrow_timestamp, logical_type,
        root_of, validate_decimal,
    },
    formats::Formats,
    parquet_int96::Int96Column,
    schemas::{UnreadNames, unread_headers},
};
use super::takes::Take;
use super::{GiveUp, Read};
use crate::columns::{
    Cells, Coefficients, Day, Decimals, FilePlaces, Filling, Form, Part, Scales, part_of,
};
use crate::dates::DeclaredTimeZone;
use crate::model::*;
use arrow_array::{
    AnyDictionaryArray, Array, ArrayAccessor, ArrayRef, RecordBatch, cast::AsArray, types,
};
use arrow_schema::{DataType, Schema};
use bytes::Bytes;
use parquet::arrow::{
    ProjectionMask,
    arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReaderBuilder},
};
use parquet::basic::ConvertedType;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The numbers and dates of a file have shorter texts than this.
pub(super) const LONGEST_NUMBER: usize = 32;
/// About how many records of a file a thread takes a column of.
const PART_ROWS: usize = 128 << 10;
/// How many records are decoded at a time: so few that their values stay in the cache.
const BATCH_ROWS: usize = 8 << 10;
/// The largest coefficient of a decimal in a column.
const LARGEST: u64 = 10u64.pow(MOST_DIGITS as u32) - 1;
const MOST_DIGITS: u8 = 18;

/// Reads files of one source.
#[derive(Clone, Copy)]
pub(super) struct ArrayReader<'a> {
    pub(super) source: &'a Source,
    pub(super) formats: &'a Formats,
    pub(super) limits: &'a Limits,
    pub(super) cancel: &'a AtomicBool,
    /// Whether whole arrays may be taken over. If not, files are read record by record.
    pub(super) takes_arrays: bool,
}

impl<'a> ArrayReader<'a> {
    pub(super) fn unread_columns(&self, schema: &Schema) -> UnreadNames {
        unread_headers(
            Adapter::Arrow,
            self.source,
            schema.fields().iter().map(|field| field.name().as_str()),
            std::iter::empty(),
        )
        .into_iter()
        .collect()
    }

    fn fields(&self) -> impl Iterator<Item = (&'a String, &'a Field)> + use<'a> {
        self.source.projection.fields.iter()
    }

    /// A part without records, for a file that has none.
    pub(super) fn no_records(&self) -> Part {
        Part::without_records(self.source.projection.fields.values())
    }

    /// The records of a batch of an Arrow file.
    pub(super) fn batch(&self, batch: &RecordBatch, file: usize) -> Read<Part> {
        guarded(|| self.take_batch(batch, file))
    }

    fn take_batch(&self, batch: &RecordBatch, file: usize) -> Read<Part> {
        check_cancel(self.cancel).map_err(|_| GiveUp)?;
        let columns = columnar::columns(&batch.schema(), self.source).map_err(|_| GiveUp)?;
        let rows = batch.num_rows();
        let columns = self.fields().zip(columns).map(|((name, field), column)| {
            let mut taking = Taking::new(name, field, self.formats, rows);
            taking.add(batch.column(column))?;
            taking.finish(self.limits)
        });
        let columns = columns.map(|taken| Ok(taken?.filling));
        Ok(part(columns.collect::<Read<_>>()?, file, rows))
    }

    /// Open the Parquet file of these bytes.
    pub(super) fn parquet(self, bytes: Bytes) -> Read<ParquetColumns<'a>> {
        guarded(|| self.open_parquet(bytes))
    }

    fn open_parquet(self, bytes: Bytes) -> Read<ParquetColumns<'a>> {
        let limits = self.limits;
        let metadata = ArrowReaderMetadata::load(&bytes, ArrowReaderOptions::default());
        let metadata = metadata.map_err(|_| GiveUp)?;
        let columns = check_types(self.source, metadata.schema(), self.formats);
        let columns = columns.map_err(|_| GiveUp)?;
        let schema = metadata.parquet_schema();
        let roots = columns
            .iter()
            .map(|c| root_of(schema, metadata.schema(), *c));
        let roots: Vec<usize> = roots.collect::<Option<_>>().ok_or(GiveUp)?;
        let mask = ProjectionMask::roots(schema, roots.iter().copied());
        let groups = metadata.metadata();
        check_row_groups(groups, &mask, limits, self.cancel).map_err(|_| GiveUp)?;
        // A column of a type that a field can have is one of values.
        let leaves = roots.iter().map(|root| {
            let mut leaves = 0..schema.num_columns();
            leaves.find(|leaf| schema.get_column_root_idx(*leaf) == *root)
        });
        let leaves: Vec<usize> = leaves.collect::<Option<_>>().ok_or(GiveUp)?;
        let mut rows = Vec::with_capacity(groups.num_row_groups());
        let mut expanded = 0usize;
        for group in groups.row_groups() {
            rows.push(usize::try_from(group.num_rows()).map_err(|_| GiveUp)?);
            for leaf in &leaves {
                let size = usize::try_from(group.column(*leaf).uncompressed_size());
                expanded = expanded.saturating_add(size.map_err(|_| GiveUp)?);
            }
        }
        let all = rows
            .iter()
            .fold(0, |all: usize, rows| all.saturating_add(*rows));
        // The columns of a run take at least about as much as those of the file.
        if all > limits.lookup_rows || expanded > limits.retained_bytes {
            return Err(GiveUp);
        }
        Ok(ParquetColumns {
            coded: with_dictionaries(&metadata, &columns),
            runs: runs(&rows, part_of(PART_ROWS)),
            columns: columns.into_iter().zip(leaves).collect(),
            reader: self,
            bytes,
            metadata,
            rows,
        })
    }
}

/// What `read` gives, or nothing when it panics, as the libraries that decode these files do
/// for some broken ones. Such a file is then read record by record.
pub(super) fn guarded<T>(read: impl FnOnce() -> Read<T>) -> Read<T> {
    catch_unwind(AssertUnwindSafe(read)).unwrap_or(Err(GiveUp))
}

/// Consecutive row groups with the given numbers of records, of up to `most` records
/// together. One with more is by itself.
fn runs(rows: &[usize], most: usize) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut together = 0;
    for (group, rows) in rows.iter().enumerate() {
        match runs.last_mut() {
            Some(run) if together + rows <= most => {
                run.end = group + 1;
                together += rows;
            }
            _ => {
                runs.push(group..group + 1);
                together = *rows;
            }
        }
    }
    runs
}

/// How to read the same file so that its texts come as the entries of a dictionary.
fn with_dictionaries(
    metadata: &ArrowReaderMetadata,
    columns: &[usize],
) -> Option<ArrowReaderMetadata> {
    let schema = metadata.schema();
    let entries = DataType::Dictionary(DataType::Int32.into(), DataType::Utf8.into());
    let mut fields = schema.fields().to_vec();
    for &column in columns {
        if is_text(fields[column].data_type()) {
            let field = fields[column].as_ref().clone();
            fields[column] = Arc::new(field.with_data_type(entries.clone()));
        }
    }
    let schema = Schema::new_with_metadata(fields, schema.metadata().clone());
    let options = ArrowReaderOptions::new().with_schema(Arc::new(schema));
    ArrowReaderMetadata::try_new(Arc::clone(metadata.metadata()), options).ok()
}

fn is_text(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
    )
}

fn part(columns: Vec<Filling>, file: usize, rows: usize) -> Part {
    let places = FilePlaces {
        file,
        rows,
        elements: rows as u32,
        ..FilePlaces::default()
    };
    Part {
        columns,
        files: vec![places],
    }
}

/// An open Parquet file, whose columns threads read by themselves.
pub(super) struct ParquetColumns<'a> {
    reader: ArrayReader<'a>,
    bytes: Bytes,
    metadata: ArrowReaderMetadata,
    /// See [`with_dictionaries`].
    coded: Option<ArrowReaderMetadata>,
    /// The column that each field reads, and which one that is among those that have values.
    columns: Vec<(usize, usize)>,
    /// How many records each row group has.
    rows: Vec<usize>,
    /// The row groups whose records a thread takes at once.
    runs: Vec<Range<usize>>,
}

/// What a thread read of one column.
pub(super) struct Taken {
    filling: Filling,
    /// The most memory that the values take in one batch when the file is read record by record.
    batch: usize,
}

impl<'a> ParquetColumns<'a> {
    pub(super) fn unread_columns(&self) -> UnreadNames {
        self.reader.unread_columns(self.metadata.schema())
    }

    /// What a thread can read by itself: a run of row groups, and a field.
    pub(super) fn pieces(&self) -> Vec<(usize, usize)> {
        let fields = 0..self.columns.len();
        let runs = 0..self.runs.len();
        runs.flat_map(|run| fields.clone().map(move |field| (run, field)))
            .collect()
    }

    pub(super) fn read(&self, piece: (usize, usize)) -> Read<Taken> {
        guarded(|| self.take(piece))
    }

    fn take(&self, (run, field): (usize, usize)) -> Read<Taken> {
        let run = self.runs[run].clone();
        let (column, leaf) = self.columns[field];
        let (name, field) = self.reader.fields().nth(field).expect("a field of its own");
        let rows = self.rows[run.clone()].iter().sum();
        let mut taking = Taking::new(name, field, self.reader.formats, rows);
        for group in run {
            check_cancel(self.reader.cancel).map_err(|_| GiveUp)?;
            let own = self.metadata.schema().field(column);
            let own_type = own.data_type();
            let chunk = self.metadata.metadata().row_group(group).column(leaf);
            // Only such texts are checked to be UTF-8 when they are read.
            let checked = chunk.column_descr().converted_type() == ConvertedType::UTF8;
            if is_text(logical_type(own_type)) && !checked {
                return Err(GiveUp);
            }
            let once = self.coded.as_ref().filter(|_| {
                let has_entries = chunk.dictionary_page_offset().is_some();
                has_entries && is_text(own_type)
            });
            let metadata = once.unwrap_or(&self.metadata).clone();
            let mask = ProjectionMask::leaves(metadata.parquet_schema(), [leaf]);
            let bytes = self.bytes.clone();
            let batches = ParquetRecordBatchReaderBuilder::new_with_metadata(bytes, metadata)
                .with_row_groups(vec![group])
                .with_projection(mask)
                .with_batch_size(BATCH_ROWS)
                .build();
            let before = taking.len();
            let (file, schema) = (Arc::new(self.bytes.clone()), self.metadata.schema());
            let groups = group..group + 1;
            let mut old = Int96Column::new(&file, self.metadata.metadata(), schema, leaf, groups);
            for batch in batches.map_err(|_| GiveUp)? {
                let batch = batch.map_err(|_| GiveUp)?;
                let looked = old
                    .as_mut()
                    .map_or(Ok(None), |old| old.look(batch.num_rows()));
                if looked.map_err(|_| GiveUp)?.is_some() {
                    return Err(GiveUp);
                }
                taking.add(batch.column(0))?;
            }
            // In a sound file, all columns of a row group have as many values as it says.
            if taking.len() - before != self.rows[group] {
                return Err(GiveUp);
            }
            if !matches!(own_type, DataType::Utf8 | DataType::LargeUtf8) {
                // An array of another type can share the memory of a whole page.
                let expanded = usize::try_from(chunk.uncompressed_size()).map_err(|_| GiveUp)?;
                taking.shared = taking.shared.max(expanded);
            }
        }
        taking.finish(self.reader.limits)
    }

    /// The records of file number `file`, from the values of all [`ParquetColumns::pieces`].
    pub(super) fn parts(&self, taken: Vec<Taken>, file: usize) -> Read<Vec<Vec<Part>>> {
        let fields = self.columns.len();
        let largest = (0..fields).map(|field| {
            let of_field = taken.iter().skip(field).step_by(fields);
            of_field.map(|taken| taken.batch).max().unwrap_or(0)
        });
        let batch = largest.fold(0, usize::saturating_add);
        if batch > self.reader.limits.engine_bytes {
            return Err(GiveUp);
        }
        if taken.is_empty() {
            return Ok(vec![vec![self.reader.no_records()]]);
        }
        let mut taken = taken.into_iter().map(|taken| taken.filling);
        let parts = self.runs.iter().map(|run| {
            let columns = taken.by_ref().take(fields).collect();
            vec![part(columns, file, self.rows[run.clone()].iter().sum())]
        });
        Ok(parts.collect())
    }
}

/// The values of one field while the arrays of its column are taken over.
struct Taking<'a> {
    take: Take<'a>,
    field: &'a Field,
    timezone: Option<DeclaredTimeZone>,
    /// Values that are taken over as whole arrays. All others go to `take`.
    cells: Option<Cells>,
    nulls: Vec<bool>,
    /// How many records there will be.
    rows: usize,
    /// The dictionary of the last array, and the code of each of its entries.
    entries: Option<(ArrayRef, Vec<u32>)>,
    /// The longest text, and the length of the texts of an array together, at most.
    longest: usize,
    together: usize,
    /// The memory that arrays share with others, at most.
    shared: usize,
}

impl<'a> Taking<'a> {
    fn new(name: &'a String, field: &'a Field, formats: &'a Formats, rows: usize) -> Self {
        Self {
            take: Take::new(name, field, formats),
            field,
            timezone: formats.timezone(name),
            cells: None,
            nulls: Vec::new(),
            rows,
            entries: None,
            longest: 0,
            together: 0,
            shared: 0,
        }
    }

    fn len(&self) -> usize {
        match &self.cells {
            Some(cells) => cells.len(),
            None => self.take.filling.len(),
        }
    }

    /// Add the values of an array of a type that goes with the type of the field.
    fn add(&mut self, array: &ArrayRef) -> Read<()> {
        let nulls = array.logical_nulls();
        let nulls = nulls.filter(|nulls| nulls.null_count() > 0);
        if nulls.is_some() && !self.field.nullable {
            return Err(GiveUp);
        }
        // Whether each value is missing. Empty when none is.
        let nulls: Vec<bool> = match &nulls {
            Some(nulls) => nulls.iter().map(|valid| !valid).collect(),
            None => Vec::new(),
        };
        let nulls = nulls.as_slice();
        macro_rules! values {
            ($type:ident) => {
                array.as_primitive::<types::$type>().values().iter()
            };
        }
        macro_rules! integers {
            ($type:ident) => {
                self.numbers(values!($type).map(|v| (i64::from(*v), true)), 0, nulls)
            };
        }
        macro_rules! decimals {
            ($type:ident, $precision:ident, $scale:ident, $wide:expr) => {{
                let scale = u8::try_from(*$scale).map_err(|_| GiveUp)?;
                let most = i128::from(10u64.pow((*$precision).min(MOST_DIGITS).into()));
                let narrow = |value: i128| (value as i64, -most < value && value < most);
                self.numbers(values!($type).map(|v| narrow($wide(*v))), scale, nulls)
            }};
        }
        match array.data_type() {
            DataType::Int8 => integers!(Int8Type),
            DataType::Int16 => integers!(Int16Type),
            DataType::Int32 => integers!(Int32Type),
            DataType::Int64 => integers!(Int64Type),
            DataType::UInt8 => integers!(UInt8Type),
            DataType::UInt16 => integers!(UInt16Type),
            DataType::UInt32 => integers!(UInt32Type),
            DataType::UInt64 => {
                let values = values!(UInt64Type).map(|v| (*v as i64, *v <= i64::MAX as u64));
                self.numbers(values, 0, nulls)
            }
            DataType::Decimal32(precision, scale) => {
                decimals!(Decimal32Type, precision, scale, i128::from)
            }
            DataType::Decimal64(precision, scale) => {
                decimals!(Decimal64Type, precision, scale, i128::from)
            }
            DataType::Decimal128(precision, scale) => {
                decimals!(Decimal128Type, precision, scale, i128::from)
            }
            DataType::Date32 => {
                let days = values!(Date32Type).map(|days| {
                    let day = Day::of_epoch(*days);
                    (day.unwrap_or_default(), day.is_some())
                });
                let cells = || Cells::Date(Vec::new());
                let Cells::Date(all) = self.cells.get_or_insert_with(cells) else {
                    return Err(GiveUp);
                };
                all.reserve(self.rows - all.len());
                extend(all, days, nulls)?;
                self.added(array.len(), nulls);
                Ok(())
            }
            DataType::Boolean => {
                let values = array.as_boolean().values().iter();
                let cells = || Cells::Boolean(Vec::new());
                let Cells::Boolean(all) = self.cells.get_or_insert_with(cells) else {
                    return Err(GiveUp);
                };
                all.reserve(self.rows - all.len());
                all.extend(values);
                self.added(array.len(), nulls);
                Ok(())
            }
            DataType::Utf8 => self.texts(array.as_string::<i32>(), nulls),
            DataType::LargeUtf8 => self.texts(array.as_string::<i64>(), nulls),
            DataType::Utf8View => self.texts(array.as_string_view(), nulls),
            DataType::Timestamp(..) => self.timestamps(array, nulls),
            DataType::Null => Ok((0..array.len()).try_for_each(|_| self.take.missing(None))?),
            DataType::Dictionary(..) => {
                let dictionary = array.as_any_dictionary();
                let values = dictionary.values();
                match values.data_type() {
                    DataType::Utf8 => self.keyed(dictionary, values.as_string::<i32>(), nulls),
                    DataType::LargeUtf8 => self.keyed(dictionary, values.as_string::<i64>(), nulls),
                    DataType::Utf8View => self.keyed(dictionary, values.as_string_view(), nulls),
                    plain => {
                        validate_decimal(array.as_ref()).map_err(|_| GiveUp)?;
                        let plain = arrow_cast::cast(array, plain).map_err(|_| GiveUp)?;
                        self.add(&plain)
                    }
                }
            }
            _ => Err(GiveUp),
        }
    }

    /// Add integers, or the coefficients of decimals of one scale. With each comes whether
    /// it is the number that the file has.
    fn numbers(
        &mut self,
        values: impl ExactSizeIterator<Item = (i64, bool)> + Clone,
        scale: u8,
        nulls: &[bool],
    ) -> Read<()> {
        let added = values.len();
        let rows = self.rows;
        let cells = self.cells.get_or_insert_with(|| {
            let all = Vec::with_capacity(rows);
            match self.field.data_type {
                Type::Decimal => Cells::Decimal(Decimals {
                    coefficients: Coefficients::Narrow(all),
                    scales: Scales::One(scale),
                }),
                _ => Cells::Int64(all),
            }
        });
        match cells {
            Cells::Int64(all) => extend(all, values, nulls)?,
            Cells::Decimal(Decimals {
                coefficients: Coefficients::Narrow(all),
                scales: Scales::One(one),
            }) if *one == scale && scale <= MOST_DIGITS => {
                let within =
                    |(value, own): (i64, bool)| (value, own && value.unsigned_abs() <= LARGEST);
                extend(all, values.map(within), nulls)?;
            }
            _ => return Err(GiveUp),
        }
        self.added(added, nulls);
        Ok(())
    }

    /// Note which of the last `count` values are missing.
    fn added(&mut self, count: usize, nulls: &[bool]) {
        let before = self.len() - count;
        if !nulls.is_empty() {
            self.nulls.resize(before, false);
            self.nulls.extend_from_slice(nulls);
        } else if !self.nulls.is_empty() {
            self.nulls.resize(before + count, false);
        }
    }

    fn texts<'t>(&mut self, texts: impl ArrayAccessor<Item = &'t str>, nulls: &[bool]) -> Read<()> {
        let mut together = 0;
        for at in 0..texts.len() {
            if nulls.get(at) == Some(&true) {
                self.take.missing(None)?;
                continue;
            }
            let text = texts.value(at).as_bytes();
            self.longest = self.longest.max(text.len());
            together += text.len();
            self.take.text(text, Form::Text)?;
        }
        self.together = self.together.max(together);
        Ok(())
    }

    /// Add the entries of a dictionary, which are `texts`, that an array has.
    fn keyed<'t>(
        &mut self,
        dictionary: &dyn AnyDictionaryArray,
        texts: impl ArrayAccessor<Item = &'t str>,
        nulls: &[bool],
    ) -> Read<()> {
        let values = dictionary.values();
        let known = self.entries.take().filter(|(known, _)| {
            // Then it is the same memory, which nothing changes as long as it is held here.
            known.to_data().ptr_eq(&values.to_data())
        });
        let (_, codes) = self
            .entries
            .insert(known.unwrap_or_else(|| (Arc::clone(values), vec![0; values.len()])));
        // Without entries all values are missing.
        let keys = match values.is_empty() {
            true => vec![0; dictionary.len()],
            false => dictionary.normalized_keys(),
        };
        let mut together = 0;
        for (at, key) in keys.into_iter().enumerate() {
            if nulls.get(at) == Some(&true) {
                self.take.missing(None)?;
                continue;
            }
            let known = codes.get_mut(key).ok_or(GiveUp)?;
            let text = texts.value(key).as_bytes();
            self.longest = self.longest.max(text.len());
            together += text.len();
            self.take.entry(known, text)?;
        }
        self.together = self.together.max(together);
        Ok(())
    }

    fn timestamps(&mut self, array: &ArrayRef, nulls: &[bool]) -> Read<()> {
        for at in 0..array.len() {
            if nulls.get(at) == Some(&true) {
                self.take.missing(None)?;
                continue;
            }
            let timestamp = decode_arrow_timestamp(array.as_ref(), at, self.timezone);
            let (_, text) = timestamp.map_err(|_| GiveUp)?;
            self.take.timestamp(&text)?;
        }
        Ok(())
    }

    fn finish(mut self, limits: &Limits) -> Read<Taken> {
        if self.longest > limits.field_bytes {
            return Err(GiveUp);
        }
        // A batch there has records of at most two arrays here. Its buffers grow by doubling.
        let texts = (CHUNK_ROWS * self.longest).min(2 * self.together);
        let batch = 2 * texts + 4 * self.shared + CHUNK_ROWS * 64;
        let filling = match self.cells {
            None => self.take.filled(),
            Some(cells) => {
                let form = match cells {
                    Cells::Boolean(_) => Form::Boolean,
                    Cells::Date(_) => Form::Text,
                    _ => Form::Number,
                };
                Filling::of_cells(cells, self.nulls, form)
            }
        };
        Ok(Taken { filling, batch })
    }
}

/// Add `values`, each of which comes with whether the column can hold it. Only a missing one
/// can be any other value.
fn extend<T: Copy + Default>(
    all: &mut Vec<T>,
    values: impl Iterator<Item = (T, bool)> + Clone,
    nulls: &[bool],
) -> Read<()> {
    let first = all.len();
    let mut fit = true;
    all.extend(values.clone().map(|(value, fits)| {
        fit &= fits;
        value
    }));
    if fit {
        return Ok(());
    }
    for (at, (_, fits)) in values.enumerate() {
        if !fits {
            if nulls.get(at) != Some(&true) {
                return Err(GiveUp);
            }
            all[first + at] = T::default();
        }
    }
    Ok(())
}
