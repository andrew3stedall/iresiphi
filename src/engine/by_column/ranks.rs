//! Put the values of a key column in order, and give each its place: a small number that
//! compares as the value does. Several columns then compare as one word.
//!
//! The groups of an output stand in the order of the text of their keys, which is not the
//! order of the values: `10` comes before `9`.
use crate::columns::{At, Cell, Cells, Column, Day, NOWHERE, TextCells, Texts, Vector};
use crate::model::Value;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

/// Which order the places are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum By {
    /// That of the text a key is written as. A missing value stands where its text does.
    Text,
    /// That of the values, as a window has them. A missing one comes last.
    Value,
    /// The same with the largest value first. A missing one still comes last.
    Descending,
}

/// The place of every value of some rows.
#[derive(Clone)]
pub(super) struct Ranks {
    places: Arc<Places>,
    values: Vector,
}

/// The places of the values of one column.
struct Places {
    of: Of,
    /// The place of a missing value.
    missing: u32,
    /// How many places there are.
    count: u32,
}

enum Of {
    /// By integer or day, from the least on.
    Number { least: i64, places: Vec<u32> },
    /// By position in the column.
    Position(Vec<u32>),
    /// By the code of the text.
    Code(Vec<u32>),
}

/// The places found so far. Outputs often group by the same columns.
#[derive(Default)]
pub(in crate::engine) struct RankedColumns(Mutex<HashMap<(usize, By), (Arc<Column>, Arc<Places>)>>);

impl RankedColumns {
    /// Forget the places in columns that nothing else holds any more.
    pub(in crate::engine) fn forget_unused(&mut self) {
        let known = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        let mut held: HashMap<usize, usize> = HashMap::new();
        for (at, _) in known.keys() {
            *held.entry(*at).or_default() += 1;
        }
        known.retain(|(at, _), (column, _)| Arc::strong_count(column) > held[at]);
    }
}

/// Numbers whose places stand in a table, for each value there is: a larger table takes
/// longer than sorting the values.
const TABLE_SPREAD: u64 = 4;
const TABLE_LEAST: u64 = 1 << 16;

