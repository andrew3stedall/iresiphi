//! Read every source of a run, independent files at the same time.
use super::{
    SourceRead,
    bindings::in_file,
    budgets::{Meters, Used, decode_weight, file_sizes, limit},
    check_cancel,
    collector::Keep,
    err,
    files::open_permitted,
    loading::{Load, SourceReader},
    snapshots::{SqliteSnapshot, nested_snapshots, sqlite_snapshots},
    sqlite,
    streams::{Deferred, Streams},
    tag_source,
    targets::Target,
    values::projected_names,
    xlsx_package::check_declared_size,
};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// The sources a run need not hold in memory whole, by how it uses them. It holds
/// every record of any other source.
#[derive(Default)]
pub(crate) struct Retention {
    /// Read only as the anchor of outputs: the run holds the key records, and each
    /// output reads the records again.
    pub(crate) streamed: BTreeSet<String>,
    /// Reached by lookups: a source larger than `limits.target_bytes` is spilled, and
    /// the run holds its key records.
    pub(crate) spillable: BTreeSet<String>,
    /// Read only for a population's periods: the run holds no record of it.
    pub(crate) periods_only: BTreeSet<String>,
}

/// What reading the sources of a run produced so far.
#[derive(Default)]
pub(super) struct Kept {
    pub(super) rows: BTreeMap<String, HeldRows>,
    reads: BTreeMap<String, SourceRead>,
    streams: Streams,
}

/// Read every source, independent files at the same time, with the results of reading
/// them one after another. The SQLite snapshots stay open only when a later read
/// needs them.
pub(super) fn materialize_sources(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
    retention: &Retention,
) -> Result<Kept> {
    let mut used = Used::default();
    // Placement is decided from declarations and policy before any source opens.
    let plan = crate::placement::plan(recipe, bindings, policy)?;
    check_sizes(recipe, bindings, policy, cancel)?;
    let snapshots = sqlite_snapshots(recipe, bindings, policy, &mut used.input, cancel)?;
    let json = nested_snapshots(recipe, bindings, policy, &mut used.input, cancel)?;
    let checked = local_groups(recipe, bindings, policy, &plan, &snapshots, cancel)?;
    let reader = SourceReader {
        recipe,
        bindings,
        policy,
        plan: &plan,
        snapshots: &snapshots,
        json: &json,
        checked: &checked,
        retention,
        cancel,
    };
    let order = reading_order(recipe, &plan);
    let independent = |source: &Source| {
        let binding = bindings.get(&source.id);
        !plan.transfers.contains_key(&source.id)
            && binding.is_some_and(|b| b.adapter != Adapter::Sqlite)
    };
    let files: Vec<&Binding> = order
        .iter()
        .filter(|source| independent(source))
        .map(|source| &bindings[&source.id])
        .collect();
    let (workers, meters) = share_workers(&files, used.input);
    // A live remote source is read once, in source order, within the remaining budgets.
    let threads = if bindings
        .values()
        .any(|binding| binding.adapter.is_remote_database() || binding.adapter == Adapter::Onelake)
    {
        1
    } else {
        workers
    };
    // An independent file is first read as though it were the only source.
    let read_alone = |source: &Source| -> Option<Result<Load>> {
        (threads > 1 && independent(source)).then(|| {
            let mut used = Used::default();
            let binding = &bindings[&source.id];
            let load = reader.load(source, binding, None, &mut used, Some(&meters))?;
            Ok(Load { used, ..load })
        })
    };
    let mut kept = Kept::default();
    crate::parallel::ordered(
        threads,
        |source: &Source| (source, read_alone(source)),
        |submit| order.iter().try_for_each(|source| submit(*source)),
        |(source, alone): (&Source, Option<Result<Load>>)| {
            check_cancel(cancel).map_err(|e| tag_source(e, &source.id))?;
            let binding = bindings
                .get(&source.id)
                .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
            // A read that fits what is left of every budget is what reading in order
            // would have produced. Any other, failed ones included, is done again in
            // order for its result.
            let load = match alone {
                Some(Ok(load)) if fits(&used, &load.used, policy) => {
                    count_alone(load, &mut used, policy)
                }
                _ => reader.load(source, binding, Some(&kept.rows), &mut used, None)?,
            };
            kept.add(source, binding, load, &reader);
            Ok(())
        },
    )?;
    if kept.streams.reads_snapshots() {
        kept.streams.snapshots = snapshots;
    }
    Ok(kept)
}

