//! What the evidence of a record says of a cell of a workbook: where the cell is, what kind
//! of value it holds, and how that became the value of a field.
use super::{Cell, Day, Form, push_text};
use crate::scalar::Decimal;
use serde_json::{Value as Json, json};
use std::fmt::Write;
use std::sync::LazyLock;

/// How a workbook numbers the days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DateSystem {
    /// The first of January 1900 has the number one, and a day that never was has 60.
    From1900,
    /// The first of January 1904 has the number zero.
    From1904,
}

/// The days from 1970-01-01 to the day before 1900, and to the first one of 1904.
const BEFORE_1900: i64 = -25_568;
const FIRST_OF_1904: i64 = -24_107;

impl DateSystem {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::From1900 => "1900",
            Self::From1904 => "1904",
        }
    }

    /// The day with this number. None when no day of the calendar has it.
    #[inline]
    pub(crate) fn day(self, number: i64) -> Option<Day> {
        let days = match self {
            Self::From1900 if number < 1 || number == 60 => return None,
            Self::From1900 => BEFORE_1900.checked_add(number)? - i64::from(number > 60),
            Self::From1904 if number < 0 => return None,
            Self::From1904 => FIRST_OF_1904.checked_add(number)?,
        };
        Day::of_epoch(i32::try_from(days).ok()?)
    }

    /// The number of a day that has one.
    #[inline]
    pub(super) fn number(self, day: Day) -> i64 {
        let days = i64::from(day.epoch());
        match self {
            Self::From1900 => {
                let number = days - BEFORE_1900;
                number + i64::from(number >= 60)
            }
            Self::From1904 => days - FIRST_OF_1904,
        }
    }

    /// Add to `to` the number that a cell holds for `value`, when reading the cell took
    /// nothing away from it.
    pub(crate) fn push_number(self, value: Cell<'_>, to: &mut String) {
        let _ = match value {
            Cell::Decimal(value) => write!(to, "{}", without_zeros(value)),
            Cell::Date(day) => write!(to, "{}", self.number(day)),
            other => {
                push_text(other, to);
                Ok(())
            }
        };
    }
}

/// The formulas of a sheet, by the row and column of their cells, both from zero.
pub(crate) type FormulaTexts = calamine::Range<String>;

/// The formulas of a sheet whose values are the results stored with them. Only evidence
/// shows them, so they are read when the first record of the sheet is recorded.
#[derive(Debug)]
pub(crate) struct Formulas {
    texts: LazyLock<FormulaTexts, Box<dyn FnOnce() -> FormulaTexts + Send>>,
    /// The size of the file that they are read from, which is held until then.
    held: usize,
}

impl Formulas {
    pub(crate) fn new(held: usize, read: impl FnOnce() -> FormulaTexts + Send + 'static) -> Self {
        Self {
            texts: LazyLock::new(Box::new(read)),
            held,
        }
    }

    pub(super) fn held_bytes(&self) -> usize {
        self.held
    }

    /// The formula of the cell in row `row`, counted from one, and the column at `column`.
    fn of(&self, row: u64, column: u32) -> Option<&str> {
        let row = u32::try_from(row).ok()?.checked_sub(1)?;
        let text = self.texts.get_value((row, column))?;
        (!text.is_empty()).then_some(text)
    }
}

/// What the cells of one column of a workbook have in common.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SheetColumn {
    /// Its position among the columns of the sheet.
    pub(crate) position: u32,
    /// The address of a cell up to the number of its row, such as `Sheet1!B`.
    pub(crate) label: String,
    pub(crate) system: DateSystem,
    /// How its numbers become decimals, when the binding says so.
    pub(crate) quantization: Json,
}

impl SheetColumn {
    /// What reading the cell in row `row` gives, which holds the text `observed` in `form`.
    /// `is_decimal` says that its field has decimals, and `formulas` has those of the sheet.
    pub(super) fn cell(
        &self,
        row: u64,
        (form, observed): (Form, &str),
        is_decimal: bool,
        formulas: Option<&Formulas>,
    ) -> Json {
        let formula = formulas.and_then(|formulas| formulas.of(row, self.position));
        let address = format!("{}{row}", self.label);
        self.at(&address, form, observed, is_decimal, formula)
    }

