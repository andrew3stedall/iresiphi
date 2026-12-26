//! Read every source of a run.
use super::{
    SourceRead,
    bindings::in_file,
    budgets::{Used, limit},
    by_column::{self, Sizes},
    check_cancel,
    column_rows::check_held,
    files::{CloudInputs, cloud_uri, open_permitted},
    loading::{Load, SourceReader},
    snapshots::{SqliteSnapshot, nested_snapshots, sqlite_snapshots},
    sqlite, tag_source,
    xlsx_package::check_declared_size,
};
use crate::fingerprints::{Fingerprint, Hashing};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

/// What reading the sources of a run produced so far.
#[derive(Default)]
pub(crate) struct Kept {
    pub(crate) rows: BTreeMap<String, HeldRows>,
    pub(crate) reads: BTreeMap<String, SourceRead>,
    pub(crate) late: Late,
}

/// The fingerprints of files whose records were read before they were known.
#[derive(Default)]
pub(crate) struct Late {
    /// Those of the files of each source, which what was read of it does not say yet.
    of_source: BTreeMap<String, Vec<Fingerprint>>,
    /// The threads that find them.
    hashing: Option<Hashing>,
}

impl Late {
    /// Wait for the fingerprints, and add them to what was read of each source.
    pub(crate) fn settle(self, reads: &mut BTreeMap<String, SourceRead>) {
        for (id, files) in self.of_source {
            if let Some(read) = reads.get_mut(&id) {
                read.settle(&files);
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.of_source.is_empty()
    }
}

/// Read every source: first those that the fast readers can read, all at the same time, and
/// then the others in order.
fn materialize_sources(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Kept> {
    // Placement is decided from declarations and policy before any source opens.
    let plan = crate::placement::plan(recipe, bindings, policy)?;
    let run = SourceReader {
        recipe,
        bindings,
        policy,
        plan: &plan,
        snapshots: &BTreeMap::new(),
        json: &BTreeMap::new(),
        checked: &BTreeMap::new(),
        cancel,
        cloud: &CloudInputs::default(),
    };
    let threads = crate::parallel::workers();
    // One thread does one thing after another, so it hashes each file when it has read it.
    let hashing = Hashing::new(if threads > 1 { threads } else { 0 });
    let by_column = by_column::read(&run, threads, Sizes::of_run(), &hashing);
    let mut kept = read_all(&run, by_column)?;
    kept.late.hashing = Some(hashing);
    Ok(kept)
}

/// Read the sources of a run that are not among those `by_column`, and give all of them.
pub(super) fn read_all(
    run: &SourceReader<'_>,
    mut by_column: BTreeMap<String, Load>,
) -> Result<Kept> {
    let SourceReader {
        recipe,
        bindings,
        policy,
        plan,
        cancel,
        ..
    } = *run;
    let read: BTreeSet<String> = by_column.keys().cloned().collect();
    let remote = bindings
        .iter()
        .filter(|(source, _)| !read.contains(*source))
        .flat_map(|(_, binding)| binding.path.iter())
        .filter(|file| cloud_uri(file).is_some())
        .map(SourceFile::name)
        .collect();
    run.cloud.keep(&remote);
    let mut used = Used::default();
    check_sizes(recipe, bindings, policy, &read, cancel)?;
    let snapshots = sqlite_snapshots(recipe, bindings, policy, &read, &mut used.input, cancel)?;
    let json = nested_snapshots(
        recipe,
        bindings,
        policy,
        &read,
        &mut used.input,
        cancel,
        run.cloud,
    )?;
    let checked = local_groups(recipe, bindings, policy, plan, &snapshots, cancel)?;
    let reader = SourceReader {
        snapshots: &snapshots,
        json: &json,
        checked: &checked,
        ..*run
    };
    let mut kept = Kept::default();
    for source in reading_order(recipe, plan) {
        check_cancel(cancel).map_err(|e| tag_source(e, &source.id))?;
        let load = match by_column.remove(&source.id) {
            Some(load) => {
                used.add(&load.used, &policy.limits)
                    .map_err(|e| tag_source(e, &source.id))?;
                load
            }
            None => reader.load(source, &bindings[&source.id], &kept.rows, &mut used)?,
        };
        kept.add(source, load);
    }
    Ok(kept)
}

/// Fail before any source is read when a file is larger than the policy allows, so that
/// the last one does not fail only after the others were read. A file that cannot be
/// opened is reported when its source is read. Those in `read` are read already.
fn check_sizes(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    read: &BTreeSet<String>,
    cancel: &AtomicBool,
) -> Result<()> {
    for source in recipe.sources.iter().filter(|s| !read.contains(&s.id)) {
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

impl Used {
    /// Count a source that was read as though it were the only one.
    fn add(&mut self, own: &Self, limits: &Limits) -> Result<()> {
        self.input = self.input.saturating_add(own.input);
        limit(
            self.input <= limits.input_bytes,
            "aggregate encoded input bytes",
        )?;
        self.expanded = self.expanded.saturating_add(own.expanded);
        limit(
            self.expanded <= limits.xlsx_bytes,
            "aggregate actual XLSX decompression bytes",
        )?;
        self.retained = self.retained.saturating_add(own.retained);
        check_held(self.retained, limits.retained_bytes)
    }
}

impl Kept {
    fn add(&mut self, source: &Source, load: Load) {
        let id = || source.id.clone();
        self.reads.insert(id(), load.read);
        if !load.late.is_empty() {
            self.late.of_source.insert(id(), load.late);
        }
        self.rows.insert(id(), load.rows);
    }
}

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
    let Kept {
        rows,
        mut reads,
        late,
    } = read_for_run(recipe, bindings, policy, cancel)?;
    late.settle(&mut reads);
    let mut whole = BTreeMap::new();
    for (id, rows) in rows {
        // Making records of columns can take longer than reading them did.
        check_cancel(cancel)?;
        whole.insert(id, rows.into_whole());
    }
    check_cancel(cancel)?;
    Ok((whole, reads))
}

/// Read and check the sources of a run.
pub(crate) fn read_for_run(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Kept> {
    let expanded = super::cloud_store::expand_bindings(bindings, policy, cancel)?;
    materialize_sources(recipe, &expanded, policy, cancel)
}
