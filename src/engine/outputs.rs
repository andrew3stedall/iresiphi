//! Produce the outputs of a recipe in order: rows and evidence go to their
//! destination as they are made, and counts and totals stay for the manifest.
use super::{
    Execution,
    batches::{BatchErrors, LINE_CHUNK, Part},
    by_column::{self, ColumnPlan, RankedColumns, Reads},
    check,
    checks::{ClashGroup, check_population},
    finished_rows::Finished,
    grouped_lines::GroupedParts,
    groups::Grouper,
    key_values,
    lines::{Allocated, Decoder, Inputs, LineJob, LinePlan, Lines},
    populations::{Materialized, Members, population_activity},
    progress::Progress,
    records::Records,
    shared_lines::{KeptLines, SharedPlan, repeats},
    status::RowStatus,
    summaries,
    totals::ReviewTotals,
    unwritten::Unwritten,
};
use crate::evidence::{DuplicateGroup, DuplicateMember, Reference};
use crate::model::*;
use crate::parallel;
use crate::results::{Record, Results, Rows, encoding_error, size};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;
use std::{collections::HashSet, time::Duration};

/// What the outputs produced so far.
struct Written<'a, 'r> {
    inputs: Inputs<'a>,
    /// The columns that the outputs so far have read.
    reads: Reads<'a>,
    /// The order of the values that they have grouped by.
    ranked: RankedColumns,
    results: Results<'r>,
    totals: ReviewTotals,
    /// Rows that a later output reads.
    finished: Finished<'a>,
    diagnostics: Vec<Error>,
    counts: serde_json::Map<String, serde_json::Value>,
    /// Per output and allocation, how it divided its quantity.
    allocations: BTreeMap<String, serde_json::Value>,
    /// Per output with a line per member of a population, what that population is.
    populations: BTreeMap<String, serde_json::Value>,
    /// For each record that anchors an output other than a detail one, whether it
    /// resolved in every output that selects it. A record that several outputs read
    /// is counted once.
    resolved: BTreeMap<&'a str, Vec<Option<bool>>>,
    /// Lines that the outputs selected.
    selected: usize,
    agreed_duplicate_recorded: usize,
    /// Outputs that summarise another output.
    summaries: usize,
    /// Primary evidence records that are not of a line its output selected.
    other_evidence: usize,
    /// What the pass of the output before made for the next one.
    ahead: Option<Ahead<'a>>,
    evidence_time: Duration,
}

/// What the pass of one output made for the next.
struct Ahead<'a> {
    /// The rest of the lines use it too: their groups join those already made.
    plan: LinePlan<'a>,
    tally: Tally,
    kept: KeptLines,
}

/// What the lines of one output came to.
#[derive(Default)]
struct Tally {
    eligible: usize,
    selected: usize,
    statuses: BTreeMap<RowStatus, usize>,
    /// Selected lines whose evidence the policy does not ask for.
    unrecorded: usize,
    excluded_unresolved: usize,
    excluded_recorded: usize,
    /// Lines of a grouped output, to group once all of them are known.
    grouped: GroupedParts,
    locations: HashSet<String>,
    /// Selected lines whose source location was already selected.
    repeated: usize,
    /// Time the workers spent recording, added up.
    recording: Duration,
}

impl Tally {
    fn status(&self, status: RowStatus) -> usize {
        self.statuses.get(&status).copied().unwrap_or(0)
    }
}

