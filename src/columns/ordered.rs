//! Keys whose records come in ascending order, as those of large files often do: the lines of
//! a report have rising numbers, and other files follow the same lines. Such keys are all
//! different, and a key is found by going on from where the one before it was, without an
//! index.
//!
//! Any order of the values does, as long as it is the same for both sides. Texts come in the
//! order of their lengths first, so that `line 9` comes before `line 10`.
use super::keys::keep_same;
use super::{At, Cells, Day, NOWHERE, TextCells, Texts, Vector, View};
use crate::scalar::Decimal;
use std::cmp::Ordering;
use std::ops::Range;

/// Parts of a key that are looked at by themselves.
const PARTS: usize = 16;

/// What of a key only ever ascends from each of `records` to the next: a bit for each part
/// that does so by itself, and one after them for the key as a whole. The record before them
/// counts as well, so when several threads each look at some records, what all of them find
/// holds for all records. No key of them has a null.
///
/// The key as a whole may ascend without a bit that says so when a part ascends by itself.
/// Not even a single record is in order by values that have none here.
pub(crate) fn ascending(key: &[Vector], records: Range<usize>) -> u32 {
    let later = records.start.max(1)..records.end;
    let parts = key.iter().take(PARTS);
    let found = (0..).zip(parts).fold(0, |found, (nth, part)| {
        found | u32::from(ascends(part, later.clone())) << nth
    });
    let whole = if !key.iter().all(has_order) {
        false
    } else if found == 0 {
        later.into_iter().all(|record| {
            let before = (key, record - 1);
            order_of_keys(before, (key, record)) == Some(Ordering::Less)
        })
    } else {
        // Such as the lines of one page, which start again on the next page.
        let before = &key[..found.trailing_zeros() as usize];
        before.iter().all(|part| is_the_same(part, later.clone()))
    };
    found | u32::from(whole) << PARTS
}

/// Whether each value of `later` is the one before it.
fn is_the_same(part: &Vector, later: Range<usize>) -> bool {
    if let At::From(start) = &part.at {
        let own = start + later.start - 1..start + later.end;
        match &part.column.cells {
            Cells::Int64(all) => return all[own].windows(2).all(|two| two[0] == two[1]),
            Cells::String(texts) => {
                if let TextCells::Coded { codes, .. } = &texts.cells {
                    return codes[own].windows(2).all(|two| two[0] == two[1]);
                }
            }
            _ => {}
        }
    }
    let mut later = later.into_iter();
    later.all(|record| order((part, record - 1), (part, record)) == Some(Ordering::Equal))
}

/// Whether [`order`] compares the values of `part`.
fn has_order(part: &Vector) -> bool {
    match &part.column.cells {
        Cells::Int64(_) | Cells::Date(_) | Cells::Decimal(_) | Cells::String(_) => true,
        Cells::Boolean(_) | Cells::Timestamp(_) => false,
    }
}

/// Whether each value of `later` is above the one before it.
fn ascends(part: &Vector, later: Range<usize>) -> bool {
    if !has_order(part) || later.is_empty() {
        return has_order(part);
    }
    // The two kinds that most keys are have loops of their own.
    if let At::From(start) = &part.at {
        let own = start + later.start - 1..start + later.end;
        match &part.column.cells {
            Cells::Int64(all) => return all[own].is_sorted_by(|a, b| a < b),
            Cells::String(texts) => {
                if let TextCells::Viewed(views) = &texts.cells {
                    let views = &views[own];
                    let mut before = Text::of(texts, views[0]);
                    return views[1..].iter().all(|view| {
                        let text = Text::of(texts, *view);
                        let rises = match before.word == text.word {
                            true => before.is_below(text),
                            false => before.word < text.word,
                        };
                        before = text;
                        rises
                    });
                }
            }
            _ => {}
        }
    }
    let mut later = later.into_iter();
    later.all(|record| order((part, record - 1), (part, record)) == Some(Ordering::Less))
}

/// A value that others are found by.
trait Value: Copy {
    fn is_below(self, other: Self) -> bool;
    fn is(self, other: Self) -> bool;
}

