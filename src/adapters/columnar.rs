//! Read flat Arrow and Parquet columns through the same typed record decoder.
use super::{
    budgets::limit,
    check_cancel,
    decode::{CHUNK_ROWS, Shared},
    err,
    formats::{Format, Formats},
    readings::Stored,
    rows::RowSink,
    values::{ValueFailures, value_from_text},
};
use crate::model::*;
use bytes::Bytes;
use datafusion::arrow::{
    array::RecordBatch,
    datatypes::{DataType, Schema, SchemaRef},
    ipc::reader::{FileReader, StreamReader},
    util::display::{ArrayFormatter, FormatOptions},
};
use parquet::arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder};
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

fn columns(schema: &Schema, source: &Source) -> Result<Vec<usize>> {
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
                let mut indices = check_types(source, schema)?;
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
            for group in builder.metadata().row_groups() {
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

pub(super) fn inspect_schema(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<()> {
    open(binding, bytes, Some(source), true, limits, cancel).map(|_| ())
}

fn check_types(source: &Source, schema: &Schema) -> Result<Vec<usize>> {
    let indices = columns(schema, source)?;
    for ((name, field), index) in source.projection.fields.iter().zip(&indices) {
        let data_type = schema.field(*index).data_type();
        let compatible = match (stored(data_type), &field.data_type) {
            (Stored::Number, Type::Int64) => logical_type(data_type).is_integer(),
            (Stored::Number, Type::Decimal)
            | (Stored::Boolean, Type::Boolean)
            | (Stored::Date, Type::Date)
            | (Stored::Text, _) => true,
            _ => *logical_type(data_type) == DataType::Null,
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

fn logical_type(data_type: &DataType) -> &DataType {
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
        kind if kind.is_integer() || kind.is_decimal() => Stored::Number,
        DataType::Float16 | DataType::Float32 | DataType::Float64 => Stored::Real,
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => Stored::Blob,
        _ => Stored::Other,
    }
}

pub(super) fn format_column(
    array: &dyn datafusion::arrow::array::Array,
    adapter: Adapter,
) -> Result<ArrayFormatter<'_>> {
    validate_decimal(array).map_err(|_| invalid(adapter))?;
    ArrayFormatter::try_new(array, &FormatOptions::default()).map_err(|_| invalid(adapter))
}

/// Arrow's formatter assumes coefficients fit their declared precision.
fn validate_decimal(
    array: &dyn datafusion::arrow::array::Array,
) -> std::result::Result<(), datafusion::arrow::error::ArrowError> {
    use datafusion::arrow::array::AsArray;
    use datafusion::arrow::datatypes::{
        Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type,
    };

    // Validate against the declared coefficient precision independently of whether
    // the decimal point is to the left or to the right of the coefficient.
    fn validate<T: datafusion::arrow::datatypes::DecimalType>(
        array: &datafusion::arrow::array::PrimitiveArray<T>,
        precision: u8,
    ) -> std::result::Result<(), datafusion::arrow::error::ArrowError> {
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
                let text = if nulls.as_ref().is_some_and(|nulls| nulls.is_null(index)) {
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
