//! Find the matching records of a relationship with a DataFusion join, when the
//! matches might not fit in the memory an index may use.
use super::{check, engine_error, matched::MatchLists, pairs::Sides, qualify::qualified};
use crate::admission::{PARTITIONS, RunControl, WORKER_THREAD, engine_batch_rows};
use crate::held::HeldView;
use crate::model::*;
use datafusion::arrow::array::{Decimal128Array, Int64Array, StringArray, UInt64Array};
use datafusion::arrow::datatypes::{DataType, Field as ArrowField, Schema};
use datafusion::arrow::record_batch::RecordBatch;
use datafusion::common::JoinType;
use datafusion::execution::context::{SessionConfig, SessionContext};
use datafusion::execution::disk_manager::{DiskManagerBuilder, DiskManagerMode};
use datafusion::execution::runtime_env::RuntimeEnvBuilder;
use datafusion::prelude::col;
use datafusion::{
    error::DataFusionError,
    prelude::{DataFrame, Expr as Condition},
};
use futures::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The engine of one join and the threads it works on.
pub(super) struct EngineJoin {
    context: SessionContext,
    runtime: tokio::runtime::Runtime,
}

impl EngineJoin {
    /// An engine that reserves its memory from the run's budget and never spills.
    pub(super) fn new(policy: &Policy, cancel: &RunControl<'_>) -> Result<Self> {
        let environment = RuntimeEnvBuilder::new()
            .with_memory_pool(cancel.memory_pool())
            .with_disk_manager_builder(
                DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled),
            )
            .build_arc()
            .map_err(engine_error)?;
        let context = SessionContext::new_with_config_rt(
            SessionConfig::new()
                .with_target_partitions(PARTITIONS)
                .with_batch_size(engine_batch_rows(policy))
                .with_repartition_joins(false)
                .with_round_robin_repartition(false),
            environment,
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(PARTITIONS)
            .thread_name(WORKER_THREAD)
            .enable_all()
            .build()
            .map_err(engine_error)?;
        Ok(Self { context, runtime })
    }

    /// For each left record, the positions of its matches in source order.
    pub(super) fn pairs(
        &self,
        recipe: &Recipe,
        sides: &Sides<'_>,
        cancel: &AtomicBool,
    ) -> Result<MatchLists> {
        let rel = sides.rel;
        let specs = range_arrow_specs(recipe, rel, sides.left, sides.right)?;
        let ranges: Vec<(usize, &RangeKey, RangeArrowSpec)> = rel
            .range_keys
            .iter()
            .zip(specs)
            .enumerate()
            .map(|(i, (key, spec))| (i, key, spec))
            .collect();
        let validity_is_ts = rel.validity.as_ref().is_some_and(|v| {
            crate::validation::key_field(recipe, &rel.from, &v.date)
                .is_ok_and(|f| f.data_type == Type::Timestamp)
        });
        let left = self
            .context
            .read_batch(batch(
                "l_",
                sides.left,
                |i| {
                    crate::scalar::canonical_key(
                        rel.from_keys
                            .iter()
                            .map(|key| sides.key_value(i, &key.name)),
                    )
                },
                [rel.validity.as_ref().map(|v| v.date.as_str()), None, None],
                validity_is_ts,
                &ranges,
                true,
            )?)
            .map_err(engine_error)?;
        let right = self
            .context
            .read_batch(batch(
                "r_",
                sides.right,
                |i| {
                    crate::scalar::canonical_key(
                        rel.to_keys
                            .iter()
                            .map(|key| sides.target_value(i, &key.name)),
                    )
                },
                [
                    None,
                    rel.validity.as_ref().map(|v| v.valid_from.as_str()),
                    rel.validity.as_ref().map(|v| v.valid_to.as_str()),
                ],
                validity_is_ts,
                &ranges,
                false,
            )?)
            .map_err(engine_error)?;
        check(cancel)?;
        // Too wide for an engine type, these ranges are compared pair by pair.
        let recheck = ranges
            .iter()
            .any(|(_, _, spec)| *spec == RangeArrowSpec::ExactBigInt);
        let mut found = Vec::new();
        self.runtime
            .block_on(async {
                let work = async {
                    let joined = left
                        .join(
                            right,
                            JoinType::Inner,
                            &["l_key"],
                            &["r_key"],
                            join_condition(rel, &ranges),
                        )?
                        .select_columns(&["l_idx", "r_idx"])?;
                    collect_pairs(joined, sides, recheck, &mut found, cancel).await
                };
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        result = &mut work => break result,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {
                            if cancel.load(Ordering::Acquire) {
                                break Err(DataFusionError::Execution("run cancelled".into()));
                            }
                        }
                    }
                }
            })
            .map_err(|e| {
                if cancel.load(Ordering::Acquire) {
                    Error::new("CANCELLED", Phase::Execution, "run cancelled")
                } else {
                    engine_error(e)
                }
            })?;
        Ok(MatchLists::from_pairs(sides.left.len(), found))
    }
}

