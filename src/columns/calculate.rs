//! Calculate with many values at once: arithmetic, comparisons, choices. Each function
//! gives what `crate::eval` gives for one value after another, or None when it has no loop
//! for values of these types.
use super::{Building, Cells, Coefficients, Column, Decimals, GrowingDecimals, Scales};
use super::{NOWHERE, Nulls, TextCells, Texts, Vector};
use crate::scalar::{Decimal, Rounding};
use std::borrow::Cow;
use std::sync::Arc;

/// The results of an operation.
pub(crate) struct Calculated {
    pub(crate) cells: Cells,
    pub(crate) nulls: Nulls,
    /// Where the operation fails. None when it does nowhere.
    pub(crate) failed: Nulls,
}

impl Calculated {
    fn sure(cells: Cells, nulls: Nulls) -> Option<Self> {
        Some(Self {
            cells,
            nulls,
            failed: None,
        })
    }

    pub(crate) fn column(self) -> Arc<Column> {
        Arc::new(Column::calculated(self.cells, self.nulls))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arithmetic {
    Add,
    Subtract,
    Multiply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Comparison {
    Equal,
    Less,
    LessEqual,
}

/// Rows that are marked in either.
pub(crate) fn either(a: Nulls, b: Nulls) -> Nulls {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            a.iter_mut().zip(b).for_each(|(a, b)| *a |= b);
            Some(a)
        }
        (a, b) => a.or(b),
    }
}

/// Rows that are marked in both.
pub(crate) fn both(a: &[bool], b: &[bool]) -> Nulls {
    let both: Vec<bool> = a.iter().zip(b).map(|(a, b)| *a & *b).collect();
    both.contains(&true).then_some(both)
}

fn marked(marks: &Nulls, row: usize) -> bool {
    marks.as_ref().is_some_and(|marks| marks[row])
}

/// The greatest power of ten that a coefficient of 64 bits is multiplied by here: the
/// product, and the sum of two of them, stay below 38 digits.
const MOST_PLACES: u32 = 18;

impl Coefficients {
    /// Coefficients of 64 bits when each of `wide` fits, and otherwise these.
    pub(crate) fn of(wide: Vec<i128>) -> Self {
        let odd = wide.iter().fold(false, |odd, &value| {
            odd | (i128::from(value as i64) != value)
        });
        if odd {
            return Self::Wide(wide);
        }
        Self::Narrow(wide.into_iter().map(|value| value as i64).collect())
    }
}

fn decimals(coefficients: Coefficients, scale: u8) -> Cells {
    Cells::Decimal(Decimals {
        coefficients,
        scales: Scales::One(scale),
    })
}

impl Vector {
    /// The first `rows` decimals, when they have one scale and coefficients of 64 bits.
    fn narrow(&self, rows: usize) -> Option<(Cow<'_, [i64]>, u8)> {
        match &self.column.cells {
            Cells::Decimal(Decimals {
                coefficients: Coefficients::Narrow(all),
                scales: Scales::One(scale),
            }) => Some((self.values(rows, all), *scale)),
            _ => None,
        }
    }

    /// The first `rows` numbers in the same way, where an integer has no decimal places.
    fn narrow_number(&self, rows: usize) -> Option<(Cow<'_, [i64]>, u8)> {
        match self.integers(rows) {
            Some(integers) => Some((integers, 0)),
            None => self.narrow(rows),
        }
    }

    /// The first `rows` numbers as decimals.
    fn numbers(&self, rows: usize) -> Option<Vec<Decimal>> {
        match self.integers(rows) {
            Some(integers) => Some(integers.iter().map(|&value| value.into()).collect()),
            None => self.decimals(rows),
        }
    }

