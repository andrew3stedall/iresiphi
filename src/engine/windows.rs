//! Evaluate windows on finished rows, preserving their physical order on output.
use super::{
    check, engine_error,
    expressions::int_sum_overflow,
    finished_rows::FinishedRows,
    totals::{Sum, add_decimal},
};
use crate::{model::*, scalar::Decimal};
use smol_str::ToSmolStr;
use std::{cmp::Ordering, collections::BTreeMap, sync::atomic::AtomicBool};

/// The value of `window` for every one of `rows`, which continue each other.
pub(super) fn calculate(
    window: &WindowColumn,
    rows: &[&FinishedRows],
    cancel: &AtomicBool,
    budget: &mut usize,
) -> Result<Vec<Value>> {
    let count = rows.iter().map(|rows| rows.len()).sum();
    // Rows are compared many times, so the columns the window reads are taken out of
    // them once.
    let column = |name: &String| -> Result<Vec<ValueRef<'_>>> {
        let mut values = Vec::with_capacity(count);
        for rows in rows {
            rows.read_column(name, &mut values, cancel)?;
        }
        Ok(values)
    };
    let owned = |name: &String| -> Result<Vec<Value>> {
        Ok(column(name)?.into_iter().map(ValueRef::to_value).collect())
    };
    let partition_by: Vec<_> = window
        .partition_by
        .iter()
        .map(column)
        .collect::<Result<_>>()?;
    let mut order_by = Vec::with_capacity(window.order_by.len());
    for order in &window.order_by {
        order_by.push((owned(&order.field)?, order.descending));
    }
    let inputs = window.value.as_ref().map(owned).transpose()?;
    let mut partitions: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut scratch = usize::saturating_mul(count, std::mem::size_of::<usize>());
    let mut key = String::new();
    for index in 0..count {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        key.clear();
        let values = partition_by.iter().map(|column| column[index]);
        crate::scalar::write_key_with_nulls(&mut key, values)?;
        if let Some(partition) = partitions.get_mut(key.as_str()) {
            partition.push(index);
            continue;
        }
        scratch = scratch.saturating_add(key.len());
        if scratch > *budget {
            return Err(budget_error());
        }
        partitions.insert(key.clone(), vec![index]);
    }
    drop(partition_by);
    let slots = count.saturating_mul(std::mem::size_of::<Value>());
    if slots.saturating_add(scratch) > *budget {
        return Err(budget_error());
    }
    *budget -= slots;
    let mut values = vec![Value::Null; count];
    let input = |index: usize| {
        inputs
            .as_ref()
            .map_or(&Value::Null, |values| &values[index])
    };
    let compare = |a: usize, b: usize| -> Result<Ordering> {
        for (values, descending) in &order_by {
            let (left, right) = (&values[a], &values[b]);
            let compared = match (left, right) {
                (Value::Null, Value::Null) => Ordering::Equal,
                (Value::Null, _) => Ordering::Greater,
                (_, Value::Null) => Ordering::Less,
                _ => {
                    let order = crate::eval::compare(left, right)?.unwrap_or(Ordering::Equal);
                    if *descending { order.reverse() } else { order }
                }
            };
            if compared != Ordering::Equal {
                return Ok(compared);
            }
        }
        Ok(Ordering::Equal)
    };
    for partition in partitions.values_mut() {
        check(cancel)?;
        let mut failure = None;
        partition.sort_unstable_by(|&a, &b| {
            if failure.is_some() {
                return a.cmp(&b);
            }
            match compare(a, b) {
                Ok(order) => order.then(a.cmp(&b)),
                Err(error) => {
                    failure = Some(error);
                    a.cmp(&b)
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        let mut rank = 1;
        let mut dense_rank = 1;
        let mut running = Value::Null;
        let mut decimal_sum = Sum::default();
        let mut int_sum: i128 = 0;
        let mut running_count = 0;
        let offset = window.offset.unwrap_or(1);
        for (position, &index) in partition.iter().enumerate() {
            if position % 1024 == 0 {
                check(cancel)?;
            }
            use WindowFunction::*;
            let current = input(index);
            let value = match window.function {
                RowNumber => whole(position + 1),
                Rank | DenseRank => {
                    if position > 0 && compare(partition[position - 1], index)? != Ordering::Equal {
                        rank = position + 1;
                        dense_rank += 1;
                    }
                    whole(if window.function == Rank {
                        rank
                    } else {
                        dense_rank
                    })
                }
                Lag | Lead => {
                    let from = if window.function == Lag {
                        position.checked_sub(offset)
                    } else {
                        position.checked_add(offset)
                    };
                    from.and_then(|from| partition.get(from))
                        .map_or(Value::Null, |&from| input(from).clone())
                }
                RunningCount => {
                    running_count += usize::from(window.value.is_none() || current != &Value::Null);
                    whole(running_count)
                }
                RunningMin | RunningMax => {
                    let wanted = if window.function == RunningMin {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                    if current != &Value::Null
                        && (running == Value::Null
                            || crate::eval::compare(current, &running)? == Some(wanted))
                    {
                        running = current.clone();
                    }
                    running.clone()
                }
                RunningSum => {
                    match current {
                        Value::Null => {}
                        Value::Decimal { value } => {
                            let current = Decimal::parse(value).map_err(engine_error)?;
                            add_decimal(
                                &mut decimal_sum,
                                Some((current.coefficient, current.scale)),
                            );
                            let sum =
                                Decimal::from_big(decimal_sum.value.clone(), decimal_sum.scale)
                                    .map_err(|e| {
                                        Error::new(
                                            "ARITHMETIC_OVERFLOW",
                                            Phase::Aggregate,
                                            e.to_string(),
                                        )
                                    })?;
                            running = Value::Decimal {
                                value: sum.to_smolstr(),
                            };
                        }
                        Value::Int64 { value } => {
                            let current: i64 = value.parse().map_err(engine_error)?;
                            int_sum = int_sum
                                .checked_add(i128::from(current))
                                .ok_or_else(|| int_sum_overflow("running sum"))?;
                            let sum = i64::try_from(int_sum)
                                .map_err(|_| int_sum_overflow("running sum"))?;
                            running = Value::Int64 {
                                value: sum.to_smolstr(),
                            };
                        }
                        _ => {
                            return Err(engine_error(
                                "validated running sum requires numeric input",
                            ));
                        }
                    }
                    running.clone()
                }
            };
            let bytes = crate::admission::serialized_size(&value).map_err(engine_error)?;
            if bytes.saturating_add(scratch) > *budget {
                return Err(budget_error());
            }
            *budget -= bytes;
            values[index] = value;
        }
    }
    Ok(values)
}

fn whole(n: usize) -> Value {
    Value::Int64 {
        value: n.to_smolstr(),
    }
}

fn budget_error() -> Error {
    Error::new(
        "RESOURCE_LIMIT",
        Phase::Execution,
        "window rows exceed limits.retained_bytes",
    )
    .with_check("budget")
}
