//! Calculate an output's lines, a chunk at a time, on worker threads.
use super::{
    allocation_entries::WeightReasons,
    at_record,
    batches::{Failure, LINE_CHUNK, Part},
    by_column::{ColumnLines, FinishedColumns, MadeRows, Note},
    checks::Uniqueness,
    evidence_budget,
    expressions::{OutputExpression, features, share_totals},
    finished_rows::FinishedRow,
    grouped_lines::{GroupedLines, key_names},
    lookups::{Matches, detail_parents},
    matched::MatchLists,
    records::{CalculationReads, Fetched, Records, View, fetch_batch, spill_projections},
    shared_lines::SharedPlan,
    status::RowStatus,
    totals::{Numeric, ScopeTotals},
    unwritten::{Recorded, Unwritten},
};
use crate::admission::QUEUED_BATCHES;
use crate::model::*;
use crate::parallel;
use crate::results::{Encoded, Encoder, Record};
use serde::Serialize;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

/// What calculating any output reads. Nothing in it changes while outputs run, so
/// worker threads share it.
#[derive(Clone, Copy)]
pub(super) struct Inputs<'a> {
    /// The recipe as written. `records.recipe` also declares its populations and
    /// the outputs that others read as sources.
    pub(super) declared: &'a Recipe,
    pub(super) records: Records<'a>,
    pub(super) matches: &'a Matches,
    pub(super) uniqueness: &'a Uniqueness,
    /// For each relationship, the lookups each of its keys is read through.
    pub(super) key_paths: &'a BTreeMap<&'a str, Vec<Vec<&'a Relationship>>>,
    pub(super) policy: &'a Policy,
    pub(super) cancel: &'a AtomicBool,
}

impl Inputs<'_> {
    /// Whether every line is recorded as evidence, not only those with a problem.
    pub(super) fn full_evidence(&self) -> bool {
        self.policy.evidence.includes_resolved()
    }

    /// The source whose records `anchor`'s uniqueness checks cover: itself, or the
    /// recipients of a population.
    pub(super) fn checked_source<'s>(&'s self, anchor: &'s str) -> &'s str {
        match self.records.populations.get(anchor) {
            Some(members) => &members.recipients,
            None => anchor,
        }
    }
}

/// An allocation that ran, and why the weights of members did not resolve.
pub(super) struct Allocated<'a> {
    pub(super) declared: &'a Allocation,
    pub(super) outcome: crate::allocation::Outcome,
    pub(super) weight_reasons: WeightReasons,
}

/// Records that the lines of one job reach through a relationship, on average.
const JOB_RECORDS: usize = 8192;

/// How to calculate the lines of one output, decided once for all of them.
pub(super) struct LinePlan<'a> {
    pub(super) inputs: Inputs<'a>,
    pub(super) output: &'a Output,
    /// The relationships that start from the output's anchor.
    pub(super) relationships: Vec<&'a Relationship>,
    /// For each record of a detail output, the lines it belongs to through each
    /// relationship.
    pub(super) parents: Option<Vec<(&'a Relationship, MatchLists)>>,
    pub(super) allocations: Vec<Allocated<'a>>,
    /// Features by name.
    pub(super) features: BTreeMap<&'a str, &'a Expr>,
    pub(super) expressions: Vec<OutputExpression<'a>>,
    /// The input and the filter of each measure of a grouped output.
    pub(super) measures: Vec<(OutputExpression<'a>, Option<OutputExpression<'a>>)>,
    /// The columns of a grouped output's keys.
    pub(super) key_names: Vec<&'a str>,
    /// None of the lines of a grouped output, which each chunk makes a part of.
    pub(super) grouped_lines: GroupedLines,
    /// What selects lines. The filter of a grouped output selects groups instead.
    pub(super) filter: Option<OutputExpression<'a>>,
    /// The fields the calculation reads back from disk, when that is not all.
    projections: Option<CalculationReads<'a>>,
    /// The table's columns when its destination takes encoded rows.
    pub(super) columns: Option<Arc<[String]>>,
    /// The numeric columns whose totals are reported.
    pub(super) kinds: Option<BTreeMap<String, Numeric>>,
    /// The columns a later output reads.
    pub(super) kept_names: Option<crate::record::FieldNames>,
    /// Whether a line's values can go straight to the encoder, in column order.
    /// Grouping, filters and allocations need them by name.
    pub(super) ordered: bool,
    /// The positions of the columns in `kinds`, for ordered lines.
    pub(super) numeric_slots: Vec<usize>,
    /// Identity fields of the population the output has a line per member of.
    pub(super) member_identity: Option<Vec<String>>,
    /// Whether two records can never have the same location.
    pub(super) unique_locations: bool,
}

