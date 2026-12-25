//! Read flat Arrow and Parquet columns through the same typed record decoder.
use super::{
    budgets::limit,
    check_cancel,
    column_rows::RowSink,
    decode::{CHUNK_ROWS, Shared},
    err,
    formats::{Format, Formats},
    readings::Stored,
    values::{ValueFailures, value_from_text},
};
use crate::model::*;
use arrow_array::{Array, PrimitiveArray, RecordBatch, cast::AsArray};
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_ipc::reader::{FileReader, StreamReader};
use arrow_schema::{ArrowError, DataType, Schema, SchemaRef};
use bytes::Bytes;
use parquet::arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder};
use parquet::file::metadata::ParquetMetaData;
use std::{collections::BTreeSet, fmt::Write, io::Cursor, sync::atomic::AtomicBool};

type Batches<'a> = Box<dyn Iterator<Item = Result<RecordBatch>> + 'a>;

pub(super) fn invalid(adapter: Adapter) -> Error {
    err(
        if adapter == Adapter::Parquet {
            "INVALID_PARQUET"
        } else {
            "INVALID_ARROW"
        },
        format!("cannot decode the {adapter} source"),
    )
}

/// The column that each field reads.
pub(super) fn columns(schema: &Schema, source: &Source) -> Result<Vec<usize>> {
    let mut names = BTreeSet::new();
    if schema.fields().iter().any(|f| !names.insert(f.name())) {
        return Err(err(
            "INVALID_PROJECTION",
            "duplicate column name in the source",
        ));
    }
    if source.projection.array.is_some() || source.projection.fields.values().any(|f| f.header) {
        return Err(err(
            "INVALID_PROJECTION",
            "a columnar projection declares no array or header fields",
        ));
    }
    source
        .projection
        .fields
        .values()
        .map(|field| {
            let name = field.path.strip_prefix('/').unwrap_or(&field.path);
            schema.index_of(name).map_err(|_| {
                err(
                    "INVALID_PROJECTION",
                    format!("declared column {name} is not present in the source"),
                )
            })
        })
        .collect()
}

/// Read only the schema for bound validation. Otherwise, select the requested columns
/// before decoding record batches.
pub(super) fn open<'a>(
    binding: &Binding,
    bytes: &'a [u8],
    source: Option<&Source>,
    schema_only: bool,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<(SchemaRef, Batches<'a>)> {
    let selected = |schema: &Schema| {
        source
            .map(|source| {
                let formats = Formats::from_binding(source, binding)?;
                let mut indices = check_types(source, schema, &formats)?;
                indices.sort_unstable();
                indices.dedup();
                Ok(indices)
            })
            .transpose()
    };
    let empty = || Box::new(std::iter::empty()) as Batches<'a>;
    match binding.adapter {
        Adapter::Parquet => {
            let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::copy_from_slice(bytes))
                .map_err(|_| invalid(binding.adapter))?;
            let schema = builder.schema().clone();
            let projection = selected(&schema)?;
            if schema_only {
                return Ok((schema, empty()));
            }
            let mask = projection.map_or_else(ProjectionMask::all, |indices| {
                ProjectionMask::roots(builder.parquet_schema(), indices)
            });
            check_row_groups(builder.metadata(), &mask, limits, cancel)?;
            let reader = builder
                .with_projection(mask)
                .with_batch_size(limits.batch_rows.clamp(1, CHUNK_ROWS))
                .build()
                .map_err(|_| invalid(binding.adapter))?;
            Ok((
                schema,
                Box::new(reader.map(move |batch| batch.map_err(|_| invalid(Adapter::Parquet)))),
            ))
        }
        Adapter::Arrow => {
            let schema = std::sync::Arc::new(super::columnar_ipc::schema(bytes)?);
            let projection = selected(&schema)?;
            if schema_only {
                return Ok((schema, empty()));
            }
            super::columnar_ipc::preflight(bytes, limits.engine_bytes, cancel)?;
            macro_rules! ipc {
                ($reader:ident) => {{
                    let reader = $reader::try_new(Cursor::new(bytes), projection)
                        .map_err(|_| invalid(Adapter::Arrow))?;
                    Ok((
                        schema,
                        Box::new(reader.map(|batch| batch.map_err(|_| invalid(Adapter::Arrow))))
                            as Batches<'a>,
                    ))
                }};
            }
            if bytes.starts_with(b"ARROW1") {
                ipc!(FileReader)
            } else {
                ipc!(StreamReader)
            }
        }
        _ => unreachable!("columnar reader called for another adapter"),
    }
}

