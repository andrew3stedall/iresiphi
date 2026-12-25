//! Evaluate windows on finished rows, preserving their physical order on output. Workers
//! read the rows, put each partition in order and calculate its values.
use super::{
    check, engine_error,
    expressions::int_sum_overflow,
    finished_rows::{FinishedRows, ROWS_PER_JOB, in_parts, rows_at},
    key_groups::{Arranged, ITEMS_PER_JOB, KeyGroups, threads},
    tag_expr,
    totals::{Sum, add_decimal},
};
use crate::{model::*, parallel, scalar::Decimal};
use smol_str::ToSmolStr;
use std::{
    cmp::Ordering,
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
};

/// The rows by partition, in the order that some windows of an output share.
struct Partitions<'a> {
    /// The first of those windows.
    window: &'a WindowColumn,
    /// The columns that order the rows, and whether each is descending.
    order_by: Vec<(Vec<Value>, bool)>,
    rows: Arranged,
    /// The text of the partitions' keys.
    key_bytes: usize,
}

/// The value of every window of `output` for each row of `tables`, which continue each
/// other. `budget` is what the values may take of `limits.retained_bytes`.
pub(super) fn calculate(
    output: &Output,
    tables: &[Arc<FinishedRows<'_>>],
    mut budget: usize,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<Value>>> {
    let mut found = Vec::with_capacity(output.windows.len());
    let mut shared: Vec<Partitions<'_>> = Vec::new();
    for window in &output.windows {
        let mut values = || {
            let same = |partitions: &Partitions<'_>| {
                let first = partitions.window;
                (&first.partition_by, &first.order_by) == (&window.partition_by, &window.order_by)
            };
            let at = match shared.iter().position(same) {
                Some(at) => at,
                None => {
                    shared.push(Partitions::new(window, tables, cancel)?);
                    shared.len() - 1
                }
            };
            shared[at].values(window, tables, &mut budget, cancel)
        };
        found.push(values().map_err(|error| {
            tag_expr(
                error,
                format!("output:{}/window:{}", output.id, window.name),
                &window.name,
            )
        })?);
    }
    Ok(found)
}

fn count(tables: &[Arc<FinishedRows<'_>>]) -> usize {
    tables.iter().map(|rows| rows.len()).sum()
}

/// The columns `names` of every row. Rows are compared many times, so what a window
/// reads is taken out of them once.
fn columns(
    names: &[&String],
    tables: &[Arc<FinishedRows<'_>>],
    cancel: &AtomicBool,
) -> Result<Vec<Vec<Value>>> {
    let count = count(tables);
    let mut columns: Vec<_> = names.iter().map(|_| Vec::with_capacity(count)).collect();
    if names.is_empty() {
        return Ok(columns);
    }
    in_parts(
        0..count,
        ROWS_PER_JOB,
        cancel,
        |part| {
            let read = names.iter().map(|name| {
                let rows = rows_at(tables, part.clone());
                rows.map(|(_, row)| row.value(name)).collect()
            });
            Ok(read.collect::<Vec<Vec<Value>>>())
        },
        |read| {
            for (column, values) in columns.iter_mut().zip(read) {
                column.extend(values);
            }
            Ok(())
        },
    )?;
    Ok(columns)
}

impl<'a> Partitions<'a> {
    fn new(
        window: &'a WindowColumn,
        tables: &[Arc<FinishedRows<'_>>],
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut groups = KeyGroups::default();
        let empty = groups.part();
        in_parts(
            0..count(tables),
            ROWS_PER_JOB,
            cancel,
            |part| {
                let mut groups = empty.part();
                let mut key = String::new();
                for (_, row) in rows_at(tables, part) {
                    key.clear();
                    let values = window.partition_by.iter().map(|name| row.value(name));
                    let values: Vec<Value> = values.collect();
                    crate::scalar::write_key_with_nulls(&mut key, &values)?;
                    groups.push(&key);
                }
                Ok(groups)
            },
            |part| {
                groups.append(part);
                Ok(())
            },
        )?;
        let fields: Vec<&String> = window.order_by.iter().map(|order| &order.field).collect();
        let descending = window.order_by.iter().map(|order| order.descending);
        let mut partitions = Self {
            window,
            order_by: columns(&fields, tables, cancel)?
                .into_iter()
                .zip(descending)
                .collect(),
            key_bytes: groups.key_bytes(),
            rows: groups.arrange()?,
        };
        partitions.sort(cancel)?;
        Ok(partitions)
    }

    /// Put the rows of each partition in the windows' order, and those it does not tell
    /// apart in their own.
    fn sort(&mut self, cancel: &AtomicBool) -> Result<()> {
        let order_by = &self.order_by;
        self.rows.sort_each(|partition| {
            check(cancel)?;
            let mut failure = None;
            partition.sort_unstable_by(|&a, &b| {
                if failure.is_some() {
                    return a.cmp(&b);
                }
                match compare(order_by, a, b) {
                    Ok(order) => order.then(a.cmp(&b)),
                    Err(error) => {
                        failure = Some(error);
                        a.cmp(&b)
                    }
                }
            });
            failure.map_or(Ok(()), Err)
        })
    }

    /// The value of `window`, which has this order, for every row.
    fn values(
        &self,
        window: &WindowColumn,
        tables: &[Arc<FinishedRows<'_>>],
        budget: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<Value>> {
        let count = count(tables);
        let scratch = count
            .saturating_mul(size_of::<usize>())
            .saturating_add(self.key_bytes);
        let slots = count.saturating_mul(size_of::<Value>());
        if slots.saturating_add(scratch) > *budget {
            return Err(budget_error());
        }
        *budget -= slots;
        let names: Vec<&String> = window.value.iter().collect();
        let inputs = columns(&names, tables, cancel)?.pop();
        let mut values = vec![Value::Null; count];
        parallel::ordered(
            threads(count),
            |job: Range<usize>| -> Result<_> {
                let (mut made, mut bytes) = (Vec::new(), 0usize);
                for nth in job.clone() {
                    let partition = self.rows.at(nth).1;
                    self.partition(window, inputs.as_deref(), partition, &mut made, cancel)?;
                }
                for value in &made {
                    let size = crate::admission::serialized_size(value).map_err(engine_error)?;
                    bytes = bytes.saturating_add(size);
                }
                Ok((job, made, bytes))
            },
            |submit| self.rows.in_jobs(ITEMS_PER_JOB, 0, submit),
            |made| {
                let (job, made, bytes) = made?;
                if bytes.saturating_add(scratch) > *budget {
                    return Err(budget_error());
                }
                *budget -= bytes;
                let rows = job.flat_map(|nth| self.rows.at(nth).1);
                for (&row, value) in rows.zip(made) {
                    values[row as usize] = value;
                }
                Ok(())
            },
        )?;
        Ok(values)
    }

    /// Add the value of `window` for each row of `partition` to `made`.
    fn partition(
        &self,
        window: &WindowColumn,
        inputs: Option<&[Value]>,
        partition: &[u32],
        made: &mut Vec<Value>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let input = |row: u32| inputs.map_or(&Value::Null, |values| &values[row as usize]);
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
                    if position > 0
                        && compare(&self.order_by, partition[position - 1], index)?
                            != Ordering::Equal
                    {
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
            made.push(value);
        }
        Ok(())
    }
}

/// How two rows compare in a window's order. Nulls come last.
fn compare(order_by: &[(Vec<Value>, bool)], a: u32, b: u32) -> Result<Ordering> {
    for (values, descending) in order_by {
        let compared = match (&values[a as usize], &values[b as usize]) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            (left, right) => {
                let order = crate::eval::compare(left, right)?.unwrap_or(Ordering::Equal);
                if *descending { order.reverse() } else { order }
            }
        };
        if compared != Ordering::Equal {
            return Ok(compared);
        }
    }
    Ok(Ordering::Equal)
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