    /// Whether no row has a value, which is known without a look at every row.
    fn is_missing(&self) -> bool {
        self.is_one() && self.present(0).is_none()
    }
}

/// `a` and `b` added, subtracted or multiplied. Both are integers, or both decimals.
pub(crate) fn arithmetic(
    how: Arithmetic,
    a: &Vector,
    b: &Vector,
    rows: usize,
) -> Option<Calculated> {
    let nulls = || either(a.nulls(rows), b.nulls(rows));
    if let (Some(a), Some(b)) = (a.integers(rows), b.integers(rows)) {
        return Some(integers(how, &a, &b, nulls()));
    }
    if let (Some((a, scale_a)), Some((b, scale_b))) = (a.narrow(rows), b.narrow(rows)) {
        let pairs = a.iter().zip(&*b);
        let pairs = pairs.map(|(&a, &b)| (i128::from(a), i128::from(b)));
        if how == Arithmetic::Multiply {
            if scale_a + scale_b <= crate::scalar::MAX_PRECISION {
                let products = Coefficients::of(pairs.map(|(a, b)| a * b).collect());
                return Calculated::sure(decimals(products, scale_a + scale_b), nulls());
            }
        } else if u32::from(scale_a.abs_diff(scale_b)) <= MOST_PLACES {
            let scale = scale_a.max(scale_b);
            let factor = |own: u8| 10i128.pow(u32::from(scale - own));
            let (by_a, by_b) = (factor(scale_a), factor(scale_b));
            let by_b = if how == Arithmetic::Subtract {
                -by_b
            } else {
                by_b
            };
            let sums = pairs.map(|(a, b)| a * by_a + b * by_b).collect();
            return Calculated::sure(decimals(Coefficients::of(sums), scale), nulls());
        }
    }
    let nulls = nulls();
    let pairs = a.decimals(rows)?.into_iter().zip(b.decimals(rows)?);
    let results = pairs.map(|(a, b)| match how {
        Arithmetic::Add => a.checked_add(b).ok(),
        Arithmetic::Subtract => a.checked_sub(b).ok(),
        Arithmetic::Multiply => a.checked_mul(b).ok(),
    });
    Some(grown(results.map(Result::Ok), rows, nulls))
}

fn integers(how: Arithmetic, a: &[i64], b: &[i64], nulls: Nulls) -> Calculated {
    fn each(
        a: &[i64],
        b: &[i64],
        nulls: &Nulls,
        calculate: impl Fn(i64, i64) -> (i64, bool),
    ) -> (Vec<i64>, Nulls) {
        let mut any = false;
        let pairs = a.iter().zip(b);
        let results = pairs.map(|(&a, &b)| {
            let (result, over) = calculate(a, b);
            any |= over;
            result
        });
        let results = results.collect();
        let failed = any.then(|| {
            let pairs = a.iter().zip(b).enumerate();
            let failed = pairs.map(|(row, (&a, &b))| calculate(a, b).1 && !marked(nulls, row));
            failed.collect::<Vec<bool>>()
        });
        (results, failed.filter(|failed| failed.contains(&true)))
    }
    let (results, failed) = match how {
        Arithmetic::Add => each(a, b, &nulls, i64::overflowing_add),
        Arithmetic::Subtract => each(a, b, &nulls, i64::overflowing_sub),
        Arithmetic::Multiply => each(a, b, &nulls, i64::overflowing_mul),
    };
    Calculated {
        cells: Cells::Int64(results),
        nulls,
        failed,
    }
}

/// Decimals that come one after another: each a value, nothing when the operation fails, or
/// the error `Missing` when it gives no value. What it gives for a row that is missing
/// already does not matter.
fn grown(
    results: impl Iterator<Item = Result<Option<Decimal>, Missing>>,
    rows: usize,
    mut nulls: Nulls,
) -> Calculated {
    let mut growing = GrowingDecimals::default();
    let mut failed: Nulls = None;
    for (row, result) in results.enumerate() {
        match result {
            _ if marked(&nulls, row) => growing.push_missing(),
            Ok(Some(value)) => growing.push(value),
            Ok(None) => {
                failed.get_or_insert_with(|| vec![false; rows])[row] = true;
                growing.push_missing();
            }
            Err(Missing) => {
                nulls.get_or_insert_with(|| vec![false; rows])[row] = true;
                growing.push_missing();
            }
        }
    }
    Calculated {
        cells: Cells::Decimal(growing.finish()),
        nulls,
        failed,
    }
}

/// An operation gave no value, and did not fail.
struct Missing;

/// The exact quotients of `a` and `b`, rounded to `scale` places. Both are integers, or both
/// decimals. Division by zero gives no value when `zero_is_missing`, and otherwise fails.
pub(crate) fn divide(
    a: &Vector,
    b: &Vector,
    rows: usize,
    (scale, rounding): (u8, Rounding),
    zero_is_missing: bool,
) -> Option<Calculated> {
    if a.column.cells.is_integer() != b.column.cells.is_integer() {
        return None;
    }
    let nulls = either(a.nulls(rows), b.nulls(rows));
    if let (Some((a, scale_a)), Some((b, scale_b))) = (a.narrow_number(rows), b.narrow_number(rows))
        && scale <= crate::scalar::MAX_PRECISION
        && let shift = i32::from(scale) + i32::from(scale_b) - i32::from(scale_a)
        && (0..=MOST_PLACES as i32).contains(&shift)
    {
        let factor = 10i128.pow(shift as u32);
        let mut zero = vec![false; rows];
        let quotients = a.iter().zip(&*b).enumerate().map(|(row, (&a, &b))| {
            if b == 0 {
                zero[row] = !marked(&nulls, row);
                return 0;
            }
            let (above, below) = (i128::from(a) * factor, i128::from(b).abs());
            let above = if b < 0 { -above } else { above };
            match (i64::try_from(above), i64::try_from(below)) {
                (Ok(above), Ok(below)) => i128::from(rounded(above, below, rounding)),
                _ => crate::scalar::div_round_i128(above, below, rounding),
            }
        });
        let quotients = Coefficients::of(quotients.collect());
        let zero = zero.contains(&true).then_some(zero);
        let (missing, failed) = match zero_is_missing {
            true => (either(nulls, zero), None),
            false => (nulls, zero),
        };
        return Some(Calculated {
            cells: decimals(quotients, scale),
            nulls: missing,
            failed,
        });
    }
    let pairs = a.numbers(rows)?.into_iter().zip(b.numbers(rows)?);
    let results = pairs.map(|(a, b)| {
        if b.coefficient == 0 {
            return if zero_is_missing {
                Err(Missing)
            } else {
                Ok(None)
            };
        }
        Ok(a.divide(b, scale, rounding).ok())
    });
    Some(grown(results, rows, nulls))
}

impl Cells {
    fn is_integer(&self) -> bool {
        matches!(self, Self::Int64(_))
    }
}

/// `above` divided by `below`, which is positive.
#[inline]
fn rounded(above: i64, below: i64, rounding: Rounding) -> i64 {
    let quotient = above / below;
    let rest = (above % below).unsigned_abs();
    let away = rest != 0
        && rounding.moves_away(
            quotient % 2 != 0,
            above > 0,
            rest.cmp(&(below.unsigned_abs() - rest)),
        );
    quotient + i64::from(away) * above.signum()
}

/// `values`, which are decimals, rounded to `scale` places.
pub(crate) fn quantize(
    values: &Vector,
    rows: usize,
    scale: u8,
    rounding: Rounding,
) -> Option<Calculated> {
    let nulls = values.nulls(rows);
    if let Some((all, own)) = values.narrow(rows)
        && u32::from(own.abs_diff(scale)) <= MOST_PLACES
        && scale <= crate::scalar::MAX_PRECISION
    {
        let coefficients = if scale >= own {
            let factor = 10i128.pow(u32::from(scale - own));
            Coefficients::of(
                all.iter()
                    .map(|&value| i128::from(value) * factor)
                    .collect(),
            )
        } else {
            Coefficients::Narrow(without_places(&all, own - scale, rounding))
        };
        return Calculated::sure(decimals(coefficients, scale), nulls);
    }
    let all = values.decimals(rows)?;
    let results = all
        .into_iter()
        .map(|v| Ok(v.quantize(scale, rounding).ok()));
    Some(grown(results, rows, nulls))
}

/// Each of `all` divided by ten to the power `places`. The compiler turns a division by a
/// number it knows into a multiplication, so there is a loop for each.
fn without_places(all: &[i64], places: u8, rounding: Rounding) -> Vec<i64> {
    fn by<const POWER: u32>(all: &[i64], rounding: Rounding) -> Vec<i64> {
        let divisor = const { 10i64.pow(POWER) };
        let divided = all.iter().map(|&value| rounded(value, divisor, rounding));
        divided.collect()
    }
    macro_rules! powers {
        ($($power:literal)*) => {
            match places {
                $($power => by::<$power>(all, rounding),)*
                _ => unreachable!("the caller checked the number of places"),
            }
        };
    }
    powers!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18)
}