/// Calculate and write every output, and report what the run checked while doing so.
pub(super) fn write_outputs(
    inputs: Inputs<'_>,
    populations: &Materialized,
    bindings: &Bindings,
    rows: &mut dyn Rows,
    diagnostics: Vec<Error>,
    executing: Instant,
    progress: &mut Progress,
) -> Result<Execution> {
    let started = Instant::now();
    let mut written = Written::new(inputs, populations.retained, rows, diagnostics)?;
    written.record_duplicate_groups()?;
    std::thread::scope(|scope| {
        let mut decoders = Decoders {
            scope,
            inputs,
            ahead: None,
        };
        for (position, output) in inputs.records.recipe.outputs.iter().enumerate() {
            progress.nodes.push(format!("output:{}", output.id));
            written.results.begin(&output.id)?;
            if inputs.records.recipe.output(&output.anchor).is_some() {
                written.summarise(output)?;
            } else {
                // Each position of a JSON array is visited once and a repeated object
                // key is rejected, so a pointer never names two records. The location of
                // a record held by column is worked out from its position in the file. That
                // of a member is its recipient's with the period.
                let binding = bindings.get(inputs.checked_source(&output.anchor));
                let members = inputs.records.populations.get(&output.anchor);
                let unique_locations = (binding.is_some_and(|b| b.adapter.reads_json())
                    || inputs
                        .records
                        .every(&output.anchor)
                        .rows()
                        .columns()
                        .is_some())
                    && members.is_none_or(Members::periods_end_locations);
                written.lines(position, output, unique_locations, &mut decoders, progress)?;
                written.describe_population(output, &populations.info);
            }
        }
        Ok(())
    })?;
    let execution = written.finish(executing, progress)?;
    progress.took("outputs", started);
    Ok(execution)
}

impl<'a, 'r> Written<'a, 'r> {
    fn new(
        inputs: Inputs<'a>,
        retained: usize,
        rows: &'r mut dyn Rows,
        diagnostics: Vec<Error>,
    ) -> Result<Self> {
        let recipe = inputs.records.recipe;
        let mut results = Results::new(rows, inputs.policy);
        results.start()?;
        let Inputs {
            records,
            matches,
            key_paths,
            cancel,
            ..
        } = inputs;
        Ok(Self {
            inputs,
            reads: Reads::new(records, matches, key_paths, cancel),
            ranked: RankedColumns::default(),
            results,
            totals: ReviewTotals::new(recipe),
            finished: Finished::new(recipe, retained, inputs.policy),
            diagnostics,
            counts: serde_json::Map::new(),
            allocations: BTreeMap::new(),
            populations: BTreeMap::new(),
            resolved: BTreeMap::new(),
            selected: 0,
            agreed_duplicate_recorded: 0,
            summaries: 0,
            other_evidence: 0,
            ahead: None,
            evidence_time: Duration::ZERO,
        })
    }

    /// Record every group of clashing records, whether or not an output reads its source.
    /// Lines refer to the groups by number.
    fn record_duplicate_groups(&mut self) -> Result<()> {
        let started = Instant::now();
        for source in &self.inputs.declared.sources {
            if let Some(clashes) = self.inputs.uniqueness.get(&source.id) {
                for group in &clashes.groups {
                    self.record_duplicate_group(source, group)?;
                }
            }
        }
        self.evidence_time += started.elapsed();
        Ok(())
    }

    fn record_duplicate_group(&mut self, source: &Source, group: &ClashGroup) -> Result<()> {
        let rows = &self.inputs.records.sources[&source.id];
        let mut records = Vec::new();
        let mut bytes = 0;
        for (nth, &index) in group.members.iter().enumerate() {
            if nth % 1024 == 0 {
                check(self.inputs.cancel)?;
                self.results.room_for(bytes)?;
            }
            let row = rows.at(index);
            let member = DuplicateMember {
                identity: key_values(row, &source.identity),
                reference: Reference::stored(row),
            };
            bytes += size(&member)?;
            records.push(member);
        }
        let record = DuplicateGroup {
            check: &group.check_id,
            group: group.number,
            group_size: group.members.len(),
            key: key_values(rows.at(group.members[0]), &group.keys),
            keys: &group.keys,
            records,
            source: &source.id,
        };
        let record = serde_json::to_value(record).map_err(encoding_error)?;
        self.results.record(Record::Duplicate, record)
    }

    /// Write an output that summarises the rows of another.
    fn summarise(&mut self, output: &'a Output) -> Result<()> {
        let (count, recorded) = summaries::summarise(
            self.inputs.records.recipe,
            output,
            &self.ranked,
            &mut self.finished,
            &mut self.results,
            self.inputs.policy,
            self.inputs.cancel,
        )?;
        self.ranked.forget_unused();
        self.counts.insert(output.id.clone(), count);
        self.other_evidence += recorded;
        self.summaries += 1;
        Ok(())
    }

