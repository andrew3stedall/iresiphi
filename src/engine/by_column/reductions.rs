//! Reduce the values of many rows at once: the detail records of a line, or the lines of a
//! group. The values of a row stand together, one row's after another's.
use super::super::expressions::reduce;
use crate::columns::{
    Building, Cell, Cells, Coefficients, Column, Decimals, NOWHERE, Scales, Vector,
};
use crate::model::*;
use crate::scalar::Decimal;
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

/// The values of some rows.
pub(super) struct Segments<'s> {
    /// Where the values of each row start, and where the last ones end.
    pub(super) starts: &'s [usize],
    /// The values that count. All of them when there is none.
    pub(super) kept: Option<&'s [bool]>,
    pub(super) values: &'s Vector,
}

/// How values are reduced to one.
pub(super) struct Reduction<'a> {
    pub(super) function: AggregateFunction,
    pub(super) order_statistic: Option<&'a OrderStatistic>,
    /// What a sum of no value at all is, when that is not null.
    pub(super) empty: Option<&'a Value>,
}

impl Segments<'_> {
    fn rows(&self) -> usize {
        self.starts.len() - 1
    }

    fn values(&self) -> usize {
        self.starts[self.rows()]
    }

    fn of(&self, row: usize) -> Range<usize> {
        self.starts[row]..self.starts[row + 1]
    }

    /// The values that count and are not missing. None when that is all of them.
    fn present(&self) -> Option<Vec<bool>> {
        let nulls = self.values.nulls(self.values());
        match (self.kept, nulls) {
            (None, None) => None,
            (Some(kept), None) => Some(kept.to_vec()),
            (kept, Some(mut nulls)) => {
                nulls.iter_mut().for_each(|missing| *missing = !*missing);
                for (present, kept) in nulls.iter_mut().zip(kept.into_iter().flatten()) {
                    *present &= kept;
                }
                Some(nulls)
            }
        }
    }

    /// How many values of each row count and are missing. None when none is.
    pub(super) fn missing(&self) -> Option<Vec<u32>> {
        let nulls = self.values.nulls(self.values())?;
        let count = |row| {
            let missing = self.of(row).filter(|&at| nulls[at]);
            missing.filter(|&at| self.counts(at)).count() as u32
        };
        let missing: Vec<u32> = (0..self.rows()).map(count).collect();
        missing.iter().any(|count| *count > 0).then_some(missing)
    }

    fn counts(&self, at: usize) -> bool {
        self.kept.is_none_or(|kept| kept[at])
    }

    /// Whether the values of each row that count and are not missing are all the same.
    pub(super) fn are_constant(&self) -> bool {
        let same = |a, b| match (self.values.cell(a), self.values.cell(b)) {
            (Cell::Decimal(a), Cell::Decimal(b)) => a.cmp_value(b) == Ordering::Equal,
            (a, b) => a == b,
        };
        if self.values.is_one() {
            return true;
        }
        (0..self.rows()).all(|row| {
            let values = self.of(row);
            if values.len() < 2 {
                return true;
            }
            let mut present =
                values.filter(|&at| self.counts(at) && self.values.present(at).is_some());
            match present.next() {
                Some(first) => present.all(|at| same(first, at)),
                None => true,
            }
        })
    }
}

/// How many of the values at `range` `marks` marks.
fn count(marks: Option<&[bool]>, range: Range<usize>) -> usize {
    match marks {
        None => range.len(),
        Some(marks) => marks[range].iter().filter(|marked| **marked).count(),
    }
}