macro_rules! by_order {
    ($type:ty, $order:expr) => {
        impl Value for $type {
            #[inline(always)]
            fn is_below(self, other: Self) -> bool {
                $order(&self, &other).is_lt()
            }

            #[inline(always)]
            fn is(self, other: Self) -> bool {
                $order(&self, &other).is_eq()
            }
        }
    };
}
by_order!(i64, i64::cmp);
// The word of a text no longer than that.
by_order!(u128, u128::cmp);
by_order!(Day, Day::cmp);
by_order!(Decimal, |a: &Decimal, b: &Decimal| a.cmp_value(*b));

/// A text, and what mostly tells how it compares with another.
#[derive(Clone, Copy)]
pub(super) struct Text<'t> {
    /// Its length, or 255 when it is longer, and after that its first 15 bytes.
    word: u128,
    texts: &'t Texts,
    view: View,
}

/// The longest text that is all in its word.
const IN_WORD: usize = 15;

impl<'t> Text<'t> {
    #[inline(always)]
    pub(super) fn of(texts: &'t Texts, view: View) -> Self {
        let block = &texts.arena.padded()[view.start()..][..16];
        let block = u128::from_be_bytes(block.try_into().expect("16 bytes"));
        let len = view.len();
        // Without the bytes that follow the text.
        let after = 8 * (IN_WORD - len.min(IN_WORD)) as u32;
        let word = (len.min(255) as u128) << 120 | block >> 8 >> after;
        Self { word, texts, view }
    }

    /// How it compares with one that has the same word.
    #[inline(never)]
    fn order_of_rest(self, other: Self) -> Ordering {
        let [own, other] = [self, other].map(|text| text.texts.arena.text(text.view));
        own.len().cmp(&other.len()).then_with(|| own.cmp(other))
    }

    #[inline(always)]
    fn order(self, other: Self) -> Ordering {
        match self.word.cmp(&other.word) {
            Ordering::Equal if self.view.len() > IN_WORD => self.order_of_rest(other),
            order => order,
        }
    }

    /// Whether it is the same as `other`.
    #[inline(always)]
    pub(super) fn is(self, other: Self) -> bool {
        self.word == other.word && (self.view.len() <= IN_WORD || self.order_of_rest(other).is_eq())
    }
}

impl Value for Text<'_> {
    #[inline(always)]
    fn is_below(self, other: Self) -> bool {
        self.word < other.word
            || self.word == other.word
                && self.view.len() > IN_WORD
                && self.order_of_rest(other).is_lt()
    }

    #[inline(always)]
    fn is(self, other: Self) -> bool {
        Text::is(self, other)
    }
}

/// The key of a record.
#[derive(Clone, Copy)]
struct Whole<'k>(&'k [Vector], usize);

impl Value for Whole<'_> {
    fn is_below(self, other: Self) -> bool {
        order_of_keys((self.0, self.1), (other.0, other.1)) == Some(Ordering::Less)
    }

    fn is(self, other: Self) -> bool {
        order_of_keys((self.0, self.1), (other.0, other.1)) == Some(Ordering::Equal)
    }
}

/// How a value of one column compares with a value of another. None when one is missing, when
/// they are of different types, and for values that have no order here.
#[inline]
fn order(a: (&Vector, usize), b: (&Vector, usize)) -> Option<Ordering> {
    let (at_a, at_b) = (a.0.present(a.1)?, b.0.present(b.1)?);
    match (&a.0.column.cells, &b.0.column.cells) {
        (Cells::Int64(a), Cells::Int64(b)) => Some(a[at_a].cmp(&b[at_b])),
        (Cells::Date(a), Cells::Date(b)) => Some(a[at_a].cmp(&b[at_b])),
        (Cells::Decimal(a), Cells::Decimal(b)) => Some(a.at(at_a).cmp_value(b.at(at_b))),
        (Cells::String(a), Cells::String(b)) => {
            Some(Text::of(a, a.view(at_a)).order(Text::of(b, b.view(at_b))))
        }
        _ => None,
    }
}

/// How two keys compare by the first of their parts that is not the same.
fn order_of_keys(a: (&[Vector], usize), b: (&[Vector], usize)) -> Option<Ordering> {
    for (part, other) in a.0.iter().zip(b.0) {
        let order = order((part, a.1), (other, b.1))?;
        if order.is_ne() {
            return Some(order);
        }
    }
    Some(Ordering::Equal)
}