impl Ranks {
    /// The places of the first `rows` of `values`. None when their order takes comparing them.
    pub(super) fn new(values: &Vector, rows: usize, by: By, known: &RankedColumns) -> Option<Self> {
        let id = (Arc::as_ptr(&values.column) as usize, by);
        let lock = || known.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, places)) = lock().get(&id) {
            let (places, values) = (Arc::clone(places), values.clone());
            return Some(Self { places, values });
        }
        if values.column.len() > rows.saturating_mul(4).max(1024) {
            // Most of the column is not read here.
            let values = compact(values, rows)?;
            let places = Arc::new(Places::new(&values.column, by)?);
            return Some(Self { places, values });
        }
        let places = Arc::new(Places::new(&values.column, by)?);
        let held = (Arc::clone(&values.column), Arc::clone(&places));
        lock().insert(id, held);
        let values = values.clone();
        Some(Self { places, values })
    }

    /// The places of `words`, one for each row.
    fn of_words(words: &[u64]) -> Self {
        let keyed = words.iter().zip(0..);
        let keyed = keyed.map(|(&word, at)| (word.into(), at)).collect();
        let (places, count) = places_of(keyed, words.len(), |_, _| true);
        let nothing = Cells::Boolean(vec![false; words.len()]);
        Self {
            places: Arc::new(Places {
                of: Of::Position(places),
                missing: 0,
                count,
            }),
            values: Vector::of(Arc::new(Column::calculated(nothing, None))),
        }
    }

    /// Bits that the largest place takes.
    pub(super) fn bits(&self) -> u32 {
        u32::BITS - self.places.count.saturating_sub(1).leading_zeros()
    }

    /// Move each of `keys` left and add the place of the row's value. They are for the rows
    /// from `first` on.
    pub(super) fn add_to(&self, keys: &mut [u64], first: usize) {
        let bits = self.bits();
        let column = &*self.values.column;
        let missing = self.places.missing;
        let nulls = column.nulls.as_deref();
        let at = &self.values.at;
        // The place of the value at a position of the column.
        macro_rules! add {
            ($place:expr) => {{
                let place = $place;
                let place = |position: usize| match nulls {
                    Some(nulls) if nulls[position] => missing,
                    _ => place(position),
                };
                match at {
                    At::From(start) => {
                        let positions = start + first..;
                        for (key, position) in keys.iter_mut().zip(positions) {
                            *key = *key << bits | u64::from(place(position));
                        }
                    }
                    At::One(position) => {
                        let place = u64::from(place(*position));
                        keys.iter_mut().for_each(|key| *key = *key << bits | place);
                    }
                    At::Each(positions, start) => {
                        let positions = &positions[start + first..][..keys.len()];
                        for (key, &position) in keys.iter_mut().zip(positions) {
                            let place = match position {
                                NOWHERE => missing,
                                position => place(position as usize),
                            };
                            *key = *key << bits | u64::from(place);
                        }
                    }
                }
            }};
        }
        match (&self.places.of, &column.cells) {
            (Of::Position(places), _) => add!(|position: usize| places[position]),
            (Of::Number { least, places }, Cells::Int64(all)) => {
                add!(|position: usize| places[all[position].wrapping_sub(*least) as usize]);
            }
            (Of::Number { least, places }, Cells::Date(all)) => {
                add!(|position: usize| places[(number(all[position]) - least) as usize]);
            }
            (Of::Code(places), Cells::String(Texts { cells, .. })) => {
                let TextCells::Coded { codes, .. } = cells else {
                    unreachable!("places by code are of texts that have codes");
                };
                add!(|position: usize| places[codes[position] as usize]);
            }
            _ => unreachable!("the places are those of the column"),
        }
    }
}

/// The first `rows` of `values` in a column of their own.
fn compact(values: &Vector, rows: usize) -> Option<Vector> {
    let mut building = crate::columns::Building::default();
    (0..rows).try_for_each(|row| building.push(values.cell(row)))?;
    Some(Vector::of(Arc::new(building.finish())))
}

fn number(day: Day) -> i64 {
    day.word().into()
}

