//! The rows of an output that later outputs read. They stay in memory, counted once
//! toward `limits.retained_bytes`, until the last such output has read them.
//!
//! There can be as many as the source has records, so they are kept as the key records
//! of a source are: one after another in shared buffers.
use super::{
    by_column::{FinishedColumns, JoinedColumns, Note, Notes},
    check, engine_error,
    reasons::{Causes, NO_CAUSES, text_bytes},
    status::RowStatus,
};
use crate::admission::string_size;
use crate::columns::{Building, Cell, NOWHERE, Vector};
use crate::{
    held::{KeyRecord, KeyTable},
    model::*,
    parallel,
    record::{FieldMap, FieldNames},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{Arc, OnceLock, atomic::AtomicBool},
};

/// One row of an output, after its final filter, ready to be kept.
pub(super) struct FinishedRow {
    /// Its columns and location, in the form of a key record.
    encoded: Vec<u8>,
    status: RowStatus,
    reason: Value,
    causes: Causes,
    /// The output, and the record or group the row was made from.
    reference: SourceReference,
    bytes: usize,
}

impl FinishedRow {
    /// `row` holds at least the columns in `names`, and its `_reason`.
    pub(super) fn new(
        names: &FieldNames,
        row: &BTreeMap<String, Value>,
        status: RowStatus,
        causes: Causes,
        reference: SourceReference,
    ) -> Result<Self> {
        let columns = names
            .iter()
            .map(|name| row.get(name).unwrap_or(&Value::Null));
        let values = FieldMap::from_values(names.clone(), columns.clone().collect());
        let reason = row["_reason"].clone();
        let bytes =
            crate::admission::serialized_size(&(&values, status, &reason, &reference.location))
                .map_err(engine_error)?
                + text_bytes(&causes);
        let mut encoded = Vec::new();
        let columns = columns.map(ValueRef::from);
        crate::spill::encode_key_values(&mut encoded, columns, &reference.location);
        Ok(Self {
            encoded,
            status,
            reason,
            causes,
            reference,
            bytes,
        })
    }
}

/// Every kept row of one output, in result order.
pub(super) struct FinishedRows<'a> {
    names: FieldNames,
    /// Rows that follow each other, with the position of the first.
    parts: Vec<(usize, Part<'a>)>,
    rows: usize,
    /// What they count toward `limits.retained_bytes`.
    bytes: usize,
    /// All of them by column, once an output reads them that way.
    joined: OnceLock<Option<JoinedColumns>>,
}

enum Part<'a> {
    Records(KeptRecords),
    Columns(FinishedColumns<'a>),
}

/// Rows held one after another.
struct KeptRecords {
    records: KeyTable,
    statuses: Vec<RowStatus>,
    /// The `_reason` and the causes of the rows that have any, by position.
    reasons: Vec<(usize, Value, Causes)>,
}

/// One kept row.
#[derive(Clone, Copy)]
pub(super) struct KeptRow<'r> {
    place: Place<'r>,
    pub(super) status: RowStatus,
    pub(super) reason: &'r Value,
    pub(super) causes: &'r Causes,
}

#[derive(Clone, Copy)]
enum Place<'r> {
    Record(KeyRecord<'r>),
    /// A row of these.
    Columns(&'r FinishedColumns<'r>, usize),
}

impl KeptRow<'_> {
    /// The value of column `name`.
    pub(super) fn value(&self, name: &str) -> Value {
        match self.place {
            Place::Record(record) => record.value(name).to_value(),
            Place::Columns(columns, row) => columns.value(row, name),
        }
    }

    pub(super) fn values(&self) -> FieldMap<Value> {
        match self.place {
            Place::Record(record) => record.to_fields(),
            Place::Columns(columns, row) => columns.values(row),
        }
    }

    pub(super) fn reference(&self) -> SourceReference {
        match self.place {
            Place::Record(record) => record.reference(),
            Place::Columns(columns, row) => columns.reference(row),
        }
    }

    pub(super) fn location(&self) -> String {
        match self.place {
            Place::Record(record) => record.location().to_owned(),
            Place::Columns(columns, row) => columns.location(row),
        }
    }
}

impl KeptRecords {
    fn push(&mut self, row: FinishedRow) -> Result<()> {
        if row.reason != Value::Null || !row.causes.is_empty() {
            let at = self.statuses.len();
            self.reasons.push((at, row.reason, row.causes));
        }
        self.records.push(&row.encoded, &row.reference)?;
        self.statuses.push(row.status);
        Ok(())
    }

