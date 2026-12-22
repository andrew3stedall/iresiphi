//! What the lookups of a run found, for every record they start from. All of it is held
//! until the last output is written, so a record costs a few bytes: most lookups find at
//! most one record, and they end in few different ways.
use super::lookups::Outcome;
use std::collections::HashMap;
use std::ops::Index;

/// For each record a relationship starts from, the positions of the records that match
/// it, in source order.
pub(super) enum MatchLists {
    /// At most one each, or [`NOTHING`].
    Single(Vec<u32>),
    /// Where the list of each record starts in `positions`, and the end of the last.
    Many {
        starts: Vec<usize>,
        positions: Vec<u32>,
    },
}

/// No record has this position, because a lookup refuses a source with that many.
const NOTHING: u32 = u32::MAX;

impl MatchLists {
    /// Most memory that one record takes, beside its matches.
    pub(super) const RECORD_BYTES: usize = size_of::<usize>() + size_of::<u32>();

    pub(super) fn with_capacity(records: usize) -> Self {
        Self::Single(Vec::with_capacity(records))
    }

    /// Room for `records` records with `matches` between them.
    fn several(records: usize, matches: usize) -> Self {
        let mut starts = Vec::with_capacity(records + 1);
        starts.push(0);
        let positions = Vec::with_capacity(matches);
        Self::Many { starts, positions }
    }

    /// Exact bytes and total pair count required to store lists with these per-record
    /// match counts, without over-allocation.
    pub(super) fn exact_bytes(counts: &[u32]) -> (usize, usize, bool) {
        let mut total = 0usize;
        let mut many = false;
        for &count in counts {
            total += count as usize;
            if count > 1 {
                many = true;
            }
        }
        let bytes = if many {
            (counts.len() + 1)
                .saturating_mul(size_of::<usize>())
                .saturating_add(total.saturating_mul(size_of::<u32>()))
        } else {
            counts.len().saturating_mul(size_of::<u32>())
        };
        (total, bytes, many)
    }

    /// Build lists with exact capacity from per-record `counts` and a stream of
    /// `(record, match)` pairs where every record's matches arrive in ascending source
    /// order. Reuses `counts` as per-record write cursors.
    pub(super) fn from_counts_and_pairs(
        counts: &mut [u32],
        mut replay: impl FnMut(&mut dyn FnMut(u32, u32)) -> crate::model::Result<()>,
    ) -> crate::model::Result<Self> {
        let (total, _, many) = Self::exact_bytes(counts);
        if !many {
            let mut singles = vec![NOTHING; counts.len()];
            replay(&mut |record, position| {
                singles[record as usize] = position;
            })?;
            return Ok(Self::Single(singles));
        }
        let mut starts = Vec::with_capacity(counts.len() + 1);
        starts.push(0);
        let mut offset = 0usize;
        for &count in counts.iter() {
            offset += count as usize;
            starts.push(offset);
        }
        debug_assert_eq!(offset, total);
        counts.fill(0);
        let mut positions = vec![0u32; total];
        replay(&mut |record, position| {
            let i = record as usize;
            let cursor = &mut counts[i];
            positions[starts[i] + *cursor as usize] = position;
            *cursor += 1;
        })?;
        Ok(Self::Many { starts, positions })
    }

    /// The lists of `records` records, from every pair of a record and its match.
    pub(super) fn from_pairs(records: usize, mut pairs: Vec<(u32, u32)>) -> Self {
        pairs.sort_unstable();
        let mut lists = if pairs.windows(2).any(|two| two[0].0 == two[1].0) {
            Self::several(records, pairs.len())
        } else {
            Self::with_capacity(records)
        };
        let mut own = pairs.chunk_by(|a, b| a.0 == b.0).peekable();
        let mut list = Vec::new();
        for record in 0..records {
            list.clear();
            if let Some(pairs) = own.next_if(|pairs| pairs[0].0 as usize == record) {
                list.extend(pairs.iter().map(|&(_, position)| position));
            }
            lists.push(&list);
        }
        lists
    }

    /// Add the matches of the next record.
    pub(super) fn push(&mut self, found: &[u32]) {
        match self {
            Self::Single(singles) => match *found {
                [] => singles.push(NOTHING),
                [position] => singles.push(position),
                _ => {
                    let space = singles.len() + found.len();
                    let mut lists = Self::several(singles.capacity(), space);
                    self.iter().for_each(|list| lists.push(list));
                    lists.push(found);
                    *self = lists;
                }
            },
            Self::Many { starts, positions } => {
                positions.extend_from_slice(found);
                starts.push(positions.len());
            }
        }
    }

    /// Give back the memory that no match took.
    pub(super) fn shrink(&mut self) {
        if let Self::Many { positions, .. } = self {
            positions.shrink_to_fit();
        }
    }