impl<'a> LinePlan<'a> {
    pub(super) fn new(
        inputs: Inputs<'a>,
        output: &'a Output,
        allocations: Vec<Allocated<'a>>,
        columns: Option<Arc<[String]>>,
        kinds: Option<BTreeMap<String, Numeric>>,
        kept_names: Option<crate::record::FieldNames>,
        unique_locations: bool,
    ) -> Self {
        let Inputs {
            records, matches, ..
        } = inputs;
        let recipe = records.recipe;
        let features = features(recipe);
        let new = |expr| OutputExpression::new(expr, recipe, output, &features);
        let mut expressions: Vec<_> = output.columns.iter().map(|c| new(&c.expr)).collect();
        let mut measures: Vec<_> = output
            .aggregates
            .iter()
            .map(|measure| (new(&measure.expr), measure.filter.as_ref().map(new)))
            .collect();
        let mut filter = output
            .filter
            .as_ref()
            .filter(|_| measures.is_empty())
            .map(new);
        share_totals(
            expressions
                .iter_mut()
                .chain(
                    measures
                        .iter_mut()
                        .flat_map(|(input, filter)| std::iter::once(input).chain(filter)),
                )
                .chain(&mut filter),
        );
        let written = output.columns.iter().map(|c| c.name.as_str());
        let ordered = output.aggregates.is_empty()
            && kept_names.is_none()
            && !output.detail
            && output.filter.is_none()
            && output.allocations.is_empty()
            && columns.as_ref().is_some_and(|names| {
                let names = names.iter().map(String::as_str);
                names.eq(written.chain(["_status", "_reason"]))
            });
        debug_assert!(
            !ordered || (measures.is_empty() && filter.is_none()),
            "measures and filters read a line's values by name"
        );
        Self {
            inputs,
            output,
            relationships: recipe
                .relationships
                .iter()
                .filter(|rel| rel.from == output.anchor)
                .collect(),
            parents: output
                .detail
                .then(|| detail_parents(records, matches, &output.anchor)),
            allocations,
            features,
            expressions,
            measures,
            key_names: key_names(output),
            grouped_lines: GroupedLines::new(output),
            filter,
            projections: calculation_reads(inputs, &[output]),
            numeric_slots: kinds
                .iter()
                .flat_map(|kinds| kinds.keys())
                .filter_map(|name| output.columns.iter().position(|c| &c.name == name))
                .collect(),
            columns,
            kinds,
            kept_names,
            ordered,
            member_identity: crate::validation::population_output(recipe, output)
                .then(|| recipe.source(&output.anchor))
                .flatten()
                .map(|source| source.identity.clone()),
            unique_locations,
        }
    }

    pub(super) fn grouped(&self) -> bool {
        !self.output.aggregates.is_empty()
    }

    /// Whether a later output reads this one's lines.
    pub(super) fn kept(&self) -> bool {
        self.kept_names.is_some()
    }