/// Integers as decimals.
pub(crate) fn to_decimal(values: &Vector, rows: usize) -> Option<Calculated> {
    let all = values.integers(rows)?.into_owned();
    Calculated::sure(decimals(Coefficients::Narrow(all), 0), values.nulls(rows))
}

/// Whether each pair compares as `how` says.
pub(crate) fn compare(how: Comparison, a: &Vector, b: &Vector, rows: usize) -> Option<Calculated> {
    fn each<T: PartialOrd + Copy>(how: Comparison, a: &[T], b: &[T]) -> Vec<bool> {
        let pairs = a.iter().zip(b);
        match how {
            Comparison::Equal => pairs.map(|(a, b)| a == b).collect(),
            Comparison::Less => pairs.map(|(a, b)| a < b).collect(),
            Comparison::LessEqual => pairs.map(|(a, b)| a <= b).collect(),
        }
    }
    let nulls = either(a.nulls(rows), b.nulls(rows));
    let results = if let (Some(a), Some(b)) = (a.integers(rows), b.integers(rows)) {
        each(how, &a, &b)
    } else if let (Some(a), Some(b)) = (a.dates(rows), b.dates(rows)) {
        each(how, &a, &b)
    } else if let (Some(a), Some(b)) = (a.booleans(rows), b.booleans(rows)) {
        each(how, &a, &b)
    } else if let (Some((a, one)), Some((b, other))) = (a.narrow(rows), b.narrow(rows))
        && one == other
    {
        each(how, &a, &b)
    } else if let (Some(a), Some(b)) = (a.decimals(rows), b.decimals(rows)) {
        let pairs = a.into_iter().zip(b);
        let orders = pairs.map(|(a, b)| a.cmp_value(b));
        let results = orders.map(|order| match how {
            Comparison::Equal => order.is_eq(),
            Comparison::Less => order.is_lt(),
            Comparison::LessEqual => order.is_le(),
        });
        results.collect()
    } else {
        compare_texts(how, (a, a.texts()?), (b, b.texts()?), rows)
    };
    Calculated::sure(Cells::Boolean(results), nulls)
}

