//! Keys as numbers. When the parts of a key are short, all of it fits into one word of 64
//! bits, or into two, and two records have the same key exactly when they have the same
//! words. Comparing them then reads nothing of their columns again.
use super::keys::{each_place, mix};
use super::texts::numbers_of_both;
use super::{Cells, Column, Day, TextCells, Texts, Vector, View};
use crate::parallel;
use std::ops::Range;

/// The number that a key is written as.
pub(crate) trait Word: Copy + Eq + Default + Send + Sync {
    /// Set some bits of one of its words, which are not set yet.
    fn set(&mut self, word: usize, bits: u64);

    /// A word whose bits depend on all of the number.
    fn spread(self) -> u64;
}

impl Word for u64 {
    #[inline(always)]
    fn set(&mut self, _: usize, bits: u64) {
        *self |= bits;
    }

    #[inline(always)]
    fn spread(self) -> u64 {
        mix(self, 0xa076_1d64_78bd_642f)
    }
}

impl Word for [u64; 2] {
    #[inline(always)]
    fn set(&mut self, word: usize, bits: u64) {
        self[word] |= bits;
    }

    #[inline(always)]
    fn spread(self) -> u64 {
        mix(
            mix(self[0], 0xe703_7ed1_a0b4_28db) ^ self[1],
            0xa076_1d64_78bd_642f,
        )
    }
}

/// How the keys of two sides are written as numbers.
pub(crate) struct Packing<'k> {
    keys: [&'k [Vector]; 2],
    pieces: Vec<Piece<'k>>,
    /// How many bits of each word are taken.
    words: [u32; 2],
}

/// Something that is written of a part of the keys, and where.
struct Piece<'k> {
    part: usize,
    of: [Of<'k>; 2],
    bits: u32,
    word: usize,
    /// How many bits of the word come before it.
    after: u32,
}

