//! The values that some rows have, as places in a column. A value that many records read
//! through a lookup is not copied for each of them: they share the column it stands in.
use super::building::Building;
use super::{Cell, Cells, Coefficients, Column, Day, Scales, TextCells, Texts, View};
use crate::model::ValueRef;
use crate::scalar::Decimal;
use std::borrow::Cow;
use std::sync::Arc;

/// No position.
pub(crate) const NOWHERE: u32 = u32::MAX;

/// One value for each of some rows.
#[derive(Debug, Clone)]
pub(crate) struct Vector {
    pub(crate) column: Arc<Column>,
    pub(crate) at: At,
}

/// Which value of its column each row has.
#[derive(Debug, Clone)]
pub(crate) enum At {
    /// Row `n` has the value `n` after this position.
    From(usize),
    /// Every row has the value at this position.
    One(usize),
    /// Row `n` has the value at the position that stands `n` after this place in the list,
    /// and none where that is [`NOWHERE`].
    Each(Arc<Vec<u32>>, usize),
}

/// Which of some values are missing. None when none is.
pub(crate) type Nulls = Option<Vec<bool>>;

impl Vector {
    /// The values of `column` one after another.
    pub(crate) fn of(column: Arc<Column>) -> Self {
        let at = At::From(0);
        Self { column, at }
    }

    /// `value` for every row. None when a column does not hold it.
    pub(crate) fn one(value: Cell<'_>) -> Option<Self> {
        let mut building = Building::default();
        building.push(value)?;
        Some(Self {
            column: Arc::new(building.finish()),
            at: At::One(0),
        })
    }

    /// The values at `positions`.
    pub(crate) fn through(column: Arc<Column>, positions: Arc<Vec<u32>>) -> Self {
        let at = At::Each(positions, 0);
        Self { column, at }
    }

    /// The same values from row `rows` on.
    pub(crate) fn after(&self, rows: usize) -> Self {
        let at = match &self.at {
            At::From(start) => At::From(start + rows),
            At::One(position) => At::One(*position),
            At::Each(positions, start) => At::Each(Arc::clone(positions), start + rows),
        };
        let column = Arc::clone(&self.column);
        Self { column, at }
    }

    /// The values of `rows` of these, none for one that is [`NOWHERE`].
    pub(crate) fn pick(&self, rows: &Arc<Vec<u32>>) -> Self {
        let each = |position: &dyn Fn(u32) -> u32| {
            let picked = rows.iter().map(|&row| match row {
                NOWHERE => NOWHERE,
                row => position(row),
            });
            At::Each(Arc::new(picked.collect()), 0)
        };
        let at = match &self.at {
            At::From(0) => At::Each(Arc::clone(rows), 0),
            At::From(start) => each(&|row| row + *start as u32),
            At::One(position) if !rows.contains(&NOWHERE) => At::One(*position),
            At::One(position) => each(&|_| *position as u32),
            At::Each(positions, start) => {
                let positions = &positions[*start..];
                each(&|row| positions[row as usize])
            }
        };
        let column = Arc::clone(&self.column);
        Self { column, at }
    }

    /// Where the value of `row` stands in the column. It may be missing there too.
    #[inline]
    pub(crate) fn position(&self, row: usize) -> Option<usize> {
        match &self.at {
            At::From(start) => Some(start + row),
            At::One(position) => Some(*position),
            At::Each(positions, start) => match positions[start + row] {
                NOWHERE => None,
                position => Some(position as usize),
            },
        }
    }

    /// Where the value of `row` stands in the column, when it has one.
    #[inline]
    pub(crate) fn present(&self, row: usize) -> Option<usize> {
        self.position(row).filter(|at| !self.column.is_null(*at))
    }