    /// How many records have a list.
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Single(singles) => singles.len(),
            Self::Many { starts, .. } => starts.len() - 1,
        }
    }

    /// The list of each record.
    pub(super) fn iter(&self) -> impl Iterator<Item = &[u32]> {
        (0..self.len()).map(|record| &self[record])
    }

    /// How many matches the records have between them.
    pub(super) fn total(&self) -> usize {
        match self {
            Self::Single(singles) => singles.iter().filter(|&&found| found != NOTHING).count(),
            Self::Many { positions, .. } => positions.len(),
        }
    }

    /// The matches of every record, one after another.
    pub(super) fn positions(&self) -> impl Iterator<Item = usize> {
        self.iter().flatten().map(|&position| position as usize)
    }
}

impl Index<usize> for MatchLists {
    type Output = [u32];

    fn index(&self, record: usize) -> &[u32] {
        match self {
            Self::Single(singles) => match &singles[record] {
                &NOTHING => &[],
                position => std::slice::from_ref(position),
            },
            Self::Many { starts, positions } => &positions[starts[record]..starts[record + 1]],
        }
    }
}

/// How the lookup of each record ended. Each different outcome is held once.
pub(super) struct Outcomes {
    different: Vec<Outcome>,
    /// For each record, its place in `different`.
    each: Vec<u32>,
}

impl Outcomes {
    pub(super) fn len(&self) -> usize {
        self.each.len()
    }
}

impl Index<usize> for Outcomes {
    type Output = Outcome;

    fn index(&self, record: usize) -> &Outcome {
        &self.different[self.each[record] as usize]
    }
}

impl FromIterator<Outcome> for Outcomes {
    fn from_iter<I: IntoIterator<Item = Outcome>>(outcomes: I) -> Self {
        let outcomes = outcomes.into_iter();
        let mut different: Vec<Outcome> = Vec::new();
        let mut each = Vec::with_capacity(outcomes.size_hint().0);
        let mut places: HashMap<Outcome, u32, ahash::RandomState> = HashMap::default();
        let mut last = 0;
        for outcome in outcomes {
            // Most lookups end like the one before them.
            if different.get(last as usize) != Some(&outcome) {
                last = *places.entry(outcome).or_insert_with_key(|outcome| {
                    different.push(outcome.clone());
                    different.len() as u32 - 1
                });
            }
            each.push(last);
        }
        Self { different, each }
    }
}

#[cfg(test)]
mod tests {
    use super::super::status::RowStatus;
    use super::*;

    #[test]
    fn lists_hold_what_was_pushed_before_and_after_the_first_with_several() {
        let single: &[&[u32]] = &[&[], &[3], &[0], &[]];
        let many: &[&[u32]] = &[&[], &[3], &[], &[1, 2, 9], &[], &[4], &[0, 7]];
        for (wanted, is_single) in [(single, true), (many, false), (&[], true)] {
            let mut pushed = MatchLists::with_capacity(0);
            wanted.iter().for_each(|list| pushed.push(list));
            pushed.shrink();
            // Pairs come from a join in any order.
            let pairs = wanted.iter().enumerate().rev();
            let pairs = pairs.flat_map(|(record, list)| {
                list.iter().rev().map(move |&found| (record as u32, found))
            });
            let joined = MatchLists::from_pairs(wanted.len(), pairs.collect());
            for lists in [pushed, joined] {
                assert_eq!(matches!(lists, MatchLists::Single(_)), is_single);
                assert_eq!(lists.len(), wanted.len());
                assert_eq!(lists.iter().collect::<Vec<_>>(), wanted);
                let positions: Vec<_> = wanted.concat().iter().map(|&p| p as usize).collect();
                assert_eq!(lists.positions().collect::<Vec<_>>(), positions);
            }
        }
    }

    #[test]
    fn each_different_outcome_is_held_once() {
        let outcome = |status, reason: Option<&str>, inherited| Outcome {
            status,
            reason: reason.map(String::from),
            inherited,
            agreed_duplicates: false,
            carried: Default::default(),
        };
        let matched = outcome(RowStatus::Matched, None, false);
        let unmatched = outcome(RowStatus::Unmatched, Some("no key"), false);
        // Equal but for one field.
        let inherited = outcome(RowStatus::Unmatched, Some("no key"), true);
        let carrying = Outcome {
            carried: [unmatched.clone()].into(),
            ..matched.clone()
        };
        let wanted = [
            &matched, &matched, &carrying, &unmatched, &inherited, &unmatched, &carrying, &matched,
        ];
        let held: Outcomes = wanted.into_iter().cloned().collect();
        assert_eq!(held.len(), wanted.len());
        assert_eq!(held.different.len(), 4);
        for (i, outcome) in wanted.into_iter().enumerate() {
            assert_eq!(&held[i], outcome);
        }
    }
}
