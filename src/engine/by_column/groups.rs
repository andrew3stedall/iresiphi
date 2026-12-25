//! Make the groups of an output from its lines by column. The lines are put in the order
//! of their keys, in buckets of whole groups, and a worker reduces a bucket at a time:
//! every measure for all of its groups, and then their statuses, computed columns and
//! final predicate.
use super::super::{
    check,
    finished_rows::Finished,
    groups::{Grouper, key_names},
    reasons::{Causes, group_reason},
    status::Standing,
    unmade,
};
use super::arranged::{Arranged, Run, threads};
use super::chunks::marked;
use super::expressions::{Expressions, Found};
use super::finished::{FinishedColumns, Origin};
use super::lines::{ColumnLines, MadeRows};
use super::notes::{Note, Notes};
use super::ranks::{By, RankedColumns, Ranks, within};
use super::reductions::{Reduction, Segments};
use crate::columns::calculate::is_true;
use crate::columns::{Cell, Vector};
use crate::engine::expressions::features;
use crate::model::*;
use crate::parallel;
use crate::record::FieldNames;
use crate::results::Results;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// How many groups there were, and what they left out.
#[derive(Default)]
pub(in crate::engine) struct Grouping {
    /// Groups that the final predicate kept.
    pub(in crate::engine) rows: usize,
    pub(in crate::engine) groups: usize,
    pub(in crate::engine) null_inputs: BTreeMap<String, usize>,
}

/// What making the groups of one output needs, beside its lines.
struct GroupPlan<'g, 'a> {
    grouper: &'g Grouper<'g, 'a>,
    output: &'a Output,
    id: Arc<str>,
    features: BTreeMap<&'a str, &'a Expr>,
    /// Whether the lines are themselves groups of another output.
    of_groups: bool,
    /// The columns of the groups' keys.
    names: Vec<&'a str>,
    /// The table's columns when its destination takes text.
    columns: Option<Vec<String>>,
    /// The columns a later output reads.
    kept: Option<FieldNames>,
}

/// Some groups that follow each other in key order.
struct MadeGroups<'a> {
    /// The groups that the final predicate kept. None when that is none of them.
    rows: Option<MadeRows>,
    /// The same for a later output that reads them.
    kept: Option<FinishedColumns<'a>>,
    groups: usize,
    /// How many nulls each measure skipped, for those that skipped any.
    skipped: Vec<(usize, usize)>,
}

/// The lines of some groups, one group's after another's.
struct Members {
    lines: Arc<Vec<u32>>,
    /// Where the lines of each group start, and where the last ones end.
    starts: Vec<usize>,
    /// The first line of each group.
    firsts: Arc<Vec<u32>>,
}

/// How many nulls a measure, by its position, skipped in each group.
type Skipped = Vec<(usize, Vec<u32>)>;

impl Members {
    /// The groups whose lines are at `runs`, which are in key order.
    fn new(runs: &[Run]) -> Self {
        let mut lines = Vec::with_capacity(runs.iter().map(|run| run.rows as usize).sum());
        let (mut starts, mut firsts) = (Vec::new(), Vec::new());
        let mut last = None;
        for run in runs {
            if last != Some(run.word) {
                last = Some(run.word);
                starts.push(lines.len());
                firsts.push(run.first);
            }
            lines.extend(run.all());
        }
        starts.push(lines.len());
        Self {
            lines: Arc::new(lines),
            starts,
            firsts: Arc::new(firsts),
        }
    }

    fn groups(&self) -> usize {
        self.firsts.len()
    }

    fn of(&self, group: usize) -> &[u32] {
        &self.lines[self.starts[group]..self.starts[group + 1]]
    }
}

