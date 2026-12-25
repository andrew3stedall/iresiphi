//! Compare records by key: a word for the key of each record, equal for equal keys. Words
//! say quickly which records may have the same key, and the values then say which do.
use super::ordered::Text;
use super::vectors::{At, NOWHERE, Vector};
use super::{Cell, Cells, TextCells, Texts, texts};
use crate::scalar::Decimal;
use std::ops::Range;

/// A word that spreads the values of `word` over all others.
#[inline]
pub(super) fn mix(word: u64, key: u64) -> u64 {
    let mixed = u128::from(word ^ 0x9e37_79b9_7f4a_7c15) * u128::from(key | 1);
    (mixed >> 64) as u64 ^ mixed as u64
}

const TEXT_KEY: u64 = 0xa076_1d64_78bd_642f;
const NEXT_KEY: u64 = 0xe703_7ed1_a0b4_28db;

#[inline]
fn text_word(text: &[u8]) -> u64 {
    let mut word = mix(texts::first_word(text) ^ text.len() as u64, TEXT_KEY);
    if text.len() > 8 {
        let mut chunks = text[8..].chunks_exact(8);
        for chunk in &mut chunks {
            let chunk = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
            word = mix(word ^ chunk, TEXT_KEY);
        }
        word = mix(word ^ texts::first_word(chunks.remainder()), TEXT_KEY);
    }
    word
}

/// Equal decimals have equal words, whatever their scales.
fn decimal_word(value: Decimal) -> u64 {
    let Decimal {
        mut coefficient,
        mut scale,
    } = value;
    while scale > 0 && coefficient % 10 == 0 {
        coefficient /= 10;
        scale -= 1;
    }
    let low = mix(coefficient as u64, TEXT_KEY);
    mix(
        low ^ (coefficient >> 64) as u64 ^ u64::from(scale) << 56,
        NEXT_KEY,
    )
}

/// Do `with` for each of `records`: with its own one of `items`, and with where its value
/// stands in the column of `values`, if it has one.
#[inline(always)]
pub(super) fn each_place<T>(
    values: &Vector,
    records: Range<usize>,
    items: impl IntoIterator<Item = T>,
    mut with: impl FnMut(T, Option<usize>),
) {
    let items = items.into_iter();
    // What most columns are has loops of its own, which do the same with fewer questions.
    match (&values.at, &values.column.nulls) {
        (At::From(start), None) => {
            for (item, at) in items.zip(records) {
                with(item, Some(start + at));
            }
        }
        (At::From(start), Some(nulls)) => {
            let nulls = &nulls[*start..][records.clone()];
            for ((item, at), is_null) in items.zip(records).zip(nulls) {
                with(item, (!is_null).then_some(start + at));
            }
        }
        (At::Each(positions, start), None) => {
            for (item, &at) in items.zip(&positions[*start..][records]) {
                with(item, (at != NOWHERE).then_some(at as usize));
            }
        }
        _ => {
            for (item, record) in items.zip(records) {
                with(item, values.present(record));
            }
        }
    }
}

/// Add to `words`, one for each of `records`, the words of one component. `nulls` marks the
/// records that have none.
fn add_words(part: &Vector, records: Range<usize>, words: &mut [u64], nulls: &mut [bool]) {
    macro_rules! add {
        ($word:expr) => {{
            let items = words.iter_mut().zip(nulls);
            each_place(part, records, items, |(word, null), at| match at {
                Some(at) => *word = mix(*word ^ $word(at), NEXT_KEY),
                None => *null = true,
            })
        }};
    }
    match &part.column.cells {
        Cells::Boolean(all) => add!(|at: usize| u64::from(all[at])),
        Cells::Int64(all) => add!(|at: usize| all[at] as u64),
        Cells::Date(all) => add!(|at: usize| u64::from(all[at].word())),
        Cells::Decimal(all) => add!(|at: usize| decimal_word(all.at(at))),
        Cells::String(all) | Cells::Timestamp(all) => match &all.cells {
            TextCells::Coded { codes, values } => {
                let text = |view: &texts::View| text_word(all.arena.text(*view).as_bytes());
                let of_code: Vec<u64> = values.iter().map(text).collect();
                add!(|at: usize| of_code[codes[at] as usize]);
            }
            TextCells::Viewed(_) => add!(|at: usize| text_word(all.at(at).as_bytes())),
        },
    }
}

/// The word of the key of each of `records`, and which of the keys have a null.
pub(crate) fn key_words(key: &[Vector], records: Range<usize>) -> (Vec<u64>, Vec<bool>) {
    let mut words = vec![0; records.len()];
    let mut nulls = vec![false; records.len()];
    for part in key {
        add_words(part, records.clone(), &mut words, &mut nulls);
    }
    (words, nulls)
}