/// The values of `records` records in order, among which others are looked for.
struct Rising<F> {
    records: usize,
    /// The value of a record.
    of: F,
}

impl<F> Rising<F> {
    /// The first record after `at`, which is below `value`, that is not below it, and how many
    /// values that took. The farther away it is, the longer the steps.
    #[inline(never)]
    fn go_on<T: Value>(&self, at: usize, value: T) -> (usize, usize)
    where
        F: Fn(usize) -> T,
    {
        let (mut from, mut to, mut step, mut steps) = (at + 1, self.records, 0, 0);
        while from + step < self.records {
            steps += 1;
            if !(self.of)(from + step).is_below(value) {
                to = from + step;
                break;
            }
            from += step + 1;
            step = 2 * step + 1;
        }
        self.halve((from, to), value, steps)
    }

    /// The same backward from `at`, which may be the one to find.
    #[inline(never)]
    fn go_back<T: Value>(&self, at: usize, value: T) -> (usize, usize)
    where
        F: Fn(usize) -> T,
    {
        let (mut from, mut to, mut step, mut steps) = (0, at, 1, 0);
        while let Some(before) = to.checked_sub(step) {
            steps += 1;
            if (self.of)(before).is_below(value) {
                from = before + 1;
                break;
            }
            to = before;
            step *= 2;
        }
        self.halve((from, to), value, steps)
    }

    /// The first record that is not below `value` when it is one of `from..to`, or `to`.
    fn halve<T: Value>(
        &self,
        (mut from, mut to): (usize, usize),
        value: T,
        mut steps: usize,
    ) -> (usize, usize)
    where
        F: Fn(usize) -> T,
    {
        while from < to {
            let middle = from + (to - from) / 2;
            steps += 1;
            match (self.of)(middle).is_below(value) {
                true => from = middle + 1,
                false => to = middle,
            }
        }
        (to, steps)
    }

    /// Set each of `found` to the record that has the value of the same one of `asked`, if one
    /// has, going on from where the one before it was. Gives how many steps that took.
    #[inline(always)]
    fn find<T: Value>(&self, asked: impl Iterator<Item = Option<T>>, found: &mut [u32]) -> usize
    where
        F: Fn(usize) -> T,
    {
        let value_of = |at: usize| (at < self.records).then(|| (self.of)(at));
        // The first record that is not below the last value, and its value.
        let mut at = 0;
        let mut here = value_of(0);
        let mut last = None;
        let mut steps = 0;
        for (found, value) in found.iter_mut().zip(asked) {
            let Some(value) = value else {
                continue;
            };
            let mut went = None;
            if last.is_some_and(|last| value.is_below(last)) {
                went = Some(self.go_back(at, value));
            } else if here.is_some_and(|here| here.is_below(value)) {
                // Mostly it is the next one.
                at += 1;
                steps += 1;
                here = value_of(at);
                if here.is_some_and(|here| here.is_below(value)) {
                    went = Some(self.go_on(at, value));
                }
            }
            if let Some((to, took)) = went {
                at = to;
                steps += took + 1;
                here = value_of(at);
            }
            last = Some(value);
            if here.is_some_and(|here| here.is(value)) {
                *found = at as u32;
            }
        }
        steps
    }
}

/// Which part of a key is in ascending order, so that the records of a side can be found by
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ordered {
    /// None when only the key as a whole is.
    part: Option<usize>,
}

impl Ordered {
    /// None when `found`, what [`ascending`] says of all records, is that none is.
    pub(crate) fn new(found: u32) -> Option<Self> {
        let first = found.trailing_zeros() as usize;
        (found != 0).then_some(Self {
            part: (first < PARTS).then_some(first),
        })
    }