/// Read the joined pairs of positions, dropping each batch before the next is
/// pulled. The join already applied the key, the dates and the ranges it can
/// compare; `recheck` applies the rest.
async fn collect_pairs(
    joined: DataFrame,
    sides: &Sides<'_>,
    recheck: bool,
    found: &mut Vec<(u32, u32)>,
    cancel: &AtomicBool,
) -> std::result::Result<(), DataFusionError> {
    let mut stream = joined.execute_stream().await?;
    while let Some(batch) = stream.next().await {
        let batch = batch?;
        if cancel.load(Ordering::Acquire) {
            return Err(DataFusionError::Execution("run cancelled".into()));
        }
        let positions = |column: usize| {
            batch
                .column(column)
                .as_any()
                .downcast_ref::<UInt64Array>()
                .unwrap()
        };
        let (left, right) = (positions(0), positions(1));
        for n in 0..batch.num_rows() {
            let (l, r) = (left.value(n) as usize, right.value(n) as usize);
            let matches = !recheck
                || qualified(sides.rel, sides.left.at(l), sides.right.at(r))
                    .map_err(|e| DataFusionError::Execution(e.message))?;
            if matches {
                found.push((l as u32, r as u32));
            }
        }
    }
    Ok(())
}

/// The date and range conditions of `rel`, beside the equality of its keys. ISO
/// dates compare correctly as text, and numbers as Arrow integers or decimals of
/// one scale. A null bound is open.
fn join_condition(
    rel: &Relationship,
    ranges: &[(usize, &RangeKey, RangeArrowSpec)],
) -> Option<Condition> {
    let mut condition = rel.validity.as_ref().map(|_| {
        col("l_date")
            .gt_eq(col("r_start"))
            .and(col("r_end").is_null().or(col("l_date").lt(col("r_end"))))
    });
    for &(i, key, spec) in ranges {
        if spec == RangeArrowSpec::ExactBigInt {
            continue;
        }
        let value = || col(format!("l_rk_{i}"));
        let low = || col(format!("r_rk_{i}_lo"));
        let high = || col(format!("r_rk_{i}_hi"));
        let above = match key.bounds {
            RangeBounds::HalfOpen | RangeBounds::Inclusive => value().gt_eq(low()),
            RangeBounds::UpperInclusive | RangeBounds::Exclusive => value().gt(low()),
        };
        let below = match key.bounds {
            RangeBounds::Inclusive | RangeBounds::UpperInclusive => value().lt_eq(high()),
            RangeBounds::HalfOpen | RangeBounds::Exclusive => value().lt(high()),
        };
        let within = value()
            .is_not_null()
            .and(low().is_null().or(above))
            .and(high().is_null().or(below));
        condition = Some(match condition {
            Some(earlier) => earlier.and(within),
            None => within,
        });
    }
    condition
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeArrowSpec {
    Int64,
    Decimal128 { precision: u8, scale: u8 },
    Date,
    Timestamp,
    ExactBigInt,
}

fn range_arrow_specs(
    recipe: &Recipe,
    rel: &Relationship,
    left: &HeldView<'_>,
    right: &HeldView<'_>,
) -> Result<Vec<RangeArrowSpec>> {
    let target = recipe.source(&rel.to).ok_or_else(|| {
        Error::new(
            "MISSING_REFERENCE",
            Phase::Validation,
            format!("source {}", rel.to),
        )
    })?;
    let mut specs = Vec::with_capacity(rel.range_keys.len());
    for rk in &rel.range_keys {
        let val_ty = &crate::validation::key_field(recipe, &rel.from, &rk.value)?.data_type;
        let lo_ty = &target.projection.fields[&rk.lower].data_type;
        let hi_ty = &target.projection.fields[&rk.upper].data_type;
        let spec = match (val_ty, lo_ty, hi_ty) {
            (Type::Int64, Type::Int64, Type::Int64) => RangeArrowSpec::Int64,
            (Type::Date, Type::Date, Type::Date) => RangeArrowSpec::Date,
            (Type::Timestamp, Type::Timestamp, Type::Timestamp) => RangeArrowSpec::Timestamp,
            (Type::Decimal, Type::Decimal, Type::Decimal) => {
                let mut max_scale = 0u8;
                let mut max_int_digits = 0u8;
                let mut inspect = |v: ValueRef<'_>| -> Result<()> {
                    if let ValueRef::Decimal(value) = v {
                        let d = crate::scalar::Decimal::parse(value)
                            .map_err(|e| Error::new("INVALID_VALUE", Phase::Data, e.to_string()))?;
                        max_scale = max_scale.max(d.scale);
                        max_int_digits = max_int_digits.max(d.int_digits());
                    }
                    Ok(())
                };
                for row in left.iter() {
                    inspect(row.value(&rk.value))?;
                }
                for row in right.iter() {
                    inspect(row.value(&rk.lower))?;
                    inspect(row.value(&rk.upper))?;
                }
                if max_int_digits.saturating_add(max_scale) <= crate::scalar::MAX_PRECISION {
                    RangeArrowSpec::Decimal128 {
                        precision: crate::scalar::MAX_PRECISION,
                        scale: max_scale,
                    }
                } else {
                    RangeArrowSpec::ExactBigInt
                }
            }
            _ => {
                return Err(Error::new(
                    "TYPE_MISMATCH",
                    Phase::Execution,
                    "range keys require matching ordered types (Int64, Decimal, Date or Timestamp)",
                ));
            }
        };
        specs.push(spec);
    }
    Ok(specs)
}

