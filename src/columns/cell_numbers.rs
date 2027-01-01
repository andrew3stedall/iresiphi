//! The numbers that stand in the cells of a workbook, and the values that fields make of
//! them.
//!
//! A workbook holds binary numbers, and writes each as a decimal that says it: often the
//! one that was typed, and often one of 17 digits, such as 1.1000000000000001. What the
//! cell shows is the shortest decimal that says the same binary number, here 1.1.
use super::spans::{Placed, Spans};
use super::{Cell, DateSystem, Filling, Form, sheets::without_zeros};
use crate::scalar::{Decimal, Rounding, div_round_i128};
use smol_str::ToSmolStr;

/// What a field makes of the number in a cell.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FromNumber {
    /// The number itself, which has to be whole.
    Whole,
    /// A decimal with so many places. A number that has more is rounded.
    Decimal { places: u8, rounding: Rounding },
    /// The day that has the number.
    Day(DateSystem),
}

const POWERS: [i64; 19] = {
    let mut powers = [1; 19];
    let mut at = 1;
    while at < 19 {
        powers[at] = powers[at - 1] * 10;
        at += 1;
    }
    powers
};

/// Two decimals of up to 15 digits that differ never say the same binary number. So one that
/// says the number of a cell is the only one, and the shortest.
const SURE_DIGITS: usize = 15;
const SURE: u64 = POWERS[SURE_DIGITS] as u64;

/// The coefficient and the places of the decimal that a cell shows, which has the number
/// `text` says. None when it takes a closer look to find it.
#[inline]
fn shown(text: Placed<'_>) -> Option<(i64, u8)> {
    match text.decimal() {
        Some((coefficient, places)) if coefficient.unsigned_abs() < SURE => {
            Some((coefficient, places))
        }
        _ => shown_by(text.bytes()),
    }
}

/// [`shown`] for a number of many digits, or one with an exponent.
#[inline(never)]
fn shown_by(text: &[u8]) -> Option<(i64, u8)> {
    let (negative, unsigned) = match text {
        [b'-', unsigned @ ..] => (true, unsigned),
        _ => (false, text),
    };
    let mut exponent = 0;
    let mut coefficient = 0u64;
    let mut point = None;
    for (at, &byte) in unsigned.iter().enumerate() {
        match byte {
            b'0'..=b'9' if coefficient < 100 * SURE => {
                coefficient = coefficient * 10 + u64::from(byte - b'0');
            }
            b'.' if point.is_none() && at > 0 => point = Some(at),
            b'e' | b'E' if at > 0 => {
                exponent = exponent_of(&unsigned[at + 1..])?;
                break;
            }
            _ => return None,
        }
    }
    let digits = |from: usize| {
        let rest = unsigned.get(from..).unwrap_or_default();
        rest.iter().take_while(|byte| byte.is_ascii_digit()).count() as i32
    };
    let places = point.map_or(0, |at| digits(at + 1));
    if digits(0) == 0 || point.is_some() && places == 0 {
        return None;
    }
    let mut places = places - exponent;
    if coefficient >= SURE {
        let over = super::digits(coefficient) - SURE_DIGITS;
        let unit = POWERS[over] as u64;
        let rounded = (coefficient + unit / 2) / unit;
        places -= over as i32;
        let number: f64 = std::str::from_utf8(unsigned).ok()?.parse().ok()?;
        if nearest(rounded, places)? != number {
            return None;
        }
        coefficient = rounded;
    }
    if coefficient == 0 {
        // A zero with a sign shows it.
        return (!negative).then_some((0, 0));
    }
    while places > 0 && coefficient.is_multiple_of(10) {
        coefficient /= 10;
        places -= 1;
    }
    if places < 0 {
        let power = *POWERS.get(places.unsigned_abs() as usize)?;
        coefficient = coefficient.checked_mul(power as u64)?;
        places = 0;
    }
    if coefficient >= SURE || places > MOST_PLACES {
        return None;
    }
    let coefficient = coefficient as i64;
    let signed = if negative { -coefficient } else { coefficient };
    Some((signed, places as u8))
}

/// Past these many places a power of ten is no binary number itself.
const MOST_PLACES: i32 = 22;

fn exponent_of(text: &[u8]) -> Option<i32> {
    let (negative, digits) = match text {
        [b'-', digits @ ..] => (true, digits),
        [b'+', digits @ ..] => (false, digits),
        _ => (false, text),
    };
    if !(1..=3).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = digits
        .iter()
        .fold(0, |number, digit| number * 10 + i32::from(digit - b'0'));
    Some(if negative { -number } else { number })
}

/// The binary number nearest to a decimal of up to 15 digits. Both parts are binary numbers
/// themselves, so one calculation rounds as finding the nearest does.
fn nearest(coefficient: u64, places: i32) -> Option<f64> {
    const POWERS: [f64; MOST_PLACES as usize + 1] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
        1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
    ];
    let power = *POWERS.get(places.unsigned_abs() as usize)?;
    let coefficient = coefficient as f64;
    Some(match places < 0 {
        true => coefficient * power,
        false => coefficient / power,
    })
}

