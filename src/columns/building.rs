//! Make a column of calculated values, one value at a time or by joining others.
use super::texts::{Arena, append};
use super::vectors::{At, Vector};
use super::{Cell, Cells, Coefficients, Column, Day, Decimals, Scales, TextCells, Texts, View};
use crate::scalar::Decimal;
use std::sync::Arc;

/// A column that grows. Its first value decides the type of all.
#[derive(Debug, Default)]
pub(crate) struct Building {
    cells: Growing,
    /// Empty until a value is missing.
    nulls: Vec<bool>,
    rows: usize,
}

#[derive(Debug, Default)]
enum Growing {
    /// Every value so far is missing.
    #[default]
    Nothing,
    Boolean(Vec<bool>),
    Int64(Vec<i64>),
    Decimal(GrowingDecimals),
    Date(Vec<Day>),
    String(GrowingTexts),
    Timestamp(GrowingTexts),
}

/// Texts one after another in a buffer, and where each stands.
#[derive(Debug, Default)]
pub(crate) struct GrowingTexts {
    bytes: Vec<u8>,
    views: Vec<View>,
}

impl GrowingTexts {
    pub(crate) fn push(&mut self, text: &str) -> Option<()> {
        self.views.push(append(&mut self.bytes, text.as_bytes())?);
        Some(())
    }

    pub(crate) fn finish(self) -> Texts {
        Texts {
            arena: Arc::new(Arena::new(self.bytes)),
            cells: TextCells::Viewed(self.views),
        }
    }
}

#[derive(Debug)]
pub(crate) struct GrowingDecimals(Decimals);

impl Default for GrowingDecimals {
    fn default() -> Self {
        Self(Decimals {
            coefficients: Coefficients::Narrow(Vec::new()),
            scales: Scales::One(0),
        })
    }
}

impl GrowingDecimals {
    #[inline]
    pub(crate) fn push(&mut self, value: Decimal) {
        let Decimals {
            coefficients,
            scales,
        } = &mut self.0;
        let count = match coefficients {
            Coefficients::Narrow(all) => all.len(),
            Coefficients::Wide(all) => all.len(),
        };
        match scales {
            Scales::One(scale) if *scale == value.scale => {}
            // Nothing before it had a scale that matters.
            Scales::One(scale) if count == 0 => *scale = value.scale,
            Scales::One(scale) => {
                let mut each = vec![*scale; count];
                each.push(value.scale);
                *scales = Scales::Each(each);
            }
            Scales::Each(each) => each.push(value.scale),
        }
        match coefficients {
            Coefficients::Narrow(all) => match i64::try_from(value.coefficient) {
                Ok(narrow) => all.push(narrow),
                Err(_) => {
                    let mut wide: Vec<_> = all.iter().copied().map(i128::from).collect();
                    wide.push(value.coefficient);
                    *coefficients = Coefficients::Wide(wide);
                }
            },
            Coefficients::Wide(all) => all.push(value.coefficient),
        }
    }

    /// Add a value that is missing, whose scale is that of the others.
    pub(crate) fn push_missing(&mut self) {
        let scale = match &self.0.scales {
            Scales::One(scale) => *scale,
            Scales::Each(_) => 0,
        };
        self.push(Decimal {
            coefficient: 0,
            scale,
        });
    }

    pub(crate) fn finish(self) -> Decimals {
        self.0
    }
}

impl Building {
    /// Add `value`. None when it is not of the type of the others, or when it is a text that
    /// is too long.
    #[inline]
    pub(crate) fn push(&mut self, value: Cell<'_>) -> Option<()> {
        if value.is_null() {
            self.push_missing();
            return Some(());
        }
        if matches!(self.cells, Growing::Nothing) {
            self.begin(value);
        }
        match (&mut self.cells, value) {
            (Growing::Boolean(all), Cell::Boolean(value)) => all.push(value),
            (Growing::Int64(all), Cell::Int64(value)) => all.push(value),
            (Growing::Decimal(all), Cell::Decimal(value)) => all.push(value),
            (Growing::Date(all), Cell::Date(value)) => all.push(value),
            (Growing::String(all), Cell::String(value))
            | (Growing::Timestamp(all), Cell::Timestamp(value)) => all.push(value)?,
            _ => return None,
        }
        if !self.nulls.is_empty() {
            self.nulls.push(false);
        }
        self.rows += 1;
        Some(())
    }

    /// Take the type of `value`, the first that is not missing.
    #[cold]
    fn begin(&mut self, value: Cell<'_>) {
        let missing = self.rows;
        let texts = || GrowingTexts {
            bytes: Vec::new(),
            views: vec![View::default(); missing],
        };
        self.cells = match value {
            Cell::Null => return,
            Cell::Boolean(_) => Growing::Boolean(vec![false; missing]),
            Cell::Int64(_) => Growing::Int64(vec![0; missing]),
            Cell::Decimal(value) => {
                let mut all = GrowingDecimals::default();
                if let Scales::One(scale) = &mut all.0.scales {
                    *scale = value.scale;
                }
                all.0.coefficients = Coefficients::Narrow(vec![0; missing]);
                Growing::Decimal(all)
            }
            Cell::Date(_) => Growing::Date(vec![Day::default(); missing]),
            Cell::String(_) => Growing::String(texts()),
            Cell::Timestamp(_) => Growing::Timestamp(texts()),
        };
    }

