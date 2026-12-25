//! The columns that the lines of a run read: fields of their own records, and those of the
//! records that lookups lead to. What one output has read, the next one does not find again.
use super::super::{
    LINE_CHUNK, check, finished_rows::in_parts, lookups::Matches, matched::MatchLists,
    records::Records, status::RowStatus,
};
use crate::columns::{Building, Cell, Column, NOWHERE, Vector, part_of};
use crate::held::{HeldRows, HeldView};
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::AtomicBool};

/// Records that a worker reads at a time.
const PART_RECORDS: usize = 16_384;

pub(in crate::engine) struct Reads<'a> {
    records: Records<'a>,
    matches: &'a Matches,
    /// For each relationship, the lookups each of its keys is read through.
    key_paths: &'a BTreeMap<&'a str, Vec<Vec<&'a Relationship>>>,
    cancel: &'a AtomicBool,
    /// By source and name. None for a field that no column can hold.
    columns: BTreeMap<(&'a str, &'a str), Option<Arc<Column>>>,
    /// By the relationships of the path.
    paths: BTreeMap<Vec<&'a str>, Reached>,
    /// By relationship: the records whose lookup has more to say than which record it found.
    odd: BTreeMap<&'a str, Marks>,
}

/// Some of many records. None when it is none of them.
pub(super) type Marks = Option<Arc<Vec<bool>>>;

/// Where a path of lookups leads.
#[derive(Clone)]
pub(super) struct Reached {
    /// For each record the path starts from, the position of the record it leads to, or
    /// [`NOWHERE`] when a lookup on the way did not resolve.
    pub(super) positions: Arc<Vec<u32>>,
    /// The records for which a lookup on the way did not resolve, or did and says more.
    pub(super) odd: Marks,
}

/// One lookup of a path.
struct Hop<'a> {
    found: &'a MatchLists,
    /// The records whose lookup did not resolve.
    unresolved: Option<Vec<bool>>,
    odd: Marks,
}

