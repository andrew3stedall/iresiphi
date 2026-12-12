//! Give the records of sources to a caller as Arrow batches.
use super::{
    check_cancel, err,
    materialize::{Retention, materialize_sources},
};
use crate::model::*;
use crate::scalar::Decimal;
use datafusion::arrow::{
    array::{
        ArrayRef, BooleanArray, Date32Array, Decimal128Array, Decimal256Array, Int64Array,
        StringArray,
    },
    datatypes::{DataType, Field as ArrowField, Schema, i256},
    record_batch::RecordBatch,
};
use num_traits::Signed;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// One owned typed batch and its source observations. Exact decimals and dates use
/// Arrow Decimal128 and Date32; evidence remains separate from calculation arrays.
pub struct AdapterBatch {
    pub batch: RecordBatch,
    pub observations: Vec<Row>,
}

/// Pull delivery over an admitted source materialization. Only the requested batch
/// is converted to Arrow. Input parsing currently materializes the bounded source.
pub struct SourceBatches<'a> {
    pub(super) cancel: &'a AtomicBool,
    pub(super) rows: std::vec::IntoIter<Row>,
    pub(super) fields: Vec<(String, Field)>,
    pub(super) batch_rows: usize,
}

impl Iterator for SourceBatches<'_> {
    type Item = Result<AdapterBatch>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Err(error) = check_cancel(self.cancel) {
            if self.rows.len() == 0 {
                return None;
            }
            self.rows = Vec::new().into_iter();
            return Some(Err(error));
        }
        let observations: Vec<_> = self.rows.by_ref().take(self.batch_rows).collect();
        if observations.is_empty() {
            return None;
        }
        Some(typed_batch(&self.fields, observations))
    }
}

pub(super) fn typed_batch(
    fields: &[(String, Field)],
    observations: Vec<Row>,
) -> Result<AdapterBatch> {
    let batch = typed_columns(fields, observations.iter())?;
    Ok(AdapterBatch {
        batch,
        observations,
    })
}

/// The typed columns of `observations`; also the typed conversion check of
/// records that stay where they are.
pub(super) fn typed_columns<'r>(
    fields: &[(String, Field)],
    observations: impl Iterator<Item = &'r Row> + Clone,
) -> Result<RecordBatch> {
    let mut arrays: Vec<ArrayRef> = Vec::new();
    let mut schema = Vec::new();
    for (name, field) in fields {
        let values: Vec<_> = observations
            .clone()
            .map(|r| r.fields.get(name).unwrap_or(&Value::Null))
            .collect();
        let (data_type, array): (DataType, ArrayRef) = match field.data_type {
            Type::Boolean => (
                DataType::Boolean,
                Arc::new(BooleanArray::from(
                    values
                        .iter()
                        .map(|v| match v {
                            Value::Boolean { value } => Some(*value),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )),
            ),
            Type::Int64 => {
                let values = values
                    .iter()
                    .map(|v| match v {
                        Value::Int64 { value } => value
                            .parse::<i64>()
                            .map(Some)
                            .map_err(|_| err("INVALID_VALUE", "integer transport")),
                        _ => Ok(None),
                    })
                    .collect::<Result<Vec<_>>>()?;
                (DataType::Int64, Arc::new(Int64Array::from(values)))
            }
            Type::String => (
                DataType::Utf8,
                Arc::new(StringArray::from(
                    values
                        .iter()
                        .map(|v| match v {
                            Value::String { value } => Some(value.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )),
            ),
            Type::Decimal => decimal_column(&values)?,
            Type::Date => {
                let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
                let values = values
                    .iter()
                    .map(|v| match v {
                        Value::Date { value } => {
                            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                                .map(|d| Some(d.signed_duration_since(epoch).num_days() as i32))
                                .map_err(|_| err("INVALID_DATE", "date transport"))
                        }
                        _ => Ok(None),
                    })
                    .collect::<Result<Vec<_>>>()?;
                (DataType::Date32, Arc::new(Date32Array::from(values)))
            }
        };
        schema.push(ArrowField::new(name, data_type, field.nullable));
        arrays.push(array);
    }
    RecordBatch::try_new(Arc::new(Schema::new(schema)), arrays)
        .map_err(|e| err("INVALID_SCHEMA", e.to_string()))
}

/// An array of exact decimals at the largest scale among them: Decimal128 when every
/// value fits its precision, and Decimal256 otherwise.
fn decimal_column(values: &[&Value]) -> Result<(DataType, ArrayRef)> {
    let parsed: Vec<Option<Decimal>> = values
        .iter()
        .map(|v| match v {
            Value::Decimal { value } => Decimal::parse(value)
                .map(Some)
                .map_err(|e| err("INVALID_DECIMAL", e.to_string())),
            _ => Ok(None),
        })
        .collect::<Result<Vec<_>>>()?;
    let max_scale = parsed.iter().flatten().map(|d| d.scale).max().unwrap_or(0);
    let max_int_digits = parsed
        .iter()
        .flatten()
        .map(|d| d.int_digits())
        .max()
        .unwrap_or(0);
    if max_int_digits.saturating_add(max_scale) <= crate::scalar::MAX_PRECISION {
        let precision = crate::scalar::MAX_PRECISION;
        let scaled: Vec<Option<i128>> = parsed
            .iter()
            .map(|opt| {
                opt.map(|d| {
                    let factor = 10i128.pow(u32::from(max_scale - d.scale));
                    d.coefficient * factor
                })
            })
            .collect();
        let array = Decimal128Array::from(scaled)
            .with_precision_and_scale(precision, max_scale as i8)
            .map_err(|e| err("INVALID_SCHEMA", e.to_string()))?;
        return Ok((
            DataType::Decimal128(precision, max_scale as i8),
            Arc::new(array),
        ));
    }
    let precision = 76u8;
    let scaled: Vec<Option<i256>> = parsed
        .iter()
        .map(|opt| {
            opt.map(|d| {
                let v = num_bigint::BigInt::from(d.coefficient)
                    * num_bigint::BigInt::from(10).pow(u32::from(max_scale - d.scale));
                let bytes = v.to_signed_bytes_le();
                let sign_ext = if v.is_negative() { 0xffu8 } else { 0x00u8 };
                let mut buf = [sign_ext; 32];
                buf[..bytes.len()].copy_from_slice(&bytes);
                i256::from_le_bytes(buf)
            })
        })
        .collect();
    let array = Decimal256Array::from(scaled)
        .with_precision_and_scale(precision, max_scale as i8)
        .map_err(|e| err("INVALID_SCHEMA", e.to_string()))?;
    Ok((
        DataType::Decimal256(precision, max_scale as i8),
        Arc::new(array),
    ))
}

/// Open all requested local sources as owned, typed pull-delivery iterators.
/// Admission/parsing is eager; this is not a streaming parser or whole-process RSS bound.
pub fn read_batches<'a>(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &'a AtomicBool,
) -> Result<BTreeMap<String, SourceBatches<'a>>> {
    let rows = materialize_sources(recipe, bindings, policy, cancel, &Retention::default())?.rows;
    rows.into_iter()
        .map(|(id, rows)| {
            let source = recipe
                .sources
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| err("INVALID_SOURCE", "missing source declaration"))?;
            Ok((
                id,
                SourceBatches {
                    cancel,
                    rows: rows.into_iter(),
                    fields: source
                        .projection
                        .fields
                        .iter()
                        .map(|(n, f)| (n.clone(), f.clone()))
                        .collect(),
                    batch_rows: policy.limits.batch_rows.max(1),
                },
            ))
        })
        .collect()
}
