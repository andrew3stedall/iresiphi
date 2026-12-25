//! The rows of an output that later outputs read. They stay in memory by column, counted
//! once toward `limits.retained_bytes`, until the last such output has read them.
use super::{
    by_column::{FinishedColumns, JoinedColumns, Notes},
    check, internal_error,
    status::RowStatus,
};
use crate::columns::{NOWHERE, Vector};
use crate::{
    model::*,
    parallel,
    record::{FieldMap, FieldNames},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{Arc, OnceLock, atomic::AtomicBool},
};

/// Every kept row of one output, in result order.
pub(super) struct FinishedRows<'a> {
    names: FieldNames,
    /// Rows that follow each other, with the position of the first.
    parts: Vec<(usize, FinishedColumns<'a>)>,
    rows: usize,
    /// What they count toward `limits.retained_bytes`.
    bytes: usize,
    /// All of them together, once an output reads them.
    joined: OnceLock<Option<JoinedColumns>>,
}

/// One kept row.
#[derive(Clone, Copy)]
pub(super) struct KeptRow<'r> {
    columns: &'r FinishedColumns<'r>,
    row: usize,
    pub(super) status: RowStatus,
    pub(super) reason: &'r Value,
}

impl KeptRow<'_> {
    pub(super) fn values(&self) -> FieldMap<Value> {
        self.columns.values(self.row)
    }

    pub(super) fn reference(&self) -> SourceReference {
        self.columns.reference(self.row)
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

    fn push(&mut self, rows: FinishedColumns<'a>) {
        if rows.len() > 0 {
            let first = self.rows;
            self.rows += rows.len();
            self.bytes += rows.bytes();
            self.parts.push((first, rows));
        }
    }

    pub(super) fn at(&self, index: usize) -> KeptRow<'_> {
        let after = self.parts.partition_point(|(first, _)| *first <= index);
        let (first, columns) = &self.parts[after - 1];
        let row = index - first;
        let note = columns.note(row);
        KeptRow {
            columns,
            row,
            status: note.status,
            reason: &note.reason,
        }
    }

    /// Every row in one table.
    pub(super) fn joined(&self) -> Result<&JoinedColumns> {
        let joined = self.joined.get_or_init(|| self.join());
        let joined = joined.as_ref();
        joined.ok_or_else(|| internal_error("the rows of an output do not fit one table"))
    }

    /// None when a column holds values of several types, or when there are more rows than
    /// positions.
    fn join(&self) -> Option<JoinedColumns> {
        if self.rows >= NOWHERE as usize {
            return None;
        }
        let mut columns = Vec::with_capacity(self.names.len());
        for at in 0..self.names.len() {
            let parts = self.parts.iter();
            let parts = parts.map(|(_, rows)| (rows.columns()[at].clone(), rows.len()));
            columns.push(Vector::join(parts.collect())?);
        }
        let mut notes = Notes::default();
        for (first, rows) in &self.parts {
            notes.append(rows.notes().clone(), *first);
        }
        Some(JoinedColumns {
            names: Arc::clone(&self.names),
            columns,
            rows: self.rows,
            notes,
        })
    }
}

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

    /// Keep the next rows of `output`, which a later output reads.
    pub(super) fn keep_columns(&mut self, output: &str, rows: FinishedColumns<'a>) -> Result<()> {
        let held = self.rows.get_mut(output).expect("a read output");
        let held = Arc::get_mut(held).expect("no output reads rows that are still added");
        let retained = self.retained.saturating_add(rows.bytes());
        if retained > self.limit {
            return Err(over_budget(output, retained, self.limit, held.len()));
        }
        self.retained = retained;
        held.push(rows);
        Ok(())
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

fn over_budget(output: &str, retained: usize, limit: usize, kept: usize) -> Error {
    Error::new(
        "RESOURCE_LIMIT",
        Phase::Execution,
        format!(
            "the rows of output {output}, kept for the outputs that read them, bring retained bytes to {retained}, more than limits.retained_bytes ({limit}); {kept} rows were kept"
        ),
    )
    .with_subject(format!("output:{output}"))
    .with_check("budget")
}
