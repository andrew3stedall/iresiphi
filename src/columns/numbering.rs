//! Numbers for the values of one part of a key, the same for equal values. When a key has
//! few different values, the numbers of its parts say where in a table it stands, so it is
//! found without a search, and without looking at a text for each record.
use super::keys::each_place;
use super::texts::Different;
use super::{At, Cells, NOWHERE, TextCells, Vector};
use std::ops::Range;

/// How the values of one part of a key are numbered.
pub(crate) enum Numbering {
    /// By how far an integer is from the least one.
    Integers {
        least: i64,
        count: u32,
    },
    /// The same for dates, each taken as one word.
    Dates {
        least: i64,
        count: u32,
    },
    Texts(Different),
}

/// The numbers of some values, and how many different ones there can be.
type Numbered<T> = (T, Vec<u32>);

impl Numbering {
    /// Number the first `records` of `values`, which are [`is_quick`], with up to `most`
    /// numbers. Gives the number of each as well, [`NOWHERE`] for one that is missing. None
    /// when this takes more numbers, and for values that are not numbered here.
    pub(crate) fn new(values: &Vector, records: usize, most: usize) -> Option<Numbered<Self>> {
        match &values.column.cells {
            Cells::Int64(all) => {
                let (range, numbers) = distances(values, records, most, |at| all[at])?;
                let (least, count) = range;
                Some((Self::Integers { least, count }, numbers))
            }
            Cells::Date(all) => {
                let word = |at: usize| i64::from(all[at].word());
                let (range, numbers) = distances(values, records, most, word)?;
                let (least, count) = range;
                Some((Self::Dates { least, count }, numbers))
            }
            Cells::String(all) => {
                if !is_quick(values, records) {
                    return None;
                }
                let (of_place, places) = match &all.cells {
                    TextCells::Coded { codes, values } => (&***values, Some(codes)),
                    TextCells::Viewed(views) => (&**views, None),
                };
                let (different, of_place) = Different::of(&all.arena, of_place, most)?;
                let mut numbers = vec![0; records];
                each_place(values, 0..records, &mut numbers, |number, at| {
                    *number = at.map_or(NOWHERE, |at| match places {
                        Some(codes) => of_place[codes[at] as usize],
                        None => of_place[at],
                    });
                });
                Some((Self::Texts(different), numbers))
            }
            _ => None,
        }
    }

    /// How many different numbers there can be, at least one.
    pub(crate) fn count(&self) -> usize {
        match self {
            Self::Integers { count, .. } | Self::Dates { count, .. } => *count as usize,
            Self::Texts(different) => different.count().max(1),
        }
    }

    /// What gives the numbers of `values`, which another column holds, for equal values.
    pub(crate) fn numbers<'n>(&'n self, values: &'n Vector, records: usize) -> Numbers<'n> {
        let of = match (self, &values.column.cells) {
            (Self::Integers { least, .. }, Cells::Int64(all)) => Of::Integers(all, *least),
            (Self::Dates { least, .. }, Cells::Date(all)) => Of::Dates(all, *least),
            (Self::Texts(different), Cells::String(all)) => {
                let find = |view: &super::View| {
                    let found = different.find(all.arena.text(*view));
                    found.unwrap_or(NOWHERE)
                };
                match &all.cells {
                    TextCells::Coded { codes, values } => {
                        Of::Codes(codes, values.iter().map(find).collect())
                    }
                    TextCells::Viewed(views) if is_shared(values, views.len(), records) => {
                        Of::Places(views.iter().map(find).collect())
                    }
                    TextCells::Viewed(_) => Of::Texts(all, different),
                }
            }
            // Values of different types are never equal.
            _ => Of::Nothing,
        };
        let count = self.count() as u32;
        Numbers { values, count, of }
    }
}

/// Whether finding the numbers of the first `records` of `values` takes no search for each.
pub(crate) fn is_quick(values: &Vector, records: usize) -> bool {
    match &values.column.cells {
        Cells::Int64(_) | Cells::Date(_) => true,
        Cells::String(all) => match &all.cells {
            TextCells::Coded { .. } => true,
            TextCells::Viewed(views) => is_shared(values, views.len(), records),
        },
        _ => false,
    }
}