    fn at(&self, index: usize) -> KeptRow<'_> {
        let found = self.reasons.binary_search_by_key(&index, |(at, ..)| *at);
        let (reason, causes) = match found {
            Ok(at) => (&self.reasons[at].1, &self.reasons[at].2),
            Err(_) => (&Value::Null, NO_CAUSES),
        };
        KeptRow {
            place: Place::Record(self.records.at(index)),
            status: self.statuses[index],
            reason,
            causes,
        }
    }

    /// The values of column `name`. None when they have no one type.
    fn column(&self, name: &str) -> Option<Vector> {
        let mut building = Building::default();
        for index in 0..self.records.len() {
            building.push(Cell::of(self.records.at(index).value(name))?)?;
        }
        Some(Vector::of(Arc::new(building.finish())))
    }

    fn notes(&self) -> Notes {
        let mut notes = Notes::default();
        for (index, &status) in self.statuses.iter().enumerate() {
            let KeptRow { reason, causes, .. } = self.at(index);
            if status != RowStatus::Matched || *reason != Value::Null || !causes.is_empty() {
                let (reason, causes) = (reason.clone(), causes.clone());
                let note = Note {
                    status,
                    reason,
                    causes,
                };
                notes.push(index, Arc::new(note));
            }
        }
        notes
    }
}

impl<'a> FinishedRows<'a> {
    fn new(names: FieldNames) -> Self {
        Self {
            names,
            parts: Vec::new(),
            rows: 0,
            bytes: 0,
            joined: OnceLock::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows
    }

    fn push(&mut self, row: FinishedRow) -> Result<()> {
        if !matches!(self.parts.last(), Some((_, Part::Records(_)))) {
            let records = KeptRecords {
                records: KeyTable::new(Arc::clone(&self.names)),
                statuses: Vec::new(),
                reasons: Vec::new(),
            };
            self.parts.push((self.rows, Part::Records(records)));
        }
        let bytes = row.bytes;
        if let Some((_, Part::Records(records))) = self.parts.last_mut() {
            records.push(row)?;
        }
        self.rows += 1;
        self.bytes += bytes;
        Ok(())
    }

    fn push_columns(&mut self, rows: FinishedColumns<'a>) {
        if rows.len() > 0 {
            let first = self.rows;
            self.rows += rows.len();
            self.bytes += rows.bytes();
            self.parts.push((first, Part::Columns(rows)));
        }
    }

    pub(super) fn at(&self, index: usize) -> KeptRow<'_> {
        let after = self.parts.partition_point(|(first, _)| *first <= index);
        let (first, part) = &self.parts[after - 1];
        let row = index - first;
        match part {
            Part::Records(records) => records.at(row),
            Part::Columns(columns) => {
                let note = columns.note(row);
                KeptRow {
                    place: Place::Columns(columns, row),
                    status: note.status,
                    reason: &note.reason,
                    causes: &note.causes,
                }
            }
        }
    }

    /// The size that the locations of the rows have as JSON strings together.
    pub(super) fn location_sizes(&self, rows: Range<usize>) -> usize {
        let mut size = 0;
        for (first, part) in &self.parts {
            let of = |len: usize| {
                let inside = |at: usize| at.saturating_sub(*first).min(len);
                inside(rows.start)..inside(rows.end)
            };
            size += match part {
                Part::Columns(columns) => match of(columns.len()) {
                    own if own.is_empty() => 0,
                    own => columns.location_sizes(own),
                },
                Part::Records(records) => {
                    let own = of(records.records.len());
                    let own = own.map(|row| records.records.at(row));
                    own.map(|record| string_size(record.location()) as usize)
                        .sum()
                }
            };
        }
        size
    }

    /// Every row by column. None when a column holds values of several types, or when there
    /// are more rows than positions.
    pub(super) fn by_column(&self) -> Option<&JoinedColumns> {
        let joined = self.joined.get_or_init(|| {
            if self.rows >= NOWHERE as usize {
                return None;
            }
            let mut columns = Vec::with_capacity(self.names.len());
            for (at, name) in self.names.iter().enumerate() {
                let parts = self.parts.iter().map(|(_, part)| match part {
                    Part::Columns(rows) => Some((rows.columns()[at].clone(), rows.len())),
                    Part::Records(rows) => Some((rows.column(name)?, rows.records.len())),
                });
                columns.push(Vector::join(parts.collect::<Option<_>>()?)?);
            }
            let mut notes = Notes::default();
            for (first, part) in &self.parts {
                let own = match part {
                    Part::Columns(rows) => rows.notes().clone(),
                    Part::Records(rows) => rows.notes(),
                };
                notes.append(own, *first);
            }
            Some(JoinedColumns {
                names: Arc::clone(&self.names),
                columns,
                rows: self.rows,
                notes,
            })
        });
        joined.as_ref()
    }
}

