//! Calculate the lines of an output by column, a chunk at a time, and what they give to the
//! table, to the groups of the output and to the outputs that read it.
use super::super::{
    grouped_lines::GroupedLines,
    lines::{Allocated, LinePlan, Lines},
    status::{RowStatus, Standing},
    totals::{ColumnTotals, Numeric, ScopeTotals, Sum, add_decimal},
    unwritten::Unwritten,
};
use super::chunks::{Chunk, Columns, fields_of, marked};
use super::details::line_at;
use super::finished::{FinishedColumns, Origin};
use super::notes::{Note, Notes};
use super::reads::Reads;
use crate::columns::{self, At, NOWHERE, Nulls, Vector, part_of};
use crate::engine::batches::Part;
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use crate::results::{Block, Encoded, Results};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Lines of one chunk, when they reach few records.
const CHUNK_LINES: usize = 8192;
/// Records that the lines of one chunk reach through a relationship, on average.
const CHUNK_RECORDS: usize = 65_536;

/// What calculating the lines of one output by column needs, found once for all of them.
pub(in crate::engine) struct ColumnPlan<'a> {
    columns: Columns<'a>,
    /// What each allocation of the output assigned to every record of the anchor.
    allocated: Vec<(&'a str, Vector)>,
    /// The records whose line has more to say than its values, or may have.
    odd: Option<Vec<bool>>,
    anchor: HeldView<'a>,
    id: Arc<str>,
}

impl<'a> ColumnPlan<'a> {
    /// None when the output needs something that only the calculation by line has.
    pub(in crate::engine) fn new(reads: &mut Reads<'a>, plan: &LinePlan<'a>) -> Option<Self> {
        let output = plan.output;
        let records = plan.inputs.records;
        let anchor = records.every(&output.anchor);
        if output.detail
            || !output.graduated.is_empty()
            || plan.inputs.full_evidence()
            || matches!(anchor.rows(), HeldRows::Keys(_))
            || records.streams.contains(&output.anchor)
            || anchor.len() == 0
            || !columns::used()
            || anchor.len() >= NOWHERE as usize
        {
            return None;
        }
        // Lookups that a filter reads do not change the status of a line.
        let columns = output.eligibility.iter();
        let columns = columns.chain(output.columns.iter().map(|column| &column.expr));
        let inputs = output.aggregates.iter().map(|measure| &measure.expr);
        let filters = output.aggregates.iter().flat_map(|a| &a.filter);
        let filters = filters.chain(output.filter.iter().filter(|_| !plan.grouped()));
        let (mut settling, mut selecting) = (BTreeSet::new(), BTreeSet::new());
        for expr in columns.chain(inputs) {
            fields_of(expr, &plan.features, &mut settling)?;
        }
        for expr in filters {
            fields_of(expr, &plan.features, &mut selecting)?;
        }
        let mut columns = Columns::default();
        let mut odd: Option<Vec<bool>> = None;
        let mut mark = |record: usize| {
            odd.get_or_insert_with(|| vec![false; anchor.len()])[record] = true;
        };
        for name in settling.union(&selecting) {
            if name.0 == output.id && name.2.is_empty() {
                continue;
            }
            let says_more = columns.add_field(reads, &output.anchor, *name)?;
            if let Some(marks) = says_more.filter(|_| settling.contains(name)) {
                let marked = marks.iter().enumerate().filter(|(_, marked)| **marked);
                marked.for_each(|(record, _)| mark(record));
            }
        }
        let checked = plan.inputs.checked_source(&output.anchor);
        if let Some(clashes) = plan.inputs.uniqueness.get(checked) {
            let clashes_at = |record: usize| !clashes.per_row[record].is_empty();
            match records.populations.get(&output.anchor) {
                None => (0..anchor.len())
                    .filter(|&record| clashes_at(record))
                    .for_each(&mut mark),
                Some(members) => (0..anchor.len())
                    .filter(|&member| clashes_at(members.recipient(member)))
                    .for_each(&mut mark),
            }
        }
        let mut allocated = Vec::new();
        for Allocated {
            declared,
            outcome,
            weight_reasons,
        } in &plan.allocations
        {
            weight_reasons.keys().copied().for_each(&mut mark);
            outcome.unresolved().into_iter().for_each(&mut mark);
            // A recipient also reports what the lookup of its quantity carries.
            let carrying = plan.inputs.matches.outcomes[&declared.via]
                .odd(|outcome| !outcome.carried.is_empty());
            if let Some(carrying) = carrying {
                marked(&carrying)
                    .into_iter()
                    .map(|member| member as usize)
                    .filter(|&member| outcome.is_recipient(member))
                    .for_each(&mut mark);
            }
            allocated.push((declared.name.as_str(), outcome.values()?));
        }
        let measures = plan.measures.iter();
        let measures = measures.flat_map(|(input, filter)| std::iter::once(input).chain(filter));
        for expression in plan.expressions.iter().chain(measures).chain(&plan.filter) {
            columns.add_totals(reads, expression, &plan.features, plan.inputs.matches)?;
        }
        Some(Self {
            columns,
            allocated,
            odd,
            anchor,
            id: output.id.as_str().into(),
        })
    }