/// Whether several of `records` records share each of the `held` values of a column.
fn is_shared(values: &Vector, held: usize, records: usize) -> bool {
    matches!(values.at, At::Each(..)) && held <= records / 2
}

/// The least of some integers and how far all of them reach, and how far each is from it.
fn distances(
    values: &Vector,
    records: usize,
    most: usize,
    integer: impl Fn(usize) -> i64,
) -> Option<Numbered<(i64, u32)>> {
    let (mut least, mut largest) = (i64::MAX, i64::MIN);
    let mut numbers = vec![0; records];
    each_place(values, 0..records, &mut numbers, |_, at| {
        if let Some(at) = at {
            least = least.min(integer(at));
            largest = largest.max(integer(at));
        }
    });
    if least > largest {
        (least, largest) = (0, 0);
    }
    let count = usize::try_from(largest.checked_sub(least)?).ok()?;
    let count = count.checked_add(1).filter(|count| *count <= most)?;
    each_place(values, 0..records, &mut numbers, |number, at| {
        *number = at.map_or(NOWHERE, |at| (integer(at) - least) as u32);
    });
    Some(((least, u32::try_from(count).ok()?), numbers))
}

/// The numbers that a [`Numbering`] gives the values of another column. Unlike the values that
/// were numbered, these may have to be looked up one by one.
pub(crate) struct Numbers<'n> {
    values: &'n Vector,
    count: u32,
    of: Of<'n>,
}