/// Whether two values are the same one. Decimals of different scales can be.
#[inline]
fn same_cell(a: Cell<'_>, b: Cell<'_>) -> bool {
    match (a, b) {
        (Cell::Decimal(a), Cell::Decimal(b)) => a.cmp_value(b).is_eq(),
        (a, b) => a == b,
    }
}

/// Whether record `a` of one side has the key of record `b` of another, neither with a null.
#[inline]
pub(crate) fn same_key(a: (&[Vector], usize), b: (&[Vector], usize)) -> bool {
    let mut parts = a.0.iter().zip(b.0);
    parts.all(|(left, right)| same_part(left, a.1, right, b.1))
}

#[inline]
fn same_part(a: &Vector, record_a: usize, b: &Vector, record_b: usize) -> bool {
    let (Some(at_a), Some(at_b)) = (a.position(record_a), b.position(record_b)) else {
        return false;
    };
    match (&a.column.cells, &b.column.cells) {
        (Cells::Int64(a), Cells::Int64(b)) => a[at_a] == b[at_b],
        (Cells::String(a), Cells::String(b)) => same_text(a, at_a, b, at_b),
        _ => same_cell(a.column.cell(at_a), b.column.cell(at_b)),
    }
}

/// Leave out of `found`, which has a record with `own` for each of `asked` or [`NOWHERE`],
/// those that do not have the value that `other` has for the one that asked.
pub(super) fn keep_same(own: &Vector, other: &Vector, asked: Range<usize>, found: &mut [u32]) {
    let sides = (own, other);
    match (&own.column.cells, &other.column.cells) {
        (Cells::Int64(a), Cells::Int64(b)) => keep(sides, asked, found, |x, y| a[x] == b[y]),
        (Cells::String(a), Cells::String(b)) => match (&a.cells, &b.cells) {
            (TextCells::Coded { codes: x, .. }, TextCells::Coded { codes: y, .. }) => {
                keep(sides, asked, found, same_texts((a, x), (b, y)))
            }
            (TextCells::Coded { codes, .. }, TextCells::Viewed(views)) => {
                keep(sides, asked, found, same_texts((a, codes), (b, views)))
            }
            (TextCells::Viewed(views), TextCells::Coded { codes, .. }) => {
                keep(sides, asked, found, same_texts((a, views), (b, codes)))
            }
            (TextCells::Viewed(x), TextCells::Viewed(y)) => {
                keep(sides, asked, found, same_texts((a, x), (b, y)))
            }
        },
        _ => keep(sides, asked, found, |x, y| {
            same_cell(own.column.cell(x), other.column.cell(y))
        }),
    }
}

/// [`keep_same`], where `same` says whether the values at two places are the same.
#[inline(always)]
fn keep(
    (own, other): (&Vector, &Vector),
    asked: Range<usize>,
    found: &mut [u32],
    mut same: impl FnMut(usize, usize) -> bool,
) {
    if let (At::From(own), None, At::From(start), None) =
        (&own.at, &own.column.nulls, &other.at, &other.column.nulls)
    {
        for (found, record) in found.iter_mut().zip(asked) {
            if *found != NOWHERE && !same(own + *found as usize, start + record) {
                *found = NOWHERE;
            }
        }
        return;
    }
    for (found, record) in found.iter_mut().zip(asked) {
        if *found != NOWHERE {
            let places = own.present(*found as usize).zip(other.present(record));
            if !places.is_some_and(|(own, at)| same(own, at)) {
                *found = NOWHERE;
            }
        }
    }
}

/// Whether the texts at two places are the same. Records that follow each other often have
/// the same text, which their side then holds once: `own` and `other` say which.
#[inline(always)]
fn same_texts<'t, A: Copy + PartialEq, B: Copy + PartialEq>(
    (a, own): (&'t Texts, &'t [A]),
    (b, other): (&'t Texts, &'t [B]),
) -> impl FnMut(usize, usize) -> bool + 't {
    let mut last = None;
    let mut is_same = false;
    move |at_own, at| {
        let pair = Some((own[at_own], other[at]));
        if last != pair {
            last = pair;
            is_same = Text::of(a, a.view(at_own)).is(Text::of(b, b.view(at)));
        }
        is_same
    }
}

#[inline]
fn same_text(a: &Texts, at_a: usize, b: &Texts, at_b: usize) -> bool {
    let (a, b) = (a.at(at_a).as_bytes(), b.at(at_b).as_bytes());
    match a.len() == b.len() {
        false => false,
        true if a.len() <= 8 => texts::first_word(a) == texts::first_word(b),
        true => a == b,
    }
}

/// Words sorted into buckets by their highest bits.
pub(crate) struct Buckets {
    words: Vec<u64>,
    /// Where each bucket ends.
    ends: Vec<u32>,
}

