//! What the lookups of a run found, for every record they start from. All of it is held
//! until the last output is written, so a record costs a few bytes: most lookups find at
//! most one record, and they end in few different ways.
use super::{lookups::Outcome, status::RowStatus};
use crate::columns::NOWHERE as NOTHING;
use std::collections::HashMap;
use std::ops::Index;
use std::sync::Arc;

/// For each record a relationship starts from, the positions of the records that match
/// it, in source order.
pub(super) enum MatchLists {
    /// At most one each, or [`NOTHING`], which no record has as its position: a lookup
    /// refuses a source with that many. What reads values through the lookup shares them.
    Single(Arc<Vec<u32>>),
    /// Where the list of each record starts in `positions`, and the end of the last.
    Many {
        starts: Vec<usize>,
        positions: Arc<Vec<u32>>,
    },
}

/// The matches of some records that follow each other.
pub(super) enum PartLists {
    /// The one match of each, or [`NOTHING`].
    Single(Vec<u32>),
    /// How many each has, and all of them.
    Many(Vec<u32>, Vec<u32>),
}

impl PartLists {
    /// Add the next record, which has the matches `found`.
    #[inline]
    pub(super) fn push(&mut self, found: &[u32]) {
        match (&mut *self, found) {
            (Self::Single(all), []) => all.push(NOTHING),
            (Self::Single(all), [one]) => all.push(*one),
            (Self::Single(all), several) => {
                let mut counts = Vec::with_capacity(all.capacity());
                counts.extend(all.iter().map(|&at| u32::from(at != NOTHING)));
                counts.push(several.len() as u32);
                let mut positions: Vec<u32> = Vec::with_capacity(all.capacity() * 2);
                positions.extend(all.iter().filter(|&&at| at != NOTHING));
                positions.extend(several);
                *self = Self::Many(counts, positions);
            }
            (Self::Many(counts, positions), found) => {
                counts.push(found.len() as u32);
                positions.extend(found);
            }
        }
    }
}

impl MatchLists {
    /// The lists of `parts` one after another, for `records` records.
    pub(super) fn join(parts: Vec<PartLists>, records: usize) -> Self {
        let is_single = |part: &PartLists| matches!(part, PartLists::Single(_));
        if parts.iter().all(is_single) {
            let mut all = Vec::with_capacity(records);
            for part in &parts {
                if let PartLists::Single(own) = part {
                    all.extend_from_slice(own);
                }
            }
            return Self::Single(Arc::new(all));
        }
        let mut starts = Vec::with_capacity(records + 1);
        let mut positions = Vec::new();
        let mut end = 0;
        starts.push(0);
        for part in &parts {
            match part {
                PartLists::Single(own) => {
                    positions.extend(own.iter().filter(|&&at| at != NOTHING));
                    starts.extend(own.iter().map(|&at| {
                        end += usize::from(at != NOTHING);
                        end
                    }));
                }
                PartLists::Many(counts, own) => {
                    positions.extend_from_slice(own);
                    starts.extend(counts.iter().map(|&count| {
                        end += count as usize;
                        end
                    }));
                }
            }
        }
        let positions = Arc::new(positions);
        Self::Many { starts, positions }
    }

    /// Most memory that one record takes, beside its matches.
    pub(super) const RECORD_BYTES: usize = size_of::<usize>() + size_of::<u32>();

    pub(super) fn with_capacity(records: usize) -> Self {
        Self::Single(Arc::new(Vec::with_capacity(records)))
    }

