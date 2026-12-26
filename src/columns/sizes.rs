//! How much room the values of columns take: as JSON, which counts toward the size of a
//! result, and in memory, which counts toward what a run may hold.
use super::texts::{Arena, Different, MOST_CODES};
use super::{At, Cell, Cells, Coefficients, Column, Scales, Table, TextCells, Texts, Vector, View};
use crate::admission::string_size;
use crate::scalar::Decimal;
use std::ops::Range;
use std::sync::Arc;

/// The lengths of the texts of some values together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lengths {
    /// How many values there are, without the missing ones.
    values: usize,
    /// Bytes of their texts between the quotes of a JSON string.
    escaped: usize,
}

/// How many digits `number` has.
#[inline]
pub(crate) fn digits(number: u64) -> usize {
    const POWERS: [u64; 20] = {
        let mut powers = [0; 20];
        let mut power = 1u64;
        let mut at = 1;
        while at < 20 {
            power *= 10;
            powers[at] = power;
            at += 1;
        }
        powers
    };
    // 1233 / 4096 is just above the logarithm of two, so the guess is right or one too many.
    let guess = ((64 - (number | 1).leading_zeros()) as usize * 1233) >> 12;
    guess + usize::from(number >= POWERS[guess])
}

/// The bytes of the text of a decimal.
fn decimal_len(value: Decimal) -> usize {
    let scale = usize::from(value.scale);
    let point = usize::from(scale > 0);
    let sign = usize::from(value.coefficient < 0);
    wide_digits(value.coefficient).max(scale + 1) + point + sign
}

/// The size of a missing value as a typed JSON value.
pub(crate) const NULL_SIZE: usize = br#"{"kind":"null"}"#.len();

/// The size of a value of `cells` as a typed JSON value, beside its text.
pub(super) fn kind_size(cells: &Cells) -> usize {
    match cells {
        // `true` and `false` have no quotes.
        Cells::Boolean(_) => br#"{"kind":"boolean","value":}"#.len(),
        Cells::Int64(_) => br#"{"kind":"int64","value":""}"#.len(),
        Cells::Decimal(_) => br#"{"kind":"decimal","value":""}"#.len(),
        Cells::Date(_) => br#"{"kind":"date","value":""}"#.len(),
        Cells::String(_) => br#"{"kind":"string","value":""}"#.len(),
        Cells::Timestamp(_) => br#"{"kind":"timestamp","value":""}"#.len(),
    }
}

impl Vector {
    /// The size of the first `rows` values as typed JSON values together.
    pub(crate) fn json_size(&self, rows: usize) -> usize {
        let kind = kind_size(&self.column.cells);
        let of_all =
            |missing: usize, text: usize| missing * NULL_SIZE + (rows - missing) * kind + text;
        match &self.at {
            At::From(start) => {
                let lengths = self.column.lengths(*start..start + rows);
                of_all(rows - lengths.values, lengths.escaped)
            }
            At::One(_) => match self.present(0) {
                Some(_) => of_all(0, rows * text_size(self.cell(0))),
                None => rows * NULL_SIZE,
            },
            At::Each(..) => {
                let (mut missing, mut text) = (0, 0);
                for row in 0..rows {
                    match self.present(row) {
                        Some(at) => text += text_size(self.column.cell(at)),
                        None => missing += 1,
                    }
                }
                of_all(missing, text)
            }
        }
    }
}

/// The bytes that the text of a value takes in a JSON string, without the quotes.
#[inline]
pub(super) fn text_size(value: Cell<'_>) -> usize {
    match value {
        Cell::Null => 0,
        Cell::Boolean(value) => 5 - usize::from(value),
        Cell::Int64(value) => digits(value.unsigned_abs()) + usize::from(value < 0),
        Cell::Decimal(value) => decimal_len(value),
        Cell::Date(_) => 10,
        Cell::String(value) | Cell::Timestamp(value) => string_size(value) as usize - 2,
    }
}

/// The sum of `lens` without those that `nulls` marks.
#[inline(always)]
fn sum_of(lens: impl Iterator<Item = usize>, nulls: Option<&[bool]>) -> usize {
    match nulls {
        None => lens.sum(),
        Some(nulls) => {
            let lens = lens.zip(nulls);
            lens.map(|(len, null)| if *null { 0 } else { len }).sum()
        }
    }
}

/// The sum of what `of` gives for the text of each record in `rows`, without those that
/// `nulls` marks.
#[inline(always)]
fn sum_of_texts(
    texts: &Texts,
    rows: Range<usize>,
    nulls: Option<&[bool]>,
    of: impl Fn(View) -> usize,
) -> usize {
    match &texts.cells {
        TextCells::Viewed(views) => sum_of(views[rows].iter().map(|view| of(*view)), nulls),
        TextCells::Coded { codes, values } => {
            let of_code: Vec<usize> = values.iter().map(|view| of(*view)).collect();
            sum_of(
                codes[rows].iter().map(|code| of_code[*code as usize]),
                nulls,
            )
        }
    }
}