/// Reduce the lines of `parts`, which follow each other, to one row per present group. Groups
/// are never manufactured; measure input predicates have already been applied; the final
/// predicate selects group rows afterwards and changes no measure. Groups are written in key
/// order while later ones are still reduced, so they are never all held.
pub(in crate::engine) fn write_groups<'a>(
    grouper: &Grouper<'_, 'a>,
    parts: &[ColumnLines],
    known: &RankedColumns,
    (results, finished): (&mut Results<'_>, &mut Finished<'a>),
) -> Result<Grouping> {
    let mut grouping = Grouping::default();
    let rows: usize = parts.iter().map(ColumnLines::len).sum();
    if rows == 0 {
        return Ok(grouping);
    }
    let id = &grouper.output.id;
    let no_order = || {
        unmade(
            grouper.cancel,
            format!("the lines of output {id} have no order"),
        )
    };
    let lines = ColumnLines::join(parts).ok_or_else(no_order)?;
    let threads = threads(rows);
    let mut ranks = Vec::with_capacity(lines.keys.len());
    parallel::ordered(
        threads.min(lines.keys.len()),
        |key: &Vector| Ranks::new(key, rows, By::Text, known).ok_or_else(no_order),
        |submit| lines.keys.iter().try_for_each(submit),
        |ranked| {
            ranks.push(ranked?);
            Ok(())
        },
    )?;
    let ranks = within(ranks, u64::BITS, rows);
    let arranged = Arranged::new(&ranks, rows, 0, threads, grouper.cancel)?;
    let noted = (!lines.notes.is_empty()).then(|| lines.notes.places(rows));
    let plan = GroupPlan::new(grouper, results, finished);
    parallel::ordered(
        threads.min(arranged.buckets()),
        |bucket: usize| {
            check(grouper.cancel)?;
            let members = Members::new(&arranged.bucket(bucket));
            match plan.groups(&lines, noted.as_deref(), &members) {
                Some(made) => Ok(made),
                None => Err(plan.failure(&lines, &members)),
            }
        },
        |submit| (0..arranged.buckets()).try_for_each(submit),
        |made: Result<MadeGroups<'a>>| plan.finish(made?, results, finished, &mut grouping),
    )?;
    Ok(grouping)
}

impl<'g, 'a> GroupPlan<'g, 'a> {
    fn new(grouper: &'g Grouper<'g, 'a>, results: &Results<'_>, finished: &Finished<'_>) -> Self {
        let output = grouper.output;
        Self {
            grouper,
            output,
            id: output.id.as_str().into(),
            features: features(grouper.recipe),
            of_groups: grouper.of_groups(),
            names: key_names(output),
            columns: results.columns(&output.id),
            kept: finished.names(&output.id),
        }
    }

    /// The error of the first of these groups that has one.
    fn failure(&self, lines: &ColumnLines, members: &Members) -> Error {
        let mut groups = 0..members.groups();
        let error = groups.find_map(|group| {
            let checked = self.grouper.check_group(lines, members.of(group));
            checked.err()
        });
        error.unwrap_or_else(|| {
            let id = &self.id;
            unmade(
                self.grouper.cancel,
                format!("groups of output {id} fail together and not alone"),
            )
        })
    }

    fn finish(
        &self,
        made: MadeGroups<'a>,
        results: &mut Results<'_>,
        finished: &mut Finished<'a>,
        grouping: &mut Grouping,
    ) -> Result<()> {
        grouping.groups += made.groups;
        for (measure, nulls) in made.skipped {
            let name = &self.output.aggregates[measure].name;
            *grouping.null_inputs.entry(name.clone()).or_default() += nulls;
        }
        if let Some(rows) = made.rows {
            grouping.rows += rows.len();
            rows.write(&self.output.id, results)?;
        }
        if let Some(rows) = made.kept {
            finished.keep_columns(&self.output.id, rows)?;
        }
        Ok(())
    }