    /// For each record `asked` of a side with the keys `other`, the one of the `records` with
    /// `key`, the keys in order, that has the same key, or [`NOWHERE`]. Gives as well how many
    /// steps that took: about one for each when both sides are in the same order.
    pub(crate) fn find(
        self,
        (key, records): (&[Vector], usize),
        other: &[Vector],
        asked: Range<usize>,
    ) -> (Vec<u32>, usize) {
        let mut found = vec![NOWHERE; asked.len()];
        let Some(nth) = self.part else {
            let rising = Rising {
                records,
                of: |record| Whole(key, record),
            };
            let has_key = |record: &usize| other.iter().all(|part| part.present(*record).is_some());
            let values = asked.map(|record| has_key(&record).then_some(Whole(other, record)));
            let steps = rising.find(values, &mut found);
            return (found, steps);
        };
        let (own, value) = (&key[nth], &other[nth]);
        // Go to where the value of each record of `asked` belongs, and see whether it is there.
        macro_rules! find {
            ($own:expr, $other:expr) => {
                match (&own.at, &value.at, &value.column.nulls) {
                    (At::From(own), At::From(start), None) => {
                        let rising = Rising {
                            records,
                            of: |record: usize| $own(own + record),
                        };
                        let values = asked.clone().map(|record| Some($other(start + record)));
                        rising.find(values, &mut found)
                    }
                    _ => {
                        let place = |record| own.position(record).expect("no key has a null");
                        let rising = Rising {
                            records,
                            of: |record: usize| $own(place(record)),
                        };
                        let places = asked.clone().map(|record| value.present(record));
                        rising.find(places.map(|at| at.map($other)), &mut found)
                    }
                }
            };
        }
        let steps = match (&own.column.cells, &value.column.cells) {
            (Cells::Int64(all), Cells::Int64(values)) => {
                find!(|at: usize| all[at], |at: usize| values[at])
            }
            (Cells::Date(all), Cells::Date(values)) => {
                find!(|at: usize| all[at], |at: usize| values[at])
            }
            (Cells::Decimal(all), Cells::Decimal(values)) => {
                find!(|at: usize| all.at(at), |at: usize| values.at(at))
            }
            (Cells::String(all), Cells::String(values)) => {
                // The last of texts in order is the longest.
                let last = own.position(records - 1).expect("no key has a null");
                let short = all.view(last).len() <= IN_WORD;
                match (&all.cells, &values.cells) {
                    (TextCells::Viewed(own), TextCells::Viewed(other)) if short => {
                        find!(|at: usize| Text::of(all, own[at]).word, |at: usize| {
                            Text::of(values, other[at]).word
                        })
                    }
                    _ if short => {
                        find!(|at: usize| Text::of(all, all.view(at)).word, |at: usize| {
                            Text::of(values, values.view(at)).word
                        })
                    }
                    _ => find!(|at: usize| Text::of(all, all.view(at)), |at: usize| {
                        Text::of(values, values.view(at))
                    }),
                }
            }
            // Values of different types are not the same.
            _ => 0,
        };
        for (at, (own, value)) in key.iter().zip(other).enumerate() {
            if at != nth {
                keep_same(own, value, asked.clone(), &mut found);
            }
        }
        (found, steps)
    }
}

#[cfg(test)]
mod tests {
    use super::super::keys::same_key;
    use super::super::{Building, Cell, Column, Day};
    use super::*;
    use std::sync::Arc;