impl Reduction<'_> {
    /// What the values of each row come to, and the rows for which no value holds it. None
    /// when a column does not hold it for all rows.
    pub(super) fn of(&self, segments: &Segments<'_>) -> Option<(Vector, Vec<usize>)> {
        use AggregateFunction::*;
        let rows = 0..segments.rows();
        let counts = |marks: Option<&[bool]>| {
            let counts = rows
                .clone()
                .map(|row| count(marks, segments.of(row)) as i64);
            Some((integers(counts.collect()), Vec::new()))
        };
        match self.function {
            CountRecords => counts(segments.kept),
            CountNonNull => counts(segments.present().as_deref()),
            Sum => self.sum(segments),
            Min | Max => {
                let order = Order::new(segments.values, segments.values())?;
                let present = segments.present();
                let wanted = wanted(self.function);
                let chosen = rows.map(|row| {
                    let mut best = NOWHERE;
                    for at in segments.of(row) {
                        if present.as_ref().is_some_and(|present| !present[at]) {
                            continue;
                        }
                        if best == NOWHERE || order.compare(at, best as usize) == wanted {
                            best = at as u32;
                        }
                    }
                    best
                });
                let chosen = Arc::new(chosen.collect());
                Some((segments.values.pick(&chosen), Vec::new()))
            }
            CountDistinct | Median | Percentile => self.by_row(segments),
        }
    }

    fn sum(&self, segments: &Segments<'_>) -> Option<(Vector, Vec<usize>)> {
        let present = segments.present();
        let slow = || self.sum_or_empty(segments, present.as_deref());
        let empty = match self.empty {
            Some(value) => Some(Cell::of(value)?),
            None => None,
        };
        // The values of each row, and which of them count, unless none does and that has a
        // value of its own.
        let rows = (0..segments.rows()).map(|row| {
            let range = segments.of(row);
            let none = empty.is_some() && count(segments.kept, range.clone()) == 0;
            let present = present.as_deref().map(|present| &present[range.clone()]);
            (!none).then_some((range, present))
        });
        let mut overflows = Vec::new();
        let mut missing = vec![false; segments.rows()];
        let cells = match (&segments.values.column.cells, empty) {
            (Cells::Int64(all), None | Some(Cell::Int64(_))) => {
                let all = segments.values.values(segments.values(), all);
                let empty = match empty {
                    Some(Cell::Int64(empty)) => empty,
                    _ => 0,
                };
                let sums = rows.enumerate().map(|(row, values)| {
                    let Some((range, present)) = values else {
                        return empty;
                    };
                    let (sum, count) = sum_of(&all[range], present);
                    missing[row] = count == 0;
                    i64::try_from(sum).unwrap_or_else(|_| {
                        overflows.push(row);
                        0
                    })
                });
                Cells::Int64(sums.collect())
            }
            (
                Cells::Decimal(Decimals {
                    coefficients: Coefficients::Narrow(all),
                    scales,
                }),
                None | Some(Cell::Decimal(_)),
            ) => {
                let len = segments.values();
                let all = segments.values.values(len, all);
                let (usual, scales) = match scales {
                    Scales::One(scale) => (*scale, None),
                    Scales::Each(each) => {
                        let each = segments.values.values(len, each);
                        if each.iter().any(|scale| *scale > FINEST) {
                            return slow();
                        }
                        (0, Some(each))
                    }
                };
                let sums = rows.enumerate().map(|(row, values)| {
                    let Some((range, present)) = values else {
                        return match empty {
                            Some(Cell::Decimal(empty)) => (empty.coefficient, empty.scale),
                            _ => (0, usual),
                        };
                    };
                    let sum = match &scales {
                        Some(each) => mixed_sum(&all[range.clone()], &each[range], present),
                        None => {
                            let (sum, count) = sum_of(&all[range], present);
                            (count > 0).then_some((sum, usual))
                        }
                    };
                    missing[row] = sum.is_none();
                    sum.unwrap_or((0, usual))
                });
                let (wide, each): (Vec<i128>, Vec<u8>) = sums.unzip();
                let first = each.first().copied().unwrap_or(usual);
                Cells::Decimal(Decimals {
                    coefficients: Coefficients::of(wide),
                    scales: match each.iter().all(|scale| *scale == first) {
                        true => Scales::One(first),
                        false => Scales::Each(each),
                    },
                })
            }
            _ => return slow(),
        };
        let missing = missing.contains(&true).then_some(missing);
        let sums = Column::calculated(cells, missing);
        Some((Vector::of(Arc::new(sums)), overflows))
    }

    /// The sums of values of any type, some of them of no value at all.
    fn sum_or_empty(
        &self,
        segments: &Segments<'_>,
        present: Option<&[bool]>,
    ) -> Option<(Vector, Vec<usize>)> {
        let all = match &segments.values.column.cells {
            Cells::Int64(_) => None,
            _ => match segments.values.decimals(segments.values()) {
                Some(all) => Some(all),
                None => return self.by_row(segments),
            },
        };
        let integers = segments.values.integers(segments.values());
        let empty = match self.empty {
            Some(value) => Cell::of(value)?,
            None => Cell::Null,
        };
        let mut sums = Building::default();
        let mut overflows = Vec::new();
        for row in 0..segments.rows() {
            let range = segments.of(row);
            if count(segments.kept, range.clone()) == 0 {
                sums.push(empty)?;
                continue;
            }
            let counted = range.filter(|&at| present.is_none_or(|present| present[at]));
            let mut counted = counted.peekable();
            if counted.peek().is_none() {
                sums.push(Cell::Null)?;
                continue;
            }
            let sum = match (&all, &integers) {
                (Some(all), _) => {
                    let zero = Decimal {
                        coefficient: 0,
                        scale: 0,
                    };
                    let mut sum = counted.map(|at| all[at]);
                    match sum.try_fold(zero, Decimal::checked_add) {
                        Ok(sum) => Cell::Decimal(sum),
                        // Later values can bring a sum back that outgrew a decimal.
                        Err(_) => return self.by_row(segments),
                    }
                }
                (None, integers) => {
                    let integers = integers.as_ref()?;
                    let sum: i128 = counted.map(|at| i128::from(integers[at])).sum();
                    match i64::try_from(sum) {
                        Ok(sum) => Cell::Int64(sum),
                        Err(_) => {
                            overflows.push(row);
                            Cell::Null
                        }
                    }
                }
            };
            sums.push(sum)?;
        }
        Some((Vector::of(Arc::new(sums.finish())), overflows))
    }

    /// Reduce the values of one row after another, for what has no loop of its own.
    fn by_row(&self, segments: &Segments<'_>) -> Option<(Vector, Vec<usize>)> {
        let mut found = Building::default();
        let mut failed = Vec::new();
        for row in 0..segments.rows() {
            let counted = segments.of(row).filter(|&at| segments.counts(at));
            let values: Vec<Value> = counted
                .map(|at| segments.values.cell(at).to_value())
                .collect();
            let reduced = match self.empty {
                Some(empty) if values.is_empty() => Ok(empty.clone()),
                _ => reduce(values.iter(), self.function, self.order_statistic),
            };
            match reduced {
                Ok(value) => found.push(Cell::of(&value)?)?,
                Err(_) => {
                    found.push(Cell::Null)?;
                    failed.push(row);
                }
            }
        }
        Some((Vector::of(Arc::new(found.finish())), failed))
    }
}