    /// How many lines a worker takes at a time, out of a batch of `batch` lines, and
    /// how many workers there are.
    pub(super) fn jobs(&self, batch: usize) -> (usize, usize) {
        // Full evidence chunks produce more bytes per line than ordinary
        // output. Smaller jobs keep the queued buffers and the work at the
        // end of each batch smaller.
        let chunk = batch.min(if self.inputs.full_evidence() && self.columns.is_some() {
            LINE_CHUNK / 2
        } else {
            LINE_CHUNK
        });
        // A handful of lines can reach hundreds of thousands of records. Bound the
        // average number a job reaches as well as its lines, and work on one job at a
        // time when a single line already reaches many times that.
        let lines = self.inputs.records.count(&self.output.anchor);
        let reached = self.relationships.iter().map(|rel| {
            let found = self.inputs.matches.candidates[&rel.id].total();
            found.div_ceil(lines.max(1))
        });
        let most = reached.max().unwrap_or(0).max(1);
        let size = chunk.min((JOB_RECORDS / most).max(1));
        let threads = if lines > size && most < 8 * JOB_RECORDS {
            parallel::workers()
        } else {
            1
        };
        (size, threads)
    }

    /// The records that calculating `lines` reads and the run does not hold.
    pub(super) fn fetch(&self, lines: std::ops::Range<usize>) -> Result<Fetched> {
        self.fetch_fields(&lines.collect::<Vec<_>>(), self.projections.as_ref())
    }

    fn fetch_fields(
        &self,
        lines: &[usize],
        fields: Option<&CalculationReads<'_>>,
    ) -> Result<Fetched> {
        fetch_batch(
            self.inputs.records,
            self.inputs.matches,
            (&self.output.anchor, fields),
            lines,
            self.inputs.cancel,
        )
    }

    /// Nothing made yet of the lines of `part`.
    pub(super) fn begin<'u>(&self, part: Part, unwritten: &'u Unwritten) -> Lines<'a, 'u> {
        Lines::new(
            self.grouped_lines.part(),
            self.columns.clone(),
            part,
            unwritten,
        )
    }

    /// Calculate one chunk of lines, and those of the output that shares this pass.
    /// Lines share nothing: what one produces goes to its chunk, and chunks are applied
    /// in order. The second result is `None` when nothing shares the pass or when the
    /// other output has to calculate the chunk itself. Its error does not matter here:
    /// it meets it again in its own pass.
    pub(super) fn calculate<'u>(
        &self,
        job: LineJob,
        unwritten: &'u Unwritten,
        shared: Option<&'u SharedPlan<'a>>,
    ) -> (Lines<'a, 'u>, Option<Lines<'a, 'u>>) {
        let lines: Vec<usize> = job.part.lines.clone().collect();
        let mut out = self.begin(job.part.clone(), unwritten);
        // A failure to read what only the other output needs is not this one's.
        let both = shared.and_then(|shared| {
            let made = shared.begin(&job.part)?;
            let fetched = self.fetch_fields(&lines, shared.reads.as_ref());
            Some((shared, made, fetched.ok()?))
        });
        let (fetched, whole, mut next) = match both {
            Some((shared, made, fetched)) => {
                let next = Some((&shared.plan, made));
                (Ok(fetched), shared.reads.is_none(), next)
            }
            None => {
                let fetched = self.fetch_fields(&lines, self.projections.as_ref());
                (fetched, self.projections.is_none(), None)
            }
        };
        let fetched = match fetched {
            Ok(fetched) => fetched,
            Err(error) => {
                out.failure = Some(Failure::Read(error));
                return (out, None);
            }
        };
        let chunk = Chunk {
            batch: job.batch.as_ref(),
            lines: &lines,
            fetched,
            whole,
            complete: OnceCell::new(),
        };
        for &index in &lines {
            if let Err(error) = self.line(index, &chunk, &mut out, &mut next) {
                let view = chunk.view(self);
                let reference = &view.row(&self.output.anchor, index).reference;
                out.failure = Some(Failure::Line(at_record(error, reference)));
                break;
            }
        }
        (out, next.map(|(_, made)| made))
    }

    /// Calculate `lines` for what they say of themselves and for their evidence, which goes
    /// to `out` with what counts them. Their values are calculated by column. None when a
    /// line fails or is not eligible.
    pub(super) fn apart(&self, lines: Vec<usize>, out: &mut Lines) -> Option<Vec<Note>> {
        let fetched = self.fetch_fields(&lines, self.projections.as_ref());
        let chunk = Chunk {
            batch: None,
            lines: &lines,
            fetched: fetched.ok()?,
            whole: self.projections.is_none(),
            complete: OnceCell::new(),
        };
        out.apart = Some(Vec::with_capacity(lines.len()));
        for &index in &lines {
            self.line(index, &chunk, out, &mut None).ok()?;
        }
        out.apart.take().filter(|said| said.len() == lines.len())
    }
}

