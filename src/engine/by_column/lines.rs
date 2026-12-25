//! Calculate the lines of an output by column, a chunk at a time, and what they give to the
//! table, to the groups of the output and to the outputs that read it.
use super::super::{
    lines::{Allocated, LinePlan, Lines},
    status::RowStatus,
    totals::{ColumnTotals, Numeric, ScopeTotals, Sum, add_decimal},
    unmade,
    unwritten::Unwritten,
};
use super::chunks::{Chunk, Columns, fields_of, marked};
use super::details::line_at;
use super::expressions::Found;
use super::finished::{FinishedColumns, Origin};
use super::notes::{Note, Notes};
use super::reads::Reads;
use super::tiers::Tier;
use crate::columns::{At, Building, Cell, NOWHERE, Nulls, Vector, part_of};
use crate::held::HeldView;
use crate::model::*;
use crate::parallel;
use crate::results::{Block, Results};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

/// Lines of one chunk, when they reach few records.
const CHUNK_LINES: usize = 8192;
/// Records that the lines of one chunk reach through a relationship, on average.
const CHUNK_RECORDS: usize = 65_536;
/// Lines of one chunk that are calculated by themselves too, on average, and the records
/// that these reach. Their evidence takes far more memory than values do.
const CHUNK_ODD: usize = 1024;
const CHUNK_ODD_RECORDS: usize = 8192;

/// What calculating the lines of one output by column needs, found once for all of them.
pub(in crate::engine) struct ColumnPlan<'a> {
    columns: Columns<'a>,
    /// What each allocation of the output assigned to every record of the anchor.
    allocated: Vec<(&'a str, Vector)>,
    tiers: Vec<Tier<'a>>,
    /// The records whose line has more to say than its values, or may have.
    odd: Option<Vec<bool>>,
    anchor: HeldView<'a>,
    id: Arc<str>,
}

impl<'a> ColumnPlan<'a> {
    pub(in crate::engine) fn new(reads: &mut Reads<'a>, plan: &LinePlan<'a>) -> Result<Self> {
        Self::made(reads, plan).ok_or_else(|| {
            let id = &plan.output.id;
            unmade(
                plan.inputs.cancel,
                format!("no column holds what output {id} reads"),
            )
        })
    }

    fn made(reads: &mut Reads<'a>, plan: &LinePlan<'a>) -> Option<Self> {
        let output = plan.output;
        let records = plan.inputs.records;
        let anchor = records.every(&output.anchor);
        if anchor.len() >= NOWHERE as usize {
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
        if plan.inputs.full_evidence() {
            (0..anchor.len()).for_each(&mut mark);
        }
        if let Some(parents) = &plan.parents {
            let of = |record: usize| parents.iter().map(move |(_, lines)| lines[record].len());
            let is_odd = |record: &usize| of(*record).sum::<usize>() != 1;
            (0..anchor.len()).filter(is_odd).for_each(&mut mark);
        }
        let mut tiers = Vec::with_capacity(output.graduated.len());
        for tier in &output.graduated {
            let schedule = &records.recipe.relationship(&tier.relationship)?.to;
            let matches = plan.inputs.matches;
            tiers.push(Tier::new(reads, matches, &output.anchor, (tier, schedule))?);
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
            allocated.push((declared.name.as_str(), outcome.values()));
        }
        let measures = plan.measures.iter();
        let measures = measures.flat_map(|(input, filter)| std::iter::once(input).chain(filter));
        for expression in plan.expressions.iter().chain(measures).chain(&plan.filter) {
            columns.add_totals(reads, expression, &plan.features, plan.inputs.matches)?;
        }
        Some(Self {
            columns,
            allocated,
            tiers,
            odd,
            anchor,
            id: output.id.as_str().into(),
        })
    }

    /// How many lines a worker takes at a time, of up to `batch`, and how many workers there
    /// are. Few lines can reach many records, and one that is calculated by itself takes
    /// longer and has evidence.
    pub(in crate::engine) fn jobs(&self, plan: &LinePlan<'a>, batch: usize) -> (usize, usize) {
        let lines = self.anchor.len().max(1);
        let reached = plan.relationships.iter().map(|rel| {
            let found = plan.inputs.matches.candidates[&rel.id].total();
            found.div_ceil(lines)
        });
        let most = reached.max().unwrap_or(0).max(1);
        let odd = self.odd.iter().flatten().filter(|odd| **odd).count();
        let few = CHUNK_ODD.min(CHUNK_ODD_RECORDS / most).max(1);
        let size = batch
            .min(part_of(CHUNK_LINES))
            .min(CHUNK_RECORDS / most)
            .min(few.saturating_mul(lines) / odd.max(1))
            .max(1);
        let threads = match lines > size && most < CHUNK_RECORDS {
            true => parallel::workers(),
            false => 1,
        };
        (size, threads)
    }

    /// Calculate `lines`. When one of them fails, the result has the first that does, and the
    /// evidence of those before it.
    pub(in crate::engine) fn calculate<'u>(
        &self,
        plan: &LinePlan<'a>,
        lines: Range<usize>,
        unwritten: &'u Unwritten,
    ) -> Lines<'a, 'u> {
        if let Some(made) = self.made_of(plan, lines.clone(), unwritten) {
            return made;
        }
        let mut out = plan.begin(lines.clone(), unwritten);
        let lines: Vec<usize> = lines.collect();
        let error = plan.apart(&lines, &mut out).err();
        out.failure = Some(error.unwrap_or_else(|| {
            let id = &plan.output.id;
            unmade(
                plan.inputs.cancel,
                format!("lines of output {id} fail together and not alone"),
            )
        }));
        out
    }

