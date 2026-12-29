//! The evidence that workers have recorded and the run has not written yet. Evidence of
//! lookups that find many records can be far larger than `limits.output_bytes`, or than
//! `limits.retained_bytes` when it is kept in memory, so workers stop recording it once
//! the run is certain to exceed a limit.
use crate::results::Spent;
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

/// Evidence a worker records between looks at what the others have.
const REPORT_BYTES: usize = 1 << 20;

/// The evidence of one output's chunks, which are written in line order.
pub(super) struct Unwritten {
    limits: Spent,
    counted: Mutex<Counted>,
}

struct Counted {
    /// What counted toward the limits already.
    written: Spent,
    /// What each chunk that is not written has recorded so far, by its first line.
    chunks: BTreeMap<usize, Spent>,
}

impl Unwritten {
    pub(super) fn new(limits: Spent, written: Spent) -> Self {
        let chunks = BTreeMap::new();
        Self {
            limits,
            counted: Mutex::new(Counted { written, chunks }),
        }
    }

    /// Whether the evidence up to here exceeds the limit. Only the chunks that are
    /// written before this one count, so writing in line order is certain to fail at
    /// or before the end of what this chunk has recorded.
    fn exceeds(&self, first_line: usize, recorded: Spent) -> bool {
        let mut counted = self.counted.lock().unwrap_or_else(PoisonError::into_inner);
        counted.chunks.insert(first_line, recorded);
        let before = counted.chunks.range(..=first_line);
        let spent = before.fold(counted.written, |sum, (_, chunk)| sum.and(*chunk));
        spent.exceeds(self.limits)
    }

    /// The chunk that starts at `first_line` was written, which brings what
    /// counted toward the limits to `written`.
    pub(super) fn wrote(&self, first_line: usize, written: Spent) {
        let mut counted = self.counted.lock().unwrap_or_else(PoisonError::into_inner);
        counted.chunks.remove(&first_line);
        counted.written = written;
    }
}

/// What one chunk has recorded.
pub(super) struct Recorded<'u> {
    unwritten: &'u Unwritten,
    first_line: usize,
    spent: Spent,
    reported: Spent,
}

impl<'u> Recorded<'u> {
    pub(super) fn new(unwritten: &'u Unwritten, first_line: usize) -> Self {
        Self {
            unwritten,
            first_line,
            spent: Spent::default(),
            reported: Spent::default(),
        }
    }

    /// Count a record. Returns whether the run is certain to fail.
    pub(super) fn add(&mut self, record: Spent) -> bool {
        self.spent = self.spent.and(record);
        let (spent, reported) = (self.spent, self.reported);
        if (spent.bytes - reported.bytes).max(spent.held - reported.held) < REPORT_BYTES {
            return false;
        }
        self.reported = spent;
        self.unwritten.exceeds(self.first_line, spent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_stops_only_for_what_is_written_before_it() {
        const MIB: usize = 1 << 20;
        let bytes = |bytes| Spent { bytes, held: 0 };
        let limits = Spent {
            bytes: 10 * MIB,
            held: 100 * MIB,
        };
        let unwritten = Unwritten::new(limits, bytes(MIB));
        let mut first = Recorded::new(&unwritten, 0);
        let mut second = Recorded::new(&unwritten, 512);
        assert!(!second.add(bytes(9 * MIB)));
        // The second chunk comes later, so it does not stop the first.
        assert!(!first.add(bytes(9 * MIB)));
        assert!(second.add(bytes(MIB)));
        // Records too small to report are not looked at.
        assert!(!second.add(bytes(MIB - 1)));
        unwritten.wrote(0, bytes(2 * MIB));
        let mut third = Recorded::new(&unwritten, 1024);
        assert!(third.add(bytes(MIB)));
        unwritten.wrote(512, bytes(3 * MIB));
        assert!(!third.add(bytes(MIB)));
        // Records that are small when serialized can take more memory than there may be.
        assert!(third.add(Spent {
            bytes: 1,
            held: 101 * MIB,
        }));
    }
}