/// Fail before any source is read when a file is larger than the policy allows, so that
/// the last one does not fail only after the others were read. A file that cannot be
/// opened is reported when its source is read.
fn check_sizes(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    for source in &recipe.sources {
        let Some(binding) = bindings.get(&source.id) else {
            continue;
        };
        for (number, input) in (1..).zip(binding.path.iter()) {
            let path = match input {
                SourceFile::Path(path) => path,
                SourceFile::Document(document) => {
                    let size = document.bytes().len();
                    limit(size <= policy.limits.file_bytes, "encoded file bytes")
                        .map_err(|e| tag_source(in_file(e, &binding.path, number), &source.id))?;
                    continue;
                }
            };
            let Ok(file) = open_permitted(path, &policy.allowed_read_roots) else {
                continue;
            };
            let check = || {
                let size = file.metadata().map_or(0, |file| file.len());
                limit(
                    size <= policy.limits.file_bytes as u64,
                    "encoded file bytes",
                )?;
                if binding.adapter == Adapter::Xlsx {
                    check_declared_size(file, &policy.limits, cancel)?;
                }
                Ok(())
            };
            check().map_err(|e| tag_source(in_file(e, &binding.path, number), &source.id))?;
        }
    }
    Ok(())
}

/// What the source-side checks of every source of a reduced group found. Sources whose
/// reductions depend on each other are decided together: every one of them is checked
/// before any record is delivered, also one that planning kept local, and one failure
/// keeps them all from being reduced at the source.
fn local_groups(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    plan: &crate::placement::Plan,
    snapshots: &BTreeMap<Vec<u8>, SqliteSnapshot>,
    cancel: &AtomicBool,
) -> Result<BTreeMap<String, sqlite::Checked>> {
    let mut checked = BTreeMap::new();
    for group in connected(plan.candidates.clone()) {
        let mut reduced = group.iter().filter(|id| plan.reductions.contains_key(*id));
        if reduced.clone().next().is_none() {
            continue;
        }
        let mut fallback = None;
        for source in recipe.sources.iter().filter(|s| group.contains(&s.id)) {
            check_cancel(cancel)?;
            let binding = &bindings[&source.id];
            let snapshot = &snapshots[binding.path.first().as_os_str().as_encoded_bytes()];
            let found = sqlite::preflight(&snapshot.conn(), source, binding, policy, cancel)
                .map_err(|e| tag_source(e, &source.id))?;
            let Some(reason) = found else { continue };
            if policy.placement == Placement::RequireSource && reason.is_encoding() {
                let stage = &reduced
                    .find_map(|id| plan.pushed.get(id))
                    .expect("a reduced source has a pushed condition")
                    .stage;
                return Err(Error::new(
                    "PLACEMENT_INFEASIBLE",
                    Phase::Source,
                    format!("policy placement require_source cannot be met for {stage}: {reason}"),
                )
                .with_subject(stage.clone())
                .with_remediation(
                    "Use placement prefer_source or local; the policy is not overridden.",
                ));
            }
            fallback.get_or_insert(reason);
        }
        let outcome = sqlite::Checked::from(fallback);
        checked.extend(group.into_iter().map(|id| (id, outcome.clone())));
    }
    Ok(checked)
}

/// The groups of names that `pairs` connect, directly or through other names.
fn connected(mut pairs: Vec<(String, String)>) -> Vec<BTreeSet<String>> {
    let mut groups = vec![];
    while let Some((a, b)) = pairs.pop() {
        let mut group = BTreeSet::from([a, b]);
        loop {
            let before = group.len();
            pairs.retain(|(a, b)| {
                let joins = group.contains(a) || group.contains(b);
                if joins {
                    group.extend([a.clone(), b.clone()]);
                }
                !joins
            });
            if group.len() == before {
                break;
            }
        }
        groups.push(group);
    }
    groups
}

/// Sources in recipe order, except that those reduced by the keys of another source
/// come last: the records those keys are taken from are then read already.
fn reading_order<'a>(recipe: &'a Recipe, plan: &crate::placement::Plan) -> Vec<&'a Source> {
    let reduced = |source: &&Source| plan.transfers.contains_key(&source.id);
    let mut order: Vec<_> = recipe.sources.iter().filter(|s| !reduced(s)).collect();
    order.extend(recipe.sources.iter().filter(reduced));
    order
}