    /// None when a line fails.
    fn made_of<'u>(
        &self,
        plan: &LinePlan<'a>,
        lines: Range<usize>,
        unwritten: &'u Unwritten,
    ) -> Option<Lines<'a, 'u>> {
        let output = plan.output;
        let mut out = plan.begin(lines.clone(), unwritten);
        let mut lines = Chunk::new(&self.columns, &plan.features, &output.id, lines);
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
        let mut odd = self.odd_rows(&lines);
        for tier in &self.tiers {
            let (charges, without) = tier.charges(&lines.lines, lines.rows)?;
            lines.own.insert(tier.name(), charges);
            if !without.is_empty() {
                odd.extend(without);
                odd.sort_unstable();
                odd.dedup();
            }
        }
        let inputs = plan.measures.iter();
        let inputs = inputs.map(|(input, _)| lines.whole(input, true));
        let inputs: Vec<Found> = inputs.collect::<Option<_>>()?;
        for (name, values) in &self.allocated {
            let values = lines.of_records(values);
            lines.own.insert(name, values);
        }
        if let Some(parents) = parents(plan, &lines)? {
            lines.own.insert("_parent", parents);
        }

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
            measures.push((input.unless(&left_out)?, left_out));
        }
        let selected = match &plan.filter {
            Some(filter) => lines.selects(&lines.whole(filter, true)?)?,
            None => None,
        };
        self.count(plan, &lines, &odd, selected.as_deref(), &mut out);
        if plan.grouped() {
            let keys = plan.key_names.iter();
            out.grouped = Some(ColumnLines {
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
                // A detail record is no line of its own.
                _ if plan.output.detail => {}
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
            out.finished = Some(kept);
        }
        out.rows = Some(MadeRows::new(plan.columns.as_deref(), &lines.own, rows)?);
        Some(())
    }
}

/// How each of `lines` names the line it belongs to, when they are detail records. A record
/// without a single one names none.
fn parents<'a>(plan: &LinePlan<'a>, lines: &Chunk<'_, 'a>) -> Option<Option<Vector>> {
    let Some(parents) = &plan.parents else {
        return Some(None);
    };
    let records = plan.inputs.records;
    let held: Vec<_> = parents
        .iter()
        .map(|(rel, of)| (rel, of, records.every(&rel.from)))
        .collect();
    let mut names = Building::default();
    for row in 0..lines.rows {
        let record = line_at(&lines.lines, row);
        let found = held.iter();
        let mut found = found.flat_map(|(rel, of, held)| {
            let of = of[record].iter();
            of.map(move |&line| (rel, held, line as usize))
        });
        match (found.next(), found.next()) {
            (Some((rel, held, line)), None) => {
                names.push(Cell::String(&plan.parent(rel, held.at(line))))?;
            }
            _ => names.push(Cell::Null)?,
        }
    }
    Some(Some(Vector::of(Arc::new(names.finish()))))
}

/// Calculate the lines `odd` of `lines` by themselves too, for their evidence and what they
/// say. None when one of them fails.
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
    let records = odd.iter().map(|&row| line_at(&lines.lines, row as usize));
    let records: Vec<usize> = records.collect();
    let said = plan.apart(&records, out).ok()?;
    let said = said.into_iter().collect::<Option<Vec<Note>>>()?;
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
    /// Each with its serialized size.
    Values(Vec<(usize, BTreeMap<String, Value>)>),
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
                (crate::admission::result_row_size(&values), values)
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
    pub(in crate::engine) fn join(parts: &[Self]) -> Option<Self> {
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
                let of = |part: &Self| {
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

    /// The key values of the group of `line`.
    pub(in crate::engine) fn key(&self, line: usize) -> impl Iterator<Item = Value> {
        self.keys
            .iter()
            .map(move |values| values.cell(line).to_value())
    }

    /// What `line` gives to a measure. None when the filter of the measure leaves it out.
    pub(in crate::engine) fn input(&self, line: usize, measure: usize) -> Option<Value> {
        self.counts(line, measure)
            .then(|| self.inputs[measure].0.cell(line).to_value())
    }

    /// Whether `line` gives anything to a measure.
    pub(in crate::engine) fn counts(&self, line: usize, measure: usize) -> bool {
        let left_out = &self.inputs[measure].1;
        !left_out.as_ref().is_some_and(|left_out| left_out[line])
    }

    pub(in crate::engine) fn note(&self, line: usize) -> &Note {
        self.notes.of(line)
    }

    /// The position of the record `line` was made from.
    pub(in crate::engine) fn record(&self, line: usize) -> usize {
        line_at(&self.records, line)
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
