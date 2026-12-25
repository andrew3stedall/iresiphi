//! The lines of a grouped output, held until all of them are known and can be reduced.
//!
//! There is one for every line the output selects, so each takes little memory. The
//! values that lines of a group share are kept once for the group, and what the lines
//! differ in stands in shared lists instead of objects of their own.
use super::{
    by_column::{ColumnLines, Note, Notes},
    key_groups::{Arranged, KeyGroups},
    reasons::{Causes, NO_CAUSES},
    status::Standing,
};
use crate::columns::{At, Building, Cell, Vector};
use crate::model::*;
use std::sync::Arc;

/// The columns `output` groups by, in the order its key text has them.
pub(super) fn key_names(output: &Output) -> Vec<&str> {
    let mut names: Vec<&str> = output.group_by.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Lines are numbered in the order they came. Positions fit `u32`, as those of the
/// records that lookups find do.
#[derive(Default)]
pub(super) struct GroupedLines {
    /// Values in each group's key, and inputs of each line.
    key_width: usize,
    measures: usize,
    /// The lines by the canonical text of their group's key.
    groups: KeyGroups,
    /// The key values of each group, as its first line has them.
    keys: Vec<Value>,
    /// The record each line was made from, by its position.
    records: Vec<u32>,
    standings: Vec<Standing>,
    /// Per line and measure: the line's input value, or `None` when the aggregate
    /// input predicate excluded the line from that measure.
    inputs: Vec<Option<Value>>,
    /// Why lines did not resolve, for those that say so, in line order.
    causes: Vec<(u32, Causes)>,
    /// The key text of the line being added.
    text: String,
}

impl GroupedLines {
    pub(super) fn new(output: &Output) -> Self {
        Self {
            key_width: key_names(output).len(),
            measures: output.aggregates.len(),
            ..Self::default()
        }
    }

    /// An empty part, which [`Self::append`] can join to this.
    pub(super) fn part(&self) -> Self {
        Self {
            key_width: self.key_width,
            measures: self.measures,
            groups: self.groups.part(),
            ..Self::default()
        }
    }

    /// The number of lines.
    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    /// Add the line made from the record at `record`. `key` has its values of
    /// [`key_names`], and `inputs` one for each measure.
    pub(super) fn push(
        &mut self,
        record: usize,
        key: &[&Value],
        standing: Standing,
        causes: Causes,
        inputs: Vec<Option<Value>>,
    ) -> Result<()> {
        debug_assert_eq!((key.len(), inputs.len()), (self.key_width, self.measures));
        self.text.clear();
        crate::scalar::write_key_with_nulls(&mut self.text, key.iter().copied())?;
        if self.groups.push(&self.text) {
            self.keys.extend(key.iter().map(|&value| value.clone()));
        }
        if !causes.is_empty() {
            self.causes.push((self.len() as u32, causes));
        }
        self.records.push(record as u32);
        self.standings.push(standing);
        self.inputs.extend(inputs);
        Ok(())
    }

    /// Add the lines of `later`, a [`Self::part`] of this, after these.
    pub(super) fn append(&mut self, mut later: Self) {
        for group in self.groups.append(later.groups) {
            let key = &mut later.keys[group * self.key_width..][..self.key_width];
            let taken = |value| std::mem::replace(value, Value::Null);
            self.keys.extend(key.iter_mut().map(taken));
        }
        let before = self.len() as u32;
        let causes = later.causes.into_iter();
        self.causes
            .extend(causes.map(|(line, causes)| (before + line, causes)));
        self.records.extend(later.records);
        self.standings.extend(later.standings);
        self.inputs.extend(later.inputs);
    }

    /// Put the groups in key order. No line can be added afterwards: what finds the
    /// group of a new line is dropped.
    pub(super) fn arrange(&mut self) -> Result<Arranged> {
        std::mem::take(&mut self.groups).arrange()
    }

    /// The key values of group number `group`, in the order of [`key_names`].
    pub(super) fn key(&self, group: u32) -> &[Value] {
        &self.keys[group as usize * self.key_width..][..self.key_width]
    }

    /// What `line` gives to a measure.
    pub(super) fn input(&self, line: u32, measure: usize) -> Option<&Value> {
        self.inputs[line as usize * self.measures + measure].as_ref()
    }

    pub(super) fn standing(&self, line: u32) -> Standing {
        self.standings[line as usize]
    }

    /// The position of the record `line` was made from.
    pub(super) fn record(&self, line: u32) -> usize {
        self.records[line as usize] as usize
    }

    /// Why `line` did not resolve.
    pub(super) fn causes(&self, line: u32) -> &Causes {
        match self.causes.binary_search_by_key(&line, |(line, _)| *line) {
            Ok(at) => &self.causes[at].1,
            Err(_) => NO_CAUSES,
        }
    }
}

/// The lines of a grouped output in the parts that workers made: by column, or one by one
/// where that was not possible.
#[derive(Default)]
pub(super) struct GroupedParts {
    parts: Vec<LinesPart>,
    lines: usize,
}

enum LinesPart {
    Lines(GroupedLines),
    Columns(ColumnLines),
}

impl GroupedParts {
    /// The number of lines.
    pub(super) fn len(&self) -> usize {
        self.lines
    }

    /// Add lines after these. They are a [`GroupedLines::part`] of the same lines as the
    /// others.
    pub(super) fn push(&mut self, lines: GroupedLines) {
        self.lines += lines.len();
        match self.parts.last_mut() {
            _ if lines.len() == 0 => {}
            Some(LinesPart::Lines(last)) => last.append(lines),
            _ => self.parts.push(LinesPart::Lines(lines)),
        }
    }

    /// Add the lines of `later` after these.
    pub(super) fn append(&mut self, later: Self) {
        for part in later.parts {
            match part {
                LinesPart::Lines(lines) => self.push(lines),
                LinesPart::Columns(lines) => self.push_columns(lines),
            }
        }
    }

    pub(super) fn push_columns(&mut self, lines: ColumnLines) {
        self.lines += lines.len();
        self.parts.push(LinesPart::Columns(lines));
    }

    /// Whether any of the lines are held by column.
    pub(super) fn has_columns(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, LinesPart::Columns(_)))
    }

    /// All of them by column. None when a column holds values of several types.
    pub(super) fn by_column(&self) -> Option<ColumnLines> {
        let made: Option<Vec<_>> = self
            .parts
            .iter()
            .map(|part| match part {
                LinesPart::Lines(lines) => lines.by_column().map(Some),
                LinesPart::Columns(_) => Some(None),
            })
            .collect();
        let made = made?;
        let parts = self.parts.iter().zip(&made);
        let parts: Vec<&ColumnLines> = parts
            .filter_map(|(part, made)| match part {
                LinesPart::Lines(_) => made.as_ref(),
                LinesPart::Columns(lines) => Some(lines),
            })
            .collect();
        ColumnLines::join(&parts)
    }

    /// All of them one by one. `none` has none of the lines.
    pub(super) fn into_lines(self, none: &GroupedLines) -> Result<GroupedLines> {
        let mut all = none.part();
        for part in self.parts {
            all.append(match part {
                LinesPart::Lines(lines) => lines,
                LinesPart::Columns(lines) => {
                    let mut own = all.part();
                    lines.push_to(0..lines.len(), &mut own)?;
                    own
                }
            });
        }
        Ok(all)
    }
}