/// The sum of integers of 64 bits, only of those that `present` marks, and how many there
/// are. Fewer than 2^32 of them stay far below 38 digits.
fn sum_of(all: &[i64], present: Option<&[bool]>) -> (i128, usize) {
    let Some(present) = present else {
        return (all.iter().map(|&value| i128::from(value)).sum(), all.len());
    };
    let values = all.iter().zip(present).filter(|(_, present)| **present);
    values.fold((0, 0), |(sum, count), (&value, _)| {
        (sum + i128::from(value), count + 1)
    })
}

/// The most places after the point for which values of different scales are added as
/// integers: fewer than 2^32 of 64 bits then stay below 38 digits in the finest scale.
const FINEST: u8 = 9;

/// Ten to the power of each place up to [`FINEST`].
const POWERS: [i64; FINEST as usize + 1] = {
    let mut powers = [1; FINEST as usize + 1];
    let mut at = 1;
    while at < powers.len() {
        powers[at] = powers[at - 1] * 10;
        at += 1;
    }
    powers
};

/// The sum of decimals, each with its own scale of up to [`FINEST`], and its scale, which is
/// the finest of theirs. Only of those that `present` marks. None when there are none.
fn mixed_sum(all: &[i64], scales: &[u8], present: Option<&[bool]>) -> Option<(i128, u8)> {
    let values = all.iter().zip(scales);
    let add = |sum: i128, scale: u8, (&value, &own): (&i64, &u8)| {
        sum + i128::from(value) * i128::from(POWERS[usize::from(scale - own)])
    };
    match present {
        None => {
            let scale = *scales.iter().max()?;
            Some((values.fold(0, |sum, value| add(sum, scale, value)), scale))
        }
        Some(present) => {
            let values = values.zip(present).filter(|(_, present)| **present);
            let values = values.map(|(value, _)| value);
            let scale = values.clone().map(|(_, scale)| *scale).max()?;
            Some((values.fold(0, |sum, value| add(sum, scale, value)), scale))
        }
    }
}