    fn push_missing(&mut self) {
        if self.nulls.is_empty() {
            self.nulls = vec![false; self.rows];
        }
        match &mut self.cells {
            Growing::Nothing => {}
            Growing::Boolean(all) => all.push(false),
            Growing::Int64(all) => all.push(0),
            Growing::Decimal(all) => all.push_missing(),
            Growing::Date(all) => all.push(Day::default()),
            Growing::String(all) | Growing::Timestamp(all) => all.views.push(View::default()),
        }
        self.nulls.push(true);
        self.rows += 1;
    }

    pub(crate) fn finish(self) -> Column {
        let cells = match self.cells {
            // No value says what the type is, and nothing reads one.
            Growing::Nothing => Cells::Boolean(vec![false; self.rows]),
            Growing::Boolean(all) => Cells::Boolean(all),
            Growing::Int64(all) => Cells::Int64(all),
            Growing::Decimal(all) => Cells::Decimal(all.finish()),
            Growing::Date(all) => Cells::Date(all),
            Growing::String(all) => Cells::String(all.finish()),
            Growing::Timestamp(all) => Cells::Timestamp(all.finish()),
        };
        Column::calculated(cells, (!self.nulls.is_empty()).then_some(self.nulls))
    }
}

/// The values of `parts` one after another, `rows` in all. None when they are not of one
/// type.
pub(super) fn join(parts: &[(Vector, usize)], rows: usize) -> Option<Column> {
    let whole =
        |part: &Vector, rows: usize| matches!(part.at, At::From(0)) && part.column.len() == rows;
    // Integers, the most common, are copied as they are.
    let integers = |(part, rows): &(Vector, usize)| {
        whole(part, *rows) && matches!(part.column.cells, Cells::Int64(_))
    };
    if parts.iter().all(integers) {
        let mut all = Vec::with_capacity(rows);
        let missing = parts.iter().any(|(part, _)| part.column.nulls.is_some());
        let mut nulls = Vec::with_capacity(if missing { rows } else { 0 });
        for (part, rows) in parts {
            if let Cells::Int64(own) = &part.column.cells {
                all.extend_from_slice(own);
            }
            match &part.column.nulls {
                Some(own) => nulls.extend_from_slice(own),
                None if missing => nulls.resize(nulls.len() + rows, false),
                None => {}
            }
        }
        let nulls = missing.then_some(nulls);
        return Some(Column::calculated(Cells::Int64(all), nulls));
    }
    let mut building = Building::default();
    for (part, rows) in parts {
        for row in 0..*rows {
            building.push(part.cell(row))?;
        }
    }
    Some(building.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(column: &Column) -> Vec<Cell<'_>> {
        (0..column.len()).map(|at| column.cell(at)).collect()
    }

    fn decimal(coefficient: i128, scale: u8) -> Cell<'static> {
        Cell::Decimal(Decimal { coefficient, scale })
    }

    #[test]
    fn a_column_holds_what_was_added() {
        let day = Day::parse(b"2024-02-29").unwrap();
        let columns: [&[Cell<'_>]; 8] = [
            &[],
            &[Cell::Null, Cell::Null],
            &[Cell::Null, Cell::Int64(4), Cell::Null, Cell::Int64(-1)],
            &[Cell::Boolean(true), Cell::Null, Cell::Boolean(false)],
            &[Cell::Date(day), Cell::Null],
            &[Cell::Null, Cell::String(""), Cell::String("ü"), Cell::Null],
            &[Cell::Timestamp("2024-01-01T00:00:00Z")],
            &[
                Cell::Null,
                decimal(5, 1),
                Cell::Null,
                decimal(7, 1),
                decimal(1, 0),
                Cell::Null,
                decimal(i128::MAX / 5, 3),
                Cell::Null,
                decimal(-3, 2),
            ],
        ];
        for cells in columns {
            let mut building = Building::default();
            cells.iter().for_each(|cell| building.push(*cell).unwrap());
            assert_eq!(building.rows, cells.len());
            assert_eq!(read(&building.finish()), cells);
        }
    }

    #[test]
    fn decimals_of_one_scale_have_one() {
        let mut building = Building::default();
        for cell in [Cell::Null, decimal(5, 2), Cell::Null, decimal(6, 2)] {
            building.push(cell).unwrap();
        }
        let Cells::Decimal(all) = building.finish().cells else {
            panic!("decimals")
        };
        assert_eq!(all.scales, Scales::One(2));
        assert!(matches!(all.coefficients, Coefficients::Narrow(_)));
    }

    #[test]
    fn a_value_of_another_type_is_refused() {
        let mut building = Building::default();
        building.push(Cell::Null).unwrap();
        building.push(Cell::Int64(1)).unwrap();
        assert_eq!(building.push(Cell::String("1")), None);
        assert_eq!(building.push(decimal(1, 0)), None);
    }
}
