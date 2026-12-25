//! The records lines read: those held in memory, those of the current batch, and
//! those fetched back from disk for it.
use super::{
    lookups::Matches,
    populations::{Members, Populations},
};
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

/// Every record of a run. A streamed or spilled source holds only its key records
/// in memory: identity, relationship keys and reference. A population holds none.
#[derive(Clone, Copy)]
pub(super) struct Records<'a> {
    pub(super) recipe: &'a Recipe,
    pub(super) sources: &'a BTreeMap<String, HeldRows>,
    pub(super) streams: &'a crate::adapters::Streams,
    pub(super) populations: &'a Populations,
}

impl<'a> Records<'a> {
    /// The number of records of `id`, or of members when it is a population.
    pub(super) fn count(&self, id: &str) -> usize {
        self.populations.count(self.sources, id)
    }

    /// Every record of `id`, as checks over all of them read it.
    pub(super) fn every(&self, id: &str) -> HeldView<'a> {
        self.populations.every(self.sources, id)
    }

    /// Record `index` of `id`, as [`Records::every`] gives it.
    pub(super) fn record(&self, id: &str, index: usize) -> Cow<'a, Row> {
        self.populations.record(self.sources, id, index)
    }
}

/// Records that one batch of anchor lines reads and the executor does not
/// hold: those of spilled sources and population members, by source and
/// position.
pub(super) type Fetched = BTreeMap<String, BatchRows>;

/// A sequential spill read already has the right layout. Keep the vector
/// and translate source positions by subtraction instead of rebuilding an index.
pub(super) enum BatchRows {
    Dense { first: usize, rows: Vec<Row> },
    Sparse(BTreeMap<usize, Row>),
}

impl BatchRows {
    pub(super) fn get(&self, index: usize) -> &Row {
        match self {
            Self::Dense { first, rows } => &rows[index - first],
            Self::Sparse(rows) => &rows[&index],
        }
    }
}

pub(super) struct CalculationReads<'a> {
    /// Relationships an expression walks, including those providing details.
    pub(super) relationships: BTreeSet<&'a str>,
    pub(super) projections: BTreeMap<String, crate::spill::Projection>,
}

/// Plan the typed fields to read from spill files for one calculation. A
/// population reads its fields from the recipient projection and adds its
/// period when the member is built.
pub(super) fn spill_projections<'a>(
    Records {
        recipe, streams, ..
    }: Records<'a>,
    expressions: impl IntoIterator<Item = &'a Expr>,
    identity: (&'a str, &'a [String]),
) -> CalculationReads<'a> {
    fn collect<'a>(
        expr: &'a Expr,
        recipe: &'a Recipe,
        fields: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
        relationships: &mut BTreeSet<&'a str>,
        features: &mut BTreeSet<&'a str>,
    ) {
        match expr {
            Expr::Field {
                source,
                field,
                path,
            } => {
                fields.entry(source).or_default().insert(field);
                relationships.extend(path.iter().map(String::as_str));
            }
            Expr::Aggregate {
                relationship,
                field,
                ..
            } => {
                relationships.insert(relationship);
                if let Some(field) = field {
                    let rel = recipe
                        .relationship(relationship)
                        .expect("validated detail aggregation");
                    fields.entry(&rel.to).or_default().insert(field);
                }
            }
            Expr::Feature { id } if features.insert(id) => {
                let feature = recipe.feature(id).expect("validated feature reference");
                collect(&feature.expr, recipe, fields, relationships, features);
            }
            _ => {}
        }
        for child in crate::validation::children(expr) {
            collect(child, recipe, fields, relationships, features);
        }
    }

    let mut fields = BTreeMap::new();
    fields.insert(identity.0, identity.1.iter().map(String::as_str).collect());
    let mut relationships = BTreeSet::new();
    let mut features = BTreeSet::new();
    for expr in expressions {
        collect(expr, recipe, &mut fields, &mut relationships, &mut features);
    }
    for population in &recipe.populations {
        if let Some(read) = fields.remove(population.id.as_str()) {
            fields
                .entry(&population.recipients)
                .or_default()
                .extend(read);
        }
    }
    let projections = recipe
        .sources
        .iter()
        .filter_map(|source| {
            let fields = fields.get(source.id.as_str());
            streams
                .spill_projection(&source.id, |field| {
                    fields.is_some_and(|f| f.contains(field))
                })
                .map(|projection| (source.id.clone(), projection))
        })
        .collect();
    CalculationReads {
        relationships,
        projections,
    }
}

