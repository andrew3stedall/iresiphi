//! Calculate windows over finished rows by column. The rows are put in the order of their
//! partitions and then in that of the window, and every value goes back to the place of its
//! row, so the rows themselves are never moved.
use super::super::{check, key_groups::threads};
use super::arranged::Arranged;
use super::finished::JoinedColumns;
use super::ranks::{By, RankedColumns, Ranks, bits, within};
use super::reductions::{Order, integers, wanted};
use crate::columns::{Cells, Column, GrowingDecimals, NOWHERE, Vector};
use crate::model::*;
use crate::parallel;
use crate::scalar::Decimal;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};

/// The rows in the order that some windows of an output share.
struct Ordered<'a> {
    /// The first of those windows.
    window: &'a WindowColumn,
    parts: Vec<Partitions>,
    /// What the text of the partitions' keys takes, or a little more.
    key_bytes: usize,
}

/// The rows of some whole partitions, one partition's after another's.
struct Partitions {
    rows: Vec<u32>,
    /// Whether the order does not tell a row apart from the one before it.
    ties: Vec<bool>,
    /// Where the rows of each partition start, and where the last ones end.
    starts: Vec<usize>,
}

/// The value of every window of `output` for each row of `tables`, which continue each
/// other. `budget` is what the values may take of `limits.retained_bytes`. None when a value
/// fails or goes past it, or when a column holds values of several types.
pub(in crate::engine) fn calculate(
    output: &Output,
    tables: &[&JoinedColumns],
    mut budget: usize,
    known: &RankedColumns,
    cancel: &AtomicBool,
) -> Result<Option<Vec<Vector>>> {
    let count = tables.iter().map(|table| table.rows).sum();
    let mut found = Vec::with_capacity(output.windows.len());
    let mut shared: Vec<Ordered<'_>> = Vec::new();
    for window in &output.windows {
        let same = |ordered: &Ordered<'_>| {
            let first = ordered.window;
            (&first.partition_by, &first.order_by) == (&window.partition_by, &window.order_by)
        };
        let at = match shared.iter().position(same) {
            Some(at) => at,
            None => {
                let Some(ordered) = Ordered::new(window, tables, count, known, cancel)? else {
                    return Ok(None);
                };
                shared.push(ordered);
                shared.len() - 1
            }
        };
        // The same rows held as values, and what putting them in order takes.
        let scratch = count
            .saturating_mul(size_of::<usize>())
            .saturating_add(shared[at].key_bytes);
        let slots = count.saturating_mul(size_of::<Value>());
        if slots.saturating_add(scratch) > budget {
            return Ok(None);
        }
        budget -= slots;
        let input = match &window.value {
            Some(name) => match column(tables, name) {
                Some(input) => Some(input),
                None => return Ok(None),
            },
            None => None,
        };
        let Some(values) = shared[at].values(window, input.as_ref(), count, cancel)? else {
            return Ok(None);
        };
        let bytes = values.json_size(count);
        if bytes.saturating_add(scratch) > budget {
            return Ok(None);
        }
        budget -= bytes;
        found.push(values);
    }
    Ok(Some(found))
}

/// Column `name` of all the rows.
fn column(tables: &[&JoinedColumns], name: &str) -> Option<Vector> {
    let parts = tables.iter().map(|table| {
        let values = table.column(name)?;
        Some((values.clone(), table.rows))
    });
    Vector::join(parts.collect::<Option<_>>()?)
}