/// How many sources to read at a time, and what they share: small ones are read one
/// after another. `input` is what the run has read already.
fn share_workers(files: &[&Binding], input: usize) -> (usize, Meters) {
    let total: u64 = files.iter().flat_map(|binding| file_sizes(binding)).sum();
    let decoding = files.iter().map(|binding| decode_weight(binding)).sum();
    let threads = if total >= CONCURRENT_BYTES {
        crate::parallel::workers()
    } else {
        1
    };
    let meters = Meters {
        decoding,
        input: AtomicUsize::new(input),
        ..Meters::default()
    };
    (threads, meters)
}

/// Whether a source read on its own also fits after everything in `used`.
fn fits(used: &Used, alone: &Used, policy: &Policy) -> bool {
    let limits = &policy.limits;
    used.input.saturating_add(alone.input) <= limits.input_bytes
        && used.expanded.saturating_add(alone.expanded) <= limits.xlsx_bytes
        && used.retained.saturating_add(alone.peak) <= limits.retained_bytes
}

/// Count a source that was read on its own, and leave it with the limits it would have
/// had when read in order.
fn count_alone(mut load: Load, used: &mut Used, policy: &Policy) -> Load {
    load.admission.limits.retained_bytes = policy.limits.retained_bytes - used.retained;
    used.input += load.used.input;
    used.expanded += load.used.expanded;
    used.retained += load.used.retained;
    load
}

impl Kept {
    /// Keep what the run needs of one source, and what reading it again takes.
    fn add(&mut self, source: &Source, binding: &Binding, load: Load, reader: &SourceReader<'_>) {
        let id = || source.id.clone();
        let mut rows = load.rows;
        self.reads.insert(id(), load.read);
        self.streams.eligible.extend(load.eligible);
        self.streams.periods.extend(load.periods);
        if let Some(store) = load.spill {
            let target = Target {
                names: projected_names(source),
                source: source.clone(),
                binding: binding.clone(),
                admission: load.admission.clone(),
                store,
            };
            self.streams.targets.insert(id(), target);
        }
        match reader.keep(source, binding) {
            Keep::Keys => {
                let deferred = Deferred {
                    source: source.clone(),
                    binding: binding.clone(),
                    files: load.files,
                    admission: load.admission,
                    pushed: reader.plan.pushed.get(&source.id).cloned(),
                    checked: load.checked,
                    rows: rows.len(),
                };
                self.streams.sources.insert(id(), deferred);
            }
            Keep::Periods => {
                self.streams.period_records += rows.len();
                rows = HeldRows::Whole(Vec::new());
            }
            Keep::Records | Keep::RecordsOrKeys => {}
        }
        self.rows.insert(id(), rows);
    }
}

/// Smallest bound files for which sources are read at the same time at all.
const CONCURRENT_BYTES: u64 = 64 << 10;

/// Read and check every source, and keep all its records.
pub fn read_sources(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<BTreeMap<String, Vec<Row>>> {
    read_sources_observed(recipe, bindings, policy, cancel).map(|(rows, _)| rows)
}

/// [`read_sources`] plus what was read for each source, for the run manifest.
pub fn read_sources_observed(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(BTreeMap<String, Vec<Row>>, BTreeMap<String, SourceRead>)> {
    let (rows, reads, _) = read_for_run(recipe, bindings, policy, cancel, &Retention::default())?;
    let whole = rows.into_iter().map(|(id, rows)| (id, rows.into_whole()));
    Ok((whole.collect(), reads))
}

/// Read the sources of a run: the records it holds of each, or their key records when
/// `retention` lets it read them again through [`Streams`]. Every record is checked in
/// full either way.
pub(crate) fn read_for_run(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
    retention: &Retention,
) -> Result<(
    BTreeMap<String, HeldRows>,
    BTreeMap<String, SourceRead>,
    Streams,
)> {
    let expanded = super::cloud_store::expand_bindings(bindings, policy, cancel)?;
    let bindings = &expanded;
    let Kept {
        rows,
        reads,
        streams,
    } = materialize_sources(recipe, bindings, policy, cancel, retention)?;
    Ok((rows, reads, streams))
}