fn whole(coefficient: i64, places: u8) -> Option<i64> {
    let power = *POWERS.get(usize::from(places))?;
    (coefficient % power == 0).then_some(coefficient / power)
}

impl FromNumber {
    /// The value for a number, and whether it says all of it. None when there is none, or
    /// when a column has no room for it.
    #[inline]
    fn value(self, coefficient: i64, places: u8) -> Option<(Cell<'static>, bool)> {
        Some(match self {
            Self::Whole => (Cell::Int64(whole(coefficient, places)?), true),
            Self::Day(system) => (Cell::Date(system.day(whole(coefficient, places)?)?), true),
            Self::Decimal {
                places: wanted,
                rounding,
            } => {
                let power = *POWERS.get(usize::from(wanted.abs_diff(places)))?;
                let (coefficient, all) = match wanted >= places {
                    true => (coefficient.checked_mul(power)?, true),
                    false if coefficient % power == 0 => (coefficient / power, true),
                    false => {
                        let rounded = div_round_i128(coefficient.into(), power.into(), rounding);
                        (rounded.try_into().ok()?, false)
                    }
                };
                let value = Decimal {
                    coefficient: coefficient.into(),
                    scale: wanted,
                };
                (Cell::Decimal(value), all)
            }
        })
    }
}

impl Filling {
    /// Add the values that a field makes of the numbers `texts` say, which cells hold in
    /// `form`, up to the first that takes a closer look. Gives how many.
    pub(crate) fn push_numbers(&mut self, texts: Spans<'_>, into: FromNumber, form: Form) -> usize {
        let before = self.len();
        for text in texts.plain(0) {
            let Some((coefficient, places)) = shown(text) else {
                break;
            };
            let value = into.value(coefficient, places);
            let Some((value, all)) = value else { break };
            if self.push_value(value).is_none() {
                break;
            }
            if all && self.is_written(form) {
                self.added(&[], form, true);
                continue;
            }
            let shown = without_zeros(Decimal {
                coefficient: coefficient.into(),
                scale: places,
            });
            self.added(shown.to_smolstr().as_bytes(), form, all);
        }
        self.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Column, SheetColumn, Span};
    use super::*;
    use crate::model::Type;
    use serde_json::{Value as Json, json};

