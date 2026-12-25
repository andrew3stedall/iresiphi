//! Group items by the text of their key.
//!
//! Workers group the items of one part each. Their groups are then joined, which looks
//! up the key of each group once more, by the hash that the worker took of it.
use crate::{model::Result, parallel};
use std::collections::{HashMap, hash_map::Entry};
use std::ops::Range;

/// Groups with fewer keys than this are put in order on one thread.
const SORTED_TOGETHER: usize = 8192;

/// Items one worker takes at a time, in whole groups.
pub(super) const ITEMS_PER_JOB: usize = 2048;

/// The threads to use for `items` items.
pub(super) fn threads(items: usize) -> usize {
    if items > crate::columns::part_of(ITEMS_PER_JOB) {
        parallel::workers()
    } else {
        1
    }
}

/// Items and groups are numbered in the order they came, and there are fewer than
/// `u32` can count.
#[derive(Default)]
pub(super) struct KeyGroups {
    /// Every part takes the same hash of a key.
    hashing: ahash::RandomState,
    /// The number of each group, by the hash of its key. A group whose hash was taken by
    /// another key is under the next free one.
    numbers: HashMap<u64, u32, ahash::RandomState>,
    /// The hash and the key of each group.
    keys: Vec<(u64, Box<str>)>,
    /// The group of each item.
    items: Vec<u32>,
}

/// The groups in key order.
pub(super) struct Arranged {
    /// The number of each group.
    groups: Vec<u32>,
    /// Where the items of each group start in `items`, and where the last ones end.
    starts: Vec<usize>,
    /// Items by group, in their own order within each.
    items: Vec<u32>,
}

impl KeyGroups {
    /// An empty part, which [`Self::append`] can join to this.
    pub(super) fn part(&self) -> Self {
        Self {
            hashing: self.hashing.clone(),
            ..Self::default()
        }
    }

    /// The number of the group of each item.
    pub(super) fn items(&self) -> &[u32] {
        &self.items
    }

    /// The text of every key together.
    pub(super) fn key_bytes(&self) -> usize {
        self.keys.iter().map(|(_, key)| key.len()).sum()
    }

    /// Add an item. Gives whether it is the first of its group.
    pub(super) fn push(&mut self, key: &str) -> bool {
        let hash = self.hashing.hash_one(key);
        let (group, new) = self.group(hash, key);
        if new {
            self.keys.push((hash, key.into()));
        }
        self.items.push(group);
        new
    }

    /// The group of `key`, and whether it is a new one, whose key is still to be added.
    fn group(&mut self, hash: u64, key: &str) -> (u32, bool) {
        let mut at = hash;
        loop {
            match self.numbers.entry(at) {
                Entry::Occupied(taken) => {
                    let group = *taken.get();
                    if *self.keys[group as usize].1 == *key {
                        return (group, false);
                    }
                    at = at.wrapping_add(1);
                }
                Entry::Vacant(free) => {
                    let group = self.keys.len() as u32;
                    free.insert(group);
                    return (group, true);
                }
            }
        }
    }

    /// Add the items of `later`, a [`Self::part`] of this, after these. Gives the groups
    /// of `later` that are new here, in their order.
    pub(super) fn append(&mut self, later: Self) -> Vec<usize> {
        debug_assert!(
            later
                .keys
                .iter()
                .all(|(hash, key)| self.hashing.hash_one(&**key) == *hash),
            "equal keys only meet when both sides take the same hash"
        );
        let mut added = Vec::new();
        let mut numbers = Vec::with_capacity(later.keys.len());
        for (nth, (hash, key)) in later.keys.into_iter().enumerate() {
            let (group, new) = self.group(hash, &key);
            if new {
                self.keys.push((hash, key));
                added.push(nth);
            }
            numbers.push(group);
        }
        let items = later.items.into_iter();
        self.items
            .extend(items.map(|group| numbers[group as usize]));
        added
    }

    /// Put the groups in key order.
    pub(super) fn arrange(self) -> Result<Arranged> {
        drop(self.numbers);
        let keys = self.keys.into_iter().zip(0..);
        let mut named: Vec<(Box<str>, u32)> = keys.map(|((_, key), nth)| (key, nth)).collect();
        if named.len() > SORTED_TOGETHER {
            let threads = parallel::workers();
            let part = named.len().div_ceil(threads);
            parallel::ordered(
                threads,
                |part: &mut [(Box<str>, u32)]| part.sort_unstable(),
                |submit| named.chunks_mut(part).try_for_each(submit),
                |()| Ok(()),
            )?;
        }
        // This sort finds the parts that are in order already, and merges them.
        named.sort();
        let mut place = vec![0; named.len()];
        let groups: Vec<u32> = named.into_iter().map(|(_, group)| group).collect();
        for (nth, &group) in groups.iter().enumerate() {
            place[group as usize] = nth;
        }
        // Count the items of each group, then put each item in its group's next slot.
        let mut starts = vec![0; groups.len() + 1];
        for &group in &self.items {
            starts[place[group as usize] + 1] += 1;
        }
        for nth in 0..groups.len() {
            starts[nth + 1] += starts[nth];
        }
        let mut next = starts.clone();
        let mut items = vec![0; self.items.len()];
        for (item, group) in self.items.into_iter().enumerate() {
            let slot = &mut next[place[group as usize]];
            items[*slot] = item as u32;
            *slot += 1;
        }
        Ok(Arranged {
            groups,
            starts,
            items,
        })
    }
}

impl Arranged {
    /// The number of groups.
    pub(super) fn len(&self) -> usize {
        self.groups.len()
    }

    /// The number of the group that comes `nth`, and its items.
    pub(super) fn at(&self, nth: usize) -> (u32, &[u32]) {
        let items = self.starts[nth]..self.starts[nth + 1];
        (self.groups[nth], &self.items[items])
    }