impl Column {
    fn lengths(&self, rows: Range<usize>) -> Lengths {
        let nulls = self.nulls.as_deref().map(|nulls| &nulls[rows.clone()]);
        let missing = nulls.map_or(0, |nulls| nulls.iter().filter(|null| **null).count());
        let values = rows.len() - missing;
        let short = |escaped: usize| Lengths { values, escaped };
        match &self.cells {
            Cells::Boolean(all) => {
                let lens = all[rows].iter().map(|value| 5 - usize::from(*value));
                short(sum_of(lens, nulls))
            }
            Cells::Int64(all) => {
                let len = |value: &i64| digits(value.unsigned_abs()) + usize::from(*value < 0);
                short(sum_of(all[rows].iter().map(len), nulls))
            }
            Cells::Date(_) => short(values * 10),
            Cells::Decimal(all) => {
                let len = |digits: usize, negative: bool, scale: u8| {
                    let point = usize::from(scale > 0);
                    digits.max(usize::from(scale) + 1) + point + usize::from(negative)
                };
                let narrow =
                    |value: i64, scale| len(digits(value.unsigned_abs()), value < 0, scale);
                short(match (&all.coefficients, &all.scales) {
                    (Coefficients::Narrow(all), Scales::One(scale)) => {
                        let values = all[rows].iter();
                        sum_of(values.map(|value| narrow(*value, *scale)), nulls)
                    }
                    (Coefficients::Narrow(all), Scales::Each(scales)) => {
                        let values = all[rows.clone()].iter().zip(&scales[rows]);
                        sum_of(values.map(|(value, scale)| narrow(*value, *scale)), nulls)
                    }
                    (Coefficients::Wide(_), _) => {
                        sum_of(rows.map(|row| decimal_len(all.at(row))), nulls)
                    }
                })
            }
            Cells::String(texts) | Cells::Timestamp(texts) => {
                let text = sum_of_texts(texts, rows.clone(), nulls, View::len);
                let more = match texts.arena.plain_in_json() {
                    true => 0,
                    false => sum_of_texts(texts, rows.clone(), nulls, |view| {
                        string_size(texts.arena.text(view)) as usize - 2 - view.len()
                    }),
                };
                short(text + more)
            }
        }
    }

    /// The memory it takes. It does not depend on how many threads filled it.
    pub(super) fn held_bytes(&self) -> usize {
        let cells = match &self.cells {
            Cells::Boolean(all) => all.len(),
            Cells::Int64(all) => size_of_val(&**all),
            Cells::Date(all) => size_of_val(&**all),
            Cells::Decimal(all) => {
                let scales = match &all.scales {
                    Scales::One(_) => 0,
                    Scales::Each(all) => all.len(),
                };
                scales
                    + match &all.coefficients {
                        Coefficients::Narrow(all) => size_of_val(&**all),
                        Coefficients::Wide(all) => size_of_val(&**all),
                    }
            }
            Cells::String(texts) | Cells::Timestamp(texts) => texts_held(texts),
        };
        let odd = self.written.odd.iter();
        let odd: usize = odd.map(|one| size_of_val(one) + one.1.text.len()).sum();
        cells + self.nulls.as_ref().map_or(0, Vec::len) + odd
    }
}

fn wide_digits(number: i128) -> usize {
    match u64::try_from(number.unsigned_abs()) {
        Ok(number) => digits(number),
        Err(_) => number.unsigned_abs().ilog10() as usize + 1,
    }
}

/// The memory that texts take: a code for each record when few of them are different, and
/// otherwise a place for each record and the bytes of its text.
fn texts_held(texts: &Texts) -> usize {
    let few = |arena: &Arc<Arena>, views: &[View]| {
        let (different, _) = Different::of(arena, views, MOST_CODES)?;
        Some(different.held_bytes())
    };
    match &texts.cells {
        TextCells::Coded { codes, values } => match few(&texts.arena, values) {
            Some(held) => size_of_val(&**codes) + held,
            None => {
                let text = sum_of_texts(texts, 0..codes.len(), None, View::len);
                codes.len() * size_of::<View>() + text
            }
        },
        // The threads that filled it did not see that few are different when each saw
        // only some of them.
        TextCells::Viewed(views) => match few(&texts.arena, views) {
            Some(held) => views.len() * size_of::<u32>() + held,
            None => size_of_val(&**views) + views.iter().map(|view| view.len()).sum::<usize>(),
        },
    }
}

impl Table {
    /// The memory the table takes.
    pub(crate) fn held_bytes(&self) -> usize {
        let columns = self.columns().iter().map(|column| column.held_bytes());
        columns.sum::<usize>() + self.places().held_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Filling, Form};
    use super::*;
    use crate::model::Type;

    #[test]
    fn digits_are_counted_as_they_are_written() {
        let mut numbers = vec![0, u64::MAX, u64::MAX - 1];
        for power in 0..20 {
            let power = 10u64.pow(power);
            numbers.extend([power - 1, power, power + 1, power.saturating_mul(3)]);
        }
        for number in numbers {
            assert_eq!(digits(number), number.to_string().len(), "{number}");
        }
        assert_eq!(wide_digits(-i128::from(u64::MAX) * 10), 21);
    }

    /// Texts held in one part and in several take the same.
    #[test]
    fn what_a_column_takes_does_not_depend_on_the_threads_that_filled_it() {
        for different in [1, 900, 4096, 4097, 20_000] {
            let texts: Vec<String> = (0..20_000)
                .map(|row| format!("text {}", row * 7919 % different))
                .collect();
            let column = |part: usize| {
                let parts = texts.chunks(part).map(|texts| {
                    let mut filling = Filling::new(&Type::String);
                    for text in texts {
                        filling.push_text(text.as_bytes(), Form::Text).unwrap();
                    }
                    filling
                });
                Column::join(parts.collect(), Vec::new()).held_bytes()
            };
            let held = column(texts.len());
            for part in [100, 1500, 6000, 9000] {
                assert_eq!(column(part), held, "{different} in parts of {part}");
            }
            let each = texts.iter().map(String::len).sum::<usize>() + texts.len() * 8;
            assert_eq!(held == each, different > 4096);
        }
    }
}
