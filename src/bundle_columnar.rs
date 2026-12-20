//! Typed Arrow batches for atomic Parquet and Arrow IPC bundle delivery.
use crate::{
    bundle::{BudgetWriter, fail, writer_error},
    dates,
    model::{Phase, Result, Type, Value},
};
use datafusion::arrow::{
    array::{
        Array, ArrayRef, BooleanArray, Date32Array, Int64Array, StringArray,
        TimestampNanosecondArray,
    },
    datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit},
    ipc,
    record_batch::RecordBatch,
};
use parquet::arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder};
use serde::Deserialize;
use std::{collections::BTreeMap, fs::File, sync::Arc};

/// Physical encoding of every table in a directory bundle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleFormat {
    #[default]
    Csv,
    Parquet,
    Arrow,
}

impl BundleFormat {
    /// Parse the encoding name accepted by all authoring APIs.
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "csv" => Ok(Self::Csv),
            "parquet" => Ok(Self::Parquet),
            "arrow" => Ok(Self::Arrow),
            _ => Err(fail(
                "INVALID_BUNDLE_FORMAT",
                "bundle_format must be csv, parquet or arrow",
            )),
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
            Self::Arrow => "arrow",
        }
    }
}

pub(crate) struct TableSchema {
    pub(crate) arrow: SchemaRef,
    types: Vec<Type>,
}

impl TableSchema {
    pub(crate) fn new(columns: &serde_json::Value) -> Result<Self> {
        let columns = columns
            .as_array()
            .ok_or_else(|| fail("INVALID_SCHEMA", "table has no columns"))?;
        let mut types = Vec::with_capacity(columns.len());
        let mut fields = Vec::with_capacity(columns.len());
        for column in columns {
            let name = column["name"]
                .as_str()
                .ok_or_else(|| fail("INVALID_SCHEMA", "column lacks a name"))?;
            let kind = match column.get("type") {
                // A literal-null column has no non-null logical type.
                Some(serde_json::Value::Null) => Type::String,
                Some(kind) => Type::deserialize(kind)
                    .map_err(|_| fail("INVALID_SCHEMA", "invalid column scalar type"))?,
                None => return Err(fail("INVALID_SCHEMA", "column lacks a scalar type")),
            };
            let data_type = match kind {
                Type::String | Type::Decimal => DataType::Utf8,
                Type::Boolean => DataType::Boolean,
                Type::Int64 => DataType::Int64,
                Type::Date => DataType::Date32,
                Type::Timestamp => DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())),
            };
            fields.push(Field::new(name, data_type, true));
            types.push(kind);
        }
        Ok(Self {
            arrow: Arc::new(Schema::new(fields)),
            types,
        })
    }
}

enum FileWriter<'a> {
    Parquet(Box<ArrowWriter<BudgetWriter<'a>>>),
    Arrow(ipc::writer::FileWriter<BudgetWriter<'a>>),
}

pub(crate) struct ColumnarWriter<'a> {
    writer: FileWriter<'a>,
    schema: TableSchema,
    rows: Vec<Vec<Value>>,
    bytes: usize,
}

impl<'a> ColumnarWriter<'a> {
    pub(crate) fn new(
        format: BundleFormat,
        file: BudgetWriter<'a>,
        schema: TableSchema,
    ) -> Result<Self> {
        let writer = match format {
            BundleFormat::Parquet => FileWriter::Parquet(Box::new(
                ArrowWriter::try_new(file, schema.arrow.clone(), None)
                    .map_err(|e| writer_error(e.to_string()))?,
            )),
            BundleFormat::Arrow => FileWriter::Arrow(
                ipc::writer::FileWriter::try_new(file, &schema.arrow)
                    .map_err(|e| writer_error(e.to_string()))?,
            ),
            BundleFormat::Csv => unreachable!("CSV has its own writer"),
        };
        Ok(Self {
            writer,
            schema,
            rows: Vec::new(),
            bytes: 0,
        })
    }

    pub(crate) fn row(&mut self, columns: &[String], row: &BTreeMap<String, Value>) -> Result<()> {
        self.bytes += crate::admission::result_row_size(row);
        self.rows
            .push(columns.iter().map(|name| row[name].clone()).collect());
        if self.rows.len() >= 4096 || self.bytes >= 4 * 1024 * 1024 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let arrays = self
            .schema
            .types
            .iter()
            .enumerate()
            .map(|(index, kind)| array(kind, self.rows.iter().map(|row| &row[index])))
            .collect::<Result<Vec<_>>>()?;
        let batch = RecordBatch::try_new(self.schema.arrow.clone(), arrays)
            .map_err(|e| writer_error(e.to_string()))?;
        match &mut self.writer {
            FileWriter::Parquet(writer) => writer
                .write(&batch)
                .and_then(|_| writer.flush())
                .map_err(|e| writer_error(e.to_string()))?,
            FileWriter::Arrow(writer) => writer
                .write(&batch)
                .map_err(|e| writer_error(e.to_string()))?,
        }
        self.rows.clear();
        self.bytes = 0;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.flush()?;
        match self.writer {
            FileWriter::Parquet(writer) => writer
                .close()
                .map(|_| ())
                .map_err(|e| writer_error(e.to_string())),
            FileWriter::Arrow(mut writer) => {
                writer.finish().map_err(|e| writer_error(e.to_string()))
            }
        }
    }
}

