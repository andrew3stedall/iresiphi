//! Some lines of an output, or some members of the population that an allocation shares a
//! quantity out over, and what expressions come to for them, by column.
use super::details::{Details, line_at};
use super::expressions::{Expressions, Found};
use super::reads::{Marks, Reads};
use crate::columns::calculate::{either, is_true};
use crate::columns::{At, Cell, Vector};
use crate::engine::expressions::OutputExpression;
use crate::engine::lookups::Matches;
use crate::model::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A field by its source, its name and the lookups it is read through.
pub(super) type FieldName<'a> = (&'a str, &'a str, &'a [String]);

/// Add every field that `expr` reads, but for those of detail records. None when it names a
/// feature that there is not.
pub(super) fn fields_of<'a>(
    expr: &'a Expr,
    features: &BTreeMap<&'a str, &'a Expr>,
    to: &mut BTreeSet<FieldName<'a>>,
) -> Option<()> {
    match expr {
        Expr::Field {
            source,
            field,
            path,
        } => {
            to.insert((source, field, path));
        }
        Expr::Feature { id } => fields_of(features.get(id.as_str())?, features, to)?,
        Expr::Aggregate { .. } => {}
        _ => {
            for operand in crate::validation::children(expr) {
                fields_of(operand, features, to)?;
            }
        }
    }
    Some(())
}

/// What expressions read of the records that lines are made from.
#[derive(Default)]
pub(super) struct Columns<'a> {
    /// What every record of the anchor reads for each field.
    fields: BTreeMap<FieldName<'a>, Vector>,
    /// The totals over details by slot, and the slot of each node that stands for one.
    details: Vec<Option<Details<'a>>>,
    slots: Vec<(&'a Expr, usize)>,
}

impl<'a> Columns<'a> {
    /// Add what every record of `anchor` reads for a field, and give the records whose
    /// lookups on the way say more than the value.
    pub(super) fn add_field(
        &mut self,
        reads: &mut Reads<'a>,
        anchor: &str,
        name: FieldName<'a>,
    ) -> Option<Marks> {
        let (values, says_more) = reads.field(anchor, name)?;
        self.fields.insert(name, values);
        Some(says_more)
    }

    /// Add the totals over details that `expression` needs.
    pub(super) fn add_totals(
        &mut self,
        reads: &mut Reads<'a>,
        expression: &OutputExpression<'a>,
        features: &BTreeMap<&'a str, &'a Expr>,
        matches: &'a Matches,
    ) -> Option<()> {
        for (node, total, slot) in &expression.aggregates {
            if self.details.len() <= *slot {
                self.details.resize_with(slot + 1, || None);
            }
            if self.details[*slot].is_none() {
                self.details[*slot] = Some(Details::new(total, reads, features, matches)?);
            }
            self.slots.push((node, *slot));
        }
        Some(())
    }
}

/// Some lines of one chunk.
pub(super) struct Chunk<'c, 'a> {
    columns: &'c Columns<'a>,
    features: &'c BTreeMap<&'a str, &'a Expr>,
    /// The output, by whose name expressions read its own columns.
    id: &'c str,
    /// The record of each line.
    pub(super) lines: At,
    pub(super) rows: usize,
    /// The columns of the output so far.
    pub(super) own: BTreeMap<&'a str, Vector>,
    /// The totals over details that were needed so far, by slot.
    totals: RefCell<Vec<Option<Found>>>,
}

impl<'c, 'a> Chunk<'c, 'a> {
    /// A line of the output `id` for each of `records`.
    pub(super) fn new(
        columns: &'c Columns<'a>,
        features: &'c BTreeMap<&'a str, &'a Expr>,
        id: &'c str,
        records: std::ops::Range<usize>,
    ) -> Self {
        Self {
            columns,
            features,
            id,
            lines: At::From(records.start),
            rows: records.len(),
            own: BTreeMap::new(),
            totals: RefCell::new(vec![None; columns.details.len()]),
        }
    }

    /// The values that the lines have in `all`, which has one for every record.
    pub(super) fn of_records(&self, all: &Vector) -> Vector {
        match &self.lines {
            At::Each(lines, 0) => all.pick(lines),
            _ => all.after(line_at(&self.lines, 0)),
        }
    }

