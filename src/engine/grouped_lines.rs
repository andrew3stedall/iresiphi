//! The lines of a grouped output, held until all of them are known and can be reduced.
//!
//! There is one for every line the output selects, so each takes little memory. The
//! values that lines of a group share are kept once for the group, and what the lines
//! differ in stands in shared lists instead of objects of their own.
use super::{reasons::Causes, status::Standing};
use crate::model::*;
use std::collections::{HashMap, hash_map::Entry};

/// The columns `output` groups by, in the order its key text has them.
pub(super) fn key_names(output: &Output) -> Vec<&str> {
    let mut names: Vec<&str> = output.group_by.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Lines and groups are numbered in the order they came. Positions fit `u32`, as those
/// of the records that lookups find do.
#[derive(Default)]
pub(super) struct GroupedLines {
    /// Values in each group's key, and inputs of each line.
    key_width: usize,
    measures: usize,
    /// The number of each group, by the canonical text of its key.
    numbers: HashMap<Box<str>, u32, ahash::RandomState>,
    /// The key values of each group, as its first line has them.
    keys: Vec<Value>,
    /// The group of each line.
    groups: Vec<u32>,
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

/// The groups in key order.
pub(super) struct Arranged {
    /// The number of each group.
    groups: Vec<u32>,
    /// Where the lines of each group start in `lines`, and where the last ones end.
    starts: Vec<usize>,
    /// Lines by group, in line order within each.
    lines: Vec<u32>,
}

impl GroupedLines {
    pub(super) fn new(output: &Output) -> Self {
        Self {
            key_width: key_names(output).len(),
            measures: output.aggregates.len(),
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
        let group = match self.numbers.get(self.text.as_str()) {
            Some(&group) => group,
            None => {
                let group = self.numbers.len() as u32;
                self.numbers.insert(self.text.as_str().into(), group);
                self.keys.extend(key.iter().map(|&value| value.clone()));
                group
            }
        };
        if !causes.is_empty() {
            self.causes.push((self.len() as u32, causes));
        }
        self.groups.push(group);
        self.records.push(record as u32);
        self.standings.push(standing);
        self.inputs.extend(inputs);
        Ok(())
    }

    /// Add the lines of `later`, which come after these.
    pub(super) fn append(&mut self, later: Self) {
        let mut texts = vec![Box::<str>::default(); later.numbers.len()];
        for (text, group) in later.numbers {
            texts[group as usize] = text;
        }
        let mut keys = later.keys.into_iter();
        let mut numbers = Vec::with_capacity(texts.len());
        for text in texts {
            let key = keys.by_ref().take(self.key_width);
            let next = self.numbers.len() as u32;
            numbers.push(match self.numbers.entry(text) {
                Entry::Occupied(known) => {
                    key.for_each(drop);
                    *known.get()
                }
                Entry::Vacant(new) => {
                    self.keys.extend(key);
                    *new.insert(next)
                }
            });
        }
        let before = self.len() as u32;
        let causes = later.causes.into_iter();
        self.causes
            .extend(causes.map(|(line, causes)| (before + line, causes)));
        let groups = later.groups.into_iter();
        self.groups
            .extend(groups.map(|group| numbers[group as usize]));
        self.records.extend(later.records);
        self.standings.extend(later.standings);
        self.inputs.extend(later.inputs);
    }

    /// Put the groups in key order. No line can be added afterwards: what finds the
    /// group of a new line is dropped.
    pub(super) fn arrange(&mut self) -> Arranged {
        let mut named: Vec<(Box<str>, u32)> =
            std::mem::take(&mut self.numbers).into_iter().collect();
        named.sort_unstable();
        let mut place = vec![0; named.len()];
        let groups: Vec<u32> = named.into_iter().map(|(_, group)| group).collect();
        for (nth, &group) in groups.iter().enumerate() {
            place[group as usize] = nth;
        }
        let of_line = std::mem::take(&mut self.groups);
        // Count the lines of each group, then put each line in its group's next slot.
        let mut starts = vec![0; groups.len() + 1];
        for &group in &of_line {
            starts[place[group as usize] + 1] += 1;
        }
        for nth in 0..groups.len() {
            starts[nth + 1] += starts[nth];
        }
        let mut next = starts.clone();
        let mut lines = vec![0; of_line.len()];
        for (line, group) in of_line.into_iter().enumerate() {
            let slot = &mut next[place[group as usize]];
            lines[*slot] = line as u32;
            *slot += 1;
        }
        Arranged {
            groups,
            starts,
            lines,
        }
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
        const NONE: &Causes = &Vec::new();
        match self.causes.binary_search_by_key(&line, |(line, _)| *line) {
            Ok(at) => &self.causes[at].1,
            Err(_) => NONE,
        }
    }
}

impl Arranged {
    /// The number of groups.
    pub(super) fn len(&self) -> usize {
        self.groups.len()
    }

    /// The number of the group that comes `nth`, and its lines.
    pub(super) fn at(&self, nth: usize) -> (u32, &[u32]) {
        let lines = self.starts[nth]..self.starts[nth + 1];
        (self.groups[nth], &self.lines[lines])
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
        let arranged = held.arrange();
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
                let mut part = lines();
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
        let mut second = lines();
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
            let mut part = GroupedLines::default();
            part.push(record, &[], Standing::Matched, vec![], vec![])
                .unwrap();
            all.append(part);
        }
        let arranged = all.arrange();
        assert_eq!(arranged.len(), 1);
        assert_eq!(arranged.at(0), (0, [0, 1, 2].as_slice()));
        assert!(all.key(0).is_empty());
    }
}