    fn vector<'a>(cells: impl IntoIterator<Item = Cell<'a>>) -> Vector {
        let mut building = Building::default();
        let mut cells = cells.into_iter();
        cells.all(|cell| building.push(cell).is_some());
        Vector::of(Arc::new(building.finish()))
    }

    fn numbers(all: impl IntoIterator<Item = i64>) -> Vector {
        vector(all.into_iter().map(Cell::Int64))
    }

    fn texts(all: &[&str]) -> Vector {
        let texts = Cells::String(Texts::of(all.iter().copied()).unwrap());
        Vector::of(Arc::new(Column::calculated(texts, None)))
    }

    /// What [`ascending`] says of all records, when it looks at `step` of them at a time.
    fn found(key: &[Vector], records: usize, step: usize) -> u32 {
        let runs = (0..records).step_by(step);
        let found = runs.map(|from| ascending(key, from..(from + step).min(records)));
        found.fold(u32::MAX, |all, found| all & found)
    }

    #[test]
    fn keys_that_ascend_do_so_by_a_part_or_as_a_whole() {
        let many: Vec<String> = (0..3000).map(|n| format!("line {n}")).collect();
        let long: Vec<String> = (0..3000)
            .map(|n| format!("a line of a report {n:05}"))
            .collect();
        let [many, long] = [many, long].map(|all| {
            let all: Vec<&str> = all.iter().map(String::as_str).collect();
            texts(&all)
        });
        let same = numbers([7; 3000]);
        let pages = numbers((0..3000).map(|n| n / 100));
        let lines = numbers((0..3000).map(|n| n % 100));
        let both = [pages.clone(), lines.clone()];
        let turned = [lines.clone(), pages.clone()];
        let whole = 1 << PARTS;
        for step in [1, 7, 100, 5000] {
            assert_eq!(found(&[many.clone()], 3000, step), whole | 1);
            assert_eq!(
                found(&[same.clone(), long.clone()], 3000, step),
                whole | 0b10
            );
            assert_eq!(found(&both, 3000, step), whole);
            for key in [&turned[..], &[pages.clone()], &[same.clone()]] {
                assert_eq!(found(key, 3000, step), 0);
                // One record or none is in any order.
                assert_ne!(found(key, 1, step), 0);
                assert_ne!(found(key, 0, step), 0);
            }
        }
        // A record that is not above the one before is found wherever it is.
        for at in 1..20 {
            let mut all: Vec<i64> = (0..20).collect();
            all[at] = all[at - 1];
            let own: Vec<String> = all.iter().map(i64::to_string).collect();
            let own: Vec<&str> = own.iter().map(String::as_str).collect();
            for key in [numbers(all), texts(&own)] {
                for step in [1, 3, 20] {
                    assert_eq!(found(&[key.clone()], 20, step), 0, "{at} {step}");
                }
            }
        }
    }

    const TEXTS: [&str; 15] = [
        "",
        "b",
        "c",
        "aa",
        "ab",
        "ü",
        "abcdefgh",
        "abcdefgi",
        "a text of 16 by",
        "a text of 16 byt",
        "a text of 16 byu",
        "a text of 17 byte",
        "a text of 17 bytf",
        "a text of more than sixteen bytes",
        "a text of more than sixteen bytez",
    ];

    #[test]
    fn texts_come_by_length_and_then_in_their_own_order() {
        let column = texts(&TEXTS);
        for (a, b) in (0..TEXTS.len()).flat_map(|a| (0..TEXTS.len()).map(move |b| (a, b))) {
            let expected = (TEXTS[a].len(), TEXTS[a]).cmp(&(TEXTS[b].len(), TEXTS[b]));
            assert_eq!(order((&column, a), (&column, b)), Some(expected), "{a} {b}");
        }
        assert_ne!(found(&[column], TEXTS.len(), 4), 0);
    }

    /// Each of `asked` finds the record of `key` that has its key, however it is asked.
    fn check(key: &[Vector], records: usize, other: &[Vector], asked: usize) {
        let ordered = Ordered::new(found(key, records, 10)).expect("the key ascends");
        let expected: Vec<u32> = (0..asked)
            .map(|nth| {
                if other.iter().any(|part| part.present(nth).is_none()) {
                    return NOWHERE;
                }
                let own = (0..records).find(|at| same_key((key, *at), (other, nth)));
                own.map_or(NOWHERE, |at| at as u32)
            })
            .collect();
        for step in [1, 5, asked.max(1)] {
            let parts = (0..asked).step_by(step);
            let parts = parts.map(|from| from..(from + step).min(asked));
            let found = parts.flat_map(|part| ordered.find((key, records), other, part).0);
            assert_eq!(found.collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn keys_are_found_where_they_stand() {
        let mut state = 1u64;
        let mut below = |most: i64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            (state >> 33) as i64 % most
        };
        for round in 0..60 {
            let records = below(60) as usize;
            let mut last = -3;
            let own: Vec<i64> = (0..records)
                .map(|_| {
                    last += 1 + below(3);
                    last
                })
                .collect();
            let asked = below(200) as usize;
            // In the same order, in any order, and far outside.
            let mut asked: Vec<i64> = (0..asked).map(|_| below(150) - 10).collect();
            if round % 2 == 0 {
                asked.sort_unstable();
            }
            let count = asked.len();
            let missing = |n: &i64| match round % 3 == 0 && n % 7 == 0 {
                true => Cell::Null,
                false => Cell::Int64(*n),
            };
            let [key, other] = [
                numbers(own.iter().copied()),
                vector(asked.iter().map(missing)),
            ];
            check(&[key.clone()], records, &[other.clone()], count);
            // The part that does not ascend decides as well.
            let odd = |all: &[i64], by: i64| numbers(all.iter().map(|n| n / by % 2));
            let (own_odd, other_odd) = (odd(&own, 1), odd(&asked, 1 + round % 2));
            check(&[own_odd, key], records, &[other_odd, other], count);
            // Texts of the same numbers, held once or each by itself.
            let text = |all: &[i64]| -> Vec<String> { all.iter().map(i64::to_string).collect() };
            let own_texts: Vec<i64> = own.iter().map(|n| n.abs()).skip(4).collect();
            let [own_texts, other_texts] = [text(&own_texts), text(&asked)];
            let own_cells = own_texts.iter().map(|text| Cell::String(text));
            let other_cells = other_texts.iter().map(|text| Cell::String(text));
            let refs: Vec<&str> = other_texts.iter().map(String::as_str).collect();
            for other in [vector(other_cells), texts(&refs)] {
                check(
                    &[vector(own_cells.clone())],
                    own_texts.len(),
                    &[other],
                    count,
                );
            }
            // Two parts that ascend only together.
            let pages = |all: &[i64], by: i64| numbers(all.iter().map(|n| n.div_euclid(by)));
            let lines = |all: &[i64], by: i64| numbers(all.iter().map(|n| n.rem_euclid(by)));
            let key = [pages(&own, 10), lines(&own, 10)];
            check(
                &key,
                records,
                &[pages(&asked, 10), lines(&asked, 10)],
                count,
            );
        }
    }

    #[test]
    fn long_texts_dates_and_other_types_are_found() {
        let key = [texts(&TEXTS)];
        let other = [
            "c",
            "d",
            TEXTS[14],
            TEXTS[13],
            "a text of more than sixteen bytet",
            "",
            "aaa",
        ];
        check(&key, TEXTS.len(), &[texts(&other)], other.len());
        let day = |n: usize| Cell::Date(Day::parse(format!("2024-01-{n:02}").as_bytes()).unwrap());
        let days = [vector((1..=20).map(day))];
        check(&days, 20, &[vector([5, 6, 1, 25, 20].map(day))], 5);
        // Values of another type are other values.
        check(&days, 20, &[numbers([1, 5])], 2);
        check(&key, TEXTS.len(), &[numbers([1, 5])], 2);
        // A side that reads its values through positions.
        let positions = Arc::new(vec![2, 5, 9, 14]);
        check(
            &[key[0].pick(&positions)],
            4,
            &[texts(&["c", "ü", "aa"])],
            3,
        );
    }

    #[test]
    fn a_record_is_in_no_order_by_values_that_have_none() {
        let numbers = numbers([1]);
        for cell in [Cell::Boolean(true), Cell::Timestamp("2024-01-01T00:00:00Z")] {
            let other = vector([cell]);
            for records in [0, 1] {
                assert_eq!(ascending(&[other.clone()], 0..records), 0);
                // Records are still found by another part, but not by the key as a whole.
                let found = ascending(&[numbers.clone(), other.clone()], 0..records);
                assert_eq!(found, 1);
                let found = ascending(&[other.clone(), numbers.clone()], 0..records);
                assert_eq!(found, 2);
            }
            let key = [numbers.clone(), other];
            check(&key, 1, &key, 1);
        }
    }

    #[test]
    fn few_steps_are_taken_when_both_sides_are_in_order() {
        let key = [numbers((0..100_000).map(|n| n * 2))];
        let other = [numbers((0..50_000).map(|n| n * 4 / 3))];
        let ordered = Ordered::new(ascending(&key, 0..100_000)).unwrap();
        let (_, steps) = ordered.find((&key, 100_000), &other, 0..50_000);
        assert!(steps < 50_000, "{steps}");
        let (_, steps) = ordered.find((&key, 100_000), &other, 49_000..50_000);
        assert!(steps < 1000 + 40, "{steps}");
    }
}