fn int64_opt(v: ValueRef<'_>) -> Result<Option<i64>> {
    match v {
        ValueRef::Null => Ok(None),
        ValueRef::Int64(value) => value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| Error::new("INVALID_VALUE", Phase::Data, "invalid Int64 range key")),
        _ => Err(Error::new(
            "TYPE_MISMATCH",
            Phase::Execution,
            "Int64 range key required",
        )),
    }
}

fn decimal128_rescaled(v: ValueRef<'_>, target_scale: u8) -> Result<Option<i128>> {
    match v {
        ValueRef::Null => Ok(None),
        ValueRef::Decimal(value) => {
            let d = crate::scalar::Decimal::parse(value)
                .map_err(|e| Error::new("INVALID_VALUE", Phase::Data, e.to_string()))?;
            let factor = 10i128.pow(u32::from(target_scale - d.scale));
            let scaled = d.coefficient.checked_mul(factor).ok_or_else(|| {
                Error::new(
                    "ARITHMETIC_OVERFLOW",
                    Phase::Execution,
                    "range key decimal rescale overflow",
                )
            })?;
            Ok(Some(scaled))
        }
        _ => Err(Error::new(
            "TYPE_MISMATCH",
            Phase::Execution,
            "Decimal range key required",
        )),
    }
}