    /// How many lines of a batch of `batch` a worker takes at a time: as many as several
    /// chunks of `size` have, or one, so that they can be calculated in those instead.
    pub(in crate::engine) fn chunk(&self, plan: &LinePlan<'a>, batch: usize, size: usize) -> usize {
        let lines = self.anchor.len().max(1);
        let reached = plan.relationships.iter().map(|rel| {
            let found = plan.inputs.matches.candidates[&rel.id].total();
            found.div_ceil(lines)
        });
        let most = reached.max().unwrap_or(0).max(1);
        let lines = batch.min(part_of(CHUNK_LINES)).min(CHUNK_RECORDS / most);
        (lines / size).max(1) * size
    }

    /// Calculate the lines of `part`. None leaves them to the calculation by line: one of
    /// them fails, or many of them have something to say.
    pub(in crate::engine) fn calculate<'u>(
        &self,
        plan: &LinePlan<'a>,
        part: &Part,
        unwritten: &'u Unwritten,
    ) -> Option<Lines<'a, 'u>> {
        let output = plan.output;
        let records = part.lines.clone();
        let mut lines = Chunk::new(&self.columns, &plan.features, &output.id, records);
        let mut out = plan.begin(part.clone(), unwritten);
        if let Some(predicate) = &output.eligibility {
            let eligible = lines.selects(&lines.evaluate(predicate, false)?)?;
            lines.keep(eligible);
        }
        if lines.rows == 0 {
            return Some(out);
        }
        let mut own = BTreeMap::new();
        for (column, expression) in output.columns.iter().zip(&plan.expressions) {
            own.insert(column.name.as_str(), lines.sure(expression, false)?);
        }
        lines.own = own;
        let inputs = plan.measures.iter();
        let inputs = inputs.map(|(input, _)| lines.sure(input, true));
        let inputs: Vec<Vector> = inputs.collect::<Option<_>>()?;
        for (name, values) in &self.allocated {
            let values = lines.of_records(values);
            lines.own.insert(name, values);
        }

        let odd = self.odd_rows(&lines);
        let notes = apart(&lines, plan, &odd, &mut out)?;
        let (statuses, reasons) = notes.columns(lines.rows);
        lines.own.insert("_status", statuses);
        lines.own.insert("_reason", reasons);

        let mut measures = Vec::with_capacity(inputs.len());
        for (input, (_, filter)) in inputs.into_iter().zip(&plan.measures) {
            let kept = match filter {
                Some(filter) => lines.selects(&lines.whole(filter, true)?)?,
                None => None,
            };
            let left_out = kept.map(|kept| kept.iter().map(|kept| !kept).collect());
            measures.push((input, left_out));
        }
        let selected = match &plan.filter {
            Some(filter) => lines.selects(&lines.whole(filter, true)?)?,
            None => None,
        };
        self.count(plan, &lines, &odd, selected.as_deref(), &mut out);
        if plan.grouped() {
            let keys = plan.key_names.iter();
            out.grouped_columns = Some(ColumnLines {
                rows: lines.rows,
                keys: keys
                    .map(|name| lines.own_value(name))
                    .collect::<Option<_>>()?,
                inputs: measures,
                records: lines.lines,
                notes,
            });
            return Some(out);
        }
        let notes = match selected {
            Some(selected) => {
                let rows = Arc::new(marked(&selected));
                for values in lines.own.values_mut() {
                    *values = values.pick(&rows);
                }
                lines.keep(Some(selected));
                notes.pick(&rows)
            }
            None => notes,
        };
        self.write(plan, &lines, notes, &mut out)?;
        Some(out)
    }

    /// The lines among `lines` that may have more to say than their values.
    fn odd_rows(&self, lines: &Chunk<'_, 'a>) -> Vec<u32> {
        let Some(odd) = &self.odd else {
            return Vec::new();
        };
        let rows = 0..lines.rows as u32;
        rows.filter(|&row| odd[line_at(&lines.lines, row as usize)])
            .collect()
    }

    /// Count the lines that are not `odd`, which were not counted yet.
    fn count(
        &self,
        plan: &LinePlan<'a>,
        lines: &Chunk<'_, 'a>,
        odd: &[u32],
        selected: Option<&[bool]>,
        out: &mut Lines<'a, '_>,
    ) {
        out.eligible += lines.rows - odd.len();
        let mut odd = odd.iter().copied().peekable();
        let mut matched = 0;
        for row in 0..lines.rows {
            let left_out = selected.is_some_and(|selected| !selected[row]);
            if odd.next_if_eq(&(row as u32)).is_some() || left_out {
                continue;
            }
            matched += 1;
            let line = line_at(&lines.lines, row);
            match out.matched.last_mut() {
                Some(last) if last.end == line => last.end += 1,
                _ => out.matched.push(line..line + 1),
            }
            if !plan.unique_locations {
                let location = self.anchor.at(line).location();
                out.locations.push(location.into_owned());
            }
        }
        if matched > 0 {
            *out.statuses.entry(RowStatus::Matched).or_default() += matched;
            out.selected += matched;
            out.unrecorded += matched;
        }
    }

    /// Write the lines as rows: to the totals, to the outputs that read them and to the
    /// table.
    fn write(
        &self,
        plan: &LinePlan<'a>,
        lines: &Chunk<'_, 'a>,
        notes: Notes,
        out: &mut Lines<'a, '_>,
    ) -> Option<()> {
        let rows = lines.rows;
        if rows == 0 {
            return Some(());
        }
        if let Some(kinds) = &plan.kinds {
            let columns = kinds.iter();
            let columns = columns.map(|(name, kind)| Some((name, lines.own_value(name)?, *kind)));
            add_totals(&mut out.totals, columns, rows, &notes)?;
        }
        if let Some(names) = &plan.kept_names {
            let columns = names.iter().map(|name| lines.own_value(name));
            let origin = Origin::Records {
                source: Arc::clone(&self.id),
                held: self.anchor.clone(),
                records: lines.lines.clone(),
            };
            let columns = columns.collect::<Option<_>>()?;
            let kept = FinishedColumns::new(names, columns, rows, notes, origin);
            out.finished_columns = Some(kept);
        }
        out.rows = Some(MadeRows::new(plan.columns.as_deref(), &lines.own, rows)?);
        Some(())
    }
}

