//! Produce the outputs of a recipe in order: rows and evidence go to their
//! destination as they are made, and counts and totals stay for the manifest.
use super::{
    Execution, LINE_CHUNK,
    by_column::{self, ColumnLines, ColumnPlan, RankedColumns, Reads},
    check,
    checks::{ClashGroup, check_population},
    finished_rows::Finished,
    groups::Grouper,
    key_values,
    lines::{Allocated, Inputs, LinePlan, Lines},
    populations::{Materialized, Members, population_activity},
    progress::Progress,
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
use std::collections::HashSet;
use std::time::{Duration, Instant};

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
    evidence_time: Duration,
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
    grouped: Vec<ColumnLines>,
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
    rows: &mut dyn Rows,
    diagnostics: Vec<Error>,
    executing: Instant,
    progress: &mut Progress,
) -> Result<Execution> {
    let started = Instant::now();
    let mut written = Written::new(inputs, populations.retained, rows, diagnostics)?;
    written.record_duplicate_groups()?;
    for output in &inputs.records.recipe.outputs {
        progress.nodes.push(format!("output:{}", output.id));
        written.results.begin(&output.id)?;
        if inputs.records.recipe.output(&output.anchor).is_some() {
            written.summarise(output)?;
        } else {
            // The location of a record is worked out from its position in the file, so no
            // two have the same. That of a member is its recipient's with the period.
            let members = inputs.records.populations.get(&output.anchor);
            let unique_locations = members.is_none_or(Members::periods_end_locations);
            written.lines(output, unique_locations, progress)?;
            written.describe_population(output, &populations.info);
        }
    }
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
    fn lines(
        &mut self,
        output: &'a Output,
        unique_locations: bool,
        progress: &Progress,
    ) -> Result<()> {
        let records = self.inputs.records;
        let held = self.finished.retained;
        let allocations = self.allocate(output)?;
        let entries = self.finished.retained - held;
        let plan = LinePlan::new(
            self.inputs,
            output,
            allocations,
            self.results.columns(&output.id),
            self.totals.kinds(&output.id),
            self.finished.names(&output.id),
            unique_locations,
        );
        let recorded_before = self.results.count(Record::Primary);
        let mut tally = self.calculate(&plan)?;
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
                tally.grouped.iter().map(ColumnLines::len).sum()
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

    /// Calculate the lines of `plan` on worker threads. This thread writes what they made, in
    /// line order.
    fn calculate(&mut self, plan: &LinePlan<'a>) -> Result<Tally> {
        let anchor = plan.output.anchor.as_str();
        let count = self.inputs.records.count(anchor);
        let by_column = ColumnPlan::new(&mut self.reads, plan)?;
        let batch = self.inputs.policy.limits.batch_rows.max(1);
        let (size, threads) = by_column.jobs(plan, batch);
        if !plan.output.detail {
            let lines = self.resolved.entry(anchor);
            lines.or_insert_with(|| vec![None; count]);
        }
        let mut tally = Tally::default();
        let (limits, written) = self.results.budget();
        let unwritten = Unwritten::new(limits, written);
        parallel::ordered(
            threads,
            |lines| by_column.calculate(plan, lines, &unwritten),
            |submit| {
                let mut starts = (0..count).step_by(size);
                starts.try_for_each(|start| submit(start..count.min(start + size)))
            },
            |made| {
                let first = made.lines.start;
                self.apply(plan.output, &mut tally, made)?;
                unwritten.wrote(first, self.results.budget().1);
                Ok(())
            },
        )?;
        // Workers record at the same time: count their share of the wall time.
        self.evidence_time += tally.recording / threads.max(1) as u32;
        Ok(tally)
    }

    /// Write what one chunk of lines made and count it.
    fn apply(
        &mut self,
        output: &'a Output,
        tally: &mut Tally,
        mut made: Lines<'a, '_>,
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
        self.results.encoded(items, &made.encoder)?;
        if let Some(error) = made.failure.take() {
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
        tally.grouped.extend(made.grouped);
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
        if let Some(rows) = made.finished {
            self.finished.keep_columns(&output.id, rows)?;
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
        let line_count: usize = lines.iter().map(ColumnLines::len).sum();
        let anchors = records.every(&output.anchor);
        let grouper = Grouper {
            recipe: records.recipe,
            output,
            reference: &|record| anchors.at(record).reference(),
            policy: self.inputs.policy,
            cancel: self.inputs.cancel,
        };
        let destination = (&mut self.results, &mut self.finished);
        let grouping = by_column::write_groups(&grouper, &lines, &self.ranked, destination)?;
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