/// Check how much the columns of `mask` expand to, which the engine takes a row group at a
/// time.
pub(super) fn check_row_groups(
    metadata: &ParquetMetaData,
    mask: &ProjectionMask,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<()> {
    for group in metadata.row_groups() {
        check_cancel(cancel)?;
        let mut decoded = 0usize;
        for (index, column) in group.columns().iter().enumerate() {
            if mask.leaf_included(index) {
                let size = usize::try_from(column.uncompressed_size())
                    .map_err(|_| invalid(Adapter::Parquet))?;
                decoded = decoded.saturating_add(size);
            }
        }
        limit(
            decoded <= limits.engine_bytes,
            "uncompressed Parquet row group bytes",
        )?;
    }
    Ok(())
}

pub(super) fn inspect_schema(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<()> {
    open(binding, bytes, Some(source), true, limits, cancel).map(|_| ())
}

/// The column that each field reads, when the types of all of them go together.
pub(super) fn check_types(
    source: &Source,
    schema: &Schema,
    formats: &Formats,
) -> Result<Vec<usize>> {
    let indices = columns(schema, source)?;
    for ((name, field), index) in source.projection.fields.iter().zip(&indices) {
        let data_type = schema.field(*index).data_type();
        let logical = logical_type(data_type);
        if let (DataType::Timestamp(_, None), Type::Timestamp) = (logical, &field.data_type) {
            if formats.timezone(name).is_none() {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!(
                        "column for field {name} is a timezone-naive Arrow timestamp ({data_type}); declare timezone in the binding"
                    ),
                ));
            }
            continue;
        }
        let compatible = match (stored(data_type), &field.data_type) {
            (Stored::Number, Type::Int64) => logical.is_integer(),
            (Stored::Number, Type::Decimal)
            | (Stored::Boolean, Type::Boolean)
            | (Stored::Date, Type::Date)
            | (Stored::Timestamp, Type::Timestamp)
            | (Stored::Text, _) => true,
            _ => *logical == DataType::Null,
        };
        if !compatible {
            return Err(err(
                "INVALID_PROJECTION",
                format!("column for field {name} has incompatible Arrow type {data_type}"),
            ));
        }
    }
    Ok(indices)
}

/// The type of the values, whether or not they are in a dictionary.
pub(super) fn logical_type(data_type: &DataType) -> &DataType {
    match data_type {
        DataType::Dictionary(_, value) => logical_type(value),
        _ => data_type,
    }
}

pub(super) fn stored(data_type: &DataType) -> Stored {
    match logical_type(data_type) {
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => Stored::Text,
        DataType::Boolean => Stored::Boolean,
        DataType::Date32 => Stored::Date,
        DataType::Timestamp(_, Some(_)) => Stored::Timestamp,
        kind if kind.is_integer() || kind.is_decimal() => Stored::Number,
        DataType::Float16 | DataType::Float32 | DataType::Float64 => Stored::Real,
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => Stored::Blob,
        _ => Stored::Other,
    }
}

pub(super) fn format_column(array: &dyn Array, adapter: Adapter) -> Result<ArrayFormatter<'_>> {
    validate_decimal(array).map_err(|_| invalid(adapter))?;
    ArrayFormatter::try_new(array, &FormatOptions::default()).map_err(|_| invalid(adapter))
}

/// Arrow's formatter assumes coefficients fit their declared precision.
pub(super) fn validate_decimal(array: &dyn Array) -> std::result::Result<(), ArrowError> {
    use arrow_array::types::{
        Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type, DecimalType,
    };

    // Validate against the declared coefficient precision independently of whether
    // the decimal point is to the left or to the right of the coefficient.
    fn validate<T: DecimalType>(
        array: &PrimitiveArray<T>,
        precision: u8,
    ) -> std::result::Result<(), ArrowError> {
        array
            .clone()
            .with_precision_and_scale(precision, 0)?
            .validate_decimal_precision(precision)
    }
    match array.data_type() {
        DataType::Decimal32(precision, _) => {
            validate(array.as_primitive::<Decimal32Type>(), *precision)
        }
        DataType::Decimal64(precision, _) => {
            validate(array.as_primitive::<Decimal64Type>(), *precision)
        }
        DataType::Decimal128(precision, _) => {
            validate(array.as_primitive::<Decimal128Type>(), *precision)
        }
        DataType::Decimal256(precision, _) => {
            validate(array.as_primitive::<Decimal256Type>(), *precision)
        }
        DataType::Dictionary(_, _) => validate_decimal(array.as_any_dictionary().values().as_ref()),
        _ => Ok(()),
    }
}

