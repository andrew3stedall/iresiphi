//! An anchor's records are calculated in batches of `limits.batch_rows`, and workers
//! take each batch in parts. This module cuts the parts, and reports the error that
//! calculating one record after another would have met first.
use super::records::Fetched;
use crate::model::*;
use std::ops::Range;

/// Anchor lines, or allocation members, one worker takes at a time: a part of
/// one batch of `limits.batch_rows`.
pub(crate) const LINE_CHUNK: usize = 512;

/// A part of one batch.
#[derive(Clone)]
pub(super) struct Part {
    pub(super) lines: Range<usize>,
    /// Every line of the batch.
    pub(super) batch: Range<usize>,
}

impl Part {
    /// The parts of `batch`, with at most `size` lines each.
    pub(super) fn of(batch: Range<usize>, size: usize) -> impl Iterator<Item = Self> {
        batch.clone().step_by(size).map(move |from| Self {
            lines: from..batch.end.min(from + size),
            batch: batch.clone(),
        })
    }

    /// The parts of every batch of `count` records.
    pub(super) fn all(count: usize, batch: usize, size: usize) -> impl Iterator<Item = Self> {
        (0..count)
            .step_by(batch)
            .flat_map(move |first| Self::of(first..count.min(first + batch), size))
    }

    /// This part in parts of at most `size` lines.
    pub(super) fn split(&self, size: usize) -> impl Iterator<Item = Self> {
        let (end, batch) = (self.lines.end, self.batch.clone());
        self.lines.clone().step_by(size).map(move |from| Self {
            lines: from..end.min(from + size),
            batch: batch.clone(),
        })
    }

    fn last(&self) -> bool {
        self.lines.end == self.batch.end
    }
}

/// Why a worker stopped before the end of its part.
pub(super) enum Failure {
    /// The records the part reads could not be read back from disk.
    Read(Error),
    /// One of its lines could not be calculated. What the part made before that
    /// line still counts.
    Line(Error),
}

/// The error of the batch whose parts are being applied.
///
/// One thread on its own reads the records of a whole batch before its first line.
/// A failed read therefore outranks the error of any line of that batch, also a line
/// that comes before it. An error is held until the last part of its batch shows
/// that every read succeeded.
#[derive(Default)]
pub(super) struct BatchErrors {
    held: Option<Error>,
}

impl BatchErrors {
    /// Start in the middle of a batch that already has `error`.
    pub(super) fn holding(error: Option<Error>) -> Self {
        Self { held: error }
    }

    /// The error that is still held once every part is applied. There is none when the
    /// last batch came to its end.
    pub(super) fn finish(self) -> Result<()> {
        self.held.map_or(Ok(()), Err)
    }

    /// Apply one part, in order, unless the batch already has an error. `apply` gets
    /// the error of the part's own line, to return once it has applied the rest.
    pub(super) fn apply(
        &mut self,
        part: &Part,
        failure: Option<Failure>,
        read_batch: impl FnOnce(Range<usize>) -> Result<Fetched>,
        apply: impl FnOnce(Option<Error>) -> Result<()>,
    ) -> Result<()> {
        let failure = match failure {
            Some(Failure::Read(error)) => {
                // Report what reading the whole batch at once reports. When that
                // succeeds, only this part's own read failed.
                read_batch(part.batch.clone())?;
                return Err(error);
            }
            Some(Failure::Line(error)) => Some(error),
            None => None,
        };
        if self.held.is_none() {
            self.held = apply(failure).err();
        }
        match self.held.take() {
            Some(error) if part.last() => Err(error),
            held => {
                self.held = held;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(code: &str) -> Error {
        Error::new(code, Phase::Execution, "")
    }

    #[test]
    fn parts_cover_every_batch_in_order() {
        let parts: Vec<_> = Part::all(7, 4, 3)
            .map(|part| (part.lines.clone(), part.batch.clone(), part.last()))
            .collect();
        assert_eq!(
            parts,
            [(0..3, 0..4, false), (3..4, 0..4, true), (4..7, 4..7, true)]
        );
        assert_eq!(Part::all(0, 4, 3).count(), 0);
        let (whole, small) = (Part::all(23, 9, 6), Part::all(23, 9, 2));
        let split = whole.flat_map(|part| part.split(2).collect::<Vec<_>>());
        let read = |part: Part| (part.lines, part.batch);
        assert!(split.map(read).eq(small.map(read)));
    }

    #[test]
    fn a_failed_read_outranks_an_earlier_line_of_its_batch() {
        let parts: Vec<_> = Part::of(0..4, 2).collect();
        let read = |_| Ok(Fetched::new());
        let line = Some(Failure::Line(error("LINE")));
        let fail = |failure: Option<Error>| failure.map_or(Ok(()), Err);

        let mut errors = BatchErrors::default();
        errors.apply(&parts[0], line, read, fail).unwrap();
        let failed = Some(Failure::Read(error("READ")));
        let outcome = errors.apply(&parts[1], failed, read, fail);
        assert_eq!(outcome.unwrap_err().code, "READ");

        let mut errors = BatchErrors::default();
        let line = Some(Failure::Line(error("LINE")));
        errors.apply(&parts[0], line, read, fail).unwrap();
        let outcome = errors.apply(&parts[1], None, read, |_| panic!("applied after an error"));
        assert_eq!(outcome.unwrap_err().code, "LINE");

        // An error is not lost with the rest of its batch.
        let mut errors = BatchErrors::default();
        let line = Some(Failure::Line(error("LINE")));
        errors.apply(&parts[0], line, read, fail).unwrap();
        assert_eq!(errors.finish().unwrap_err().code, "LINE");
    }
}