    /// Write an output that has a line per record of a source or member of a
    /// population, or that groups such lines.
    fn lines<'s>(
        &mut self,
        position: usize,
        output: &'a Output,
        unique_locations: bool,
        decoders: &mut Decoders<'s, '_, 'a>,
        progress: &Progress,
    ) -> Result<()>
    where
        'a: 's,
    {
        let records = self.inputs.records;
        let held = self.finished.retained;
        let allocations = self.allocate(output)?;
        let entries = self.finished.retained - held;
        // The destination takes the evidence of every output as it takes that of this one.
        let columns = self.results.columns(&output.id).map(Arc::from);
        let line_plan = |output: &'a Output, allocations| {
            LinePlan::new(
                self.inputs,
                output,
                allocations,
                columns.clone(),
                self.totals.kinds(&output.id),
                self.finished.names(&output.id),
                unique_locations,
            )
        };
        let (plan, made) = match self.ahead.take() {
            Some(Ahead { plan, tally, kept }) => (plan, Some((tally, kept))),
            None => (line_plan(output, allocations), None),
        };
        let by_column = match made {
            Some(_) => None,
            None => ColumnPlan::new(&mut self.reads, &plan),
        };
        // Full evidence would soon be more than is kept for a later output, and by column
        // the next one calculates its own lines as fast.
        let shared = records.recipe.outputs.get(position + 1).filter(|next| {
            made.is_none()
                && by_column.is_none()
                && !self.inputs.full_evidence()
                && repeats(output, next)
        });
        let shared = shared.map(|next| SharedPlan::new(line_plan(next, vec![]), output));
        let recorded_before = self.results.count(Record::Primary);
        let (mut tally, later) = self.calculate(
            &plan,
            by_column.as_ref(),
            made,
            shared.as_ref(),
            position,
            decoders,
        )?;
        let later = shared.zip(later);
        self.ahead = later.map(|(shared, (tally, kept))| Ahead {
            plan: shared.plan,
            tally,
            kept,
        });
        let recorded = self.results.count(Record::Primary) - recorded_before;
        let anchor_records = records.count(&output.anchor);
        check_population(
            output,
            anchor_records,
            tally.selected,
            tally.repeated,
            tally.eligible,
            recorded - tally.excluded_recorded + tally.unrecorded,
            if plan.grouped() {
                tally.grouped.len()
            } else {
                self.results.rows_in(&output.id)
            },
        )?;
        self.selected += tally.selected;
        self.other_evidence += tally.excluded_recorded;
        self.finished.retained -= entries;

        // A source that applied the eligibility itself holds more records than the
        // run scanned.
        let read = progress.reads.get(&output.anchor);
        let source_rows = read.map_or(anchor_records, |read| read.rows);
        let mut count = if plan.grouped() {
            self.write_groups(&plan, &mut tally, source_rows)?
        } else {
            self.count_lines(output, &tally, source_rows)
        };
        if plan.kept() && !plan.grouped() && output.filter.is_some() {
            count["excluded_unresolved_rows"] = tally.excluded_unresolved.into();
        }
        let checked = self.inputs.checked_source(&output.anchor);
        if self.inputs.uniqueness.contains_key(checked) {
            count["duplicate_rows"] = tally.status(RowStatus::Duplicate).into();
        }
        self.counts.insert(output.id.clone(), count);
        Ok(())
    }

    /// Run the allocations of `output` over every member of its population. No row is
    /// selected yet, so the output's filter never changes what a share is taken of.
    /// Their entries count toward `limits.retained_bytes` until the lines are made.
    fn allocate(&mut self, output: &'a Output) -> Result<Vec<Allocated<'a>>> {
        let mut allocations = vec![];
        for declared in &output.allocations {
            check(self.inputs.cancel)?;
            let (mut allocated, bytes) = by_column::allocate(
                &mut self.reads,
                self.inputs,
                (output, declared),
                self.finished.retained,
            )?;
            self.finished.retained = self.finished.retained.saturating_add(bytes);
            let outcome = &mut allocated.outcome;
            self.diagnostics.append(&mut outcome.warnings);
            for partition in std::mem::take(&mut outcome.partitions) {
                self.results.record(Record::Allocation, partition)?;
            }
            let summaries = self.allocations.entry(output.id.clone());
            let summaries = summaries.or_insert_with(|| serde_json::json!({}));
            summaries[declared.name.as_str()] = outcome.summary.clone();
            allocations.push(allocated);
        }
        Ok(allocations)
    }

    /// Calculate the lines of `plan` that are not `made` yet, on worker threads, and
    /// those of the output that shares the pass, whose result comes second. This thread
    /// decodes the records of a streamed anchor and writes what the workers made, in
    /// line order.
    fn calculate<'s>(
        &mut self,
        plan: &LinePlan<'a>,
        by_column: Option<&ColumnPlan<'a>>,
        made: Option<(Tally, KeptLines)>,
        shared: Option<&SharedPlan<'a>>,
        position: usize,
        decoders: &mut Decoders<'s, '_, 'a>,
    ) -> Result<(Tally, Option<(Tally, KeptLines)>)>
    where
        'a: 's,
    {
        let anchor = plan.output.anchor.as_str();
        let count = self.inputs.records.count(anchor);
        let (mut tally, kept) = made.unwrap_or_default();
        let made = kept.lines;
        let mut errors = BatchErrors::holding(self.write_kept(plan.output, kept)?);
        if made == count && made > 0 {
            return Ok((tally, None));
        }
        let batch = self.inputs.policy.limits.batch_rows.max(1);
        let (by_line, threads) = plan.jobs(batch);
        let size = by_column.map_or(by_line, |plans| plans.chunk(plan, batch, by_line));
        let next = position + 1 + usize::from(shared.is_some());
        let decoder = (count > size)
            .then(|| decoders.take(position, next, anchor, size))
            .flatten();
        if !plan.output.detail {
            let lines = self.resolved.entry(anchor);
            lines.or_insert_with(|| vec![None; count]);
        }
        let mut later = shared.map(|shared| (shared, Tally::default(), KeptLines::default()));
        let (limit, written) = self.results.budget();
        let unwritten = Unwritten::new(limit, written);
        // The lines of a part that is not made by column. Those after an error are made too:
        // it counts once every part of its batch is there.
        let one_by_one = |part: &Part| {
            let parts = part.split(by_line);
            let lines = |part| plan.calculate(LineJob { batch: None, part }, &unwritten, None);
            parts.map(lines).collect::<Vec<_>>()
        };
        let calculate = |job: LineJob| match by_column {
            Some(plans) => match plans.calculate(plan, &job.part, &unwritten) {
                Some(made) => vec![(made, None)],
                None => one_by_one(&job.part),
            },
            None => vec![plan.calculate(job, &unwritten, shared)],
        };
        parallel::ordered(
            threads,
            calculate,
            |submit| submit_lines(plan.inputs, anchor, (made, size), decoder, submit),
            |mut parts| {
                check(plan.inputs.cancel)?;
                if let [(made, None)] = &parts[..]
                    && !self.has_room(made)
                {
                    // Counted one by one, the lines say which of them goes past a limit.
                    parts = one_by_one(&made.part);
                }
                for (mut made, next) in parts {
                    let (part, failure) = (made.part.clone(), made.failure.take());
                    let read = |batch| plan.fetch(batch);
                    let applied = errors.apply(&part, failure, read, |failure| {
                        self.apply(plan.output, &mut tally, made, failure)
                    });
                    unwritten.wrote(part.lines.start, self.results.budget().1);
                    if let Some((shared, tally, kept)) = &mut later
                        && let Some(next) = shared.keep(next, kept)
                    {
                        self.count(shared.plan.output, tally, next)?;
                    }
                    applied?;
                }
                Ok(())
            },
        )?;
        errors.finish()?;
        // Workers record at the same time: count their share of the wall time.
        let mut recording = tally.recording;
        let later = later.map(|(_, mut tally, kept)| {
            recording += std::mem::take(&mut tally.recording);
            (tally, kept)
        });
        self.evidence_time += recording / threads.max(1) as u32;
        Ok((tally, later))
    }

    /// Write the evidence of the lines of `output` that were made ahead of its turn.
    /// Returns an error of a batch whose last lines are not made yet: a failed read of
    /// one of those would come first.
    fn write_kept(&mut self, output: &Output, kept: KeptLines) -> Result<Option<Error>> {
        let writing = Instant::now();
        for chunk in kept.evidence {
            check(self.inputs.cancel)?;
            let items = chunk.items.into_iter().map(Ok);
            let written = self
                .results
                .encoded_chunk(&output.id, items, &chunk.encoder);
            match written {
                Err(error) if chunk.part.batch.end > kept.lines => return Ok(Some(error)),
                written => written?,
            }
        }
        self.evidence_time += writing.elapsed();
        Ok(None)
    }

    /// Whether what lines made by column is certainly within the limits.
    fn has_room(&self, made: &Lines<'_, '_>) -> bool {
        let kept = made.finished_columns.as_ref();
        kept.is_none_or(|rows| rows.bytes() <= self.finished.budget())
            && made
                .rows
                .as_ref()
                .is_none_or(|rows| rows.fit(&self.results, &made.items))
    }

    /// Write what one chunk of lines made and count it. `failure` is the error of the
    /// line the chunk stopped at.
    fn apply(
        &mut self,
        output: &'a Output,
        tally: &mut Tally,
        mut made: Lines<'a, '_>,
        failure: Option<Error>,
    ) -> Result<()> {
        let cancel = self.inputs.cancel;
        check(cancel)?;
        if let Some(rows) = made.rows.take() {
            rows.write(&output.id, &mut self.results)?;
        }
        let recording = Instant::now();
        let items = std::mem::take(&mut made.items)
            .into_iter()
            .enumerate()
            .map(|(n, item)| {
                if n % LINE_CHUNK == LINE_CHUNK - 1 {
                    check(cancel)?;
                }
                Ok(item)
            });
        self.results
            .encoded_chunk(&output.id, items, &made.encoder)?;
        if let Some(error) = failure {
            return Err(error);
        }
        self.count(output, tally, made)?;
        self.evidence_time += recording.elapsed();
        Ok(())
    }

    /// Count what one chunk of lines made, beside what is written of it.
    fn count(&mut self, output: &'a Output, tally: &mut Tally, made: Lines<'a, '_>) -> Result<()> {
        tally.eligible += made.eligible;
        tally.selected += made.selected;
        tally.unrecorded += made.unrecorded;
        tally.excluded_unresolved += made.excluded_unresolved;
        tally.excluded_recorded += made.excluded_recorded;
        tally.recording += made.recording;
        match made.grouped_columns {
            Some(lines) => tally.grouped.push_columns(lines),
            None => tally.grouped.push(made.grouped),
        }
        for (status, count) in made.statuses {
            *tally.statuses.entry(status).or_default() += count;
        }
        for location in made.locations {
            tally.repeated += usize::from(!tally.locations.insert(location));
        }
        if let Some(lines) = self.resolved.get_mut(output.anchor.as_str()) {
            for (index, matched) in made.resolved {
                *lines[index].get_or_insert(true) &= matched;
            }
            for range in made.matched {
                for line in &mut lines[range] {
                    line.get_or_insert(true);
                }
            }
        }
        for row in made.finished {
            self.finished.keep(&output.id, row)?;
        }
        if let Some(rows) = made.finished_columns {
            self.finished.keep_columns(&output.id, rows);
        }
        self.totals.merge(&output.id, made.totals);
        self.agreed_duplicate_recorded += made.agreed_duplicate_recorded;
        Ok(())
    }

    /// Group the lines of `output` and write the groups.
    fn write_groups(
        &mut self,
        plan: &LinePlan<'a>,
        tally: &mut Tally,
        source_rows: usize,
    ) -> Result<serde_json::Value> {
        let output = plan.output;
        let records = self.inputs.records;
        let lines = std::mem::take(&mut tally.grouped);
        let line_count = lines.len();
        let anchors = records.every(&output.anchor);
        let grouper = Grouper {
            recipe: records.recipe,
            output,
            reference: &|record| anchors.at(record).reference(),
            policy: self.inputs.policy,
            cancel: self.inputs.cancel,
            ranked: &self.ranked,
        };
        let none = &plan.grouped_lines;
        let grouping = grouper.write(lines, none, &mut self.results, &mut self.finished)?;
        self.ranked.forget_unused();
        let matched = tally.status(RowStatus::Matched);
        Ok(serde_json::json!({
            "source_rows": source_rows,
            "eligible_rows": tally.eligible,
            "output_rows": grouping.rows,
            "group_rows": grouping.groups,
            "resolved_rows": matched,
            "unresolved_rows": line_count - matched,
            "aggregate_null_inputs": grouping.null_inputs,
        }))
    }

    fn count_lines(&self, output: &Output, tally: &Tally, source_rows: usize) -> serde_json::Value {
        let output_rows = self.results.rows_in(&output.id);
        let mut count = serde_json::json!({
            "source_rows": source_rows,
            "eligible_rows": tally.eligible,
            "output_rows": output_rows,
        });
        let matched = tally.status(RowStatus::Matched);
        if output.detail {
            count["parented_rows"] = matched.into();
            count["orphan_rows"] = tally.status(RowStatus::Unmatched).into();
            count["ambiguous_parent_rows"] = tally.status(RowStatus::Ambiguous).into();
        } else {
            count["resolved_rows"] = matched.into();
            count["unresolved_rows"] = (output_rows - matched).into();
        }
        count
    }

    /// Report the population that `output` has a line per member of, if it has one.
    fn describe_population(&mut self, output: &Output, info: &BTreeMap<String, serde_json::Value>) {
        let Inputs {
            records, matches, ..
        } = self.inputs;
        if let Some(population) = records.recipe.population(&output.anchor) {
            let mut report = info[&population.id].clone();
            report["activity"] = population_activity(records, output, matches);
            self.populations.insert(output.id.clone(), report);
        }
    }

    /// Finish the tables, and report what held for every output.
    fn finish(mut self, executing: Instant, progress: &mut Progress) -> Result<Execution> {
        let recipe = self.inputs.records.recipe;
        self.report_lines(recipe, progress);
        if !self.allocations.is_empty() {
            let partitions = self.results.count(Record::Allocation);
            progress.pass(
                "allocation.conservation",
                format!("full: {partitions} allocation partitions; assigned sum plus residual equals the source quantity exactly in each"),
            );
        }
        let evidence_coverage = self.evidence_coverage();
        let totals = self.totals.finish(recipe, &self.allocations)?;
        let finishing = Instant::now();
        let result_bytes = self.results.finish()?;
        self.evidence_time += finishing.elapsed();
        let spent = crate::adapters::micros(executing);
        let evidence = u64::try_from(self.evidence_time.as_micros()).unwrap_or(u64::MAX);
        let evidence = evidence.min(spent);
        *progress.phases.entry("evidence").or_default() += evidence;
        *progress.phases.entry("execution").or_default() += spent - evidence;
        progress.pass("evidence", evidence_coverage);
        let lines = || self.resolved.values().flatten().flatten();
        Ok(Execution {
            records: std::array::from_fn(|i| self.results.count(Record::ALL[i])),
            result_bytes,
            resolved: lines().filter(|&&matched| matched).count(),
            unresolved: lines().filter(|&&matched| !matched).count(),
            populations: self.populations,
            allocations: self.allocations,
            diagnostics: self.diagnostics,
            counts: self.counts,
            totals,
        })
    }

    fn report_lines(&self, recipe: &Recipe, progress: &mut Progress) {
        let summaries = self.summaries;
        let read_again = if summaries == 0 {
            String::new()
        } else {
            format!("; {summaries} outputs each read every row of another output once")
        };
        let evidence = if self.inputs.full_evidence() {
            " and evidence"
        } else {
            ""
        };
        progress.pass(
            "output.population",
            format!(
                "full: {} anchor lines across {} outputs each appear once in their output{evidence}; no line was added, dropped or repeated by lookups or detail{read_again}",
                self.selected,
                recipe.outputs.len() - summaries,
            ),
        );
    }

    fn evidence_coverage(&self) -> String {
        let [primary, candidates, details] =
            [Record::Primary, Record::Candidate, Record::Detail].map(|r| self.results.count(r));
        let recorded = primary - self.other_evidence;
        let selected = self.selected;
        let coverage = if self.inputs.full_evidence() {
            "complete".to_string()
        } else if self.agreed_duplicate_recorded == 0 {
            format!(
                "problems only: {recorded} of {selected} selected lines did not resolve and are recorded; resolved lines are counted, not recorded (policy evidence: problems)"
            )
        } else {
            format!(
                "problems only: {recorded} of {selected} selected lines did not resolve or resolved through agreeing duplicate candidates and are recorded; clean resolved lines are counted, not recorded (policy evidence: problems)"
            )
        };
        format!(
            "{coverage}: {primary} primary, {candidates} candidate and {details} detail evidence records within the declared bounds"
        )
    }
}