impl GroupedLines {
    /// The same lines by column. None when a column holds values of several types.
    fn by_column(&self) -> Option<ColumnLines> {
        let rows = self.len();
        let of = |values: &mut dyn Iterator<Item = &Value>| {
            let mut building = Building::default();
            for value in values {
                building.push(Cell::of(value)?)?;
            }
            Some(Arc::new(building.finish()))
        };
        let groups = Arc::new(self.groups.items().to_vec());
        let keys = (0..self.key_width).map(|at| {
            let column = of(&mut self.keys.iter().skip(at).step_by(self.key_width))?;
            Some(Vector::through(column, Arc::clone(&groups)))
        });
        let inputs = (0..self.measures).map(|at| {
            let own = || self.inputs.iter().skip(at).step_by(self.measures);
            let column = of(&mut own().map(|input| input.as_ref().unwrap_or(&Value::Null)))?;
            let any = own().any(Option::is_none);
            Some((
                Vector::of(column),
                any.then(|| own().map(Option::is_none).collect()),
            ))
        });
        let mut notes = Notes::default();
        for (line, &standing) in self.standings.iter().enumerate() {
            if standing != Standing::Matched {
                let note = Note {
                    status: standing.into(),
                    reason: Value::Null,
                    causes: self.causes(line as u32).clone(),
                };
                notes.push(line, Arc::new(note));
            }
        }
        Some(ColumnLines::new(
            rows,
            keys.collect::<Option<_>>()?,
            inputs.collect::<Option<_>>()?,
            At::Each(Arc::new(self.records.clone()), 0),
            notes,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::reasons::Cause;

    fn text(value: &str) -> Value {
        Value::String {
            value: value.into(),
        }
    }

    fn decimal(value: &str) -> Value {
        Value::Decimal {
            value: value.into(),
        }
    }

    fn lines() -> GroupedLines {
        GroupedLines {
            key_width: 1,
            measures: 1,
            ..GroupedLines::default()
        }
    }

    fn push(to: &mut GroupedLines, record: usize, key: Value, cause: Option<&str>) {
        let causes: Causes = cause
            .map(|text| (Cause::Line(text.into()), 0))
            .into_iter()
            .collect();
        let standing = match causes.is_empty() {
            true => Standing::Matched,
            false => Standing::Unresolved,
        };
        let input = (record % 2 == 0).then(|| text(&record.to_string()));
        to.push(record, &[&key], standing, causes, vec![input])
            .unwrap();
    }

    /// Every group: its key, then the record, input and causes of each line.
    fn read(mut held: GroupedLines) -> Vec<(Value, Vec<(usize, bool, usize)>)> {
        let arranged = held.arrange().unwrap();
        (0..arranged.len())
            .map(|nth| {
                let (group, lines) = arranged.at(nth);
                let lines = lines.iter().map(|&line| {
                    let causes = held.causes(line).len();
                    assert_eq!(held.standing(line) == Standing::Unresolved, causes == 1);
                    let input = held.input(line, 0);
                    let record = held.record(line);
                    assert!(input.is_none_or(|input| *input == text(&record.to_string())));
                    (record, input.is_some(), causes)
                });
                (held.key(group)[0].clone(), lines.collect())
            })
            .collect()
    }

    #[test]
    fn chunks_give_the_same_groups_as_one_list() {
        let made = [
            (4, text("b"), None),
            (5, text("a"), Some("no rate")),
            (6, text("b"), Some("no rate")),
            (8, Value::Null, None),
            (9, text("a"), None),
            (10, text("c"), None),
            (12, text("b"), None),
        ];
        let mut whole = lines();
        for (record, key, cause) in &made {
            push(&mut whole, *record, key.clone(), *cause);
        }
        let expected = read(whole);
        assert_eq!(
            expected,
            [
                (Value::Null, vec![(8, true, 0)]),
                (text("a"), vec![(5, false, 1), (9, false, 0)]),
                (text("b"), vec![(4, true, 0), (6, true, 1), (12, true, 0)]),
                (text("c"), vec![(10, true, 0)]),
            ]
        );
        for size in 1..=made.len() {
            let mut joined = lines();
            for chunk in made.chunks(size) {
                let mut part = joined.part();
                for (record, key, cause) in chunk {
                    push(&mut part, *record, key.clone(), *cause);
                }
                joined.append(part);
            }
            assert_eq!(joined.len(), made.len());
            assert_eq!(read(joined), expected, "chunks of {size}");
        }
    }

    #[test]
    fn a_group_shows_its_key_as_its_first_line_has_it() {
        let mut first = lines();
        push(&mut first, 0, decimal("1.50"), None);
        let mut second = first.part();
        push(&mut second, 1, decimal("1.5"), None);
        first.append(second);
        push(&mut first, 2, decimal("1.500"), None);
        let groups = read(first);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, decimal("1.50"));
        assert_eq!(groups[0].1.len(), 3);
    }

    #[test]
    fn without_key_columns_every_line_is_in_one_group() {
        let mut all = GroupedLines::default();
        for record in 0..3 {
            let mut part = all.part();
            part.push(record, &[], Standing::Matched, vec![], vec![])
                .unwrap();
            all.append(part);
        }
        let arranged = all.arrange().unwrap();
        assert_eq!(arranged.len(), 1);
        assert_eq!(arranged.at(0), (0, [0, 1, 2].as_slice()));
        assert!(all.key(0).is_empty());
    }
}
