//! Decode a file's records in file order and report field failures together.
use super::{
    column_rows::RowSink,
    values::{ValueFailures, blank_row, projected_names},
};
use crate::model::*;

/// Records of one source buffered together during batch decoding.
pub(super) const CHUNK_ROWS: usize = 512;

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
    sink: &mut dyn RowSink,
    run: impl FnOnce(&mut dyn FnMut(Decoded) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut failures = ValueFailures::default();
    run(&mut |record| match record {
        Ok(record) => sink.push(record),
        Err(failed) => failures.record(failed.0, &failed.1),
    })?;
    failures.finish(policy)
}