fn push_range_column(
    fields: &mut Vec<ArrowField>,
    arrays: &mut Vec<Arc<dyn datafusion::arrow::array::Array>>,
    rows: &HeldView<'_>,
    col_name: String,
    field_name: &str,
    spec: RangeArrowSpec,
) -> Result<()> {
    match spec {
        RangeArrowSpec::Int64 => {
            fields.push(ArrowField::new(col_name, DataType::Int64, true));
            let vals: Vec<Option<i64>> = rows
                .iter()
                .map(|r| int64_opt(r.value(field_name)))
                .collect::<Result<_>>()?;
            arrays.push(Arc::new(Int64Array::from(vals)));
        }
        RangeArrowSpec::Decimal128 { precision, scale } => {
            fields.push(ArrowField::new(
                col_name,
                DataType::Decimal128(precision, scale as i8),
                true,
            ));
            let vals: Vec<Option<i128>> = rows
                .iter()
                .map(|r| decimal128_rescaled(r.value(field_name), scale))
                .collect::<Result<_>>()?;
            let arr = Decimal128Array::from(vals)
                .with_precision_and_scale(precision, scale as i8)
                .map_err(engine_error)?;
            arrays.push(Arc::new(arr));
        }
        RangeArrowSpec::Date => {
            fields.push(ArrowField::new(col_name, DataType::Utf8, true));
            let vals: Vec<Option<&str>> = rows
                .iter()
                .map(|r| match r.value(field_name) {
                    ValueRef::Date(value) => Some(value),
                    _ => None,
                })
                .collect();
            arrays.push(Arc::new(StringArray::from(vals)));
        }
        RangeArrowSpec::Timestamp => {
            fields.push(ArrowField::new(
                col_name,
                DataType::Decimal128(crate::scalar::MAX_PRECISION, 0),
                true,
            ));
            let vals: Vec<Option<i128>> = rows
                .iter()
                .map(|r| match r.value(field_name) {
                    ValueRef::Null => Ok(None),
                    ValueRef::Timestamp(value) => {
                        crate::dates::timestamp_epoch_nanos(value).map(Some)
                    }
                    _ => Err(Error::new(
                        "TYPE_MISMATCH",
                        Phase::Execution,
                        "Timestamp range key required",
                    )),
                })
                .collect::<Result<_>>()?;
            let arr = Decimal128Array::from(vals)
                .with_precision_and_scale(crate::scalar::MAX_PRECISION, 0)
                .map_err(engine_error)?;
            arrays.push(Arc::new(arr));
        }
        RangeArrowSpec::ExactBigInt => {}
    }
    Ok(())
}

fn batch(
    prefix: &str,
    rows: &HeldView<'_>,
    key_for: impl Fn(usize) -> Result<Option<String>>,
    dates: [Option<&str>; 3],
    validity_is_ts: bool,
    ranges: &[(usize, &RangeKey, RangeArrowSpec)],
    is_left: bool,
) -> Result<RecordBatch> {
    let name = |n: &str| format!("{prefix}{n}");
    let validity_type = if validity_is_ts {
        DataType::Decimal128(crate::scalar::MAX_PRECISION, 0)
    } else {
        DataType::Utf8
    };
    let mut fields = vec![
        ArrowField::new(name("key"), DataType::Utf8, true),
        ArrowField::new(name("idx"), DataType::UInt64, false),
        ArrowField::new(name("date"), validity_type.clone(), true),
        ArrowField::new(name("start"), validity_type.clone(), true),
        ArrowField::new(name("end"), validity_type, true),
    ];
    let mut arrays: Vec<Arc<dyn datafusion::arrow::array::Array>> = vec![
        Arc::new(StringArray::from(
            (0..rows.len()).map(key_for).collect::<Result<Vec<_>>>()?,
        )),
        Arc::new(UInt64Array::from_iter_values(0..rows.len() as u64)),
    ];
    for field in dates {
        if validity_is_ts {
            let vals: Vec<Option<i128>> = rows
                .iter()
                .map(|r| match field.map(|f| r.value(f)) {
                    Some(ValueRef::Timestamp(value)) => {
                        crate::dates::timestamp_epoch_nanos(value).map(Some)
                    }
                    _ => Ok(None),
                })
                .collect::<Result<_>>()?;
            let arr = Decimal128Array::from(vals)
                .with_precision_and_scale(crate::scalar::MAX_PRECISION, 0)
                .map_err(engine_error)?;
            arrays.push(Arc::new(arr));
        } else {
            arrays.push(Arc::new(StringArray::from(
                rows.iter()
                    .map(|r| {
                        field.and_then(|f| match r.value(f) {
                            ValueRef::Date(value) => Some(value),
                            _ => None,
                        })
                    })
                    .collect::<Vec<_>>(),
            )));
        }
    }
    for &(i, rk, spec) in ranges {
        if is_left {
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("l_rk_{i}"),
                &rk.value,
                spec,
            )?;
        } else {
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("r_rk_{i}_lo"),
                &rk.lower,
                spec,
            )?;
            push_range_column(
                &mut fields,
                &mut arrays,
                rows,
                format!("r_rk_{i}_hi"),
                &rk.upper,
                spec,
            )?;
        }
    }
    RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).map_err(engine_error)
}