impl Buckets {
    /// `bits` says how many buckets there are: two to its power.
    pub(crate) fn new(words: &[u64], bits: u32) -> Self {
        let bucket = |word: u64| (word >> 1 >> (63 - bits)) as usize;
        let mut starts = vec![0u32; 1 << bits];
        for &word in words {
            starts[bucket(word)] += 1;
        }
        let mut sum = 0;
        for start in &mut starts {
            sum += std::mem::replace(start, sum);
        }
        let mut sorted = vec![0; words.len()];
        for &word in words {
            let at = &mut starts[bucket(word)];
            sorted[*at as usize] = word;
            *at += 1;
        }
        Self {
            words: sorted,
            // Filling a bucket moved its start to its end.
            ends: starts,
        }
    }

    pub(crate) fn bucket(&self, at: usize) -> &[u64] {
        let start = at.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.words[start as usize..self.ends[at] as usize]
    }
}

/// Whether a word occurs twice in bucket `at` of `parts` together.
pub(crate) fn has_repeated(parts: &[Buckets], at: usize) -> bool {
    let count: usize = parts.iter().map(|part| part.bucket(at).len()).sum();
    let mut seen = vec![0u64; (count * 2).next_power_of_two().max(8)];
    let mask = seen.len() - 1;
    let mut zero = false;
    for part in parts {
        for &word in part.bucket(at) {
            // Zero marks a free place.
            if word == 0 {
                if std::mem::replace(&mut zero, true) {
                    return true;
                }
                continue;
            }
            let mut place = word as usize & mask;
            while seen[place] != 0 {
                if seen[place] == word {
                    return true;
                }
                place = (place + 1) & mask;
            }
            seen[place] = word;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::vectors::NOWHERE;
    use super::super::{Coefficients, Column, Decimals, Scales};
    use super::*;
    use std::sync::Arc;

    fn own(cells: Cells) -> Vector {
        Vector::of(Arc::new(Column::calculated(cells, None)))
    }

    fn texts_of(all: &[&str]) -> Vector {
        own(Cells::String(Texts::of(all.iter().copied()).unwrap()))
    }

    #[test]
    fn equal_keys_have_equal_words_and_others_do_not() {
        let long = "a text of more than sixteen bytes";
        let many: Vec<String> = (0..5000).map(|n| format!("{long} {n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let coded = [texts_of(&["a", "b", many[7], "", "abcdefgh", "abcdefghi"])];
        let viewed = [texts_of(&many)];
        let (words, nulls) = key_words(&coded, 0..6);
        assert_eq!(nulls, [false; 6]);
        let (other, _) = key_words(&viewed, 0..many.len());
        assert_eq!(words[2], other[7]);
        assert!(same_key((&coded, 2), (&viewed, 7)));
        assert!(!same_key((&coded, 2), (&viewed, 8)));
        let mut all = [words, other].concat();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 6 + many.len() - 1);
    }

    #[test]
    fn decimals_of_different_scales_can_be_the_same_key() {
        let decimals = |values: &[(i64, u8)]| {
            let (coefficients, scales) = values.iter().copied().unzip();
            [own(Cells::Decimal(Decimals {
                coefficients: Coefficients::Narrow(coefficients),
                scales: Scales::Each(scales),
            }))]
        };
        let a = decimals(&[(105, 1), (0, 3), (-20, 1)]);
        let b = decimals(&[(10500, 3), (0, 0), (-2, 0)]);
        assert_eq!(key_words(&a, 0..3), key_words(&b, 0..3));
        for (i, j) in (0..3).flat_map(|i| (0..3).map(move |j| (i, j))) {
            assert_eq!(same_key((&a, i), (&b, j)), i == j);
        }
    }

    #[test]
    fn a_key_can_be_read_through_positions() {
        let nulls = Some(vec![false, true, false]);
        let column = Arc::new(Column::calculated(Cells::Int64(vec![5, 6, 7]), nulls));
        let read = Vector::through(Arc::clone(&column), Arc::new(vec![2, NOWHERE, 1, 0]));
        let (words, nulls) = key_words(&[read], 0..4);
        assert_eq!(nulls, [false, true, true, false]);
        let (own, _) = key_words(&[Vector::of(column)], 0..3);
        assert_eq!((words[0], words[3]), (own[2], own[0]));
    }

    #[test]
    fn a_repeated_word_is_found_across_parts() {
        let words: Vec<u64> = (0..10_000).map(|n| mix(n, TEXT_KEY)).collect();
        let buckets = |words: &[u64]| Buckets::new(words, 4);
        let repeated = |parts: &[Buckets]| (0..16).any(|at| has_repeated(parts, at));
        let (a, b) = words.split_at(3000);
        assert!(!repeated(&[buckets(a), buckets(b)]));
        assert!(repeated(&[buckets(a), buckets(&[b, &a[2999..]].concat())]));
        assert!(repeated(&[buckets(&[0]), buckets(&[5, 0])]));
        let total: usize = (0..16).map(|at| buckets(&words).bucket(at).len()).sum();
        assert_eq!(total, words.len());
    }
}