/// Calculate the lines `odd` of `lines` by themselves too, for their evidence and what they
/// say. None when they are many.
fn apart<'a>(
    lines: &Chunk<'_, 'a>,
    plan: &LinePlan<'a>,
    odd: &[u32],
    out: &mut Lines<'a, '_>,
) -> Option<Notes> {
    let mut notes = Notes::default();
    if odd.is_empty() {
        return Some(notes);
    }
    if odd.len() > lines.rows / 2 {
        return None;
    }
    let records = odd.iter().map(|&row| line_at(&lines.lines, row as usize));
    let said = plan.apart(records.collect(), out)?;
    // Many lines say the same, one after another.
    let mut known: Vec<Arc<Note>> = Vec::new();
    for (&row, note) in odd.iter().zip(said) {
        let same = known.iter().rev().take(8).find(|known| ***known == note);
        let note = match same {
            Some(same) => Arc::clone(same),
            None => {
                known.push(Arc::new(note));
                Arc::clone(&known[known.len() - 1])
            }
        };
        notes.push(row as usize, note);
    }
    Some(notes)
}

/// The rows of an output in the form its destination takes.
pub(in crate::engine) enum MadeRows {
    Text(Block),
    Values(Vec<Encoded>),
}

impl MadeRows {
    /// `rows` rows with the values of `own`. `columns` has those of a table that takes text.
    pub(in crate::engine) fn new(
        columns: Option<&[String]>,
        own: &BTreeMap<&str, Vector>,
        rows: usize,
    ) -> Option<Self> {
        let Some(columns) = columns else {
            let row = |row| {
                let values = own.iter();
                let values = values.map(|(&name, all)| (name.into(), all.cell(row).to_value()));
                let values: BTreeMap<String, Value> = values.collect();
                let bytes = crate::admission::result_row_size(&values);
                Encoded::Row { bytes, values }
            };
            return Some(Self::Values((0..rows).map(row).collect()));
        };
        if columns.len() != own.len() {
            return None;
        }
        let values = columns.iter().map(|name| own.get(name.as_str()).cloned());
        let values: Vec<Vector> = values.collect::<Option<_>>()?;
        let mut text = Vec::new();
        let names = columns.iter().map(String::as_str);
        let bytes = crate::columns::csv::maps_size(names, rows)
            + crate::columns::csv::write(&values, rows, &mut text);
        Some(Self::Text(Block { rows, bytes, text }))
    }