pub(super) fn integers(all: Vec<i64>) -> Vector {
    Vector::of(Arc::new(Column::calculated(Cells::Int64(all), None)))
}

/// The order that makes a value the one that `function`, a minimum or maximum, chooses.
pub(super) fn wanted(function: AggregateFunction) -> Ordering {
    match function {
        AggregateFunction::Min => Ordering::Less,
        _ => Ordering::Greater,
    }
}

/// Compares values of one column as `crate::eval` does.
pub(super) struct Order<'v> {
    values: &'v Vector,
    integers: Option<std::borrow::Cow<'v, [i64]>>,
    /// Timestamps can say the same moment in different ways.
    moments: Option<Vec<i128>>,
}

impl<'v> Order<'v> {
    /// For the first `rows` of `values`. None when a timestamp among them is not one.
    pub(super) fn new(values: &'v Vector, rows: usize) -> Option<Self> {
        let moment = |row| match values.cell(row) {
            Cell::Timestamp(text) => crate::dates::timestamp_epoch_nanos(text).ok(),
            _ => Some(0),
        };
        let moments = match values.column.cells {
            Cells::Timestamp(_) => Some((0..rows).map(moment).collect::<Option<_>>()?),
            _ => None,
        };
        Some(Self {
            values,
            integers: values.integers(rows),
            moments,
        })
    }