/// Compare texts. A row without a text has any result.
fn compare_texts(
    how: Comparison,
    (a, texts_a): (&Vector, &Texts),
    (b, texts_b): (&Vector, &Texts),
    rows: usize,
) -> Vec<bool> {
    let test = |a: &str, b: &str| match how {
        Comparison::Equal => a == b,
        Comparison::Less => a < b,
        Comparison::LessEqual => a <= b,
    };
    // One text against a column with few different ones.
    let known = |(other, texts): (&Vector, &Texts), test: &dyn Fn(&str) -> bool| {
        let TextCells::Coded { codes, values } = &texts.cells else {
            return None;
        };
        if values.len() > rows {
            return None;
        }
        let results = values.iter().map(|&view| test(texts.arena.text(view)));
        let results: Vec<bool> = results.collect();
        Some(other.gather(rows, |at| results[codes[at] as usize]))
    };
    let one = |vector: &Vector| vector.is_one().then(|| vector.present(0)).flatten();
    if let Some(at) = one(b) {
        let b = texts_b.at(at);
        if let Some(results) = known((a, texts_a), &|a| test(a, b)) {
            return results;
        }
    }
    if let Some(at) = one(a) {
        let a = texts_a.at(at);
        if let Some(results) = known((b, texts_b), &|b| test(a, b)) {
            return results;
        }
    }
    let pairs = (0..rows).map(|row| match (a.position(row), b.position(row)) {
        (Some(a), Some(b)) => test(texts_a.at(a), texts_b.at(b)),
        _ => false,
    });
    pairs.collect()
}

/// Whether each row has a value that is true.
pub(crate) fn is_true(values: &Vector, rows: usize) -> Option<Vec<bool>> {
    let mut all = values.booleans(rows)?.into_owned();
    if let Some(nulls) = values.nulls(rows) {
        all.iter_mut()
            .zip(nulls)
            .for_each(|(value, null)| *value &= !null);
    }
    Some(all)
}

