//! The evidence that workers have recorded and the run has not written yet. Evidence of
//! lookups that find many records can be far larger than `limits.output_bytes`, so
//! workers stop recording it once the run is certain to exceed that limit.
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

/// Evidence a worker records between looks at what the others have.
const REPORT_BYTES: usize = 1 << 20;

/// The evidence of one output's chunks, which are written in line order.
pub(super) struct Unwritten {
    limit: usize,
    counted: Mutex<Counted>,
}

struct Counted {
    /// Serialized bytes that counted toward the limit already.
    written: usize,
    /// What each chunk that is not written has recorded so far, by its first line.
    chunks: BTreeMap<usize, usize>,
}

impl Unwritten {
    pub(super) fn new(limit: usize, written: usize) -> Self {
        let chunks = BTreeMap::new();
        Self {
            limit,
            counted: Mutex::new(Counted { written, chunks }),
        }
    }

    /// Whether the evidence up to here exceeds the limit. Only the chunks that are
    /// written before this one count, so writing in line order is certain to fail at
    /// or before the end of what this chunk has recorded.
    fn exceeds(&self, first_line: usize, recorded: usize) -> bool {
        let mut counted = self.counted.lock().unwrap_or_else(PoisonError::into_inner);
        counted.chunks.insert(first_line, recorded);
        let before = counted.chunks.range(..=first_line);
        let bytes = before.fold(counted.written, |sum, (_, bytes)| {
            sum.saturating_add(*bytes)
        });
        bytes > self.limit
    }

    /// The chunk that starts at `first_line` was written, which brings the bytes
    /// counted toward the limit to `written`.
    pub(super) fn wrote(&self, first_line: usize, written: usize) {
        let mut counted = self.counted.lock().unwrap_or_else(PoisonError::into_inner);
        counted.chunks.remove(&first_line);
        counted.written = written;
    }
}

/// What one chunk has recorded.
pub(super) struct Recorded<'u> {
    unwritten: &'u Unwritten,
    first_line: usize,
    bytes: usize,
    reported: usize,
}

impl<'u> Recorded<'u> {
    pub(super) fn new(unwritten: &'u Unwritten, first_line: usize) -> Self {
        Self {
            unwritten,
            first_line,
            bytes: 0,
            reported: 0,
        }
    }

    /// Count a record of `bytes`. Returns whether the run is certain to fail.
    pub(super) fn add(&mut self, bytes: usize) -> bool {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes - self.reported < REPORT_BYTES {
            return false;
        }
        self.reported = self.bytes;
        self.unwritten.exceeds(self.first_line, self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_stops_only_for_what_is_written_before_it() {
        const MIB: usize = 1 << 20;
        let unwritten = Unwritten::new(10 * MIB, MIB);
        let mut first = Recorded::new(&unwritten, 0);
        let mut second = Recorded::new(&unwritten, 512);
        assert!(!second.add(9 * MIB));
        // The second chunk comes later, so it does not stop the first.
        assert!(!first.add(9 * MIB));
        assert!(second.add(MIB));
        // Records too small to report are not looked at.
        assert!(!second.add(MIB - 1));
        unwritten.wrote(0, 2 * MIB);
        let mut third = Recorded::new(&unwritten, 1024);
        assert!(third.add(MIB));
        unwritten.wrote(512, 3 * MIB);
        assert!(!third.add(MIB));
    }
}