/// The fields that calculating `outputs`, which have the same anchor, reads from
/// records the run does not hold, or `None` when it has to read them whole.
pub(super) fn calculation_reads<'a>(
    inputs: Inputs<'a>,
    outputs: &[&'a Output],
) -> Option<CalculationReads<'a>> {
    let Records {
        streams,
        populations,
        ..
    } = inputs.records;
    if inputs.full_evidence()
        || outputs.iter().any(|output| !output.graduated.is_empty())
        || !(streams.spills() || !populations.is_empty())
    {
        return None;
    }
    let expressions = outputs.iter().flat_map(|output| {
        let measures = output
            .aggregates
            .iter()
            .flat_map(|aggregate| std::iter::once(&aggregate.expr).chain(&aggregate.filter));
        output
            .columns
            .iter()
            .map(|column| &column.expr)
            .chain(&output.eligibility)
            .chain(&output.filter)
            .chain(measures)
    });
    let reads = spill_projections(inputs.records, expressions, (&outputs[0].anchor, &[]));
    (!reads.projections.is_empty() || !populations.is_empty()).then_some(reads)
}

/// The records one chunk of lines reads.
pub(super) struct Chunk<'j> {
    /// A streamed anchor's current batch.
    batch: Option<&'j (usize, Arc<Vec<Row>>)>,
    lines: &'j [usize],
    /// Records read back from disk, with only the fields calculating needs.
    fetched: Fetched,
    /// Whether those records have all their fields.
    whole: bool,
    /// The same records whole, read when a line first records evidence. Lines of a
    /// chunk often share candidates, so they are read together.
    complete: OnceCell<Fetched>,
}

impl Chunk<'_> {
    /// The records as lines calculate from them.
    pub(super) fn view<'v>(&'v self, plan: &'v LinePlan<'_>) -> View<'v> {
        View {
            held: plan.inputs.records.sources,
            batch: self
                .batch
                .map(|(first, rows)| (plan.output.anchor.as_str(), *first, rows.as_slice())),
            fetched: &self.fetched,
        }
    }

    /// The records as evidence shows them: whole.
    pub(super) fn complete_view<'v>(&'v self, plan: &'v LinePlan<'_>) -> Result<View<'v>> {
        let view = self.view(plan);
        if self.whole {
            return Ok(view);
        }
        if self.complete.get().is_none() {
            let read = plan.fetch_fields(self.lines, None)?;
            let _ = self.complete.set(read);
        }
        Ok(View {
            fetched: self.complete.get().unwrap_or(&self.fetched),
            ..view
        })
    }
}

/// One chunk of an anchor's lines for a worker.
pub(super) struct LineJob {
    /// A streamed anchor's current batch: the position of its first record and
    /// its records.
    pub(super) batch: Option<(usize, Arc<Vec<Row>>)>,
    pub(super) part: Part,
}

/// A thread decoding one streamed anchor's records into batches, at most
/// [`QUEUED_BATCHES`] ahead of the lines.
pub(super) struct Decoder<'scope> {
    pub(super) batches: mpsc::Receiver<(usize, Vec<Row>)>,
    pub(super) thread: std::thread::ScopedJoinHandle<'scope, Result<()>>,
}

