//! Decode a large file on several threads, with its records in file order.
use super::{
    budgets::charge,
    check_cancel,
    csv::read_csv,
    err,
    json::{JsonRead, read_json},
    key_records::Kept,
    ndjson::source_of_lines,
    rows::{Prepare, Ready, RowSink},
    values::{ValueFailures, blank_row, projected_names},
    xlsx::read_xlsx,
};
use crate::model::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Records of one source a worker decodes at a time, and the smallest file
/// decoded on more than one thread.
pub(super) const CHUNK_ROWS: usize = 512;

pub(super) const SPLIT_BYTES: usize = 256 << 10;

/// Bytes a worker decodes between charges of the shared meter.
const CHARGE_BYTES: usize = 64 << 10;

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

/// How one read of a source spreads over threads.
#[derive(Clone, Copy)]
pub(super) struct Split<'a> {
    pub(super) policy: &'a Policy,
    /// Threads decoding records.
    pub(super) threads: usize,
    /// Whether the two passes a JSON document or a worksheet is read in run at
    /// the same time.
    pub(super) beside: bool,
    pub(super) prepare: Option<&'a Prepare<'a>>,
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

/// Decoded record and, when originals were encoded directly, its spill bytes
/// and exact size in the JSON transport.
pub(super) struct DecodedRow {
    pub(super) row: Row,
    pub(super) spill: Option<(Vec<u8>, usize)>,
}

impl From<Row> for DecodedRow {
    fn from(row: Row) -> Self {
        Self { row, spill: None }
    }
}

pub(super) type Decoded = std::result::Result<DecodedRow, Box<(Error, SourceReference)>>;

/// One record of a [`Chunk`].
pub(super) enum Item {
    Record {
        row: Option<Row>,
        size: usize,
        /// End of its serialized form in the chunk's text, and of its key record in
        /// the chunk's keys.
        ends: (usize, usize),
    },
    Failed(Box<(Error, SourceReference)>),
}

/// The records one job decoded, and the error that ended it.
pub(super) struct Chunk<'a> {
    pub(super) items: Vec<Item>,
    pub(super) text: Vec<u8>,
    /// The key records, when the collector keeps them, and the reference of one.
    pub(super) keys: Vec<u8>,
    pub(super) file: Option<SourceReference>,
    /// Bytes charged to `held` for these records, given back when the chunk is
    /// collected or dropped unread after an earlier chunk failed.
    pub(super) charged: usize,
    pub(super) held: Option<&'a AtomicUsize>,
    pub(super) ended: Result<()>,
}

impl Drop for Chunk<'_> {
    fn drop(&mut self) {
        if let Some(held) = self.held {
            held.fetch_sub(std::mem::take(&mut self.charged), Ordering::Relaxed);
        }
    }
}

/// Builds a [`Chunk`] on the thread that decodes its records, doing the collector's share
/// of the work on each.
pub(super) struct ChunkBuilder<'a> {
    prepare: Option<&'a Prepare<'a>>,
    /// A record is dropped here once its collector has no use for it.
    drop_rows: bool,
    items: Vec<Item>,
    text: Vec<u8>,
    keys: Vec<u8>,
    file: Option<SourceReference>,
    charged: usize,
    uncharged: usize,
}

impl<'a> ChunkBuilder<'a> {
    pub(super) fn new(prepare: Option<&'a Prepare<'a>>) -> Self {
        Self {
            prepare,
            drop_rows: prepare
                .is_some_and(|p| p.keep.is_some() && !p.takes_rows.load(Ordering::Relaxed)),
            items: Vec::new(),
            text: Vec::new(),
            keys: Vec::new(),
            file: None,
            charged: 0,
            uncharged: 0,
        }
    }

    fn record(&mut self, DecodedRow { row, spill }: DecodedRow) -> Result<()> {
        let Some(prepare) = self.prepare else {
            self.items.push(Item::Record {
                row: Some(row),
                size: 0,
                ends: (0, 0),
            });
            return Ok(());
        };
        let size = if let Some((encoded, size)) = spill {
            self.text.extend_from_slice(&encoded);
            size
        } else {
            if prepare.text {
                crate::spill::encode(&mut self.text, &row);
            }
            crate::admission::row_json_size(&row)
        };
        self.uncharged = self.uncharged.saturating_add(size);
        if self.uncharged >= CHARGE_BYTES {
            self.charge(prepare)?;
        }
        if let Some(keep) = &prepare.keep {
            crate::spill::encode_key(&mut self.keys, &row, keep);
            self.file.get_or_insert_with(|| row.reference.clone());
        }
        self.items.push(Item::Record {
            row: (!self.drop_rows).then_some(row),
            size,
            ends: (self.text.len(), self.keys.len()),
        });
        Ok(())
    }

    fn charge(&mut self, prepare: &Prepare<'_>) -> Result<()> {
        let bytes = std::mem::take(&mut self.uncharged);
        self.charged = self.charged.saturating_add(bytes);
        charge(
            Some(prepare.held),
            bytes,
            prepare.max,
            "retained source materialization bytes",
        )
    }

