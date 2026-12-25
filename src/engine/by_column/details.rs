//! Totals over the detail records of many lines at once: every record that some lines
//! reach is read together, and then the values of each line are reduced.
use super::super::expressions::DetailAggregate;
use super::expressions::{Expressions, Found};
use super::reads::Reads;
use super::reductions::{Reduction, Segments};
use crate::columns::calculate::is_true;
use crate::columns::{At, Cell, Nulls, Vector};
use crate::engine::{lookups::Matches, matched::MatchLists};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// One total, for any lines of an output.
pub(super) struct Details<'a> {
    function: AggregateFunction,
    order_statistic: Option<&'a OrderStatistic>,
    source: &'a str,
    /// What is reduced: a calculation, or else a field.
    calculation: Option<&'a Expr>,
    field: Option<Vector>,
    filter: Option<&'a Expr>,
    /// The fields that the calculation and the filter read.
    columns: BTreeMap<&'a str, Vector>,
    /// The total of no record when the records are declared complete.
    empty: Option<Value>,
    /// The detail records of each line.
    lists: &'a MatchLists,
    /// The detail records that belong to several lines.
    shared: Option<&'a BTreeSet<usize>>,
}

/// The detail records of some lines, one line's after another's.
struct Reached {
    positions: Arc<Vec<u32>>,
    first: usize,
    /// Where those of each line start after `first`, and where the last ones end.
    starts: Vec<usize>,
}

impl Reached {
    fn new(lists: &MatchLists, lines: &At, rows: usize) -> Self {
        if let (MatchLists::Many { starts, positions }, At::From(first)) = (lists, lines) {
            let bounds = &starts[*first..=first + rows];
            return Self {
                positions: Arc::clone(positions),
                first: bounds[0],
                starts: bounds.iter().map(|start| start - bounds[0]).collect(),
            };
        }
        let mut starts = Vec::with_capacity(rows + 1);
        let mut positions = Vec::new();
        starts.push(0);
        for row in 0..rows {
            positions.extend_from_slice(&lists[line_at(lines, row)]);
            starts.push(positions.len());
        }
        Self {
            positions: Arc::new(positions),
            first: 0,
            starts,
        }
    }

    fn len(&self) -> usize {
        *self.starts.last().expect("the end of the last line")
    }

    /// The values that the records have among those of `all`.
    fn read(&self, all: &Vector) -> Vector {
        match all.at {
            At::From(0) => Vector {
                column: Arc::clone(&all.column),
                at: At::Each(Arc::clone(&self.positions), self.first),
            },
            _ => {
                let positions = &self.positions[self.first..][..self.len()];
                all.pick(&Arc::new(positions.to_vec()))
            }
        }
    }
}

/// The record that the line `row` of some lines is made from.
pub(super) fn line_at(lines: &At, row: usize) -> usize {
    match lines {
        At::From(first) => first + row,
        At::One(line) => *line,
        At::Each(all, start) => all[start + row] as usize,
    }
}

impl<'a> Details<'a> {
    /// None when the total reads anything but its detail records.
    pub(super) fn new(
        total: &DetailAggregate<'a>,
        reads: &mut Reads<'a>,
        features: &BTreeMap<&'a str, &'a Expr>,
        matches: &'a Matches,
    ) -> Option<Self> {
        let source = total.rel.to.as_str();
        let mut fields = BTreeSet::new();
        for expr in total.calculation.iter().chain(&total.filter) {
            super::chunks::fields_of(expr, features, &mut fields)?;
        }
        let mut columns = BTreeMap::new();
        for (from, field, path) in fields {
            if from != source || !path.is_empty() {
                return None;
            }
            columns.insert(field, reads.own(source, field)?);
        }
        let field = match (total.calculation, total.field) {
            (None, Some(field)) => Some(reads.own(source, field)?),
            _ => None,
        };
        Some(Self {
            function: total.function,
            order_statistic: total.order_statistic,
            source,
            calculation: total.calculation,
            field,
            filter: total.filter,
            columns,
            empty: total.empty_sum.clone(),
            lists: matches.candidates.get(&total.rel.id)?,
            shared: matches.shared_detail.get(&total.rel.id),
        })
    }

    /// The total of each of `rows` lines, made from the records at `lines`.
    pub(super) fn of_lines(
        &self,
        lines: &At,
        rows: usize,
        features: &BTreeMap<&'a str, &'a Expr>,
    ) -> Option<Found> {
        let reached = Reached::new(self.lists, lines, rows);
        let mut failed: Nulls = None;
        let mut fail = |record: usize| {
            // The first line that starts after the record comes after its own line.
            let row = reached.starts.partition_point(|start| *start <= record) - 1;
            failed.get_or_insert_with(|| vec![false; rows])[row] = true;
        };
        let expressions = Expressions {
            rows: reached.len(),
            features,
            field: &|source, field, path| {
                let own = source == self.source && path.is_empty();
                own.then(|| self.columns.get(field).map(|column| reached.read(column)))?
            },
            total: &|_| None,
        };
        let evaluate = |expr: &'a Expr| match reached.len() {
            0 => Some(Found::sure(Vector::one(Cell::Null)?)),
            _ => expressions.evaluate(expr),
        };
        let mut kept: Option<Vec<bool>> = None;
        if let Some(filter) = self.filter {
            let found = evaluate(filter)?;
            for_each_marked(&found.failed, &mut fail);
            kept = Some(match reached.len() {
                0 => Vec::new(),
                rows => is_true(&found.values, rows)?,
            });
        }
        let is_kept = |record: usize| kept.as_ref().is_none_or(|kept| kept[record]);
        if let Some(shared) = self.shared {
            for record in (0..reached.len()).filter(|record| is_kept(*record)) {
                let position = reached.positions[reached.first + record];
                if shared.contains(&(position as usize)) {
                    fail(record);
                }
            }
        }
        let values = match (self.calculation, &self.field) {
            (Some(calculation), _) => {
                let found = evaluate(calculation)?;
                for_each_marked(&found.failed, |record| {
                    if is_kept(record) {
                        fail(record);
                    }
                });
                found.values
            }
            (None, Some(field)) => reached.read(field),
            (None, None) => Vector::one(Cell::Null)?,
        };
        let segments = Segments {
            starts: &reached.starts,
            kept: kept.as_deref(),
            values: &values,
        };
        let reduction = Reduction {
            function: self.function,
            order_statistic: self.order_statistic,
            empty: self.empty.as_ref(),
        };
        let (totals, overflows) = reduction.of(&segments)?;
        for row in overflows {
            failed.get_or_insert_with(|| vec![false; rows])[row] = true;
        }
        Some(Found {
            values: totals,
            failed,
        })
    }
}

pub(super) fn for_each_marked(marks: &Nulls, mut each: impl FnMut(usize)) {
    for (at, marked) in marks.iter().flatten().enumerate() {
        if *marked {
            each(at);
        }
    }
}