    pub(in crate::engine) fn len(&self) -> usize {
        match self {
            Self::Text(block) => block.rows,
            Self::Values(rows) => rows.len(),
        }
    }

    /// Whether these rows and the evidence of `items` are certainly within the limits.
    pub(in crate::engine) fn fit(&self, results: &Results<'_>, items: &[Encoded]) -> bool {
        match self {
            Self::Text(block) => results.has_room(block.bytes, block.text.len(), items),
            Self::Values(rows) => {
                let bytes = rows.iter().map(Encoded::bytes).sum();
                results.has_room(bytes, 0, items)
            }
        }
    }

    pub(in crate::engine) fn write(self, table: &str, results: &mut Results<'_>) -> Result<()> {
        match self {
            Self::Text(block) => results.block(table, &block),
            Self::Values(rows) => results.values(table, rows),
        }
    }
}

/// The lines of a grouped output, by column.
pub(in crate::engine) struct ColumnLines {
    pub(super) rows: usize,
    /// In the order the key text of a group has them.
    pub(super) keys: Vec<Vector>,
    /// What each measure takes from each line, and the lines that its filter leaves out.
    pub(super) inputs: Vec<(Vector, Nulls)>,
    /// The record each line was made from.
    pub(super) records: At,
    pub(super) notes: Notes,
}

impl ColumnLines {
    pub(in crate::engine) fn len(&self) -> usize {
        self.rows
    }

    pub(in crate::engine) fn new(
        rows: usize,
        keys: Vec<Vector>,
        inputs: Vec<(Vector, Nulls)>,
        records: At,
        notes: Notes,
    ) -> Self {
        Self {
            rows,
            keys,
            inputs,
            records,
            notes,
        }
    }

    /// The lines of `parts` one after another. None when a column of them has several types,
    /// or when there are more lines than positions.
    pub(in crate::engine) fn join(parts: &[&Self]) -> Option<Self> {
        let first = parts.iter().find(|part| part.rows > 0)?;
        let rows = parts.iter().map(|part| part.rows).sum();
        if rows >= NOWHERE as usize {
            return None;
        }
        let column = |of: &dyn Fn(&Self) -> Vector| {
            let columns = parts.iter().map(|part| (of(part), part.rows));
            Vector::join(columns.collect())
        };
        let keys = (0..first.keys.len()).map(|at| column(&|part| part.keys[at].clone()));
        let mut inputs = Vec::with_capacity(first.inputs.len());
        for at in 0..first.inputs.len() {
            let any = parts.iter().any(|part| part.inputs[at].1.is_some());
            let left_out = any.then(|| {
                let mut all = Vec::with_capacity(rows);
                for part in parts {
                    match &part.inputs[at].1 {
                        Some(own) => all.extend_from_slice(own),
                        None => all.resize(all.len() + part.rows, false),
                    }
                }
                all
            });
            inputs.push((column(&|part| part.inputs[at].0.clone())?, left_out));
        }
        let mut notes = Notes::default();
        let mut before = 0;
        for part in parts {
            notes.append(part.notes.clone(), before);
            before += part.rows;
        }
        let mut next = line_at(&first.records, 0);
        let all = parts.iter().all(|part| {
            let continues = matches!(part.records, At::From(start) if start == next);
            next += part.rows;
            continues
        });
        let records = match all {
            true => first.records.clone(),
            false => {
                let of = |part: &&Self| {
                    let records = part.records.clone();
                    (0..part.rows).map(move |row| line_at(&records, row) as u32)
                };
                At::Each(Arc::new(parts.iter().flat_map(of).collect()), 0)
            }
        };
        Some(Self {
            rows,
            keys: keys.collect::<Option<_>>()?,
            inputs,
            records,
            notes,
        })
    }