    /// The records so far, and how decoding them `ended`.
    pub(super) fn finish(mut self, mut ended: Result<()>) -> Chunk<'a> {
        if let Some(prepare) = self.prepare {
            ended = ended.and(self.charge(prepare));
        }
        Chunk {
            items: self.items,
            text: self.text,
            keys: self.keys,
            file: self.file,
            charged: self.charged,
            held: self.prepare.map(|p| p.held),
            ended,
        }
    }
}

impl RowSink for ChunkBuilder<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.record(row.into())
    }
}

fn decode_chunk<'a, J>(
    split: Split<'a>,
    job: J,
    decode: &impl Fn(J, &mut dyn FnMut(Decoded) -> Result<()>) -> Result<()>,
) -> Chunk<'a> {
    let mut chunk = ChunkBuilder::new(split.prepare);
    chunk.items.reserve(CHUNK_ROWS);
    let ended = decode(job, &mut |record| match record {
        Ok(record) => chunk.record(record),
        Err(failed) => {
            chunk.items.push(Item::Failed(failed));
            Ok(())
        }
    });
    chunk.finish(ended)
}

impl Chunk<'_> {
    /// Hand the records to `sink`, then give the error that ended the chunk.
    pub(super) fn collect(
        mut self,
        prepare: Option<&Prepare<'_>>,
        sink: &mut dyn RowSink,
        failures: &mut ValueFailures,
    ) -> Result<()> {
        // The collector counts what it keeps of these records.
        if let Some(held) = self.held {
            held.fetch_sub(std::mem::take(&mut self.charged), Ordering::Relaxed);
        }
        let mut start = (0, 0);
        for item in std::mem::take(&mut self.items) {
            match item {
                Item::Record { row: Some(row), .. } if prepare.is_none() => sink.push(row)?,
                Item::Record { row, size, ends } => {
                    sink.push_ready(Ready {
                        row,
                        size: prepare.map(|_| size),
                        kept: self.file.as_ref().map(|file| Kept {
                            encoded: &self.keys[start.1..ends.1],
                            file,
                        }),
                        text: prepare
                            .filter(|p| p.text)
                            .map(|_| &self.text[start.0..ends.0]),
                    })?;
                    start = ends;
                }
                Item::Failed(failed) => failures.record(failed.0, &failed.1)?,
            }
        }
        if let Some(prepare) = prepare {
            prepare.follow(sink);
        }
        std::mem::replace(&mut self.ended, Ok(()))
    }
}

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
    sink: &mut dyn RowSink,
) -> Result<()> {
    let mut failures = ValueFailures::default();
    if split.threads < 2 {
        produce(&mut |job| {
            decode(job, &mut |record| match record {
                Ok(record) => sink.push(record.row),
                Err(failed) => failures.record(failed.0, &failed.1),
            })
        })?;
        return failures.finish(split.policy);
    }
    if let Some(prepare) = split.prepare {
        prepare.follow(sink);
    }
    crate::parallel::ordered(
        split.threads,
        |job| decode_chunk(split, job, &decode),
        produce,
        |chunk: Chunk| {
            check_cancel(cancel)?;
            chunk.collect(split.prepare, sink, &mut failures)
        },
    )?;
    failures.finish(split.policy)
}

/// Positions `0..count` cut into runs of at most [`CHUNK_ROWS`].
pub(super) fn runs(count: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    (0..count)
        .step_by(CHUNK_ROWS)
        .map(move |first| first..count.min(first.saturating_add(CHUNK_ROWS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_dropped_after_a_failed_chunk_give_back_their_charge() {
        struct Keep(Vec<Row>);
        impl RowSink for Keep {
            fn push(&mut self, row: Row) -> Result<()> {
                self.0.push(row);
                Ok(())
            }
        }
        let held = AtomicUsize::new(0);
        let prepare = Prepare {
            keep: None,
            text: false,
            takes_rows: AtomicBool::new(true),
            held: &held,
            max: usize::MAX,
        };
        let policy = serde_json::from_value(
            serde_json::json!({"allowed_read_roots": [], "allowed_output_roots": []}),
        )
        .unwrap();
        let split = Split {
            policy: &policy,
            threads: 4,
            beside: false,
            prepare: Some(&prepare),
        };
        let names: crate::record::FieldNames = std::sync::Arc::new(Vec::new());
        let reference = SourceReference {
            source: "s".into(),
            binding: "b".into(),
            fingerprint: "f".into(),
            location: String::new(),
        };
        let cancel = AtomicBool::new(false);
        let read = decode_records(
            split,
            |submit| (0..64usize).try_for_each(submit),
            |job, push| {
                for _ in 0..CHUNK_ROWS {
                    push(Ok(blank_row(&names, &reference).into()))?;
                }
                match job {
                    0 => Err(err("INVALID_CSV", "the first part fails")),
                    _ => Ok(()),
                }
            },
            &cancel,
            &mut Keep(Vec::new()),
        );
        assert!(read.is_err());
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }
}