impl Places {
    fn new(column: &Column, by: By) -> Option<Self> {
        if by == By::Descending {
            let mut places = Self::new(column, By::Value)?;
            // The missing value has the last place, and the others turn around.
            let last = places.missing.wrapping_sub(1);
            let (Of::Number { places: all, .. } | Of::Position(all) | Of::Code(all)) =
                &mut places.of;
            all.iter_mut()
                .for_each(|place| *place = last.wrapping_sub(*place));
            return Some(places);
        }
        let nulls = column.nulls.as_deref();
        let present = |at: &usize| !nulls.is_some_and(|nulls| nulls[*at]);
        // The text of a missing value comes before that of a string or a timestamp, and
        // after that of anything else.
        let first = match (&column.cells, by) {
            (Cells::String(_) | Cells::Timestamp(_), By::Text) => 1,
            _ => 0,
        };
        let finish = |of: Of, different: u32| Self {
            of,
            missing: if first == 1 { 0 } else { different },
            count: different + 1,
        };
        let numbered = |(of, different)| finish(of, different);
        Some(match &column.cells {
            Cells::Int64(all) => numbered(of_numbers(all, nulls, |value| value, by == By::Text)),
            Cells::Date(all) => numbered(of_numbers(all, nulls, number, false)),
            Cells::Boolean(all) => {
                let places = all.iter().map(|value| u32::from(*value)).collect();
                finish(Of::Position(places), 2)
            }
            Cells::String(texts) => {
                let ordered = |views: &[crate::columns::View], present: &dyn Fn(&usize) -> bool| {
                    let arena = &texts.arena;
                    let of = |at: usize| arena.text(views[at]).as_bytes();
                    let plain = arena.plain_in_json();
                    if by == By::Value || plain {
                        let end = if by == By::Text { QUOTE } else { 0 };
                        let keyed = (0..views.len()).filter(present);
                        let keyed = keyed.map(|at| (first_bytes(of(at), end), at as u32));
                        return sorted_places(keyed.collect(), views.len(), |a, b| {
                            compare_texts(of(a), of(b), end)
                        });
                    }
                    by_key_text(views.len(), present, &|at| {
                        Cell::String(arena.text(views[at]))
                    })
                };
                match &texts.cells {
                    TextCells::Coded { values, .. } => {
                        let (mut places, different) = ordered(values, &|_| true);
                        places.iter_mut().for_each(|place| *place += first);
                        finish(Of::Code(places), different)
                    }
                    TextCells::Viewed(views) => {
                        let (mut places, different) = ordered(views, &present);
                        places.iter_mut().for_each(|place| *place += first);
                        finish(Of::Position(places), different)
                    }
                }
            }
            Cells::Decimal(all) => {
                let (places, different) = match by {
                    By::Text => by_key_text(column.len(), &present, &|at| column.cell(at)),
                    _ => {
                        let keyed = (0..column.len()).filter(present);
                        let keyed = keyed.map(|at| (0, at as u32)).collect();
                        sorted_places(keyed, column.len(), |a, b| all.at(a).cmp_value(all.at(b)))
                    }
                };
                finish(Of::Position(places), different)
            }
            // The same moment can be written in different ways.
            Cells::Timestamp(texts) if by == By::Value => {
                let moment = |at: usize| {
                    let nanos = crate::dates::timestamp_epoch_nanos(texts.at(at)).ok()?;
                    Some((nanos as u128 ^ 1 << 127, at as u32))
                };
                let keyed = (0..column.len()).filter(present).map(moment);
                let keyed = keyed.collect::<Option<_>>()?;
                let (places, different) = places_of(keyed, column.len(), |_, _| true);
                finish(Of::Position(places), different)
            }
            Cells::Timestamp(_) => {
                let of = |at: usize| column.cell(at);
                let (mut places, different) = by_key_text(column.len(), &present, &of);
                places.iter_mut().for_each(|place| *place += first);
                finish(Of::Position(places), different)
            }
        })
    }
}

/// The places of the numbers that `values` say, and how many different ones there are.
/// `nulls` marks those that are missing.
fn of_numbers<T: Copy>(
    values: &[T],
    nulls: Option<&[bool]>,
    number: impl Fn(T) -> i64,
    by_text: bool,
) -> (Of, u32) {
    // Do something with every number that is not missing. Most columns have no missing
    // ones, and then nothing is asked for each.
    macro_rules! each {
        ($value:ident => $what:expr) => {
            match nulls {
                None => values.iter().for_each(|value| {
                    let $value = number(*value);
                    $what
                }),
                Some(nulls) => values.iter().zip(nulls).for_each(|(value, null)| {
                    if !null {
                        let $value = number(*value);
                        $what
                    }
                }),
            }
        };
    }
    let (mut least, mut most) = (i64::MAX, i64::MIN);
    each!(value => {
        least = least.min(value);
        most = most.max(value);
    });
    if least > most {
        let places = Vec::new();
        return (Of::Number { least: 0, places }, 0);
    }
    let spread = most.abs_diff(least);
    if spread < (values.len() as u64 * TABLE_SPREAD).max(TABLE_LEAST) {
        let mut places = vec![0u32; spread as usize + 1];
        each!(value => places[(value - least) as usize] = 1);
        let mut different = 0;
        let mut place = |slot: &mut u32| {
            if *slot == 1 {
                *slot = different;
                different += 1;
            }
        };
        match by_text {
            true => {
                let found = (0..places.len()).filter(|&at| places[at] == 1);
                let mut found: Vec<_> = found.map(|at| text_order(least + at as i64)).collect();
                found.sort_unstable();
                for order in found {
                    place(&mut places[(number_of(order) - least) as usize]);
                }
            }
            false => places.iter_mut().for_each(place),
        }
        return (Of::Number { least, places }, different);
    }
    let order = |number: i64| match by_text {
        true => text_order(number),
        false => u128::from(number.abs_diff(i64::MIN)),
    };
    let present = (0..values.len()).filter(|&at| !nulls.is_some_and(|nulls| nulls[at]));
    let keyed = present.map(|at| (order(number(values[at])), at as u32));
    let (places, different) = places_of(keyed.collect(), values.len(), |_, _| true);
    (Of::Position(places), different)
}