    /// Texts of numbers as programs write them, and some that need a closer look.
    fn texts() -> Vec<String> {
        let mut texts: Vec<String> = [
            "0",
            "-0",
            "-0.0",
            "0.0",
            "7",
            "007",
            "5.0",
            "-12.50",
            "1e3",
            "1E+3",
            "1E-07",
            "1e-07",
            "2.5E-5",
            "1.0000000000000001E-5",
            "-4.0000000000000001E-3",
            "1E+20",
            "1e22",
            "1e23",
            "1e-300",
            "4.9e-324",
            "1e400",
            "123456789012345",
            "999999999999999",
            "1000000000000000",
            "9007199254740993",
            "0.30000000000000004",
            "0.1",
            "0.10000000000000001",
            "1.1000000000000001",
            "17.399999999999999",
            "19.989999999999998",
            "99999999999999.994",
            "999999999999999.94",
            "9.9999999999999995E-8",
            "0.000000000000001",
            "123456789.12345678901",
            "45351",
            "45293.12783564815",
        ]
        .map(str::to_owned)
        .into();
        // Numbers of money and of measures, with the 17 digits that some programs write.
        let mut seed = 7u64;
        for at in 0..60_000 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let places = at % 9;
            let coefficient = (seed >> 20) % 10u64.pow(4 + at as u32 % 13);
            let number: f64 = format!("{coefficient}e-{places}").parse().unwrap();
            let exponent = number.abs().log10().floor().max(-20.0) as i32;
            let digits = (16 - exponent).max(0) as usize;
            texts.push(format!("{number:.digits$}"));
            texts.push(format!("{number:.16e}"));
            texts.push(format!("{number:.14e}"));
            texts.push(format!("-{number}"));
        }
        texts
    }

    #[test]
    fn a_cell_shows_the_shortest_decimal_that_says_its_number() {
        let (mut found, mut left) = (0, 0);
        for text in texts() {
            let mut file = text.clone().into_bytes();
            file.resize(text.len() + 16, 0);
            let span = [Span::new(0, text.len())];
            let placed = Spans::new(&file, &[], &span, 1).plain(0).next().unwrap();
            let number: f64 = text.parse().unwrap();
            let Some((coefficient, places)) = shown(placed) else {
                left += 1;
                continue;
            };
            let decimal = Decimal {
                coefficient: coefficient.into(),
                scale: places,
            };
            assert_eq!(
                without_zeros(decimal).to_string(),
                number.to_string(),
                "{text}"
            );
            found += 1;
        }
        // Only numbers whose shortest decimal is long are left.
        assert!(found > 8 * left, "{found} found and {left} left");
        for text in [
            "", "-", ".", "5.", ".5", "+5", "1e", "1e+", "1e1000", "e5", "-e5", "1.2.3", "1 ",
            " 1", "0x1", "inf", "nan", "1,5", "1e5.0", "--1", "1-",
        ] {
            assert_eq!(shown_by(text.as_bytes()), None, "{text:?}");
        }
    }

    /// The column that a field of this type makes of numbers in cells.
    fn column(data_type: &Type, texts: &[&str], into: FromNumber, form: Form) -> Column {
        let mut file = texts.concat().into_bytes();
        let mut at = 0;
        let spans = texts.iter().map(|text| {
            at += text.len();
            Span::new(at - text.len(), text.len())
        });
        let spans: Vec<Span> = spans.collect();
        file.resize(file.len() + 16, 0);
        let mut filling = Filling::new(data_type);
        let added = filling.push_numbers(Spans::new(&file, &[], &spans, 1), into, form);
        assert_eq!(added, texts.len());
        let sheet = SheetColumn {
            position: 0,
            label: "S!A".into(),
            system: DateSystem::From1900,
            quantization: Json::Null,
        };
        Column::join(vec![filling], vec![(0, sheet)])
    }

    #[test]
    fn numbers_become_values_and_keep_what_the_cell_shows() {
        let observed = |column: &Column| -> Vec<Json> {
            let cells = (0..column.len()).map(|at| column.original(at, 1, None));
            cells.map(|cell| cell["observed"].clone()).collect()
        };
        let values = |column: &Column| -> Vec<Json> {
            let cells = (0..column.len()).map(|at| column.cell(at).to_value());
            cells.map(|value| json!(value)["value"].clone()).collect()
        };
        let texts = [
            "12.5",
            "1.1000000000000001",
            "0.125",
            "0.135",
            "7",
            "-0.004",
        ];
        let into = FromNumber::Decimal {
            places: 2,
            rounding: Rounding::HalfEven,
        };
        let decimals = column(&Type::Decimal, &texts, into, Form::Number);
        let expected = json!(["12.50", "1.10", "0.12", "0.14", "7.00", "0.00"]);
        assert_eq!(json!(values(&decimals)), expected);
        let expected = json!(["12.5", "1.1", "0.125", "0.135", "7", "-0.004"]);
        assert_eq!(json!(observed(&decimals)), expected);
        assert_eq!(decimals.original(0, 1, None)["cell_type"], "number");

        let into = FromNumber::Decimal {
            places: 2,
            rounding: Rounding::HalfAwayFromZero,
        };
        let texts = ["0.125", "-0.125", "0.121", "-0.121"];
        let decimals = column(&Type::Decimal, &texts, into, Form::Number);
        let expected = json!(["0.13", "-0.13", "0.12", "-0.12"]);
        assert_eq!(json!(values(&decimals)), expected);

        let texts = ["12", "5.0", "1E+3", "-7"];
        let numbers = column(&Type::Int64, &texts, FromNumber::Whole, Form::Number);
        assert_eq!(json!(values(&numbers)), json!(["12", "5", "1000", "-7"]));
        assert_eq!(values(&numbers), observed(&numbers));

        let into = FromNumber::Day(DateSystem::From1900);
        let days = column(&Type::Date, &["45351", "1", "61.0"], into, Form::Serial);
        let expected = json!(["2024-02-29", "1900-01-01", "1900-03-01"]);
        assert_eq!(json!(values(&days)), expected);
        assert_eq!(json!(observed(&days)), json!(["45351", "1", "61"]));
        assert_eq!(days.original(0, 1, None)["cell_type"], "date_serial");
    }

    #[test]
    fn a_number_that_is_no_value_of_a_field_is_left() {
        let two_places = FromNumber::Decimal {
            places: 2,
            rounding: Rounding::HalfEven,
        };
        let days = |system| FromNumber::Day(system);
        let cases = [
            (Type::Int64, "1.5", FromNumber::Whole),
            (Type::Date, "60", days(DateSystem::From1900)),
            (Type::Date, "0", days(DateSystem::From1900)),
            (Type::Date, "-1", days(DateSystem::From1904)),
            (Type::Date, "2958466", days(DateSystem::From1900)),
            (Type::Date, "1.5", days(DateSystem::From1904)),
            (Type::Decimal, "-0", two_places),
            (Type::Decimal, "x", two_places),
            (Type::String, "1", two_places),
        ];
        for (data_type, text, into) in cases {
            let mut file = text.as_bytes().to_vec();
            file.resize(text.len() + 16, 0);
            let span = [Span::new(0, text.len())];
            let mut filling = Filling::new(&data_type);
            let texts = Spans::new(&file, &[], &span, 1);
            assert_eq!(filling.push_numbers(texts, into, Form::Number), 0, "{text}");
            assert_eq!(filling.len(), 0);
        }
    }
}
