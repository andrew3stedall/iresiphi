//! The records of a run, and those of them that some lines read, made into rows.
use super::{
    lookups::Matches,
    populations::{Members, Populations},
};
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Every record of a run. The members of a population are made when they are read.
#[derive(Clone, Copy)]
pub(super) struct Records<'a> {
    pub(super) recipe: &'a Recipe,
    pub(super) sources: &'a BTreeMap<String, HeldRows>,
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

/// The records that some lines read, by source and position.
#[derive(Default)]
pub(super) struct Fetched(BTreeMap<String, BatchRows>);

impl Fetched {
    pub(super) fn row(&self, source: &str, index: usize) -> &Row {
        self.0[source].get(index)
    }
}

/// Records that follow each other are found without an index.
enum BatchRows {
    Dense { first: usize, rows: Vec<Row> },
    Sparse(BTreeMap<usize, Row>),
}

impl BatchRows {
    fn get(&self, index: usize) -> &Row {
        match self {
            Self::Dense { first, rows } => &rows[index - first],
            Self::Sparse(rows) => &rows[&index],
        }
    }
}

/// Make the records that anchor lines `lines` of `anchor` read: the lines' own, and those
/// that the lines reach through any chain of relationships, one-to-many details included. A
/// member is built from its recipient's record. Outputs, evidence and aggregates read other
/// records only along those chains.
pub(super) fn fetch_batch(
    Records {
        recipe,
        sources,
        populations,
    }: Records<'_>,
    matches: &Matches,
    anchor: &str,
    lines: &[usize],
) -> Fetched {
    let mut fetched = Fetched::default();
    let mut wanted: BTreeMap<&str, std::collections::BTreeSet<usize>> =
        BTreeMap::from([(anchor, lines.iter().copied().collect())]);
    let mut next: Vec<(&str, Vec<usize>)> = vec![(anchor, lines.to_vec())];
    while let Some((source, positions)) = next.pop() {
        for rel in recipe.relationships.iter().filter(|r| r.from == source) {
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
    // Members reached, and the records of their recipients.
    let members: Vec<(&Members, Vec<usize>)> = wanted
        .iter()
        .filter_map(|(source, positions)| {
            populations
                .get(source)
                .map(|found| (found, positions.iter().copied().collect()))
        })
        .collect();
    for (found, positions) in &members {
        wanted
            .entry(found.recipients.as_str())
            .or_default()
            .extend(positions.iter().map(|&n| found.recipient(n)));
    }
    for (source, positions) in wanted {
        if positions.is_empty() || populations.get(source).is_some() {
            continue;
        }
        let positions: Vec<usize> = positions.into_iter().collect();
        let held = &sources[source];
        let rows = positions.iter().map(|&at| held.at(at).row().into_owned());
        let rows = rows.collect();
        let rows = if positions[positions.len() - 1] - positions[0] == positions.len() - 1 {
            BatchRows::Dense {
                first: positions[0],
                rows,
            }
        } else {
            BatchRows::Sparse(positions.into_iter().zip(rows).collect())
        };
        fetched.0.insert(source.to_owned(), rows);
    }
    for (found, positions) in members {
        let recipient = |n| fetched.row(&found.recipients, found.recipient(n));
        let build = |n| (n, found.build(n, recipient(n)));
        let built = positions.into_iter().map(build).collect();
        fetched
            .0
            .insert(found.id.to_string(), BatchRows::Sparse(built));
    }
    fetched
}