/// `a` and `b`, or `a` or `b` when `is_or`. One that is missing matters only when the other
/// does not decide.
pub(crate) fn logic(is_or: bool, a: &Vector, b: &Vector, rows: usize) -> Option<Calculated> {
    let (values_a, values_b) = (a.booleans(rows)?, b.booleans(rows)?);
    let (nulls_a, nulls_b) = (a.nulls(rows), b.nulls(rows));
    if nulls_a.is_none() && nulls_b.is_none() {
        let pairs = values_a.iter().zip(&*values_b);
        let results = match is_or {
            true => pairs.map(|(a, b)| a | b).collect(),
            false => pairs.map(|(a, b)| a & b).collect(),
        };
        return Calculated::sure(Cells::Boolean(results), None);
    }
    let mut results = Vec::with_capacity(rows);
    let mut nulls = Vec::with_capacity(rows);
    for row in 0..rows {
        let (null_a, null_b) = (marked(&nulls_a, row), marked(&nulls_b, row));
        let decided = |null: bool, value: bool| !null && value == is_or;
        let is_decided = decided(null_a, values_a[row]) || decided(null_b, values_b[row]);
        results.push(is_decided == is_or);
        nulls.push(!is_decided && (null_a || null_b));
    }
    let nulls = nulls.contains(&true).then_some(nulls);
    Calculated::sure(Cells::Boolean(results), nulls)
}

pub(crate) fn not(values: &Vector, rows: usize) -> Option<Calculated> {
    let all = values.booleans(rows)?;
    let results = all.iter().map(|value| !value).collect();
    Calculated::sure(Cells::Boolean(results), values.nulls(rows))
}

pub(crate) fn is_null(values: &Vector, rows: usize) -> Option<Calculated> {
    let nulls = values.nulls(rows).unwrap_or_else(|| vec![false; rows]);
    Calculated::sure(Cells::Boolean(nulls), None)
}

/// The value of `a` for each row that `take` marks, and that of `b` for the others.
pub(crate) fn choose(take: &[bool], a: &Vector, b: &Vector) -> Option<Vector> {
    let rows = take.len();
    if !take.contains(&false) {
        return Some(a.clone());
    }
    if !take.contains(&true) {
        return Some(b.clone());
    }
    // Values of one column, or no value for some rows, need no copy.
    let same = Arc::ptr_eq(&a.column, &b.column);
    if same || a.is_missing() || b.is_missing() {
        let column = if a.is_missing() { &b.column } else { &a.column };
        let place = |vector: &Vector, row: usize| {
            let missing = !Arc::ptr_eq(&vector.column, column) || vector.is_missing();
            let place = (!missing).then(|| vector.position(row)).flatten();
            place.map_or(NOWHERE, |place| place as u32)
        };
        let places = take.iter().enumerate();
        let places = places.map(|(row, &take)| place(if take { a } else { b }, row));
        return Some(Vector::through(
            Arc::clone(column),
            Arc::new(places.collect()),
        ));
    }
    if let (Some(integers_a), Some(integers_b)) = (a.integers(rows), b.integers(rows)) {
        let pairs = integers_a.iter().zip(&*integers_b).zip(take);
        let chosen = pairs.map(|((&a, &b), &take)| if take { a } else { b });
        let chosen = Cells::Int64(chosen.collect());
        let (nulls_a, nulls_b) = (a.nulls(rows), b.nulls(rows));
        let nulls = (nulls_a.is_some() || nulls_b.is_some()).then(|| {
            let nulls = take.iter().enumerate();
            let nulls =
                nulls.map(|(row, &take)| marked(if take { &nulls_a } else { &nulls_b }, row));
            nulls.collect::<Vec<bool>>()
        });
        let nulls = nulls.filter(|nulls| nulls.contains(&true));
        return Some(Vector::of(Arc::new(Column::calculated(chosen, nulls))));
    }
    let mut building = Building::default();
    for (row, &take) in take.iter().enumerate() {
        building.push(if take { a.cell(row) } else { b.cell(row) })?;
    }
    Some(Vector::of(Arc::new(building.finish())))
}