fn scalar<'a, T>(
    value: &'a Value,
    convert: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>> {
    if value == &Value::Null {
        Ok(None)
    } else {
        convert(value).map(Some).ok_or_else(|| {
            fail(
                "INVALID_SCHEMA",
                "output value does not match its columnar type or range",
            )
        })
    }
}

fn array<'a>(kind: &Type, values: impl Iterator<Item = &'a Value>) -> Result<ArrayRef> {
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
    macro_rules! build {
        ($array:ty, $convert:expr) => {
            <$array>::from(
                values
                    .map(|v| scalar(v, $convert))
                    .collect::<Result<Vec<_>>>()?,
            )
        };
    }
    Ok(match kind {
        Type::String | Type::Decimal => Arc::new(build!(StringArray, |v: &'a Value| match v {
            Value::String { value } | Value::Decimal { value, .. } => Some(value.as_str()),
            _ => None,
        })),
        Type::Int64 => Arc::new(build!(Int64Array, |v| match v {
            Value::Int64 { value } => value.parse::<i64>().ok(),
            _ => None,
        })),
        Type::Boolean => Arc::new(build!(BooleanArray, |v| match v {
            Value::Boolean { value } => Some(*value),
            _ => None,
        })),
        Type::Date => Arc::new(build!(Date32Array, |v| match v {
            Value::Date { value } => chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .ok()
                .and_then(|day| i32::try_from((day - epoch).num_days()).ok()),
            _ => None,
        })),
        Type::Timestamp => Arc::new(
            build!(TimestampNanosecondArray, |v| match v {
                Value::Timestamp { value } => dates::parse_timestamp_strict(value, Phase::Delivery)
                    .ok()
                    .and_then(|timestamp| timestamp.timestamp_nanos_opt()),
                _ => None,
            })
            .with_timezone("UTC"),
        ),
    })
}

pub(crate) fn visit(
    file: File,
    format: BundleFormat,
    schema: TableSchema,
    mut row: impl FnMut(&mut [Value]) -> Result<()>,
) -> Result<()> {
    let invalid = |e: &dyn std::fmt::Display| fail("INVALID_BUNDLE", e.to_string());
    let batches: Box<dyn Iterator<Item = _>> = match format {
        BundleFormat::Arrow => {
            let reader = ipc::reader::FileReader::try_new(file, None).map_err(|e| invalid(&e))?;
            if reader.schema().fields() != schema.arrow.fields() {
                return Err(fail(
                    "INVALID_BUNDLE",
                    "Arrow table does not match its schema",
                ));
            }
            Box::new(reader)
        }
        BundleFormat::Parquet => {
            let builder =
                ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| invalid(&e))?;
            if builder.schema().fields() != schema.arrow.fields() {
                return Err(fail(
                    "INVALID_BUNDLE",
                    "Parquet table does not match its schema",
                ));
            }
            Box::new(builder.build().map_err(|e| invalid(&e))?)
        }
        BundleFormat::Csv => unreachable!("CSV has its own reader"),
    };
    let mut values = Vec::with_capacity(schema.types.len());
    for batch in batches {
        let batch = batch.map_err(|e| invalid(&e))?;
        for index in 0..batch.num_rows() {
            values.clear();
            for (column, kind) in batch.columns().iter().zip(&schema.types) {
                values.push(cell(column.as_ref(), kind, index)?);
            }
            row(&mut values)?;
        }
    }
    Ok(())
}

fn cell(array: &dyn Array, kind: &Type, index: usize) -> Result<Value> {
    if array.is_null(index) {
        return Ok(Value::Null);
    }
    macro_rules! get {
        ($array:ty) => {
            array
                .as_any()
                .downcast_ref::<$array>()
                .ok_or_else(|| fail("INVALID_BUNDLE", "columnar array type mismatch"))?
                .value(index)
        };
    }
    Ok(match kind {
        Type::String => Value::String {
            value: get!(StringArray).into(),
        },
        Type::Decimal => {
            let text = get!(StringArray);
            crate::scalar::Decimal::validate_fixed_text(text)
                .map_err(|_| fail("INVALID_BUNDLE", "invalid exact decimal"))?;
            Value::Decimal { value: text.into() }
        }
        Type::Boolean => Value::Boolean {
            value: get!(BooleanArray),
        },
        Type::Int64 => Value::Int64 {
            value: get!(Int64Array).to_string().into(),
        },
        Type::Date => {
            let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
            let day = epoch
                .checked_add_signed(chrono::TimeDelta::days(i64::from(get!(Date32Array))))
                .ok_or_else(|| fail("INVALID_BUNDLE", "invalid Date32 value"))?;
            Value::Date {
                value: day.to_string().into(),
            }
        }
        Type::Timestamp => Value::Timestamp {
            value: dates::format_timestamp_utc(
                chrono::DateTime::from_timestamp_nanos(get!(TimestampNanosecondArray)),
                Phase::Delivery,
            )?,
        },
    })
}