impl<'a> Reads<'a> {
    pub(in crate::engine) fn new(
        records: Records<'a>,
        matches: &'a Matches,
        key_paths: &'a BTreeMap<&'a str, Vec<Vec<&'a Relationship>>>,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            records,
            matches,
            key_paths,
            cancel,
            columns: BTreeMap::new(),
            paths: BTreeMap::new(),
            odd: BTreeMap::new(),
        }
    }

    /// The value that every record of `anchor` reads for a field of `source`, through the
    /// lookups of `path`, and the records for which those say more than the value. None when
    /// no column can hold the field, or its records are not in memory.
    pub(super) fn field(
        &mut self,
        anchor: &str,
        (source, field, path): (&'a str, &'a str, &'a [String]),
    ) -> Option<(Vector, Marks)> {
        let own = self.own(source, field)?;
        if path.is_empty() {
            return (source == anchor).then_some((own, None));
        }
        let recipe = self.records.recipe;
        let path: Option<Vec<&'a Relationship>> =
            path.iter().map(|id| recipe.relationship(id)).collect();
        let path = path?;
        let mut from = anchor;
        for hop in &path {
            if hop.from != from {
                return None;
            }
            from = &hop.to;
        }
        if from != source {
            return None;
        }
        let Reached { positions, odd } = self.path(&path)?;
        Some((own.pick(&positions), odd))
    }

    /// The values that the records of a source, or the members of a population, have for
    /// `field`.
    pub(super) fn own(&mut self, source: &'a str, field: &'a str) -> Option<Vector> {
        let Some(population) = self.records.populations.get(source) else {
            return self.column(source, field).map(Vector::of);
        };
        let HeldView::Members(members) = self.records.every(source) else {
            return None;
        };
        members.vector(field, |_, _| {
            self.column(&population.recipients, field).map(Vector::of)
        })
    }

    /// The values that the records of `source` have for `field`.
    pub(super) fn column(&mut self, source: &'a str, field: &'a str) -> Option<Arc<Column>> {
        if let Some(found) = self.columns.get(&(source, field)) {
            return found.clone();
        }
        let made = match self.records.sources.get(source)? {
            HeldRows::Columns(rows) => rows.table().column(field).cloned(),
            HeldRows::Whole(rows) => of_rows(rows, field, self.cancel),
            HeldRows::Keys(_) => None,
        };
        self.columns.insert((source, field), made.clone());
        made
    }

    /// Follow the lookups of `path` from every record.
    fn path(&mut self, path: &[&'a Relationship]) -> Option<Reached> {
        let names: Vec<&'a str> = path.iter().map(|rel| rel.id.as_str()).collect();
        if let Some(found) = self.paths.get(&names) {
            return Some(found.clone());
        }
        let hops: Vec<Hop<'a>> = path
            .iter()
            .map(|rel| self.hop(rel))
            .collect::<Option<_>>()?;
        let reached = follow(&hops, self.cancel)?;
        self.paths.insert(names, reached.clone());
        Some(reached)
    }

    fn hop(&mut self, rel: &'a Relationship) -> Option<Hop<'a>> {
        let matches = self.matches;
        Some(Hop {
            found: matches.candidates.get(&rel.id)?,
            unresolved: matches.outcomes[&rel.id].odd(|o| o.status != RowStatus::Matched),
            odd: self.odd(rel)?,
        })
    }

    /// The records for which the lookup of `rel` says more than which record it found: that
    /// it did not resolve, that several records agree, or how those before it ended.
    fn odd(&mut self, rel: &'a Relationship) -> Option<Marks> {
        if let Some(found) = self.odd.get(rel.id.as_str()) {
            return Some(found.clone());
        }
        let matches = self.matches;
        let mut odd = matches.outcomes[&rel.id].odd(|outcome| !outcome.is_plain());
        if matches.has_agreements {
            // A line also reports the agreeing records that its lookups' keys met.
            let key_paths = self.key_paths;
            for path in key_paths.get(rel.id.as_str())? {
                let Some(met) = self.path(path)?.odd else {
                    continue;
                };
                match &mut odd {
                    Some(odd) => odd.iter_mut().zip(&*met).for_each(|(odd, met)| *odd |= met),
                    None => odd = Some(met.to_vec()),
                }
            }
        }
        let odd = odd.map(Arc::new);
        self.odd.insert(&rel.id, odd.clone());
        Some(odd)
    }
}

/// The values of `field` in `rows`. None when they have no one type.
fn of_rows(rows: &[Row], field: &str, cancel: &AtomicBool) -> Option<Arc<Column>> {
    let mut parts = Vec::new();
    let made = in_parts(
        0..rows.len(),
        part_of(PART_RECORDS),
        cancel,
        |part| {
            let count = part.len();
            let mut building = Building::default();
            let mut values = rows[part].iter().map(|row| row.fields.get(field));
            let added = values.try_for_each(|value| {
                building.push(value.map_or(Some(Cell::Null), |value| Cell::of(value))?)
            });
            Ok(added.map(|()| (Vector::of(Arc::new(building.finish())), count)))
        },
        |part| {
            parts.push(part);
            Ok(())
        },
    );
    made.ok()?;
    let parts: Option<Vec<_>> = parts.into_iter().collect();
    let joined = Vector::join(parts?)?;
    Some(joined.column)
}

fn follow(hops: &[Hop<'_>], cancel: &AtomicBool) -> Option<Reached> {
    let (first, rest) = hops.split_first()?;
    if let (true, None, MatchLists::Single(found)) =
        (rest.is_empty(), &first.unresolved, first.found)
    {
        return Some(Reached {
            positions: Arc::clone(found),
            odd: first.odd.clone(),
        });
    }
    let count = first.found.len();
    let any_odd = hops.iter().any(|hop| hop.odd.is_some());
    let mut positions = Vec::with_capacity(count);
    let mut odd = Vec::with_capacity(if any_odd { count } else { 0 });
    in_parts(
        0..count,
        part_of(PART_RECORDS),
        cancel,
        |part| {
            let mut own = (Vec::with_capacity(part.len()), Vec::new());
            for (nth, record) in part.enumerate() {
                if nth % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                let mut at = record;
                let mut is_odd = false;
                for hop in hops {
                    is_odd |= hop.odd.as_ref().is_some_and(|odd| odd[at]);
                    let resolved = !hop.unresolved.as_ref().is_some_and(|all| all[at]);
                    let next = hop.found[at].first().filter(|_| resolved);
                    at = next.map_or(NOWHERE as usize, |&next| next as usize);
                    if next.is_none() {
                        break;
                    }
                }
                own.0.push(at as u32);
                if any_odd {
                    own.1.push(is_odd);
                }
            }
            Ok(own)
        },
        |own| {
            positions.extend(own.0);
            odd.extend(own.1);
            Ok(())
        },
    )
    .ok()?;
    Some(Reached {
        positions: Arc::new(positions),
        odd: odd.contains(&true).then(|| Arc::new(odd)),
    })
}
