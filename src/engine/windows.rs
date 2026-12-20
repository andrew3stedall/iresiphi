//! Evaluate windows on finished rows, preserving their physical order on output.
use super::{
    check, engine_error,
    totals::{Sum, add_decimal},
};
use crate::{model::*, record::FieldMap, scalar::Decimal};
use smol_str::ToSmolStr;
use std::{cmp::Ordering, collections::BTreeMap, sync::atomic::AtomicBool};

pub(super) fn calculate(
    window: &WindowColumn,
    rows: &[&FieldMap<Value>],
    cancel: &AtomicBool,
    budget: &mut usize,
) -> Result<Vec<Value>> {
    let mut partitions: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut scratch = rows.len().saturating_mul(std::mem::size_of::<usize>());
    for (index, row) in rows.iter().enumerate() {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let key = crate::scalar::key_with_nulls(
            window
                .partition_by
                .iter()
                .map(|name| row.get(name).unwrap_or(&Value::Null)),
        )?;
        use std::collections::btree_map::Entry;
        match partitions.entry(key) {
            Entry::Occupied(mut entry) => entry.get_mut().push(index),
            Entry::Vacant(entry) => {
                scratch = scratch.saturating_add(entry.key().len());
                if scratch > *budget {
                    return Err(budget_error());
                }
                entry.insert(vec![index]);
            }
        }
    }
    let slots = rows.len().saturating_mul(std::mem::size_of::<Value>());
    if slots.saturating_add(scratch) > *budget {
        return Err(budget_error());
    }
    *budget -= slots;
    let mut values = vec![Value::Null; rows.len()];
    let input = |index: usize| {
        window
            .value
            .as_ref()
            .and_then(|name| rows[index].get(name))
            .unwrap_or(&Value::Null)
    };
    let compare = |a: usize, b: usize| -> Result<Ordering> {
        for order in &window.order_by {
            let left = rows[a].get(&order.field).unwrap_or(&Value::Null);
            let right = rows[b].get(&order.field).unwrap_or(&Value::Null);
            let compared = match (left, right) {
                (Value::Null, Value::Null) => Ordering::Equal,
                (Value::Null, _) => Ordering::Greater,
                (_, Value::Null) => Ordering::Less,
                _ => {
                    let order_by = crate::eval::compare(left, right)?.unwrap_or(Ordering::Equal);
                    if order.descending {
                        order_by.reverse()
                    } else {
                        order_by
                    }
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
                            let previous = match &running {
                                Value::Int64 { value } => {
                                    value.parse::<i64>().map_err(engine_error)?
                                }
                                _ => 0,
                            };
                            let sum = previous.checked_add(current).ok_or_else(|| {
                                Error::new(
                                    "ARITHMETIC_OVERFLOW",
                                    Phase::Aggregate,
                                    "running Int64 sum",
                                )
                            })?;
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