enum Of<'n> {
    Integers(&'n [i64], i64),
    Dates(&'n [super::Day], i64),
    /// By the code of a text.
    Codes(&'n [u32], Vec<u32>),
    /// By where a value stands in its column.
    Places(Vec<u32>),
    Texts(&'n super::Texts, &'n Different),
    /// No value has a number.
    Nothing,
}

impl Numbers<'_> {
    /// Go on with `places`, which say for each of `records` where the parts of its key before
    /// this one stand among all that they can be. [`NOWHERE`] is where a part has no number.
    pub(crate) fn add(&self, records: Range<usize>, places: &mut [u32]) {
        let count = self.count;
        let distance = |value: i64, least: i64| {
            let number = value.wrapping_sub(least) as u64;
            if number < u64::from(count) {
                number as u32
            } else {
                NOWHERE
            }
        };
        macro_rules! add {
            ($number:expr) => {
                each_place(self.values, records, places, |place, at| {
                    *place = go_on(*place, count, at.map_or(NOWHERE, $number));
                })
            };
        }
        match &self.of {
            Of::Integers(all, least) => add!(|at| distance(all[at], *least)),
            Of::Dates(all, least) => add!(|at| distance(all[at].word().into(), *least)),
            Of::Codes(codes, of_code) => add!(|at| of_code[codes[at] as usize]),
            Of::Places(of_place) => add!(|at| of_place[at]),
            Of::Texts(all, different) => {
                add!(|at| different.find(all.at(at)).unwrap_or(NOWHERE));
            }
            Of::Nothing => places.fill(NOWHERE),
        }
    }
}

/// Where a key stands whose next part has `number` of `count`, when the parts before it
/// stand at `place`.
#[inline(always)]
pub(crate) fn go_on(place: u32, count: u32, number: u32) -> u32 {
    if place == NOWHERE || number == NOWHERE {
        NOWHERE
    } else {
        place * count + number
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Building, Cell, Day, Texts};
    use super::*;
    use std::sync::Arc;

    fn vector(cells: &[Cell<'_>]) -> Vector {
        let mut building = Building::default();
        cells.iter().for_each(|cell| building.push(*cell).unwrap());
        Vector::of(Arc::new(building.finish()))
    }

    /// The numbers of `asked` are those of the equal values of `values`.
    fn check(values: &[Cell<'_>], asked: &[Cell<'_>]) {
        let positions = |len: usize| {
            let positions = (0..2 * len as u32 + 1).map(|n| match n % 5 {
                4 => NOWHERE,
                _ => (n * 7) % len as u32,
            });
            Arc::new(positions.collect::<Vec<_>>())
        };
        let [own, other] = [values, asked].map(vector);
        let own = [own.pick(&positions(values.len())), own];
        let other = [other.pick(&positions(asked.len())), other];
        for (own, records) in own.iter().zip([2 * values.len() + 1, values.len()]) {
            let numbered = Numbering::new(own, records, 1 << 20);
            assert_eq!(numbered.is_some(), is_quick(own, records));
            let Some((numbering, numbers)) = numbered else {
                continue;
            };
            for at in 0..records {
                assert_eq!(numbers[at] == NOWHERE, own.cell(at).is_null());
                assert!(numbers[at] == NOWHERE || numbers[at] < numbering.count() as u32);
            }
            assert!(Numbering::new(own, records, numbering.count()).is_some());
            assert!(Numbering::new(own, records, numbering.count() - 1).is_none());
            for (other, asked) in other.iter().zip([2 * asked.len() + 1, asked.len()]) {
                let mut found = vec![0; asked];
                let split = asked / 3;
                let numbers_of = numbering.numbers(other, asked);
                numbers_of.add(0..split, &mut found[..split]);
                numbers_of.add(split..asked, &mut found[split..]);
                for (at, found) in found.into_iter().enumerate() {
                    let cell = other.cell(at);
                    let same = |of: &usize| !cell.is_null() && own.cell(*of) == cell;
                    match (0..records).find(same) {
                        Some(of) => assert_eq!(found, numbers[of]),
                        // A number that no record has finds nothing either.
                        None => assert!(!numbers.contains(&found) || found == NOWHERE),
                    }
                }
            }
        }
    }

    #[test]
    fn equal_values_have_the_same_number() {
        let int = Cell::Int64;
        let few = [int(5), int(-2), Cell::Null, int(5), int(9)];
        let others = [int(9), int(6), int(i64::MIN), int(i64::MAX), int(-2)];
        check(&few, &others);
        check(&others[..2], &few);
        let day = |text: &str| Cell::Date(Day::parse(text.as_bytes()).unwrap());
        let days = [day("2026-01-31"), Cell::Null, day("2025-12-01")];
        check(&days, &[day("2026-01-01"), day("2025-12-01"), Cell::Null]);
        let many: Vec<String> = (0..3000).map(|n| format!("a text {n}")).collect();
        let many: Vec<_> = many.iter().map(|text| Cell::String(text)).collect();
        let texts = [
            Cell::String("a text 7"),
            Cell::String(""),
            Cell::Null,
            Cell::String("a text 7"),
        ];
        check(&texts, &many);
        check(&many, &texts);
        // Values of another type are other values.
        check(&few, &texts);
        check(&texts, &days);
    }

    #[test]
    fn integers_far_apart_and_other_types_are_not_numbered() {
        let far = vector(&[Cell::Int64(i64::MIN), Cell::Int64(i64::MAX)]);
        assert!(Numbering::new(&far, 2, usize::MAX).is_none());
        let yes = vector(&[Cell::Boolean(true)]);
        assert!(Numbering::new(&yes, 1, 10).is_none());
        let missing = vector(&[Cell::Int64(1), Cell::Null]).after(1);
        let (numbering, numbers) = Numbering::new(&missing, 1, 10).unwrap();
        assert_eq!((numbering.count(), &*numbers), (1, &[NOWHERE][..]));
    }

    #[test]
    fn texts_are_quick_when_records_share_them() {
        let column = |texts: &mut dyn Iterator<Item = &'static str>| {
            let texts = Cells::String(Texts::of(texts).unwrap());
            Vector::of(Arc::new(super::super::Column::calculated(texts, None)))
        };
        // A column of few texts holds each once.
        assert!(is_quick(&column(&mut std::iter::repeat_n("a", 3)), 3));
        let own = vector(&[Cell::String("a"), Cell::String("b"), Cell::String("a")]);
        assert!(!is_quick(&own, 3));
        let shared = own.pick(&Arc::new((0..6).map(|n| n / 2).collect()));
        assert!(is_quick(&shared, 6));
        assert!(!is_quick(&shared, 5));
    }

    #[test]
    fn a_key_of_several_parts_has_a_place_of_its_own() {
        assert_eq!(go_on(go_on(0, 3, 2), 12, 5), 2 * 12 + 5);
        for (place, number) in [(NOWHERE, 1), (1, NOWHERE)] {
            assert_eq!(go_on(place, 7, number), NOWHERE);
        }
    }
}