/// Rows one worker reads at a time, one after another.
pub(super) const ROWS_PER_JOB: usize = 1024;

/// `rows` in parts of `size` rows, but for the first and the last. The same rows of any
/// larger multiple are cut at the same places.
pub(super) fn cut(rows: Range<usize>, size: usize) -> impl Iterator<Item = Range<usize>> {
    let end = rows.end;
    let starts = (rows.start - rows.start % size..end).step_by(size);
    starts.map(move |start| start.max(rows.start)..end.min(start + size))
}

/// Make something of every one of `rows`, a part of `size` at a time, and give it to `take`
/// in row order.
pub(super) fn in_parts<T: Send>(
    rows: Range<usize>,
    size: usize,
    cancel: &AtomicBool,
    make: impl Fn(Range<usize>) -> Result<T> + Sync,
    mut take: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    let threads = match rows.len() > size {
        true => parallel::workers(),
        false => 1,
    };
    parallel::ordered(
        threads,
        |rows| {
            check(cancel)?;
            make(rows)
        },
        |submit| cut(rows, size).try_for_each(submit),
        |made| take(made?),
    )
}

/// The rows at `range` among those of `tables`, which continue each other, each with the
/// table it is in.
pub(super) fn rows_at<'r>(
    tables: &'r [Arc<FinishedRows<'_>>],
    range: Range<usize>,
) -> impl Iterator<Item = (usize, KeptRow<'r>)> {
    let mut before = 0;
    tables.iter().enumerate().flat_map(move |(nth, rows)| {
        let inside = |at: usize| at.saturating_sub(before).min(rows.len());
        let part = inside(range.start)..inside(range.end);
        before += rows.len();
        part.map(move |at| (nth, rows.at(at)))
    })
}

/// The finished rows that later outputs still have to read.
pub(super) struct Finished<'a> {
    /// The outputs left to read each output.
    readers: BTreeMap<&'a str, usize>,
    names: BTreeMap<&'a str, FieldNames>,
    /// Shared with the output that reads them, whose own rows are added meanwhile.
    rows: BTreeMap<&'a str, Arc<FinishedRows<'a>>>,
    limit: usize,
    /// Everything this run retains: source records, allocation entries and rows.
    pub(super) retained: usize,
}

impl<'a> Finished<'a> {
    pub(super) fn new(recipe: &'a Recipe, retained: usize, policy: &Policy) -> Self {
        let mut readers = BTreeMap::new();
        for output in &recipe.outputs {
            for read in output.read_outputs(recipe) {
                *readers.entry(read).or_default() += 1;
            }
        }
        let names: BTreeMap<&str, FieldNames> = readers
            .keys()
            .map(|id| {
                let output = recipe.output(id).expect("read output");
                let columns: BTreeSet<&str> = crate::validation::finished_columns(output)
                    .into_iter()
                    .collect();
                let names = columns.into_iter().map(str::to_owned).collect();
                (*id, Arc::new(names))
            })
            .collect();
        let rows = names
            .iter()
            .map(|(id, names)| (*id, Arc::new(FinishedRows::new(names.clone()))))
            .collect();
        Self {
            readers,
            names,
            rows,
            limit: policy.limits.retained_bytes,
            retained,
        }
    }

    /// The columns to keep of `output`'s rows, when a later output reads them.
    pub(super) fn names(&self, output: &str) -> Option<FieldNames> {
        self.names.get(output).cloned()
    }