impl<'scope> Decoder<'scope> {
    /// `None` when the system refuses a thread; the caller then decodes.
    pub(super) fn start(
        scope: &'scope std::thread::Scope<'scope, '_>,
        streams: &'scope crate::adapters::Streams,
        anchor: &'scope str,
        batch_rows: usize,
        cancel: &'scope AtomicBool,
    ) -> Option<Self> {
        let (send, batches) = mpsc::sync_channel(QUEUED_BATCHES);
        let thread = parallel::spawn(scope, move || {
            streams.read(anchor, batch_rows, cancel, &mut |first, rows| {
                // Nobody receives once the run has failed.
                send.send((first, rows))
                    .map_err(|_| Error::new("CANCELLED", Phase::Execution, "run cancelled"))
            })
        })?;
        Some(Self { batches, thread })
    }
    /// Give each batch to `each`, then the decoding's own result.
    pub(super) fn drain(self, mut each: impl FnMut(usize, Vec<Row>) -> Result<()>) -> Result<()> {
        let taken = self
            .batches
            .iter()
            .try_for_each(|(first, rows)| each(first, rows));
        // Closing the channel stops a decoder whose batches are not wanted.
        drop(self.batches);
        let decoded = match self.thread.join() {
            Ok(decoded) => decoded,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        taken.and(decoded)
    }
}

/// What a chunk of anchor lines produced, applied to the run in line order.
pub(super) struct Lines<'a, 'u> {
    /// Rows and evidence records in the order the lines made them.
    pub(super) items: Vec<Encoded>,
    /// Rows made by column, which are not among the items.
    pub(super) rows: Option<MadeRows>,
    pub(super) encoder: Encoder,
    /// The error that ended the chunk, after everything in `items`.
    pub(super) failure: Option<Failure>,
    pub(super) part: Part,
    pub(super) eligible: usize,
    pub(super) selected: usize,
    /// Selected lines whose evidence the policy does not ask for.
    pub(super) unrecorded: usize,
    pub(super) agreed_duplicate_recorded: usize,
    pub(super) statuses: BTreeMap<RowStatus, usize>,
    /// Each selected line of a primary output, and whether it resolved.
    pub(super) resolved: Vec<(usize, bool)>,
    /// Selected lines that resolved and are not among those.
    pub(super) matched: Vec<std::ops::Range<usize>>,
    /// The source location of each selected line.
    pub(super) locations: Vec<String>,
    /// What the lines of a grouped output give to their groups.
    pub(super) grouped: GroupedLines,
    /// The same of lines calculated by column.
    pub(super) grouped_columns: Option<ColumnLines>,
    pub(super) totals: ScopeTotals,
    /// Rows that a later output reads.
    pub(super) finished: Vec<FinishedRow>,
    pub(super) finished_columns: Option<FinishedColumns<'a>>,
    /// What lines say of themselves, while others than these make their values.
    pub(super) apart: Option<Vec<Note>>,
    /// Lines the final filter left out that did not resolve, and the evidence
    /// records of every line it left out.
    pub(super) excluded_unresolved: usize,
    pub(super) excluded_recorded: usize,
    pub(super) recording: std::time::Duration,
    recorded: Recorded<'u>,
}

impl<'u> Lines<'_, 'u> {
    fn new(
        grouped: GroupedLines,
        columns: Option<Arc<[String]>>,
        part: Part,
        unwritten: &'u Unwritten,
    ) -> Self {
        Self {
            recorded: Recorded::new(unwritten, part.lines.start),
            items: Vec::new(),
            rows: None,
            encoder: Encoder::new(columns),
            failure: None,
            part,
            eligible: 0,
            selected: 0,
            unrecorded: 0,
            agreed_duplicate_recorded: 0,
            statuses: BTreeMap::new(),
            resolved: Vec::new(),
            matched: Vec::new(),
            locations: Vec::new(),
            grouped,
            grouped_columns: None,
            totals: ScopeTotals::default(),
            finished: Vec::new(),
            finished_columns: None,
            apart: None,
            excluded_unresolved: 0,
            excluded_recorded: 0,
            recording: std::time::Duration::ZERO,
        }
    }
    pub(super) fn row(&mut self, row: BTreeMap<String, Value>) -> Result<()> {
        let item = self.encoder.row(row)?;
        self.items.push(item);
        Ok(())
    }
    pub(super) fn record(&mut self, kind: Record, record: impl Serialize) -> Result<()> {
        let item = self.encoder.record(kind, &record)?;
        let exceeds = self.recorded.add(item.bytes());
        self.items.push(item);
        if exceeds {
            // Writing what is recorded up to here fails first, with the exact size.
            return Err(evidence_budget("evidence exceeds limits.output_bytes"));
        }
        Ok(())
    }
}