    fn field(&self, name: (&str, &str, &[String]), reads_own: bool) -> Option<Vector> {
        if reads_own && name.0 == self.id && name.2.is_empty() {
            return match self.own.get(name.1) {
                Some(values) => Some(values.clone()),
                None => Vector::one(Cell::Null),
            };
        }
        self.columns
            .fields
            .get(&name)
            .map(|all| self.of_records(all))
    }

    fn total(&self, node: &'a Expr) -> Option<Found> {
        let mut slots = self.columns.slots.iter();
        let (_, slot) = slots.find(|(known, _)| std::ptr::eq(*known, node))?;
        if let Some(found) = &self.totals.borrow()[*slot] {
            return Some(found.clone());
        }
        let details = self.columns.details[*slot].as_ref()?;
        let found = details.of_lines(&self.lines, self.rows, self.features)?;
        self.totals.borrow_mut()[*slot] = Some(found.clone());
        Some(found)
    }

    /// What `expr` comes to. It can read the output's own columns when `reads_own`.
    pub(super) fn evaluate(&self, expr: &'a Expr, reads_own: bool) -> Option<Found> {
        let expressions = Expressions {
            rows: self.rows,
            features: self.features,
            field: &|source, field, path| self.field((source, field, path), reads_own),
            total: &|node| self.total(node),
        };
        expressions.evaluate(expr)
    }

    /// Leave out the lines for which `predicate` is not true, before anything is calculated.
    /// It is about the records themselves, so a line fails that needs a total for it. None
    /// when one fails.
    pub(super) fn keep_eligible(&mut self, predicate: &'a Expr) -> Option<()> {
        let no_total = Found {
            values: Vector::one(Cell::Null)?,
            failed: Some(vec![true; self.rows]),
        };
        let expressions = Expressions {
            rows: self.rows,
            features: self.features,
            field: &|source, field, path| self.field((source, field, path), false),
            total: &|_| Some(no_total.clone()),
        };
        let eligible = self.selects(&expressions.evaluate(predicate)?)?;
        self.keep(eligible);
        Some(())
    }

    /// What `expression` comes to. A total over details that fails, fails it also where the
    /// expression does not use the total.
    pub(super) fn whole(
        &self,
        expression: &OutputExpression<'a>,
        reads_own: bool,
    ) -> Option<Found> {
        let mut found = self.evaluate(expression.expr, reads_own)?;
        for (node, _, _) in &expression.aggregates {
            found.failed = either(found.failed, self.total(node)?.failed);
        }
        Some(found)
    }

    /// The values of `expression`, unless it fails for a line.
    pub(super) fn sure(
        &self,
        expression: &OutputExpression<'a>,
        reads_own: bool,
    ) -> Option<Vector> {
        let found = self.whole(expression, reads_own)?;
        found.failed.is_none().then_some(found.values)
    }

    /// The lines for which a predicate is true: none when that is all of them. The outer
    /// `None` is for one that fails.
    pub(super) fn selects(&self, found: &Found) -> Option<Option<Vec<bool>>> {
        if found.failed.is_some() {
            return None;
        }
        let selected = is_true(&found.values, self.rows)?;
        Some(selected.contains(&false).then_some(selected))
    }

    /// Leave out the lines that `kept` does not mark.
    pub(super) fn keep(&mut self, kept: Option<Vec<bool>>) {
        if let Some(kept) = kept {
            let rows = marked(&kept);
            let lines = rows.iter().map(|&row| line_at(&self.lines, row as usize));
            let lines: Vec<u32> = lines.map(|line| line as u32).collect();
            self.rows = lines.len();
            self.lines = At::Each(Arc::new(lines), 0);
            self.totals.borrow_mut().fill(None);
        }
    }

    pub(super) fn own_value(&self, name: &str) -> Option<Vector> {
        self.own.get(name).cloned()
    }
}

/// The places that `marks` marks.
pub(super) fn marked(marks: &[bool]) -> Vec<u32> {
    let marked = marks.iter().enumerate().filter(|(_, marked)| **marked);
    marked.map(|(at, _)| at as u32).collect()
}