    /// Sort the items of each group with `sort`.
    pub(super) fn sort_each(
        &mut self,
        sort: impl Fn(&mut [u32]) -> Result<()> + Sync,
    ) -> Result<()> {
        let mut sorted = Vec::with_capacity(self.items.len());
        parallel::ordered(
            threads(self.items.len()),
            |job: Range<usize>| -> Result<Vec<u32>> {
                let first = self.starts[job.start];
                let mut items = self.items[first..self.starts[job.end]].to_vec();
                for nth in job {
                    sort(&mut items[self.starts[nth] - first..self.starts[nth + 1] - first])?;
                }
                Ok(items)
            },
            |submit| self.in_jobs(ITEMS_PER_JOB, 0, submit),
            |items| {
                sorted.extend(items?);
                Ok(())
            },
        )?;
        self.items = sorted;
        Ok(())
    }

    /// Give `submit` every group, those that follow each other together until they have
    /// `items` items. The first ones follow others that have `before` already.
    pub(super) fn in_jobs(
        &self,
        items: usize,
        mut before: usize,
        submit: &mut dyn FnMut(Range<usize>) -> Result<()>,
    ) -> Result<()> {
        let mut start = 0;
        while start < self.len() {
            let full = (self.starts[start] + items).saturating_sub(before);
            let end = self.starts.partition_point(|&at| at < full);
            let end = end.clamp(start + 1, self.len());
            submit(start..end)?;
            start = end;
            before = 0;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn read(groups: KeyGroups) -> Vec<Vec<u32>> {
        let arranged = groups.arrange().unwrap();
        (0..arranged.len())
            .map(|nth| arranged.at(nth).1.to_vec())
            .collect()
    }

    /// With more keys than are sorted together, in parts of every size.
    #[test]
    fn joined_parts_group_items_as_a_sorted_map_does() {
        let count = 3 * SORTED_TOGETHER as u32;
        let key = |item: u32| format!("key {}", item.wrapping_mul(2_654_435_761) % (count / 2));
        let mut expected: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for item in 0..count {
            expected.entry(key(item)).or_default().push(item);
        }
        let expected: Vec<_> = expected.into_values().collect();
        assert!(expected.len() > SORTED_TOGETHER);
        for size in [1, 700, count as usize] {
            let mut all = KeyGroups::default();
            let items: Vec<u32> = (0..count).collect();
            for items in items.chunks(size) {
                let mut part = all.part();
                let mut firsts = 0;
                for &item in items {
                    firsts += usize::from(part.push(&key(item)));
                }
                assert_eq!(firsts, part.keys.len());
                let before = all.keys.len();
                let added = all.append(part);
                assert_eq!(before + added.len(), all.keys.len());
                assert!(added.is_sorted());
            }
            assert_eq!(all.items.len(), count as usize);
            assert!(read(all) == expected, "parts of {size}");
        }
    }

    #[test]
    fn keys_with_the_same_hash_are_groups_of_their_own() {
        let mut groups = KeyGroups::default();
        for key in ["a", "b", "c", "b", "a"] {
            let (group, new) = groups.group(u64::MAX, key);
            if new {
                groups.keys.push((u64::MAX, key.into()));
            }
            groups.items.push(group);
        }
        assert_eq!(read(groups), [vec![0, 4], vec![1, 3], vec![2]]);
    }

    /// Groups after some that are done already are in the jobs that all of them would have
    /// had.
    #[test]
    fn jobs_after_other_groups_end_where_they_would_with_them() {
        let sizes = [1, 5, 1, 1, 1, 9, 2, 2, 1, 3, 3, 1];
        let arranged = |sizes: &[usize]| {
            let mut groups = KeyGroups::default();
            for (nth, &size) in sizes.iter().enumerate() {
                (0..size).for_each(|_| {
                    groups.push(&format!("{nth:02}"));
                });
            }
            groups.arrange().unwrap()
        };
        let jobs = |sizes: &[usize], items, before| {
            let mut jobs = vec![];
            let mut submit = |job: Range<usize>| {
                jobs.push(job.end);
                Ok(())
            };
            arranged(sizes).in_jobs(items, before, &mut submit).unwrap();
            jobs
        };
        for items in 1..8 {
            let whole = jobs(&sizes, items, 0);
            for done in 0..sizes.len() {
                let before = whole.iter().rev().find(|&&end| end <= done);
                let before = sizes[before.copied().unwrap_or(0)..done].iter().sum();
                let rest = jobs(&sizes[done..], items, before);
                let rest: Vec<usize> = rest.iter().map(|end| end + done).collect();
                let expected: Vec<usize> =
                    whole.iter().copied().filter(|&end| end > done).collect();
                assert_eq!(rest, expected, "{items} items after {done} groups");
            }
        }
    }

    #[test]
    fn jobs_cover_every_group_once_and_end_when_they_are_full() {
        let mut groups = KeyGroups::default();
        for (key, items) in [("a", 1), ("b", 5), ("c", 1), ("d", 1), ("e", 1), ("f", 9)] {
            (0..items).for_each(|_| {
                groups.push(key);
            });
        }
        let arranged = groups.arrange().unwrap();
        for (items, expected) in [
            (1, vec![0..1, 1..2, 2..3, 3..4, 4..5, 5..6]),
            (3, vec![0..2, 2..5, 5..6]),
            (100, vec![0..6]),
        ] {
            let mut jobs = vec![];
            let mut submit = |job| {
                jobs.push(job);
                Ok(())
            };
            arranged.in_jobs(items, 0, &mut submit).unwrap();
            assert_eq!(jobs, expected);
        }
    }
}