/// What ends a text in a JSON string.
const QUOTE: u8 = b'"';

/// The first 16 bytes of `text` and `end` as a number that compares as they do.
fn first_bytes(text: &[u8], end: u8) -> u128 {
    let mut bytes = [0; 16];
    let len = text.len().min(16);
    bytes[..len].copy_from_slice(&text[..len]);
    if len < 16 {
        bytes[len] = end;
    }
    u128::from_be_bytes(bytes)
}

/// How two texts compare when `end` follows each. No text has it.
fn compare_texts(a: &[u8], b: &[u8], end: u8) -> std::cmp::Ordering {
    let same = a.len().min(b.len());
    let next = |text: &[u8]| text.get(same).copied().unwrap_or(end);
    a[..same]
        .cmp(&b[..same])
        .then_with(|| next(a).cmp(&next(b)))
        .then_with(|| a.len().cmp(&b.len()))
}

/// Places by the text that a key has for each value.
fn by_key_text<'v>(
    len: usize,
    present: &dyn Fn(&usize) -> bool,
    of: &dyn Fn(usize) -> Cell<'v>,
) -> (Vec<u32>, u32) {
    let mut texts = String::new();
    let mut ends = vec![0; len + 1];
    for at in 0..len {
        if present(&at) {
            let value: Value = of(at).to_value();
            crate::scalar::write_key_with_nulls(&mut texts, [&value])
                .expect("a value of a column has a key");
        }
        ends[at + 1] = texts.len();
    }
    let text = |at: usize| texts[ends[at]..ends[at + 1]].as_bytes();
    let keyed = (0..len).filter(present).map(|at| (0, at as u32));
    sorted_places(keyed.collect(), len, |a, b| text(a).cmp(text(b)))
}

/// Places of the positions in `keyed`, in the order of their keys and then of `compare`.
/// Equal ones have one place.
fn sorted_places(
    mut keyed: Vec<(u128, u32)>,
    len: usize,
    compare: impl Fn(usize, usize) -> std::cmp::Ordering,
) -> (Vec<u32>, u32) {
    keyed.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| compare(a.1 as usize, b.1 as usize))
    });
    number_sorted(&keyed, len, |a, b| compare(a, b).is_eq())
}

fn places_of(
    mut keyed: Vec<(u128, u32)>,
    len: usize,
    same: impl Fn(usize, usize) -> bool,
) -> (Vec<u32>, u32) {
    keyed.sort_unstable();
    number_sorted(&keyed, len, same)
}

fn number_sorted(
    keyed: &[(u128, u32)],
    len: usize,
    same: impl Fn(usize, usize) -> bool,
) -> (Vec<u32>, u32) {
    let mut places = vec![0; len];
    let mut different = 0;
    let mut last: Option<(u128, u32)> = None;
    for &(key, at) in keyed {
        let is_same =
            last.is_some_and(|(before, other)| before == key && same(other as usize, at as usize));
        different += u32::from(!is_same);
        places[at as usize] = different - 1;
        last = Some((key, at));
    }
    (places, different)
}

