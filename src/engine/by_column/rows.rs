//! Calculate by column what an output makes of the finished rows of another: the lines of
//! its groups, or a row of its own for each.
use super::super::grouped_lines::key_names;
use super::details::for_each_marked;
use super::expressions::{Expressions, Found};
use super::finished::{FinishedColumns, JoinedColumns, Origin};
use super::lines::{ColumnLines, MadeRows};
use crate::columns::calculate::is_true;
use crate::columns::{At, Cell, Nulls, Vector};
use crate::engine::expressions::features;
use crate::model::*;
use crate::record::FieldNames;
use std::collections::BTreeMap;
use std::ops::Range;

/// What calculating the columns of one output needs, beside the rows it reads.
pub(in crate::engine) struct RowPlan<'a> {
    output: &'a Output,
    features: BTreeMap<&'a str, &'a Expr>,
    /// The columns of the groups' keys.
    names: Vec<&'a str>,
}

/// Some rows of an output that follow each other, and the same for a later one.
pub(in crate::engine) struct OwnRows<'a> {
    pub(in crate::engine) rows: MadeRows,
    pub(in crate::engine) kept: Option<FinishedColumns<'a>>,
}

/// Rows of a table that are read together.
struct ReadRows<'r> {
    table: &'r JoinedColumns,
    rows: Range<usize>,
}

impl<'a> RowPlan<'a> {
    pub(in crate::engine) fn new(recipe: &'a Recipe, output: &'a Output) -> Self {
        Self {
            output,
            features: features(recipe),
            names: key_names(output),
        }
    }

    /// What the rows of `table` at `rows` give to their groups. None when one of them fails.
    pub(in crate::engine) fn lines(
        &self,
        table: &JoinedColumns,
        rows: Range<usize>,
    ) -> Option<ColumnLines> {
        let count = rows.len();
        let first = rows.start;
        let read = ReadRows { table, rows };
        let mut own = self.columns(&read)?;
        let notes = table.notes.slice(read.rows.clone());
        let (statuses, reasons) = notes.columns(count);
        own.insert("_status", statuses);
        own.insert("_reason", reasons);
        let mut inputs = Vec::with_capacity(self.output.aggregates.len());
        for measure in &self.output.aggregates {
            let left_out: Nulls = match &measure.filter {
                Some(filter) => {
                    let Found { values, failed } = self.evaluate(filter, &read, &own)?;
                    if failed.is_some() {
                        return None;
                    }
                    let mut left_out = is_true(&values, count)?;
                    left_out.iter_mut().for_each(|kept| *kept = !*kept);
                    left_out.contains(&true).then_some(left_out)
                }
                None => None,
            };
            // An input that the filter leaves out cannot fail the run.
            let Found { values, failed } = self.evaluate(&measure.expr, &read, &own)?;
            let mut fails = false;
            for_each_marked(&failed, |row| {
                fails |= left_out.as_ref().is_none_or(|left_out| !left_out[row]);
            });
            if fails {
                return None;
            }
            inputs.push((values, left_out));
        }
        let keys = self.names.iter().map(|name| own.get(name).cloned());
        Some(ColumnLines::new(
            count,
            keys.collect::<Option<_>>()?,
            inputs,
            At::From(first),
            notes,
        ))
    }

    /// The rows of the output for those of `table` at `rows`. `windows` has the values of its
    /// windows for them, `written` the columns of its table when that takes text, and `kept`
    /// those that a later output reads. None when a row fails.
    pub(in crate::engine) fn rows(
        &self,
        table: &JoinedColumns,
        rows: Range<usize>,
        windows: Vec<Vector>,
        (written, kept): (Option<&[String]>, Option<&FieldNames>),
        origin: Origin<'a>,
    ) -> Option<OwnRows<'a>> {
        let count = rows.len();
        let read = ReadRows { table, rows };
        let mut own = self.columns(&read)?;
        for (window, values) in self.output.windows.iter().zip(windows) {
            own.insert(&window.name, values);
        }
        let notes = table.notes.slice(read.rows.clone());
        let (statuses, reasons) = notes.columns(count);
        own.insert("_status", statuses);
        own.insert("_reason", reasons);
        let rows = MadeRows::new(written, &own, count)?;
        let kept = match kept {
            Some(names) => {
                let columns = names.iter().map(|name| match own.get(name.as_str()) {
                    Some(values) => Some(values.clone()),
                    None => Vector::one(Cell::Null),
                });
                let columns = columns.collect::<Option<_>>()?;
                Some(FinishedColumns::new(names, columns, count, notes, origin))
            }
            None => None,
        };
        Some(OwnRows { rows, kept })
    }

    /// The columns that the output declares.
    fn columns(&self, read: &ReadRows<'_>) -> Option<BTreeMap<&'a str, Vector>> {
        let mut own = BTreeMap::new();
        for column in &self.output.columns {
            let Found { values, failed } = self.evaluate(&column.expr, read, &own)?;
            if failed.is_some() {
                return None;
            }
            own.insert(column.name.as_str(), values);
        }
        Some(own)
    }

    /// What `expr` comes to. It reads the output's own columns by its name, and those of the
    /// rows by any other.
    fn evaluate(
        &self,
        expr: &'a Expr,
        read: &ReadRows<'_>,
        own: &BTreeMap<&'a str, Vector>,
    ) -> Option<Found> {
        let expressions = Expressions {
            rows: read.rows.len(),
            features: &self.features,
            field: &|source, name, _| {
                let values = match source == self.output.id {
                    true => own.get(name).cloned(),
                    false => {
                        let all = read.table.column(name);
                        all.map(|all| all.after(read.rows.start))
                    }
                };
                values.or_else(|| Vector::one(Cell::Null))
            },
            total: &|_| None,
        };
        expressions.evaluate(expr)
    }
}
