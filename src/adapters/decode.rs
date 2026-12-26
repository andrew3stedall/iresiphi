//! Decode a file's records in file order and report field failures together.
use super::{
    column_rows::RowSink,
    values::{ValueFailures, blank_row, projected_names},
};
use crate::model::*;

/// Records of one source buffered together during batch decoding.
pub(super) const CHUNK_ROWS: usize = 512;

/// What to do once the sink has refused a record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// End the read.
    End,
    /// Decode the rest first, whose errors come before that of the record: the records are
    /// all in one document, which is wrong as a whole.
    ReadOn,
}

/// What the records of one source share.
pub(super) struct Shared {
    pub(super) names: crate::record::FieldNames,
    pub(super) reference: SourceReference,
}

impl Shared {
    pub(super) fn new(source: &Source, reference: &SourceReference) -> Self {
        Self {
            names: projected_names(source),
            reference: reference.clone(),
        }
    }
    pub(super) fn blank(&self) -> Row {
        blank_row(&self.names, &self.reference)
    }
}

/// A record, or why it is none and where it is.
pub(super) type Decoded = std::result::Result<Row, Box<(Error, SourceReference)>>;

/// Decode records handed out by `run` in source order and pass them to `sink`.
pub(super) fn decode_records(
    policy: &Policy,
    when_refused: Refused,
    sink: &mut dyn RowSink,
    run: impl FnOnce(&mut dyn FnMut(Decoded) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut failures = ValueFailures::default();
    let mut refused = None;
    let mut take = |record: Decoded| {
        if refused.is_some() {
            return Ok(());
        }
        let taken = match record {
            Ok(record) => sink.push(record),
            Err(failed) => failures.record(failed.0, &failed.1),
        };
        match when_refused {
            Refused::End => taken,
            Refused::ReadOn => {
                refused = taken.err();
                Ok(())
            }
        }
    };
    run(&mut take)?;
    match refused {
        Some(error) => Err(error),
        None => failures.finish(policy),
    }
}