    /// How the values of two rows compare, neither of them missing.
    #[inline]
    pub(super) fn compare(&self, a: usize, b: usize) -> Ordering {
        if let Some(all) = &self.integers {
            return all[a].cmp(&all[b]);
        }
        if let Some(all) = &self.moments {
            return all[a].cmp(&all[b]);
        }
        match (self.values.cell(a), self.values.cell(b)) {
            (Cell::Decimal(a), Cell::Decimal(b)) => a.cmp_value(b),
            (Cell::Date(a), Cell::Date(b)) => a.cmp(&b),
            (Cell::String(a), Cell::String(b)) => a.cmp(b),
            (Cell::Boolean(a), Cell::Boolean(b)) => a.cmp(&b),
            _ => Ordering::Equal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vector(cells: &[Cell<'_>]) -> Vector {
        let mut building = Building::default();
        cells.iter().for_each(|cell| building.push(*cell).unwrap());
        Vector::of(Arc::new(building.finish()))
    }

    fn decimal(text: &str) -> Cell<'static> {
        Cell::Decimal(Decimal::parse(text).unwrap())
    }

    /// Every function gives what reducing the values of each row by itself does.
    #[test]
    fn rows_reduce_as_their_values_do_by_themselves() {
        use AggregateFunction::*;
        let int = Cell::Int64;
        let columns: [&[Cell<'_>]; 11] = [
            &[int(4), int(1), Cell::Null, int(1), int(-7), int(3)],
            &[int(4), int(1), int(9), int(1), int(-7), int(3)],
            &[
                int(i64::MAX),
                int(1),
                int(-1),
                int(i64::MAX),
                int(5),
                int(1),
            ],
            &["1.50", "2.25", "0.00", "-3.00", "7.10", "7.10"].map(decimal),
            &["1.5", "2.25", "0", "-3.00", "7.1", "7.10"].map(decimal),
            &[
                decimal("922337203685477580.7"),
                decimal("92233720368547758.07"),
                Cell::Null,
                decimal("9223372036.854775807"),
                decimal("-3"),
                decimal("0.000"),
            ],
            // With more places than are added as integers.
            &["1.5", "0.0000000001", "3", "-0.0000000001", "2", "2.00"].map(decimal),
            &[
                decimal("99999999999999999999999999999999999999"),
                decimal("1"),
                decimal("-1.5"),
                Cell::Null,
                decimal("12345678901234567890.12"),
                decimal("0.01"),
            ],
            &["b", "a", "", "ab", "ab", "b"].map(Cell::String),
            &[
                "2024-01-02",
                "2024-01-01",
                "2023-05-05",
                "2024-01-02",
                "2020-01-01",
                "2020-01-01",
            ]
            .map(|day| Cell::Date(crate::columns::Day::parse(day.as_bytes()).unwrap())),
            &[Cell::Null; 6],
        ];
        let starts: [&[usize]; 5] = [
            &[0, 6],
            &[0, 0, 2, 3, 3, 6, 6],
            &[0, 1, 2, 3, 4, 5, 6],
            &[0, 3, 6],
            &[0, 0],
        ];
        let zeros = [
            Value::Int64 { value: "0".into() },
            Cell::Decimal(Decimal::parse("0").unwrap()).to_value(),
            Cell::Decimal(Decimal::parse("0.00").unwrap()).to_value(),
        ];
        for cells in columns {
            let values = vector(cells);
            for starts in starts {
                let len = starts[starts.len() - 1];
                for mask in 0..1u32 << len {
                    let kept: Vec<bool> = (0..len).map(|at| mask >> at & 1 == 1).collect();
                    let kept = (mask + 1 < 1 << len).then_some(kept);
                    let segments = Segments {
                        starts,
                        kept: kept.as_deref(),
                        values: &values,
                    };
                    let own = |row: usize| -> Vec<Value> {
                        let own = segments.of(row).filter(|&at| segments.counts(at));
                        own.map(|at| cells[at].to_value()).collect()
                    };
                    let nulls = |row| own(row).iter().filter(|v| **v == Value::Null).count();
                    let missing = segments.missing();
                    for row in 0..segments.rows() {
                        assert_eq!(missing.as_ref().map_or(0, |m| m[row] as usize), nulls(row));
                    }
                    let constant = (0..segments.rows()).all(|row| {
                        let own = own(row);
                        let own = own.iter().filter(|value| **value != Value::Null);
                        let keys = own.map(|value| crate::scalar::distinct_key(value).unwrap());
                        keys.collect::<std::collections::HashSet<_>>().len() < 2
                    });
                    assert_eq!(segments.are_constant(), constant);
                    let numeric = match values.column.cells {
                        Cells::Int64(_) => 0..1,
                        Cells::Decimal(_) => 1..3,
                        _ => 0..0,
                    };
                    for function in [CountRecords, CountNonNull, CountDistinct, Sum, Min, Max] {
                        let given = match function {
                            Sum => &zeros[numeric.clone()],
                            _ => &[],
                        };
                        for empty in given.iter().map(Some).chain([None]) {
                            let reduction = Reduction {
                                function,
                                order_statistic: None,
                                empty,
                            };
                            let (found, failed) = reduction.of(&segments).unwrap();
                            for row in 0..segments.rows() {
                                let own = own(row);
                                let expected = match empty {
                                    Some(empty) if own.is_empty() => Ok(empty.clone()),
                                    _ => reduce(own.iter(), function, None),
                                };
                                assert_eq!(expected.is_err(), failed.contains(&row));
                                if let Ok(expected) = expected {
                                    let found = found.cell(row).to_value();
                                    assert_eq!(found, expected, "{function:?} of {own:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
