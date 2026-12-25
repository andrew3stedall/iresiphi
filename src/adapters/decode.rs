//! Decode a large file on several threads, with its records in file order.
use super::{
    check_cancel,
    column_rows::RowSink,
    csv::read_csv,
    err,
    json::{JsonRead, read_json},
    ndjson::source_of_lines,
    values::{ValueFailures, blank_row, projected_names},
    xlsx::read_xlsx,
};
use crate::model::*;
use std::sync::atomic::AtomicBool;

/// Records of one source a worker decodes at a time, and the smallest file
/// decoded on more than one thread.
pub(super) const CHUNK_ROWS: usize = 512;

pub(super) const SPLIT_BYTES: usize = 256 << 10;

/// Decode a JSON, NDJSON, CSV or XLSX file and push its records into `rows`. `json` says what
/// is known of a JSON document already, and `expanded` counts what workbooks expand to.
/// Returns how many rows the binding left out.
pub(super) fn read_file(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    json: JsonRead<'_>,
    expanded: &mut usize,
    cancel: &AtomicBool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<usize> {
    match binding.adapter {
        Adapter::Json => read_json(
            source, binding, bytes, reference, json, cancel, split, false, rows,
        )
        .map(|()| 0),
        Adapter::Ndjson => {
            let source = source_of_lines(source)?;
            read_json(
                &source, binding, bytes, reference, json, cancel, split, true, rows,
            )
            .map(|()| 0)
        }
        Adapter::Csv => read_csv(
            source, binding, bytes, reference, policy, cancel, split, rows,
        ),
        Adapter::Xlsx => read_xlsx(
            source, binding, bytes, reference, policy, expanded, cancel, split, rows,
        ),
        Adapter::Arrow | Adapter::Parquet => {
            super::columnar::read(source, binding, bytes, reference, policy, cancel, rows)?;
            Ok(0)
        }
        Adapter::Sqlite
        | Adapter::Postgres
        | Adapter::Snowflake
        | Adapter::AzureSql
        | Adapter::Mssql
        | Adapter::Onelake => Err(err(
            "UNSUPPORTED_CAPABILITY",
            "a database or Delta table is read through its connector, not decoded from raw bytes",
        )),
    }
}

/// What to do once the sink has refused a record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// End the read.
    End,
    /// Decode the rest first, whose errors come before that of the record: the records are
    /// all in one document, which is wrong as a whole.
    ReadOn,
}

/// How one read of a source spreads over threads.
#[derive(Clone, Copy)]
pub(super) struct Split<'a> {
    pub(super) policy: &'a Policy,
    /// Threads decoding records.
    pub(super) threads: usize,
}

/// What the records of one source share. Each job's records share a copy of
/// their own, so that workers do not contend for one set of reference counts.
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
    pub(super) fn copy(&self) -> Self {
        Self {
            names: std::sync::Arc::new(self.names.to_vec()),
            reference: self.reference.own_file(),
        }
    }
    pub(super) fn blank(&self) -> Row {
        blank_row(&self.names, &self.reference)
    }
}

/// A record, or why it is none and where it is.
pub(super) type Decoded = std::result::Result<Row, Box<(Error, SourceReference)>>;

/// Decode the records of the jobs `produce` submits, consecutive parts of one
/// source, on up to `split.threads` threads and hand them to `sink` in source
/// order. Whatever a job decoded reaches the sink before the error that ended it,
/// so a source fails as it does when one thread decodes it. `produce` runs on the
/// caller's thread and waits while enough jobs are under way.
pub(super) fn decode_records<J: Send>(
    split: Split<'_>,
    produce: impl FnOnce(&mut dyn FnMut(J) -> Result<()>) -> Result<()>,
    decode: impl Fn(J, &mut dyn FnMut(Decoded) -> Result<()>) -> Result<()> + Sync,
    cancel: &AtomicBool,
    when_refused: Refused,
    sink: &mut dyn RowSink,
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
    if split.threads < 2 {
        produce(&mut |job| decode(job, &mut take))?;
    } else {
        crate::parallel::ordered(
            split.threads,
            |job| {
                let mut records = Vec::with_capacity(CHUNK_ROWS);
                let ended = decode(job, &mut |record| {
                    records.push(record);
                    Ok(())
                });
                (records, ended)
            },
            produce,
            |(records, ended): (Vec<Decoded>, Result<()>)| {
                check_cancel(cancel)?;
                records.into_iter().try_for_each(&mut take)?;
                ended
            },
        )?;
    }
    match refused {
        Some(error) => Err(error),
        None => failures.finish(split.policy),
    }
}

/// Positions `0..count` cut into runs of at most [`CHUNK_ROWS`].
pub(super) fn runs(count: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    (0..count)
        .step_by(CHUNK_ROWS)
        .map(move |first| first..count.min(first.saturating_add(CHUNK_ROWS)))
}