    #[inline]
    pub(crate) fn cell(&self, row: usize) -> Cell<'_> {
        self.position(row)
            .map_or(Cell::Null, |at| self.column.cell(at))
    }

    /// The date that `row` has. None when it has none.
    #[inline]
    pub(crate) fn day(&self, row: usize) -> Option<Day> {
        match &self.column.cells {
            Cells::Date(days) => self.present(row).map(|at| days[at]),
            _ => None,
        }
    }

    /// The value of `row`, whose text the column then holds.
    pub(crate) fn value(&self, row: usize) -> ValueRef<'_> {
        self.position(row)
            .map_or(ValueRef::Null, |at| self.column.value(at))
    }

    /// Whether every row has the same value.
    pub(crate) fn is_one(&self) -> bool {
        matches!(self.at, At::One(_))
    }

    /// Whether one of `rows` has no value.
    pub(crate) fn has_null(&self, rows: std::ops::Range<usize>) -> bool {
        match (&self.at, &self.column.nulls) {
            (At::From(_) | At::One(_), None) => false,
            (At::From(start), Some(nulls)) => {
                nulls[start + rows.start..start + rows.end].contains(&true)
            }
            _ => rows.into_iter().any(|row| self.present(row).is_none()),
        }
    }

    /// Which of the first `rows` rows have no value.
    pub(crate) fn nulls(&self, rows: usize) -> Nulls {
        let held = self.column.nulls.as_deref();
        let missing = match &self.at {
            At::From(start) => held?[*start..][..rows].to_vec(),
            At::One(position) => {
                return held
                    .is_some_and(|nulls| nulls[*position])
                    .then(|| vec![true; rows]);
            }
            At::Each(positions, start) => {
                let positions = positions[*start..][..rows].iter();
                match held {
                    None => positions.map(|&at| at == NOWHERE).collect(),
                    Some(nulls) => positions
                        .map(|&at| at == NOWHERE || nulls[at as usize])
                        .collect::<Vec<_>>(),
                }
            }
        };
        missing.contains(&true).then_some(missing)
    }

    /// Something of each of the first `rows` values, as `read` gives it by position. A row
    /// without a position has the default.
    #[inline]
    pub(super) fn gather<T: Copy + Default>(
        &self,
        rows: usize,
        read: impl Fn(usize) -> T,
    ) -> Vec<T> {
        match &self.at {
            At::From(start) => (*start..start + rows).map(read).collect(),
            At::One(position) => vec![read(*position); rows],
            At::Each(positions, start) => {
                let positions = positions[*start..][..rows].iter();
                positions
                    .map(|&at| match at {
                        NOWHERE => T::default(),
                        at => read(at as usize),
                    })
                    .collect()
            }
        }
    }

    /// The first `rows` of `all`, which are values of the column.
    pub(crate) fn values<'a, T: Copy + Default>(&self, rows: usize, all: &'a [T]) -> Cow<'a, [T]> {
        match self.at {
            At::From(start) => Cow::Borrowed(&all[start..][..rows]),
            _ => Cow::Owned(self.gather(rows, |at| all[at])),
        }
    }

    /// The first `rows` integers. None when the column holds something else. One that is
    /// missing has any value, as in the methods below.
    pub(crate) fn integers(&self, rows: usize) -> Option<Cow<'_, [i64]>> {
        match &self.column.cells {
            Cells::Int64(all) => Some(self.values(rows, all)),
            _ => None,
        }
    }

    pub(crate) fn booleans(&self, rows: usize) -> Option<Cow<'_, [bool]>> {
        match &self.column.cells {
            Cells::Boolean(all) => Some(self.values(rows, all)),
            _ => None,
        }
    }

    pub(crate) fn dates(&self, rows: usize) -> Option<Cow<'_, [Day]>> {
        match &self.column.cells {
            Cells::Date(all) => Some(self.values(rows, all)),
            _ => None,
        }
    }

    pub(crate) fn decimals(&self, rows: usize) -> Option<Vec<Decimal>> {
        let Cells::Decimal(all) = &self.column.cells else {
            return None;
        };
        let zero = Decimal {
            coefficient: 0,
            scale: 0,
        };
        Some(match (&self.at, &all.coefficients, &all.scales) {
            (At::From(start), Coefficients::Narrow(all), Scales::One(scale)) => {
                let all = all[*start..][..rows].iter();
                all.map(|&coefficient| Decimal {
                    coefficient: coefficient.into(),
                    scale: *scale,
                })
                .collect()
            }
            _ => (0..rows)
                .map(|row| self.position(row).map_or(zero, |at| all.at(at)))
                .collect(),
        })
    }

    pub(crate) fn texts(&self) -> Option<&Texts> {
        match &self.column.cells {
            Cells::String(all) => Some(all),
            _ => None,
        }
    }

    /// Where the text of each of the first `rows` rows stands in the buffer of `texts`, the
    /// column's own.
    pub(crate) fn views<'a>(&self, rows: usize, texts: &'a Texts) -> Cow<'a, [View]> {
        match &texts.cells {
            TextCells::Viewed(views) => self.values(rows, views),
            TextCells::Coded { codes, values } => {
                Cow::Owned(self.gather(rows, |at| values[codes[at] as usize]))
            }
        }
    }

    /// The values of `parts` one after another, each with how many rows it has. None when
    /// they are not of one type.
    pub(crate) fn join(parts: Vec<(Self, usize)>) -> Option<Self> {
        let parts: Vec<_> = parts.into_iter().filter(|(_, rows)| *rows > 0).collect();
        let Some((first, _)) = parts.first() else {
            let column = Column::calculated(Cells::Boolean(Vec::new()), None);
            return Some(Self::of(Arc::new(column)));
        };
        let mut before = 0;
        let continues = parts.iter().all(|(part, rows)| {
            let expected = before;
            before += rows;
            Arc::ptr_eq(&part.column, &first.column) && part.is_after(first, expected)
        });
        if continues {
            return Some(first.clone());
        }
        let rows: usize = parts.iter().map(|(_, rows)| rows).sum();
        if parts
            .iter()
            .all(|(part, _)| Arc::ptr_eq(&part.column, &first.column))
        {
            let mut positions = Vec::with_capacity(rows);
            for (part, rows) in &parts {
                match &part.at {
                    At::From(start) => {
                        positions.extend((*start..start + rows).map(|at| at as u32));
                    }
                    At::One(at) => positions.resize(positions.len() + rows, *at as u32),
                    At::Each(all, start) => {
                        positions.extend_from_slice(&all[*start..][..*rows]);
                    }
                }
            }
            let column = Arc::clone(&first.column);
            return Some(Self::through(column, Arc::new(positions)));
        }
        let joined = super::building::join(&parts, rows)?;
        Some(Self::of(Arc::new(joined)))
    }

    /// Whether these are the values of `first` from row `rows` on.
    fn is_after(&self, first: &Self, rows: usize) -> bool {
        match (&self.at, &first.at) {
            (At::From(own), At::From(start)) => *own == start + rows,
            (At::One(own), At::One(at)) => own == at,
            (At::Each(own, from), At::Each(all, start)) => {
                Arc::ptr_eq(own, all) && *from == start + rows
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(values: &[Option<i64>]) -> Arc<Column> {
        let nulls = values.iter().map(Option::is_none).collect();
        let values = values.iter().map(|value| value.unwrap_or(7)).collect();
        Arc::new(Column::calculated(Cells::Int64(values), Some(nulls)))
    }

    fn cells(vector: &Vector, rows: usize) -> Vec<Option<i64>> {
        let read = (0..rows).map(|row| match vector.cell(row) {
            Cell::Null => None,
            Cell::Int64(value) => Some(value),
            other => panic!("{other:?}"),
        });
        let read: Vec<_> = read.collect();
        let nulls = vector.nulls(rows);
        let integers = vector.integers(rows).unwrap();
        for (row, value) in read.iter().enumerate() {
            let missing = nulls.as_ref().is_some_and(|nulls| nulls[row]);
            assert_eq!(value.is_none(), missing);
            assert!(value.is_none_or(|value| integers[row] == value));
        }
        assert!(nulls.is_none_or(|nulls| nulls.contains(&true)));
        read
    }

    #[test]
    fn rows_read_the_values_at_their_positions() {
        let column = numbers(&[Some(1), None, Some(3), Some(4)]);
        let own = Vector::of(Arc::clone(&column));
        assert_eq!(cells(&own, 4), [Some(1), None, Some(3), Some(4)]);
        assert_eq!(cells(&own.after(2), 2), [Some(3), Some(4)]);
        let read = Vector::through(column, Arc::new(vec![3, NOWHERE, 1, 0]));
        assert_eq!(cells(&read, 4), [Some(4), None, None, Some(1)]);
        assert_eq!(cells(&read.after(3), 1), [Some(1)]);
        let rows = Arc::new(vec![3, NOWHERE, 0, 0]);
        assert_eq!(
            cells(&read.pick(&rows), 4),
            [Some(1), None, Some(4), Some(4)]
        );
        assert_eq!(
            cells(&own.pick(&rows), 4),
            [Some(4), None, Some(1), Some(1)]
        );
        let rest = own.after(1).pick(&Arc::new(vec![2, 1]));
        assert_eq!(cells(&rest, 2), [Some(4), Some(3)]);
        let one = Vector::one(Cell::Int64(9)).unwrap();
        assert_eq!(cells(&one.after(5), 3), [Some(9); 3]);
        assert_eq!(
            cells(&one.pick(&rows), 4),
            [Some(9), None, Some(9), Some(9)]
        );
        assert!(one.pick(&Arc::new(vec![4, 1])).is_one());
    }

    #[test]
    fn parts_join_without_a_copy_when_they_go_on() {
        let column = numbers(&[Some(1), None, Some(3), Some(4)]);
        let other = numbers(&[Some(5)]);
        let own = Vector::of(Arc::clone(&column));
        let read = Vector::through(column, Arc::new(vec![3, 2, NOWHERE, 0]));
        let one = Vector::one(Cell::Int64(9)).unwrap();
        for whole in [&own, &read, &one] {
            let parts = vec![
                (whole.after(0), 1),
                (one.clone(), 0),
                (whole.after(1), 2),
                (whole.after(3), 1),
            ];
            let joined = Vector::join(parts).unwrap();
            assert!(joined.is_after(whole, 0));
        }
        let joined = Vector::join(vec![(own.after(2), 2), (read.clone(), 4)]).unwrap();
        assert!(Arc::ptr_eq(&joined.column, &own.column));
        let expected = [Some(3), Some(4), Some(4), Some(3), None, Some(1)];
        assert_eq!(cells(&joined, 6), expected);
        let text = Vector::one(Cell::String("")).unwrap();
        assert!(Vector::join(vec![(read.clone(), 4), (text, 1)]).is_none());
        let joined = Vector::join(vec![(read, 4), (Vector::of(other), 1), (one, 2)]).unwrap();
        let expected = [Some(4), Some(3), None, Some(1), Some(5), Some(9), Some(9)];
        assert_eq!(cells(&joined, 7), expected);
    }
}