/// What is written for each value of a column.
enum Of<'k> {
    /// How far an integer is from the least one of both sides.
    Integers(&'k [i64], i64),
    Dates(&'k [Day]),
    Booleans(&'k [bool]),
    /// What a table has for the code of a text that is held once.
    Codes(&'k [u32], Vec<u64>),
    Texts(&'k Texts, &'k [View], Eight),
}

/// The longest text that is written as a number.
const LONGEST: usize = 15;
/// How many values one thread looks at to say how far they reach.
const REACHED_ROWS: usize = 64 << 10;

impl<'k> Packing<'k> {
    /// None when the keys do not fit into two words, or have values that are not written as
    /// a number. `keys` has the same parts for both sides.
    pub(crate) fn new(keys: [&'k [Vector]; 2], threads: usize) -> Option<Self> {
        let mut pieces = Vec::new();
        let reaches = reaches(keys, threads);
        let parts = keys[0].iter().zip(keys[1]).map(<[_; 2]>::from);
        for (part, (values, reach)) in parts.zip(reaches).enumerate() {
            let mut add = |bits, of| {
                pieces.push(Piece {
                    part,
                    of,
                    bits,
                    word: 0,
                    after: 0,
                });
            };
            match values.map(|values| &values.column.cells) {
                [Cells::Int64(a), Cells::Int64(b)] => {
                    let least = reach.least;
                    let distance = reach.largest.max(least).wrapping_sub(least) as u64;
                    let bits = u64::BITS - distance.leading_zeros();
                    add(bits, [a, b].map(|all| Of::Integers(all, least)));
                }
                [Cells::Date(a), Cells::Date(b)] => {
                    add(u32::BITS, [a, b].map(|all| Of::Dates(all)));
                }
                [Cells::Boolean(a), Cells::Boolean(b)] => {
                    add(1, [a, b].map(|all| Of::Booleans(all)));
                }
                [Cells::String(a), Cells::String(b)]
                | [Cells::Timestamp(a), Cells::Timestamp(b)] => {
                    if let Some((bits, codes)) = codes([a, b]) {
                        add(bits, codes);
                        continue;
                    }
                    let longest = reach.longest as usize;
                    let sizes = match longest {
                        0..8 => [Some(Eight::first(longest)), None],
                        8..=LONGEST => [Some(Eight::first(longest)), Some(Eight::rest(longest))],
                        _ => return None,
                    };
                    for eight in sizes.into_iter().flatten() {
                        add(eight.bits, [a, b].map(|texts| Of::texts(texts, eight)));
                    }
                }
                _ => return None,
            }
        }
        // The largest first, each into the first word that has room for it.
        let mut largest_first: Vec<_> = pieces.iter_mut().collect();
        largest_first.sort_by_key(|piece| std::cmp::Reverse(piece.bits));
        let mut words = [0; 2];
        for piece in largest_first {
            let has_room = |taken: &u32| taken + piece.bits <= u64::BITS;
            piece.word = words.iter().position(has_room)?;
            piece.after = words[piece.word];
            words[piece.word] += piece.bits;
        }
        // One that takes no bits says nothing.
        pieces.retain(|piece| piece.bits > 0);
        Some(Self {
            keys,
            pieces,
            words,
        })
    }

    /// Whether one word is enough for a key.
    pub(crate) fn is_short(&self) -> bool {
        self.words[1] == 0
    }

    /// The number of the key of each of `records` on one side, and which of the keys miss a
    /// part. The second is empty when none does. The numbers can only have one word when
    /// [`Packing::is_short`] says so.
    pub(crate) fn keys<W: Word>(&self, side: usize, records: Range<usize>) -> (Vec<W>, Vec<bool>) {
        let mut keys = vec![W::default(); records.len()];
        for piece in &self.pieces {
            let values = &self.keys[side][piece.part];
            piece.of[side].set(
                values,
                (piece.word, piece.after),
                records.clone(),
                &mut keys,
            );
        }
        let mut missing = Vec::new();
        for values in self.keys[side] {
            if values.has_null(records.clone()) {
                missing.resize(records.len(), false);
                each_place(values, records.clone(), &mut missing, |missing, at| {
                    *missing |= at.is_none();
                });
            }
        }
        (keys, missing)
    }
}

/// Numbers for the texts of both sides, and how many bits they take, when both have so few
/// that each is held once. These are small, however long the texts are.
fn codes<'k>(sides: [&'k Texts; 2]) -> Option<(u32, [Of<'k>; 2])> {
    let [
        TextCells::Coded { codes: a, values },
        TextCells::Coded {
            codes: b,
            values: others,
        },
    ] = sides.map(|texts| &texts.cells)
    else {
        return None;
    };
    let ([of_a, of_b], count) =
        numbers_of_both([(&sides[0].arena, values), (&sides[1].arena, others)]);
    let bits = u32::BITS - count.saturating_sub(1).leading_zeros();
    Some((bits, [Of::Codes(a, of_a), Of::Codes(b, of_b)]))
}

/// Up to eight bytes of a text, as a number.
#[derive(Clone, Copy)]
struct Eight {
    /// The first of them.
    from: usize,
    bits: u32,
    /// By the length of the text, which bits of the eight bytes are its own, and what is
    /// written after them, so that a text is not the same as a longer one.
    of_length: [(u64, u64); 16],
}

impl Eight {
    /// The first eight bytes of texts of which the longest has `longest`. The length is only
    /// written when all of the text is.
    fn first(longest: usize) -> Self {
        let has_length = longest < 8;
        Self::new(0, longest.min(8), has_length)
    }

    /// All after those, with the length.
    fn rest(longest: usize) -> Self {
        Self::new(8, longest - 8, true)
    }

    fn new(from: usize, bytes: usize, has_length: bool) -> Self {
        let longest = from + bytes;
        let own = |len: usize| {
            let mask = |bytes: usize| match bytes {
                8 => u64::MAX,
                bytes => (1 << (8 * bytes)) - 1,
            };
            let length = if has_length {
                (len as u64) << (8 * bytes)
            } else {
                0
            };
            (mask(len.saturating_sub(from).min(bytes)), length)
        };
        let of_length = std::array::from_fn(|len| match len <= longest || !has_length {
            true => own(len),
            // No text is so long.
            false => (0, 0),
        });
        let for_length = usize::BITS - longest.leading_zeros();
        Self {
            from,
            bits: 8 * bytes as u32 + if has_length { for_length } else { 0 },
            of_length,
        }
    }

    #[inline(always)]
    fn of(&self, texts: &Texts, view: View) -> u64 {
        let bytes = &texts.arena.padded()[view.start() + self.from..][..8];
        let bytes = u64::from_le_bytes(bytes.try_into().expect("8 bytes"));
        let (own, length) = self.of_length[view.len() % 16];
        bytes & own | length
    }
}

impl<'k> Of<'k> {
    fn texts(texts: &'k Texts, eight: Eight) -> Self {
        match &texts.cells {
            TextCells::Coded { codes, values } => {
                let of = |view: &View| eight.of(texts, *view);
                Self::Codes(codes, values.iter().map(of).collect())
            }
            TextCells::Viewed(views) => Self::Texts(texts, views, eight),
        }
    }

    /// Write this for the value that each of `records` has, if it has one, into a word of
    /// its key after some bits.
    fn set<W: Word>(
        &self,
        values: &Vector,
        (word, after): (usize, u32),
        records: Range<usize>,
        keys: &mut [W],
    ) {
        // The same as a shift, which would take longer because the compiler does not know by
        // how much.
        let times = 1u64 << after;
        macro_rules! set {
            ($of:expr) => {
                each_place(values, records, keys, |key, at| {
                    if let Some(at) = at {
                        let of: u64 = $of(at);
                        key.set(word, of.wrapping_mul(times));
                    }
                })
            };
        }
        match self {
            Self::Integers(all, least) => set!(|at: usize| all[at].wrapping_sub(*least) as u64),
            Self::Dates(all) => set!(|at: usize| u64::from(all[at].word())),
            Self::Booleans(all) => set!(|at: usize| u64::from(all[at])),
            Self::Codes(codes, of_code) => set!(|at: usize| of_code[codes[at] as usize]),
            Self::Texts(texts, views, eight) => set!(|at: usize| eight.of(texts, views[at])),
        }
    }
}

/// How far some values of a part of the keys reach.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reach {
    /// The least and the largest integer.
    least: i64,
    largest: i64,
    /// How many bytes the longest text has.
    longest: u32,
}

impl Reach {
    const NONE: Self = Self {
        least: i64::MAX,
        largest: i64::MIN,
        longest: 0,
    };

    fn and(self, other: Self) -> Self {
        Self {
            least: self.least.min(other.least),
            largest: self.largest.max(other.largest),
            longest: self.longest.max(other.longest),
        }
    }

    fn with(self, integer: i64) -> Self {
        Self {
            least: self.least.min(integer),
            largest: self.largest.max(integer),
            ..self
        }
    }

    /// That of the values of `column` at `places`.
    fn of(column: &Column, places: Range<usize>) -> Self {
        let longest = |views: &[View]| {
            let longest = |longest: u32, view: &View| longest.max(view.len() as u32);
            Self {
                longest: views.iter().fold(0, longest),
                ..Self::NONE
            }
        };
        match (&column.cells, &column.nulls) {
            (Cells::Int64(all), None) => {
                let all = all[places].iter();
                all.fold(Self::NONE, |reach, integer| reach.with(*integer))
            }
            // What stands for a missing value may be anything.
            (Cells::Int64(all), Some(nulls)) => {
                let all = all[places.clone()].iter().zip(&nulls[places]);
                all.filter(|(_, is_null)| !**is_null)
                    .fold(Self::NONE, |reach, (integer, _)| reach.with(*integer))
            }
            (Cells::String(texts) | Cells::Timestamp(texts), _) => match &texts.cells {
                TextCells::Coded { values, .. } => longest(values),
                TextCells::Viewed(views) => longest(&views[places]),
            },
            _ => Self::NONE,
        }
    }
}

/// How far the values of both sides reach for each part of their keys.
fn reaches(sides: [&[Vector]; 2], threads: usize) -> Vec<Reach> {
    let mut looks = Vec::new();
    for (nth, values) in sides.into_iter().flat_map(|side| (0..).zip(side)) {
        let column = &*values.column;
        let count = match &column.cells {
            Cells::Int64(all) => all.len(),
            Cells::String(texts) | Cells::Timestamp(texts) => match &texts.cells {
                // The few texts that it has are looked at together.
                TextCells::Coded { .. } => 1,
                TextCells::Viewed(views) => views.len(),
            },
            _ => 0,
        };
        let starts = (0..count).step_by(REACHED_ROWS);
        looks.extend(starts.map(|from| (nth, column, from..count.min(from + REACHED_ROWS))));
    }
    let threads = if looks.len() > 2 * threads {
        threads
    } else {
        1
    };
    let mut reaches = vec![Reach::NONE; sides[0].len()];
    let look = |(nth, column, places): (usize, &Column, _)| (nth, Reach::of(column, places));
    parallel::ordered(
        threads,
        look,
        |submit| looks.into_iter().try_for_each(submit),
        |(nth, reach)| {
            reaches[nth] = reach.and(reaches[nth]);
            Ok(())
        },
    )
    .expect("a look at values does not fail");
    reaches
}

#[cfg(test)]
mod tests {
    use super::super::keys::same_key;
    use super::super::{Building, Cell, Column};
    use super::*;
    use std::sync::Arc;

    /// What one part of a key can be.
    fn cell(kind: usize, number: usize, text: &mut String) -> Cell<'_> {
        let day = |n: usize| Day::parse(format!("2024-{:02}-01", n % 12 + 1).as_bytes()).unwrap();
        *text = match kind {
            4 => ["", "a", "a\0", "\0", "ab", "\u{fc}", "abcdefg", "a\0b"][number % 8].into(),
            5 => ["", "a", "a\0", "fifteen bytes..", "abcdefgh", "abcdefgh\0"][number % 6].into(),
            _ => format!("2024-01-{:02}T00Z", number % 20 + 1),
        };
        match kind {
            0 => Cell::Int64(number as i64 % 40 - 20),
            1 => Cell::Int64([i64::MIN, i64::MAX, 0, -1, 1][number % 5]),
            2 => Cell::Date(day(number)),
            3 => Cell::Boolean(number.is_multiple_of(2)),
            4 | 5 => Cell::String(text),
            _ => Cell::Timestamp(text),
        }
    }

    #[test]
    fn numbers_are_the_same_exactly_when_the_keys_are() {
        let mut state = 7u64;
        let mut below = |most: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            (state >> 33) as usize % most
        };
        let (mut packed, mut wide) = (0, 0);
        for round in 0..300 {
            let kinds: Vec<usize> = (0..below(3) + 1).map(|_| below(7)).collect();
            let records = [below(60) + 1, below(60) + 1];
            let sides = records.map(|records| {
                let part = |&kind: &usize| {
                    let mut building = Building::default();
                    let mut text = String::new();
                    for _ in 0..records {
                        let value = match below(10) {
                            0 => Cell::Null,
                            _ => cell(kind, below(1000), &mut text),
                        };
                        building.push(value).unwrap();
                    }
                    let mut column = building.finish();
                    if below(3) == 0 {
                        // As in a column with many different texts.
                        if let Cells::String(all) | Cells::Timestamp(all) = &mut column.cells {
                            let views = (0..all.len()).map(|at| all.view(at)).collect();
                            all.cells = TextCells::Viewed(views);
                        }
                    }
                    let column = Arc::new(column);
                    // Each record its own value, or those that the records read through others.
                    match round % 3 {
                        0 => {
                            let at = (0..records).map(|_| below(records) as u32);
                            Vector::through(column, Arc::new(at.collect()))
                        }
                        _ => Vector::of(column),
                    }
                };
                kinds.iter().map(part).collect::<Vec<_>>()
            });
            let [left, right] = &sides;
            let Some(packing) = Packing::new([left, right], 1 + round % 2) else {
                continue;
            };
            packed += 1;
            wide += usize::from(!packing.is_short());
            let numbers = |side: usize| {
                let (keys, missing) = packing.keys::<[u64; 2]>(side, 0..records[side]);
                if packing.is_short() {
                    // The shorter number is the same one.
                    let (short, also_missing) = packing.keys::<u64>(side, 0..records[side]);
                    assert_eq!(missing, also_missing);
                    let present = |at: &usize| missing.get(*at) != Some(&true);
                    for at in (0..records[side]).filter(present) {
                        assert_eq!([short[at], 0], keys[at]);
                    }
                }
                (keys, missing)
            };
            let [(a, a_missing), (b, b_missing)] = [numbers(0), numbers(1)];
            for (x, y) in (0..records[0]).flat_map(|x| (0..records[1]).map(move |y| (x, y))) {
                let present = [(left, x, &a_missing), (right, y, &b_missing)].map(
                    |(side, record, missing)| {
                        let present = side.iter().all(|part| part.present(record).is_some());
                        assert_eq!(missing.get(record) == Some(&true), !present);
                        present
                    },
                );
                if present == [true; 2] {
                    let same = same_key((left, x), (right, y));
                    assert_eq!(a[x] == b[y], same, "round {round}: {kinds:?}");
                }
            }
        }
        assert!(packed > 150 && wide > 20, "{packed} {wide}");
    }

    #[test]
    fn values_of_both_sides_say_how_far_they_reach() {
        let integers = |from: i64, count: usize| {
            let nulls = (0..count).map(|nth| nth % 3 == 1).collect();
            let all = (0..count).map(|nth| match nth % 3 {
                1 => i64::MIN,
                _ => from + nth as i64,
            });
            let column = Column::calculated(Cells::Int64(all.collect()), Some(nulls));
            Vector::of(Arc::new(column))
        };
        let (few, many) = (integers(-7, 1), integers(5, 6 * REACHED_ROWS));
        let of = |threads| {
            let sides = [[few.clone(), many.clone()], [many.clone(), few.clone()]];
            reaches([&sides[0], &sides[1]], threads)
        };
        let expected = Reach {
            least: -7,
            largest: 6 * REACHED_ROWS as i64 + 4,
            longest: 0,
        };
        assert_eq!(of(1), [expected; 2]);
        assert_eq!(of(3), [expected; 2]);
    }

    #[test]
    fn keys_that_do_not_fit_are_not_packed() {
        let texts = |text: &str, is_held_once: bool| {
            let mut texts = Texts::of([text]).unwrap();
            if !is_held_once {
                texts.cells = TextCells::Viewed(vec![texts.view(0)]);
            }
            Vector::of(Arc::new(Column::calculated(Cells::String(texts), None)))
        };
        let [short, long] = ["fifteen bytes..", "sixteen bytes..."].map(|text| texts(text, false));
        let of = |left: &[&Vector], right: &[&Vector]| {
            let side = |parts: &[&Vector]| parts.iter().map(|&part| part.clone()).collect();
            let [left, right]: [Vec<Vector>; 2] = [side(left), side(right)];
            Packing::new([&left, &right], 1).map(|packing| packing.words)
        };
        assert_eq!(of(&[&short], &[&short]), Some([64, 60]));
        assert_eq!(of(&[&short], &[&long]), None);
        assert_eq!(of(&[&short, &short], &[&short, &short]), None);
        let number = Vector::one(Cell::Int64(5)).unwrap();
        // Texts that both sides hold once have small numbers.
        let [once, other] = ["sixteen bytes...", "other"].map(|text| texts(text, true));
        assert_eq!(of(&[&once], &[&once]), Some([0, 0]));
        assert_eq!(of(&[&once, &once], &[&other, &once]), Some([1, 0]));
        assert_eq!(of(&[&once], &[&long]), None);
        // Integers that are all the same take no bits, and those of another type never match.
        assert_eq!(of(&[&number, &short], &[&number, &short]), Some([64, 60]));
        assert_eq!(of(&[&number], &[&short]), None);
    }
}
