//! The records of one side of a relationship that have the same key, each with the next one,
//! and what finds them for the records of the other side.
use crate::admission::MemoryReservation;
use crate::columns::NOWHERE;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// For each record, the next one with the same key and how many follow it. Several threads
/// can link records at the same time, each those of other keys.
#[derive(Default)]
pub(super) struct KeyLinks {
    /// The next record and one, and how many follow it, in the lower and the upper half of a
    /// word. Zero when none follows, and unset when none follows any record.
    links: OnceLock<Vec<AtomicU64>>,
}

impl KeyLinks {
    /// Note that `after`, unless it is none, is the next of `records` records with the key
    /// of `record`. Those that follow `after` are linked already.
    #[inline]
    pub(super) fn link(&self, records: usize, record: u32, after: u32) {
        if after == NOWHERE {
            return;
        }
        let empty = || (0..records).map(|_| AtomicU64::new(0)).collect();
        let links = self.links.get_or_init(empty);
        let count = (links[after as usize].load(Relaxed) >> 32) + 1;
        links[record as usize].store(count << 32 | u64::from(after + 1), Relaxed);
    }

    /// Whether no two records have the same key.
    pub(super) fn is_empty(&self) -> bool {
        self.links.get().is_none()
    }

    /// The next record with the key of `record`, or [`NOWHERE`].
    #[inline]
    pub(super) fn next(&self, record: u32) -> u32 {
        self.links.get().map_or(NOWHERE, |links| {
            (links[record as usize].load(Relaxed) as u32).wrapping_sub(1)
        })
    }

    /// How many records have the key of `first`, the first of them.
    #[inline]
    pub(super) fn count(&self, first: u32) -> u32 {
        self.links.get().map_or(1, |links| {
            1 + (links[first as usize].load(Relaxed) >> 32) as u32
        })
    }

    /// Most records that have the same key.
    pub(super) fn largest(&self) -> usize {
        self.links.get().map_or(1, |links| {
            let counts = links.iter().map(|link| link.load(Relaxed) >> 32);
            1 + counts.max().unwrap_or(0) as usize
        })
    }
}

/// What finds the records of one side that have the key of a record of the other.
pub(super) struct Search<'s> {
    firsts: Box<dyn Fn(Range<usize>) -> Vec<u32> + Sync + 's>,
    /// The others with the key of each first one.
    pub(super) links: Arc<KeyLinks>,
    /// Memory reserved for this search.
    pub(super) memory: MemoryReservation,
    /// Bytes held by this search itself.
    pub(super) bytes: usize,
}

impl<'s> Search<'s> {
    /// `firsts` gives the first record with the key of each of some records of the other
    /// side, or [`NOWHERE`].
    pub(super) fn new(
        firsts: impl Fn(Range<usize>) -> Vec<u32> + Sync + 's,
        links: Arc<KeyLinks>,
        memory: MemoryReservation,
        bytes: usize,
    ) -> Self {
        let firsts = Box::new(firsts);
        Self {
            firsts,
            links,
            memory,
            bytes,
        }
    }

    /// The first record with the key of each of `asked`, or [`NOWHERE`].
    pub(super) fn firsts(&self, asked: Range<usize>) -> Vec<u32> {
        (self.firsts)(asked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_with_the_same_key_follow_each_other() {
        let links = KeyLinks::default();
        assert_eq!((links.next(0), links.count(0)), (NOWHERE, 1));
        assert!(links.is_empty() && links.largest() == 1);
        // Records 1, 3, 4 and 8 of ten, from the last on.
        for (record, after) in [(8, NOWHERE), (4, 8), (3, 4), (1, 3)] {
            links.link(10, record, after);
        }
        let mut all = vec![1];
        while links.next(all[all.len() - 1]) != NOWHERE {
            all.push(links.next(all[all.len() - 1]));
        }
        assert_eq!(all, [1, 3, 4, 8]);
        assert_eq!((links.count(1), links.count(8), links.count(0)), (4, 1, 1));
        assert!(!links.is_empty() && links.largest() == 4);
    }
}