    /// Reduce the lines of each group. None when a group fails.
    fn groups(
        &self,
        lines: &ColumnLines,
        noted: Option<&[u32]>,
        members: &Members,
    ) -> Option<MadeGroups<'a>> {
        let output = self.output;
        let groups = members.groups();
        let mut skipped = Skipped::new();
        let mut own: BTreeMap<&'a str, Vector> = BTreeMap::new();
        for (name, key) in self.names.iter().zip(&lines.keys) {
            own.insert(name, key.pick(&members.firsts));
        }
        for (at, measure) in output.aggregates.iter().enumerate() {
            let (values, left_out) = &lines.inputs[at];
            let values = values.pick(&members.lines);
            let kept = left_out.as_ref().map(|left_out| {
                let lines = members.lines.iter();
                lines
                    .map(|&line| !left_out[line as usize])
                    .collect::<Vec<_>>()
            });
            let segments = Segments {
                starts: &members.starts,
                kept: kept.as_deref(),
                values: &values,
            };
            if measure.function.reads_value() {
                skipped.extend(segments.missing().map(|missing| (at, missing)));
            }
            if measure.context && !segments.are_constant() {
                return None;
            }
            let reduction = Reduction {
                function: measure.function,
                order_statistic: measure.order_statistic.as_deref(),
                empty: None,
            };
            let (reduced, failed) = reduction.of(&segments)?;
            if !failed.is_empty() {
                return None;
            }
            own.insert(&measure.name, reduced);
        }
        let mut notes = self.notes(lines, noted, members, &skipped);
        let (statuses, reasons) = notes.columns(groups);
        own.insert("_status", statuses);
        own.insert("_reason", reasons);
        // Computed columns and the final predicate read the group row itself.
        for column in &output.computed {
            let values = self.calculate(&column.expr, &own, groups)?;
            own.insert(&column.name, values);
        }
        let mut rows = groups;
        if let Some(predicate) = &output.filter {
            let selected = is_true(&self.calculate(predicate, &own, groups)?, groups)?;
            if selected.contains(&false) {
                let selected = Arc::new(marked(&selected));
                for values in own.values_mut() {
                    *values = values.pick(&selected);
                }
                notes = notes.pick(&selected);
                rows = selected.len();
            }
        }
        for measure in output.aggregates.iter().filter(|measure| measure.hidden) {
            own.remove(measure.name.as_str());
        }
        let skipped = skipped.iter().map(|(measure, nulls)| {
            let nulls = nulls.iter().map(|&nulls| nulls as usize);
            (*measure, nulls.sum())
        });
        let mut made = MadeGroups {
            rows: None,
            kept: None,
            groups,
            skipped: skipped.collect(),
        };
        if rows > 0 {
            made.rows = Some(MadeRows::new(self.columns.as_deref(), &own, rows)?);
            if let Some(names) = &self.kept {
                made.kept = Some(self.kept(names, &own, rows, notes)?);
            }
        }
        Some(made)
    }

    /// The values of `expr`, which reads the columns of the groups. None when it fails.
    fn calculate(
        &self,
        expr: &'a Expr,
        own: &BTreeMap<&'a str, Vector>,
        groups: usize,
    ) -> Option<Vector> {
        let expressions = Expressions {
            rows: groups,
            features: &self.features,
            field: &|source, name, _| {
                if source != self.output.id {
                    return None;
                }
                match own.get(name) {
                    Some(values) => Some(values.clone()),
                    None => Vector::one(Cell::Null),
                }
            },
            total: &|_| None,
        };
        let Found { values, failed } = expressions.evaluate(expr)?;
        failed.is_none().then_some(values)
    }

    /// The groups that did not simply match: a line of theirs did not, or a measure skipped
    /// a null.
    fn notes(
        &self,
        lines: &ColumnLines,
        noted: Option<&[u32]>,
        members: &Members,
        skipped: &Skipped,
    ) -> Notes {
        let mut notes = Notes::default();
        if noted.is_none() && skipped.is_empty() {
            return notes;
        }
        // What groups say that only skipped nulls, by how many each measure skipped.
        let mut known: HashMap<Vec<(usize, u32)>, Arc<Note>, ahash::RandomState> =
            HashMap::default();
        for group in 0..members.groups() {
            let skipped = skipped.iter().map(|(at, nulls)| (*at, nulls[group]));
            let skipped: Vec<_> = skipped.filter(|(_, nulls)| *nulls > 0).collect();
            let said = noted.filter(|noted| {
                let mut lines = members.of(group).iter();
                lines.any(|&line| noted[line as usize] > 0)
            });
            if skipped.is_empty() && said.is_none() {
                continue;
            }
            if said.is_none()
                && let Some(note) = known.get(&skipped)
            {
                notes.push(group, Arc::clone(note));
                continue;
            }
            let own = members.of(group).iter();
            let own = own.map(|&line| lines.notes.of(line as usize));
            // A measure that skipped null inputs is never labelled complete.
            let complete = match skipped.is_empty() {
                true => Standing::Matched,
                false => Standing::Incomplete,
            };
            let standings = own.clone().map(|note| Standing::from(note.status));
            let standing = standings.fold(complete, Ord::max);
            let causes: Vec<&Causes> = own.map(|note| &note.causes).collect();
            let named = skipped.iter().map(|&(at, nulls)| {
                let name = self.output.aggregates[at].name.as_str();
                (name, nulls as usize)
            });
            let named: Vec<_> = named.collect();
            let (reason, causes) = group_reason(&self.output.id, &causes, self.of_groups, &named);
            let note = Arc::new(Note {
                status: standing.into(),
                reason,
                causes,
            });
            if said.is_none() {
                known.insert(skipped, Arc::clone(&note));
            }
            notes.push(group, note);
        }
        notes
    }

    /// The groups for the outputs that read them.
    fn kept(
        &self,
        names: &FieldNames,
        own: &BTreeMap<&'a str, Vector>,
        rows: usize,
        notes: Notes,
    ) -> Option<FinishedColumns<'a>> {
        let columns = names.iter().map(|name| match own.get(name.as_str()) {
            Some(values) => Some(values.clone()),
            None => Vector::one(Cell::Null),
        });
        let columns = columns.collect::<Option<_>>()?;
        let keys = self.names.iter();
        let origin = Origin::Groups {
            output: Arc::clone(&self.id),
            keys: keys
                .map(|&name| (name.to_owned(), own[name].clone()))
                .collect(),
        };
        Some(FinishedColumns::new(names, columns, rows, notes, origin))
    }
}