    fn at(
        &self,
        address: &str,
        form: Form,
        observed: &str,
        is_decimal: bool,
        formula: Option<&str>,
    ) -> Json {
        let kind = match form {
            Form::Text => "string",
            Form::Number => "number",
            Form::Boolean | Form::Bit => "boolean",
            Form::Serial => "date_serial",
            Form::Null => "blank",
        };
        // The number of a cell is binary, so a decimal is made of the text that says it.
        let converted = form == Form::Number && is_decimal;
        json!({
            "cell": address,
            "cell_type": kind,
            "conversion": converted.then_some("shortest_roundtrip_decimal"),
            "date_system": self.system.name(),
            "formula": formula,
            "observed": observed,
            "quantization": self.quantization,
        })
    }

    /// The size of what [`SheetColumn::cell`] gives as JSON, without the digits of the row,
    /// the text observed and the formula.
    pub(super) fn cell_size(&self, form: Form, is_decimal: bool) -> usize {
        let cell = self.at(&self.label, form, "", is_decimal, None);
        cell.to_string().len()
    }
}

/// The same decimal without the zeros that its places end with.
pub(super) fn without_zeros(value: Decimal) -> Decimal {
    let mut scale = value.scale;
    if let Ok(mut coefficient) = i64::try_from(value.coefficient) {
        while scale > 0 && coefficient % 10 == 0 {
            coefficient /= 10;
            scale -= 1;
        }
        return Decimal {
            coefficient: coefficient.into(),
            scale,
        };
    }
    let mut coefficient = value.coefficient;
    while scale > 0 && coefficient % 10 == 0 {
        coefficient /= 10;
        scale -= 1;
    }
    Decimal { coefficient, scale }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_have_the_numbers_that_workbooks_give_them() {
        let both = [DateSystem::From1900, DateSystem::From1904];
        let known = [
            ("1900-01-01", 1, None),
            ("1900-02-28", 59, None),
            ("1900-03-01", 61, None),
            ("1904-01-01", 1462, Some(0)),
            ("2024-02-29", 45351, Some(43889)),
            ("9999-12-31", 2_958_465, Some(2_957_003)),
        ];
        for (text, from_1900, from_1904) in known {
            let day = Day::parse(text.as_bytes()).unwrap();
            assert_eq!(DateSystem::From1900.day(from_1900), Some(day), "{text}");
            if let Some(number) = from_1904 {
                assert_eq!(DateSystem::From1904.day(number), Some(day), "{text}");
            }
        }
        for system in both {
            let days = (0..3_000_000).filter_map(|number| Some((number, system.day(number)?)));
            let mut count = 0;
            for (number, day) in days {
                assert_eq!(system.number(day), number);
                count += 1;
            }
            assert!(count > 2_950_000);
            for outside in [-1, 3_000_000, i64::MIN, i64::MAX] {
                assert_eq!(system.day(outside), None);
            }
        }
        assert_eq!(DateSystem::From1900.day(0), None);
        assert_eq!(DateSystem::From1900.day(60), None);
    }

    #[test]
    fn a_number_is_written_without_zeros_after_its_last_place() {
        let written = |value: Cell<'_>| {
            let mut text = String::new();
            DateSystem::From1900.push_number(value, &mut text);
            text
        };
        let texts = [
            ("12.50", "12.5"),
            ("12.00", "12"),
            ("100", "100"),
            ("0.00", "0"),
            ("-0.010", "-0.01"),
            ("123456789012345678901.500", "123456789012345678901.5"),
        ];
        for (text, expected) in texts {
            let value = Decimal::parse(text).unwrap();
            assert_eq!(written(Cell::Decimal(value)), expected);
        }
        assert_eq!(written(Cell::Int64(-1200)), "-1200");
        let day = Day::parse(b"2024-02-29").unwrap();
        assert_eq!(written(Cell::Date(day)), "45351");
    }
}