/// A number that compares as the text of `number` does, and from which [`number_of`] gives
/// it back: its digits moved to the front, and then how many there are.
fn text_order(number: i64) -> u128 {
    let digits = crate::columns::digits(number.unsigned_abs());
    // The minus sign comes before every digit.
    let sign = u128::from(number >= 0);
    let front = u128::from(number.unsigned_abs()) * 10u128.pow(19 - digits as u32);
    sign << 72 | front << 8 | digits as u128
}

fn number_of(order: u128) -> i64 {
    let digits = (order & 0xff) as u32;
    let front = order >> 8 & u128::from(u64::MAX);
    let number = (front / 10u128.pow(19 - digits)) as i64;
    if order >> 72 == 1 {
        number
    } else {
        number.wrapping_neg()
    }
}

/// The bits that the places of `columns` take together.
pub(super) fn bits(columns: &[Ranks]) -> u32 {
    columns.iter().map(Ranks::bits).sum()
}

/// The same order as that of `columns` in places that take at most `most` bits together,
/// which is 32 or more.
pub(super) fn within(columns: Vec<Ranks>, most: u32, rows: usize) -> Vec<Ranks> {
    let mut kept: Vec<Ranks> = Vec::with_capacity(columns.len());
    for column in columns {
        if bits(&kept) + column.bits() > u64::BITS {
            kept = vec![Ranks::of_words(&words(&kept, 0..rows))];
        }
        kept.push(column);
    }
    if bits(&kept) > most {
        kept = vec![Ranks::of_words(&words(&kept, 0..rows))];
    }
    kept
}