/// Decode a single non-null Arrow Timestamp element into canonical UTC text.
pub(super) fn decode_arrow_timestamp(
    array: &dyn arrow_array::Array,
    index: usize,
    timezone: Option<crate::dates::DeclaredTimeZone>,
) -> Result<(Value, String)> {
    use arrow_array::cast::AsArray;
    use arrow_array::types::{
        TimestampMicrosecondType, TimestampMillisecondType, TimestampNanosecondType,
        TimestampSecondType,
    };
    use arrow_schema::TimeUnit;
    if let DataType::Dictionary(_, _) = array.data_type() {
        let dict = array.as_any_dictionary();
        let key_index = dict.normalized_keys()[index];
        return decode_arrow_timestamp(dict.values().as_ref(), key_index, timezone);
    }
    let DataType::Timestamp(unit, tz_meta) = array.data_type() else {
        unreachable!("decode_arrow_timestamp called for non-timestamp array");
    };
    let raw_i64 = match unit {
        TimeUnit::Second => array.as_primitive::<TimestampSecondType>().value(index),
        TimeUnit::Millisecond => array
            .as_primitive::<TimestampMillisecondType>()
            .value(index),
        TimeUnit::Microsecond => array
            .as_primitive::<TimestampMicrosecondType>()
            .value(index),
        TimeUnit::Nanosecond => array.as_primitive::<TimestampNanosecondType>().value(index),
    };
    let utc = match unit {
        TimeUnit::Second => chrono::DateTime::from_timestamp(raw_i64, 0),
        TimeUnit::Millisecond => chrono::DateTime::from_timestamp_millis(raw_i64),
        TimeUnit::Microsecond => chrono::DateTime::from_timestamp_micros(raw_i64),
        TimeUnit::Nanosecond => Some(chrono::DateTime::from_timestamp_nanos(raw_i64)),
    }
    .ok_or_else(|| err("INVALID_TIMESTAMP", "Arrow timestamp out of range"))?;
    let utc = if tz_meta.is_some() {
        utc
    } else {
        let tz = timezone.ok_or_else(|| {
            err(
                "INVALID_TIMESTAMP",
                "timezone-naive Arrow timestamp requires timezone in the binding",
            )
        })?;
        tz.local_to_utc(utc.naive_utc(), Phase::Source)?
    };
    let canonical = crate::dates::format_timestamp_utc(utc, Phase::Source)?;
    let raw = canonical.to_string();
    Ok((Value::Timestamp { value: canonical }, raw))
}

pub(super) fn read(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    rows: &mut dyn RowSink,
) -> Result<()> {
    check_cancel(cancel)?;
    let (_, batches) = open(binding, bytes, Some(source), false, &policy.limits, cancel)?;
    let shared = Shared::new(source, reference);
    let formats = Formats::from_binding(source, binding)?;
    let mut failures = ValueFailures::default();
    let mut number = 0;
    for batch in batches {
        check_cancel(cancel)?;
        let batch = batch?;
        limit(
            batch.get_array_memory_size() <= policy.limits.engine_bytes,
            "decoded columnar batch bytes",
        )?;
        let columns = columns(&batch.schema(), source)?;
        let readers = columns
            .iter()
            .map(|index| {
                let array = batch.column(*index);
                Ok((
                    format_column(array.as_ref(), binding.adapter)?,
                    array.logical_nulls(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        for index in 0..batch.num_rows() {
            check_cancel(cancel)?;
            number += 1;
            limit(number <= policy.limits.lookup_rows, "source row count")?;
            let mut row = shared.blank();
            let _ = write!(row.reference.location, "record:{number}");
            let mut valid = true;
            for (((name, field), column), (reader, nulls)) in
                source.projection.fields.iter().zip(&columns).zip(&readers)
            {
                let array = batch.column(*column);
                let kind = stored(array.data_type());
                let is_null = nulls.as_ref().is_some_and(|nulls| nulls.is_null(index));
                if matches!(logical_type(array.data_type()), DataType::Timestamp(_, _))
                    && field.data_type == Type::Timestamp
                {
                    let decoded = if is_null {
                        value_from_text(None, name, field, Format::Plain)
                            .map(|value| (value, serde_json::Value::Null))
                    } else {
                        decode_arrow_timestamp(array.as_ref(), index, formats.timezone(name))
                            .map(|(value, raw)| (value, raw.into()))
                    };
                    match decoded {
                        Ok((value, raw)) => {
                            row.fields.insert_borrowed(name, value);
                            row.raw.insert_borrowed(name, raw);
                        }
                        Err(error) => {
                            failures.record(error, &row.reference)?;
                            valid = false;
                            break;
                        }
                    }
                    continue;
                }
                let text = if is_null {
                    None
                } else {
                    Some(
                        reader
                            .value(index)
                            .try_to_string()
                            .map_err(|_| invalid(binding.adapter))?,
                    )
                };
                limit(
                    text.as_ref()
                        .is_none_or(|text| text.len() <= policy.limits.field_bytes),
                    "columnar field bytes",
                )?;
                let format = if kind == Stored::Text {
                    formats.of(name)
                } else {
                    Format::Plain
                };
                match value_from_text(text.as_deref(), name, field, format) {
                    Ok(value) => {
                        let raw = match (kind, text) {
                            (Stored::Boolean, Some(text)) => {
                                serde_json::Value::Bool(text == "true")
                            }
                            (Stored::Number, Some(text)) => {
                                serde_json::from_str(&text).unwrap_or(text.into())
                            }
                            (_, Some(text)) => text.into(),
                            (_, None) => serde_json::Value::Null,
                        };
                        row.fields.insert_borrowed(name, value);
                        row.raw.insert_borrowed(name, raw);
                    }
                    Err(error) => {
                        failures.record(error, &row.reference)?;
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                rows.push(row)?;
            }
        }
    }
    failures.finish(policy)
}