    /// Room for `records` records with `matches` between them.
    fn several(records: usize, matches: usize) -> Self {
        let mut starts = Vec::with_capacity(records + 1);
        starts.push(0);
        let positions = Arc::new(Vec::with_capacity(matches));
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
            return Ok(Self::Single(Arc::new(singles)));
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
        let positions = Arc::new(positions);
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
                [] => Arc::make_mut(singles).push(NOTHING),
                [position] => Arc::make_mut(singles).push(position),
                _ => {
                    let space = singles.len() + found.len();
                    let mut lists = Self::several(singles.capacity(), space);
                    self.iter().for_each(|list| lists.push(list));
                    lists.push(found);
                    *self = lists;
                }
            },
            Self::Many { starts, positions } => {
                Arc::make_mut(positions).extend_from_slice(found);
                starts.push(positions.len());
            }
        }
    }

    /// Give back the memory that no match took.
    pub(super) fn shrink(&mut self) {
        if let Self::Many { positions, .. } = self {
            Arc::make_mut(positions).shrink_to_fit();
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

    /// The records with no match or several, in order.
    pub(super) fn not_single(&self) -> Box<dyn Iterator<Item = usize> + '_> {
        /// Most records have a match, so many are passed over at a time.
        const BLOCK: usize = 256;
        match self {
            Self::Single(singles) => {
                let blocks = singles.chunks(BLOCK).enumerate();
                // Without a way out in the middle, the compiler compares several at once.
                let missing = |block: &[u32]| {
                    let found = block.iter().map(|&found| found == NOTHING);
                    found.fold(false, |any, missing| any | missing)
                };
                let blocks = blocks.filter(move |(_, block)| missing(block));
                Box::new(blocks.flat_map(|(at, block)| {
                    let own = block.iter().enumerate();
                    let own = own.filter(|&(_, &found)| found == NOTHING);
                    own.map(move |(nth, _)| at * BLOCK + nth)
                }))
            }
            Self::Many { starts, .. } => {
                let lists = starts.windows(2).enumerate();
                let several = lists.filter(|(_, ends)| ends[1] - ends[0] != 1);
                Box::new(several.map(|(record, _)| record))
            }
        }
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
    /// The first is the one most lookups have.
    different: Vec<Outcome>,
    /// For each record, its place in `different`. Empty when every record has the first.
    each: Vec<u32>,
    records: usize,
}

impl Outcomes {
    /// The outcomes of `records` lookups. `other` gives that of a record when it is not
    /// `usual`, which only those of `asked` can be.
    pub(super) fn new(
        records: usize,
        usual: Outcome,
        asked: impl Iterator<Item = usize>,
        mut other: impl FnMut(usize) -> Option<Outcome>,
    ) -> Self {
        let mut different = vec![usual.clone()];
        let mut each = Vec::new();
        let mut places: HashMap<Outcome, u32, ahash::RandomState> = HashMap::default();
        places.insert(usual, 0);
        for record in asked {
            let Some(outcome) = other(record) else {
                continue;
            };
            let place = *places.entry(outcome).or_insert_with_key(|outcome| {
                different.push(outcome.clone());
                different.len() as u32 - 1
            });
            if each.is_empty() {
                each.resize(records, 0);
            }
            each[record] = place;
        }
        Self {
            different,
            each,
            records,
        }
    }

    /// The outcomes of lookups that all end in one of two ways: `with` when a record has a
    /// match in `found`, and `without` when it has none.
    pub(super) fn by_match(found: &MatchLists, with: Outcome, without: Outcome) -> Self {
        let mut each: Vec<u32> = match found {
            MatchLists::Single(singles) => {
                let missing = singles.iter().map(|&found| found == NOTHING);
                missing.map(u32::from).collect()
            }
            MatchLists::Many { starts, .. } => {
                let missing = starts.windows(2).map(|ends| ends[0] == ends[1]);
                missing.map(u32::from).collect()
            }
        };
        let mut different = vec![with];
        match each.contains(&1) {
            true => different.push(without),
            false => each = Vec::new(),
        }
        Self {
            different,
            each,
            records: found.len(),
        }
    }

    /// The records whose outcome is `wanted`, in order.
    pub(super) fn which(&self, wanted: impl Fn(&Outcome) -> bool) -> Vec<usize> {
        let wanted: Vec<bool> = self.different.iter().map(wanted).collect();
        if !wanted.contains(&true) {
            return Vec::new();
        }
        let is_wanted = |record: &usize| wanted[self.place(*record)];
        (0..self.records).filter(is_wanted).collect()
    }

    fn place(&self, record: usize) -> usize {
        self.each.get(record).map_or(0, |&place| place as usize)
    }

    /// Which records have an outcome that is `odd`. None when none has.
    pub(super) fn odd(&self, odd: impl Fn(&Outcome) -> bool) -> Option<Vec<bool>> {
        let odd: Vec<bool> = self.different.iter().map(odd).collect();
        let each = || (0..self.records).map(|record| odd[self.place(record)]);
        odd.contains(&true).then(|| each().collect())
    }
}

impl Outcome {
    /// Whether the lookup found its record and neither it nor those before it has more to
    /// say.
    pub(super) fn is_plain(&self) -> bool {
        self.status == RowStatus::Matched && !self.agreed_duplicates && self.carried.is_empty()
    }
}

impl Index<usize> for Outcomes {
    type Output = Outcome;

    fn index(&self, record: usize) -> &Outcome {
        &self.different[self.place(record)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(status: RowStatus) -> Outcome {
        Outcome {
            status,
            reason: None,
            inherited: false,
            agreed_duplicates: false,
            carried: Default::default(),
        }
    }

    #[test]
    fn outcomes_that_no_record_has_are_not_held() {
        let [with, without] = [RowStatus::Matched, RowStatus::Unmatched].map(ended);
        let all = MatchLists::Single(Arc::new(vec![4, 0, 2]));
        let outcomes = Outcomes::by_match(&all, with.clone(), without.clone());
        assert_eq!(outcomes[2], with);
        assert!(outcomes.odd(|outcome| *outcome == without).is_none());
        let none = MatchLists::Single(Arc::new(vec![NOTHING; 3]));
        let outcomes = Outcomes::by_match(&none, with, without.clone());
        let odd = outcomes.odd(|outcome| *outcome == without);
        assert_eq!(odd, Some(vec![true; 3]));
    }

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
                let [with, without] = [RowStatus::Matched, RowStatus::Unmatched].map(ended);
                let outcomes = Outcomes::by_match(&lists, with, without);
                for (record, list) in wanted.iter().enumerate() {
                    let unmatched = outcomes[record].status == RowStatus::Unmatched;
                    assert_eq!(unmatched, list.is_empty());
                }
                let unmatched = outcomes.which(|outcome| outcome.status == RowStatus::Unmatched);
                assert!(unmatched.iter().all(|&record| wanted[record].is_empty()));
                assert_eq!(lists.len(), wanted.len());
                assert_eq!(lists.iter().collect::<Vec<_>>(), wanted);
                let positions: Vec<_> = wanted.concat().iter().map(|&p| p as usize).collect();
                assert_eq!(lists.positions().collect::<Vec<_>>(), positions);
                let not_single = (0..wanted.len()).filter(|&record| wanted[record].len() != 1);
                assert!(lists.not_single().eq(not_single));
            }
        }
    }

    #[test]
    fn records_without_a_match_are_found_among_many() {
        let missing = [0, 255, 256, 700, 999];
        let mut lists = MatchLists::with_capacity(1000);
        for record in 0..1000 {
            let found = [record as u32];
            lists.push(if missing.contains(&record) {
                &[]
            } else {
                &found
            });
        }
        assert!(lists.not_single().eq(missing));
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
        let other = |i: usize| (wanted[i] != &matched).then(|| wanted[i].clone());
        let held = Outcomes::new(wanted.len(), matched.clone(), 0..wanted.len(), other);
        assert_eq!(held.records, wanted.len());
        assert_eq!(held.different.len(), 4);
        for (i, outcome) in wanted.into_iter().enumerate() {
            assert_eq!(&held[i], outcome);
        }
        assert_eq!(held.which(|outcome| outcome.inherited), [4]);
        assert_eq!(held.which(|outcome| outcome == &unmatched), [3, 5]);
        assert!(held.which(|outcome| outcome.agreed_duplicates).is_empty());
        let odd = held.odd(|outcome| !outcome.is_plain()).unwrap();
        assert_eq!(odd, [false, false, true, true, true, true, true, false]);
        let usual = Outcomes::new(3, matched.clone(), 0..3, |_| None);
        assert!(usual.each.is_empty() && usual.odd(|outcome| !outcome.is_plain()).is_none());
        assert_eq!((usual.records, &usual[2]), (3, &matched));
        assert_eq!(usual.which(Outcome::is_plain), [0, 1, 2]);
    }
}