/// The places of several columns as one word for each of `rows`. They take at most as many
/// bits as a word has.
pub(super) fn words(columns: &[Ranks], rows: Range<usize>) -> Vec<u64> {
    let mut keys = vec![0; rows.len()];
    for column in columns {
        column.add_to(&mut keys, rows.start);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Building;
    use crate::scalar::Decimal;

    fn vector(cells: &[Cell<'_>]) -> Vector {
        let mut building = Building::default();
        cells.iter().for_each(|cell| building.push(*cell).unwrap());
        Vector::of(Arc::new(building.finish()))
    }

    /// The places of the cells compare as the texts, or the values, do.
    fn check(cells: &[Cell<'_>]) {
        let values = vector(cells);
        let known = RankedColumns::default();
        let turned: Arc<Vec<u32>> = Arc::new((0..cells.len() as u32).rev().collect());
        let turned = values.pick(&turned);
        for by in [By::Text, By::Value, By::Descending] {
            let ranks = Ranks::new(&values, cells.len(), by, &known).unwrap();
            let words = words(&[ranks.clone()], 0..cells.len());
            assert!(words.iter().all(|word| word >> ranks.bits() == 0));
            let backwards = Ranks::new(&turned, cells.len(), by, &known).unwrap();
            let mut backwards = super::words(&[backwards], 0..cells.len());
            backwards.reverse();
            assert_eq!(words, backwards);
            let text = |at: usize| {
                let mut text = String::new();
                let value = cells[at].to_value();
                crate::scalar::write_key_with_nulls(&mut text, [&value]).unwrap();
                text
            };
            let texts: Vec<String> = (0..cells.len()).map(text).collect();
            let own: Vec<Value> = cells.iter().map(|cell| cell.to_value()).collect();
            for a in 0..cells.len() {
                for b in 0..cells.len() {
                    let expected = match (by, &own[a], &own[b]) {
                        (By::Text, ..) => texts[a].cmp(&texts[b]),
                        (_, Value::Null, Value::Null) => std::cmp::Ordering::Equal,
                        (_, Value::Null, _) => std::cmp::Ordering::Greater,
                        (_, _, Value::Null) => std::cmp::Ordering::Less,
                        (By::Value, a, b) => crate::eval::compare(a, b).unwrap().unwrap(),
                        (_, a, b) => crate::eval::compare(b, a).unwrap().unwrap(),
                    };
                    let found = words[a].cmp(&words[b]);
                    assert_eq!(found, expected, "{by:?} {} {}", texts[a], texts[b]);
                }
            }
        }
    }

    #[test]
    fn many_columns_take_no_more_than_one_word() {
        let rows = 3000usize;
        let known = RankedColumns::default();
        let column = |step: usize| {
            let number = |row: usize| (row * step % 2048) as i64;
            let cells: Vec<Cell<'_>> = (0..rows).map(|row| Cell::Int64(number(row))).collect();
            Ranks::new(&vector(&cells), rows, By::Value, &known).unwrap()
        };
        for count in [1, 5, 6, 8] {
            let columns: Vec<Ranks> = (0..count)
                .map(|at| column([7, 1, 512, 3][at % 4]))
                .collect();
            let expected: Vec<Vec<u64>> = (0..rows)
                .map(|row| {
                    let of = |column| words(std::slice::from_ref(column), row..row + 1)[0];
                    columns.iter().map(of).collect()
                })
                .collect();
            for most in [32, 64] {
                let kept = within(columns.clone(), most, rows);
                assert!(bits(&kept) <= most);
                let found = words(&kept, 0..rows);
                for row in 1..rows {
                    let expected = expected[row].cmp(&expected[row - 1]);
                    assert_eq!(found[row].cmp(&found[row - 1]), expected);
                    let expected = expected.then(std::cmp::Ordering::Equal);
                    assert_eq!(found[row].cmp(&found[row - 1]), expected);
                }
            }
        }
    }

    #[test]
    fn places_compare_as_the_texts_or_the_values_do() {
        let int = Cell::Int64;
        let numbers = [
            0, 1, 9, 10, 11, 99, 100, 101, -1, -10, -9, 1000, 12, 2, 20, 200, 7, 7,
        ];
        let mut numbers: Vec<Cell<'_>> = numbers.map(int).to_vec();
        check(&numbers);
        numbers.push(Cell::Null);
        check(&numbers);
        numbers.extend([i64::MIN, i64::MAX, 1 << 40, 922_337_203_685_477_580].map(int));
        check(&numbers);
        let day = |text: &str| Cell::Date(Day::parse(text.as_bytes()).unwrap());
        let days = ["2024-02-29", "2024-03-01", "0001-01-01", "9999-12-31"].map(day);
        check(&[&days[..], &[Cell::Null]].concat());
        check(&days[..2]);
        check(&[Cell::Boolean(true), Cell::Null, Cell::Boolean(false)]);
        let texts = [
            "",
            " ",
            "!",
            "a",
            "a b",
            "a!",
            "ab",
            "abcdefgh",
            "abcdefgh i",
            "abcdefgh!",
            "abcdefghi",
            "abcdefgh",
            "abcdefghijklmno",
            "abcdefghijklmnop",
            "abcdefghijklmnop q",
            "abcdefghijklmnop!",
            "abcdefghijklmnopq",
            "ü",
            "b",
            "a#",
        ];
        let mut texts: Vec<Cell<'_>> = texts.map(Cell::String).to_vec();
        check(&texts);
        texts.extend(["a\"b", "a\\b", "a\nb", "a\u{1}", "\u{1f}"].map(Cell::String));
        texts.push(Cell::Null);
        check(&texts);
        let decimal = |text: &str| Cell::Decimal(Decimal::parse(text).unwrap());
        let decimals = [
            "1.5",
            "1.50",
            "10",
            "9",
            "-0.5",
            "0.00",
            "0",
            "123456789012345678901.5",
        ];
        check(&[&decimals.map(decimal)[..], &[Cell::Null]].concat());
        let moments = [
            "2024-01-01T00:00:00Z",
            "2023-01-01T00:00:00Z",
            "2024-01-01T00:00:00.5Z",
        ];
        check(&[&moments.map(Cell::Timestamp)[..], &[Cell::Null]].concat());
        check(&[Cell::Null, Cell::Null]);
        check(&[]);
    }
}