    /// The rows of `output`, once it is finished.
    pub(super) fn rows(&self, output: &str) -> Arc<FinishedRows<'a>> {
        self.rows[output].clone()
    }

    /// What more the run may retain.
    pub(super) fn budget(&self) -> usize {
        self.limit.saturating_sub(self.retained)
    }

    /// Keep the next rows of `output`, which a later output reads, when [`Self::budget`]
    /// has room for them.
    pub(super) fn keep_columns(&mut self, output: &str, rows: FinishedColumns<'a>) {
        debug_assert!(rows.bytes() <= self.budget());
        self.retained += rows.bytes();
        let held = self.rows.get_mut(output).expect("a read output");
        let held = Arc::get_mut(held).expect("no output reads rows that are still added");
        held.push_columns(rows);
    }

    /// Keep the next row of `output`, which a later output reads.
    pub(super) fn keep(&mut self, output: &str, row: FinishedRow) -> Result<()> {
        let rows = self.rows.get_mut(output).expect("a read output");
        let rows = Arc::get_mut(rows).expect("no output reads rows that are still added");
        let retained = self.retained.saturating_add(row.bytes);
        if retained > self.limit {
            return Err(Error::new(
                "RESOURCE_LIMIT",
                Phase::Execution,
                format!(
                    "the rows of output {output}, kept for the outputs that read them, bring retained bytes to {retained}, more than limits.retained_bytes ({}); {} rows were kept",
                    self.limit,
                    rows.len()
                ),
            )
            .with_subject(format!("output:{output}"))
            .with_check("budget"));
        }
        self.retained = retained;
        rows.push(row)
    }

    /// Drop the rows of `output` once its last reader has finished.
    pub(super) fn read_by_one(&mut self, output: &str) {
        let left = self.readers.get_mut(output).expect("a read output");
        *left -= 1;
        if *left == 0 {
            let rows = self.rows.remove(output).expect("rows left to read");
            self.retained -= rows.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::reasons::Cause;

    fn text(value: String) -> Value {
        Value::String {
            value: value.into(),
        }
    }

    /// What is read of a kept row is what it was made from, whether it has a reason,
    /// only causes or neither, and whichever record it came from.
    #[test]
    fn a_kept_row_reads_as_the_row_it_was_made_from() {
        let names: FieldNames = Arc::new(["amount", "missing", "name"].map(String::from).into());
        let mut kept = FinishedRows::new(names.clone());
        let mut expected = Vec::new();
        for i in 0..3000 {
            let amount = Value::Decimal {
                value: format!("{i}.50").into(),
            };
            let name = text(format!("Größe \"{i}\"").repeat(1 + i % 5));
            let reason = match i % 7 {
                0 => text(format!("no rate {i}")),
                _ => Value::Null,
            };
            let causes: Causes = match i % 14 {
                0 | 3 => vec![(Cause::Line(format!("cause {i}").into()), i)],
                _ => vec![],
            };
            let status = match i % 7 {
                0 => RowStatus::Unmatched,
                _ => RowStatus::Matched,
            };
            let reference = SourceReference {
                source: format!("part {}", i / 1100).into(),
                binding: "binding".into(),
                fingerprint: "file".into(),
                location: format!("record:{i}"),
            };
            let row = BTreeMap::from([
                ("amount".to_string(), amount.clone()),
                ("name".to_string(), name.clone()),
                ("not kept".to_string(), Value::Null),
                ("_reason".to_string(), reason.clone()),
            ]);
            let row =
                FinishedRow::new(&names, &row, status, causes.clone(), reference.clone()).unwrap();
            kept.push(row).unwrap();
            let values = vec![amount, Value::Null, name];
            expected.push((values, status, reason, causes, reference));
        }
        assert_eq!(kept.len(), expected.len());
        for (i, (values, status, reason, causes, reference)) in expected.iter().enumerate() {
            let row = kept.at(i);
            assert!(row.values().keys().eq(names.iter()));
            assert!(row.values().values().eq(values));
            assert!(row.status == *status && row.causes == causes);
            assert_eq!(row.reason, reason);
            assert_eq!(row.reference(), *reference);
        }
        let name = |i: usize| kept.at(i).value("name");
        assert!(
            (0..kept.len())
                .map(name)
                .eq(expected.into_iter().map(|e| e.0[2].clone()))
        );
    }

    #[test]
    fn rows_are_read_across_the_tables_they_are_in() {
        let names: FieldNames = Arc::new(vec!["n".to_string()]);
        let table = |numbers: Range<usize>| {
            let mut rows = FinishedRows::new(names.clone());
            for n in numbers {
                let row = [("n", n.to_string()), ("_reason", String::new())];
                let row = row.map(|(name, value)| (name.to_string(), text(value)));
                let reference = SourceReference {
                    source: "s".into(),
                    binding: "b".into(),
                    fingerprint: "f".into(),
                    location: n.to_string(),
                };
                let status = RowStatus::Matched;
                let row = FinishedRow::new(&names, &row.into(), status, vec![], reference);
                rows.push(row.unwrap()).unwrap();
            }
            Arc::new(rows)
        };
        let tables = [
            table(0..0),
            table(0..3),
            table(3..3),
            table(3..4),
            table(4..9),
        ];
        let of = |n| [1, 1, 1, 3, 4, 4, 4, 4, 4][n];
        for start in 0..=9 {
            for end in start..=9 {
                let read = rows_at(&tables, start..end).map(|(table, row)| (table, row.value("n")));
                let expected = (start..end).map(|n| (of(n), text(n.to_string())));
                assert!(read.eq(expected), "{start}..{end}");
            }
        }
    }
}