/// Read the records that anchor lines `lines` of `anchor` read and the executor
/// does not hold as rows: the lines' own records when the anchor spilled, is held by
/// column or is a population, and those the lines reach through any chain of
/// relationships, one-to-many details included. A member is built from its recipient's record,
/// which a spilled recipient source reads first. Outputs, evidence and
/// aggregates read other records only along those chains.
pub(super) fn fetch_batch(
    Records {
        recipe,
        sources,
        streams,
        populations,
    }: Records<'_>,
    matches: &Matches,
    (anchor, projection): (&str, Option<&CalculationReads<'_>>),
    lines: &[usize],
    cancel: &AtomicBool,
) -> Result<Fetched> {
    let mut fetched = Fetched::new();
    let by_column = |id: &str| sources.get(id).and_then(HeldRows::columns);
    let absent = |id: &str| streams.spilled(id) || by_column(id).is_some();
    if populations.is_empty() && !sources.keys().any(|id| absent(id)) {
        return Ok(fetched);
    }
    let mut wanted: BTreeMap<&str, std::collections::BTreeSet<usize>> =
        BTreeMap::from([(anchor, lines.iter().copied().collect())]);
    let mut next: Vec<(&str, Vec<usize>)> = vec![(anchor, lines.to_vec())];
    while let Some((source, positions)) = next.pop() {
        for rel in recipe.relationships.iter().filter(|r| {
            r.from == source
                && projection.is_none_or(|reads| reads.relationships.contains(r.id.as_str()))
        }) {
            let Some(found) = matches.candidates.get(&rel.id) else {
                continue;
            };
            let reached = wanted.entry(rel.to.as_str()).or_default();
            let new: Vec<usize> = positions
                .iter()
                .flat_map(|&p| found[p].iter().map(|&t| t as usize))
                .filter(|&t| reached.insert(t))
                .collect();
            if !new.is_empty() {
                next.push((rel.to.as_str(), new));
            }
        }
    }
    // Members reached, and the records of their recipients that a spilled
    // recipient source reads again.
    let members: Vec<(&Members, Vec<usize>)> = wanted
        .iter()
        .filter_map(|(source, positions)| {
            populations
                .get(source)
                .map(|found| (found, positions.iter().copied().collect()))
        })
        .collect();
    for (found, positions) in &members {
        if absent(&found.recipients) {
            wanted
                .entry(found.recipients.as_str())
                .or_default()
                .extend(positions.iter().map(|&n| found.recipient(n)));
        }
    }
    for (source, positions) in wanted {
        if !absent(source) || positions.is_empty() {
            continue;
        }
        let positions: Vec<usize> = positions.into_iter().collect();
        let rows = match by_column(source) {
            Some(table) => positions.iter().map(|&at| table.row(at)).collect(),
            None => streams
                .fetch(
                    source,
                    &sources[source],
                    &positions,
                    projection.and_then(|reads| reads.projections.get(source)),
                    cancel,
                )
                .map_err(|e| {
                    // Cancellation noticed while reading is the run's cancellation.
                    if e.code == "CANCELLED" {
                        Error::new("CANCELLED", Phase::Execution, "run cancelled")
                    } else {
                        e
                    }
                })?,
        };
        let rows = if positions[positions.len() - 1] - positions[0] == positions.len() - 1 {
            BatchRows::Dense {
                first: positions[0],
                rows,
            }
        } else {
            BatchRows::Sparse(positions.into_iter().zip(rows).collect())
        };
        fetched.insert(source.to_owned(), rows);
    }
    for (found, positions) in members {
        let spilled = fetched.get(&found.recipients);
        let built: BTreeMap<usize, Row> = positions
            .into_iter()
            .map(|n| {
                let at = found.recipient(n);
                let recipient = match spilled {
                    Some(rows) => rows.get(at),
                    None => &sources[&found.recipients].whole()[at],
                };
                let member = if projection.is_some() {
                    found.key(n, recipient)
                } else {
                    found.build(n, recipient)
                };
                (n, member)
            })
            .collect();
        fetched.insert(found.id.to_string(), BatchRows::Sparse(built));
    }
    Ok(fetched)
}

/// Records an output line can read: held records, the current batch of a
/// streamed anchor, which stands in for that anchor's key records, and the
/// records of spilled sources that batch reads.
#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    pub(super) held: &'a BTreeMap<String, HeldRows>,
    /// Streamed anchor, position of the batch's first record, its records.
    pub(super) batch: Option<(&'a str, usize, &'a [Row])>,
    pub(super) fetched: &'a Fetched,
}

impl<'a> View<'a> {
    pub(super) fn row(&self, source: &str, index: usize) -> &'a Row {
        let held = self.held;
        match self.batch {
            Some((anchor, first, rows)) if anchor == source => &rows[index - first],
            _ => match self.fetched.get(source) {
                Some(rows) => rows.get(index),
                None => &held[source].whole()[index],
            },
        }
    }
}