/// The threads that decode streamed anchors.
struct Decoders<'scope, 'env, 'a> {
    scope: &'scope std::thread::Scope<'scope, 'env>,
    inputs: Inputs<'a>,
    /// The decoder of a later output, by its position. It starts while the output
    /// before it still runs.
    ahead: Option<(usize, Decoder<'scope>)>,
}

impl<'scope, 'a: 'scope> Decoders<'scope, '_, 'a> {
    /// The decoder for the output at `position`, when its anchor is streamed. Also
    /// starts the one for the first streamed output of more than `size` lines from
    /// position `next` on.
    fn take(
        &mut self,
        position: usize,
        next: usize,
        anchor: &'a str,
        size: usize,
    ) -> Option<Decoder<'scope>> {
        let Records {
            recipe,
            sources,
            streams,
            ..
        } = self.inputs.records;
        let decoder = match self.ahead.take_if(|(at, _)| *at == position) {
            Some((_, started)) => Some(started),
            None if streams.contains(anchor) => self.start(anchor),
            None => None,
        };
        if self.ahead.is_none() {
            let mut later = recipe.outputs.iter().enumerate().skip(next);
            self.ahead = later
                .find(|(_, next)| {
                    streams.contains(&next.anchor) && sources[&next.anchor].len() > size
                })
                .and_then(|(at, next)| Some((at, self.start(&next.anchor)?)));
        }
        decoder
    }

    fn start(&self, anchor: &'a str) -> Option<Decoder<'scope>> {
        let Inputs {
            records,
            policy,
            cancel,
            ..
        } = self.inputs;
        Decoder::start(
            self.scope,
            records.streams,
            anchor,
            policy.limits.batch_rows,
            cancel,
        )
    }
}

/// Submit the lines of `anchor` from `first_line` on, in chunks of `size`.
fn submit_lines(
    inputs: Inputs<'_>,
    anchor: &str,
    (first_line, size): (usize, usize),
    decoder: Option<Decoder<'_>>,
    submit: &mut dyn FnMut(LineJob) -> Result<()>,
) -> Result<()> {
    let Records { streams, .. } = inputs.records;
    let batch_rows = inputs.policy.limits.batch_rows;
    if !streams.contains(anchor) {
        let count = inputs.records.count(anchor);
        return Part::all(count, batch_rows.max(1), size)
            .filter(|part| part.lines.start >= first_line)
            .try_for_each(|part| submit(LineJob { batch: None, part }));
    }
    let mut submit_batch = |first: usize, rows: Vec<Row>| {
        let lines = first..first + rows.len();
        let rows = Arc::new(rows);
        let mut parts = Part::of(lines, size).filter(|part| part.lines.start >= first_line);
        parts.try_for_each(|part| {
            let batch = Some((first, rows.clone()));
            submit(LineJob { batch, part })
        })
    };
    match decoder {
        Some(decoder) => decoder.drain(submit_batch),
        None => streams.read(anchor, batch_rows, inputs.cancel, &mut submit_batch),
    }
}