impl<'a> Ordered<'a> {
    fn new(
        window: &'a WindowColumn,
        tables: &[&JoinedColumns],
        count: usize,
        known: &RankedColumns,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>> {
        let threads = threads(count);
        let partition_by = window.partition_by.iter().map(|name| (name, By::Text));
        let order_by = window.order_by.iter().map(|order| {
            let by = match order.descending {
                true => By::Descending,
                false => By::Value,
            };
            (&order.field, by)
        });
        let names: Vec<(&String, By)> = partition_by.chain(order_by).collect();
        let columns = names.iter().map(|(name, _)| column(tables, name));
        let Some(columns) = columns.collect::<Option<Vec<Vector>>>() else {
            return Ok(None);
        };
        let mut ranks = Vec::with_capacity(names.len());
        parallel::ordered(
            threads.min(names.len()),
            |(values, by): (&Vector, By)| Ranks::new(values, count, by, known),
            |submit| {
                let mut each = columns.iter().zip(names.iter().map(|(_, by)| *by));
                each.try_for_each(submit)
            },
            |ranked| {
                ranks.extend(ranked);
                Ok(())
            },
        )?;
        if ranks.len() < names.len() {
            return Ok(None);
        }
        let mut order = ranks.split_off(window.partition_by.len());
        let mut partition = ranks;
        if bits(&partition) + bits(&order) > u64::BITS {
            partition = within(partition, u32::BITS, count);
            order = within(order, u32::BITS, count);
        }
        let apart = bits(&order);
        partition.append(&mut order);
        let arranged = Arranged::new(&partition, count, apart, threads, cancel)?;
        let keys = &columns[..window.partition_by.len()];
        let mut ordered = Self {
            window,
            parts: Vec::with_capacity(arranged.buckets()),
            key_bytes: 0,
        };
        parallel::ordered(
            threads.min(arranged.buckets()),
            |bucket: usize| {
                check(cancel)?;
                let partitions = Partitions::new(&arranged, bucket, apart);
                let bytes = partitions.key_bytes(keys);
                Ok((partitions, bytes))
            },
            |submit| (0..arranged.buckets()).try_for_each(submit),
            |made: Result<_>| {
                let (partitions, bytes) = made?;
                ordered.parts.push(partitions);
                ordered.key_bytes += bytes;
                Ok(())
            },
        )?;
        Ok(Some(ordered))
    }

    /// The value of `window`, which has this order, for each of `count` rows. None when one
    /// fails.
    fn values(
        &self,
        window: &WindowColumn,
        input: Option<&Vector>,
        count: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Vector>> {
        use WindowFunction::*;
        // Write something for every row of each partition.
        let each = |write: &(dyn Fn(&Partitions, std::ops::Range<usize>) + Sync)| {
            parallel::ordered(
                threads(count).min(self.parts.len()),
                |part: &Partitions| {
                    check(cancel)?;
                    let ends = part.starts.windows(2);
                    ends.for_each(|ends| write(part, ends[0]..ends[1]));
                    Ok(())
                },
                |submit| self.parts.iter().try_for_each(submit),
                |done: Result<()>| done,
            )
        };
        let nulls = input.and_then(|input| input.nulls(count));
        let is_missing = |row: u32| nulls.as_ref().is_some_and(|nulls| nulls[row as usize]);
        Ok(match window.function {
            RowNumber | Rank | DenseRank | RunningCount => {
                let numbers: Vec<AtomicI64> = (0..count).map(|_| AtomicI64::new(0)).collect();
                each(&|part, partition| {
                    let first = partition.start;
                    let (mut rank, mut dense, mut counted) = (1, 0, 0);
                    for at in partition {
                        let row = part.rows[at];
                        let position = (at - first + 1) as i64;
                        if at == first || !part.ties[at] {
                            rank = position;
                            dense += 1;
                        }
                        counted += i64::from(!is_missing(row));
                        let number = match window.function {
                            RowNumber => position,
                            Rank => rank,
                            DenseRank => dense,
                            _ => counted,
                        };
                        numbers[row as usize].store(number, Relaxed);
                    }
                })?;
                let numbers = numbers.into_iter().map(AtomicI64::into_inner);
                Some(integers(numbers.collect()))
            }
            Lag | Lead | RunningMin | RunningMax => {
                let Some(input) = input else {
                    return Ok(None);
                };
                // The row whose value each row has.
                let from: Vec<AtomicU32> = (0..count).map(|_| AtomicU32::new(NOWHERE)).collect();
                if matches!(window.function, Lag | Lead) {
                    let offset = window.offset.unwrap_or(1);
                    each(&|part, partition| {
                        let rows = &part.rows[partition];
                        let given = rows.iter().skip(offset);
                        for (&after, &before) in given.zip(rows) {
                            let (to, value) = match window.function {
                                Lag => (after, before),
                                _ => (before, after),
                            };
                            from[to as usize].store(value, Relaxed);
                        }
                    })?;
                } else {
                    let function = match window.function {
                        RunningMin => AggregateFunction::Min,
                        _ => AggregateFunction::Max,
                    };
                    let Some(order) = Order::new(input, count) else {
                        return Ok(None);
                    };
                    each(&|part, partition| {
                        let mut best = NOWHERE;
                        for &row in &part.rows[partition] {
                            let better = !is_missing(row)
                                && (best == NOWHERE
                                    || order.compare(row as usize, best as usize)
                                        == wanted(function));
                            if better {
                                best = row;
                            }
                            from[row as usize].store(best, Relaxed);
                        }
                    })?;
                }
                let from = from.into_iter().map(AtomicU32::into_inner);
                Some(input.pick(&Arc::new(from.collect())))
            }
            RunningSum => match input {
                Some(input) => self.running_sum(input, count, cancel)?,
                None => None,
            },
        })
    }

    fn running_sum(
        &self,
        input: &Vector,
        count: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Vector>> {
        let of_integers = input.integers(count);
        let of_decimals = input.decimals(count);
        let value = |row: usize| match (&of_integers, &of_decimals) {
            (Some(all), _) => Some(Decimal {
                coefficient: all[row].into(),
                scale: 0,
            }),
            (_, Some(all)) => Some(all[row]),
            _ => None,
        };
        let nulls = input.nulls(count);
        let is_missing = |row: usize| nulls.as_ref().is_some_and(|nulls| nulls[row]);
        // The sum up to each row of a part. The outer `None` is for one that fails.
        let sums = |part: &Partitions| -> Option<Vec<Option<Decimal>>> {
            let mut sums = Vec::with_capacity(part.rows.len());
            for ends in part.starts.windows(2) {
                let mut sum: Option<Decimal> = None;
                for &row in &part.rows[ends[0]..ends[1]] {
                    let row = row as usize;
                    if !is_missing(row) {
                        let zero = Decimal {
                            coefficient: 0,
                            scale: 0,
                        };
                        let next = sum.unwrap_or(zero).checked_add(value(row)?).ok()?;
                        if of_integers.is_some() {
                            i64::try_from(next.coefficient).ok()?;
                        }
                        sum = Some(next);
                    }
                    sums.push(sum);
                }
            }
            Some(sums)
        };
        let mut all: Vec<Option<Decimal>> = vec![None; count];
        let mut fails = false;
        parallel::ordered(
            threads(count).min(self.parts.len()),
            |part: &Partitions| {
                check(cancel)?;
                Ok((part, sums(part)))
            },
            |submit| self.parts.iter().try_for_each(submit),
            |made: Result<_>| {
                let (part, sums) = made?;
                let Some(sums) = sums else {
                    fails = true;
                    return Ok(());
                };
                for (&row, sum) in part.rows.iter().zip(sums) {
                    all[row as usize] = sum;
                }
                Ok(())
            },
        )?;
        if fails {
            return Ok(None);
        }
        let missing: Vec<bool> = all.iter().map(Option::is_none).collect();
        let cells = if of_integers.is_some() {
            let sum = |sum: &Option<Decimal>| sum.map_or(0, |sum| sum.coefficient as i64);
            Cells::Int64(all.iter().map(sum).collect())
        } else {
            let mut growing = GrowingDecimals::default();
            for sum in all {
                match sum {
                    Some(sum) => growing.push(sum),
                    None => growing.push_missing(),
                }
            }
            Cells::Decimal(growing.finish())
        };
        let missing = missing.contains(&true).then_some(missing);
        Ok(Some(Vector::of(Arc::new(Column::calculated(
            cells, missing,
        )))))
    }
}

impl Partitions {
    /// Those of a bucket. Two rows of one partition differ in the last `apart` bits only.
    fn new(arranged: &Arranged, bucket: usize, apart: u32) -> Self {
        let runs = arranged.bucket(bucket);
        let count = runs.iter().map(|run| run.rows as usize).sum();
        let (mut rows, mut ties) = (Vec::with_capacity(count), Vec::with_capacity(count));
        let mut starts = Vec::new();
        let mut last: Option<u64> = None;
        let partition = |word: u64| word.checked_shr(apart).unwrap_or(0);
        for run in runs {
            if last.is_none_or(|last| partition(last) != partition(run.word)) {
                starts.push(rows.len());
            }
            ties.push(last == Some(run.word));
            rows.extend(run.all());
            ties.resize(rows.len(), true);
            last = Some(run.word);
        }
        starts.push(rows.len());
        Self { rows, ties, starts }
    }

    /// The size of the key texts of the partitions. A decimal can take less in its key.
    fn key_bytes(&self, keys: &[Vector]) -> usize {
        let partitions = self.starts.len() - 1;
        let first = self.starts[..partitions].iter().map(|&at| self.rows[at]);
        let first = Arc::new(first.collect());
        let values = keys.iter();
        let values = values.map(|key| key.pick(&first).json_size(partitions));
        partitions * (2 + keys.len().saturating_sub(1)) + values.sum::<usize>()
    }
}