    /// Add the lines at `rows` to `to`, each by itself.
    pub(in crate::engine) fn push_to(
        &self,
        rows: impl Iterator<Item = usize>,
        to: &mut GroupedLines,
    ) -> Result<()> {
        for row in rows {
            let key = self.keys.iter().map(|values| values.cell(row).to_value());
            let key: Vec<Value> = key.collect();
            let inputs = self.inputs.iter().map(|(values, left_out)| {
                let counts = !left_out.as_ref().is_some_and(|left_out| left_out[row]);
                counts.then(|| values.cell(row).to_value())
            });
            let note = self.notes.of(row);
            to.push(
                line_at(&self.records, row),
                &key.iter().collect::<Vec<_>>(),
                Standing::from(note.status),
                note.causes.clone(),
                inputs.collect(),
            )?;
        }
        Ok(())
    }
}

/// Add the totals of the numeric columns of some rows.
fn add_totals<'n>(
    totals: &mut ScopeTotals,
    columns: impl Iterator<Item = Option<(&'n String, Vector, Numeric)>>,
    rows: usize,
    notes: &Notes,
) -> Option<()> {
    let mut unresolved = vec![false; if notes.is_empty() { 0 } else { rows }];
    for (row, note) in notes.iter() {
        unresolved[row] = note.status != RowStatus::Matched;
    }
    let left = unresolved.iter().filter(|unresolved| **unresolved).count();
    totals.rows[0] += rows;
    totals.rows[1] += rows - left;
    totals.rows[2] += left;
    let is_matched = |row: usize| unresolved.is_empty() || !unresolved[row];
    for column in columns {
        let (name, values, kind) = column?;
        let comparable = sum(&values, kind, rows, is_matched)?;
        let other = match left {
            0 => Sum::default(),
            _ => sum(&values, kind, rows, |row| !is_matched(row))?,
        };
        let mut population = comparable.clone();
        population.merge(&other);
        let total = totals.columns.entry(name.clone()).or_default();
        let ColumnTotals {
            population: all,
            comparable: matched,
            unresolved,
        } = total;
        all.merge(&population);
        matched.merge(&comparable);
        unresolved.merge(&other);
    }
    Some(())
}

/// The exact sum of the values of the rows that `counts` counts.
fn sum(values: &Vector, kind: Numeric, rows: usize, counts: impl Fn(usize) -> bool) -> Option<Sum> {
    let nulls = values.nulls(rows);
    let is_null = |row: usize| nulls.as_ref().is_some_and(|nulls| nulls[row]);
    let mut sum = Sum::default();
    let counted = (0..rows).filter(|row| counts(*row));
    if nulls.is_some() {
        sum.nulls = counted.clone().filter(|row| is_null(*row)).count();
    }
    if nulls.as_ref().is_some_and(|nulls| !nulls.contains(&false)) {
        return Some(sum);
    }
    let present = counted.filter(|row| !is_null(*row));
    match kind {
        Numeric::Int => {
            let all = values.integers(rows)?;
            // A chunk has far fewer rows than it takes to go past 128 bits.
            let total: i128 = present.map(|row| i128::from(all[row])).sum();
            sum.value = total.into();
        }
        Numeric::Decimal => {
            let all = values.decimals(rows)?;
            // The sum of the values since one had another scale.
            let mut total: Option<(i128, u8)> = None;
            for row in present {
                let value = all[row];
                let more = total.filter(|(_, scale)| *scale == value.scale);
                let more = more.and_then(|(total, _)| total.checked_add(value.coefficient));
                if more.is_none() && total.is_some() {
                    add_decimal(&mut sum, total);
                }
                total = Some((more.unwrap_or(value.coefficient), value.scale));
            }
            if total.is_some() {
                add_decimal(&mut sum, total);
            }
        }
    }
    Some(sum)
}
