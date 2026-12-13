//! Decode a large file on several threads, with its records in file order.
use super::{
    batches::typed_columns,
    budgets::charge,
    check_cancel,
    csv::read_csv,
    err,
    json::{JsonRead, read_json},
    key_records::{key_record, take_key_record},
    micros,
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

/// Decode a JSON, CSV or XLSX file and push its records into `rows`. `json` says what
/// is known of a JSON document already, and `expanded` counts what workbooks expand to.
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
) -> Result<()> {
    match binding.adapter {
        Adapter::Json => read_json(source, bytes, reference, json, cancel, split, rows),
        Adapter::Csv => read_csv(
            source, binding, bytes, reference, policy, cancel, split, rows,
        ),
        Adapter::Xlsx => read_xlsx(
            source, binding, bytes, reference, policy, expanded, cancel, split, rows,
        ),
        Adapter::Sqlite => Err(err(
            "UNSUPPORTED_CAPABILITY",
            "a SQLite table is read through its database, not decoded from bytes",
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
        let reference = &self.reference;
        Self {
            names: std::sync::Arc::new(self.names.to_vec()),
            reference: SourceReference {
                source: (*reference.source).into(),
                binding: (*reference.binding).into(),
                fingerprint: (*reference.fingerprint).into(),
                location: reference.location.clone(),
            },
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
        kept: Option<(Row, usize)>,
        /// End of its serialized form in the chunk's text.
        end: usize,
    },
    Failed(Box<(Error, SourceReference)>),
}

/// The records one job decoded, and the error that ended it.
pub(super) struct Chunk<'a> {
    pub(super) items: Vec<Item>,
    pub(super) text: Vec<u8>,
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

fn decode_chunk<'a, J>(
    split: Split<'a>,
    job: J,
    decode: &impl Fn(J, &mut dyn FnMut(Decoded) -> Result<()>) -> Result<()>,
) -> Chunk<'a> {
    let prepare = split.prepare;
    let mut items = Vec::with_capacity(CHUNK_ROWS);
    let mut text = Vec::new();
    let (mut charged, mut uncharged) = (0usize, 0usize);
    let keep = prepare
        .and_then(|p| p.keep.as_ref())
        .map(|keep| std::sync::Arc::new(keep.to_vec()));
    // A record is dropped here once its collector has no use for it.
    let drop_rows =
        keep.is_some() && prepare.is_some_and(|p| !p.takes_rows.load(Ordering::Relaxed));
    // Records still to be converted, kept only while this job runs.
    let mut dropped = Vec::new();
    let mut ended = decode(job, &mut |record| {
        let DecodedRow { row, spill } = match record {
            Ok(record) => record,
            Err(failed) => {
                items.push(Item::Failed(failed));
                return Ok(());
            }
        };
        let Some(prepare) = prepare else {
            items.push(Item::Record {
                row: Some(row),
                size: 0,
                kept: None,
                end: 0,
            });
            return Ok(());
        };
        let size = if let Some((encoded, size)) = spill {
            text.extend_from_slice(&encoded);
            size
        } else {
            if prepare.text {
                crate::spill::encode(&mut text, &row);
            }
            crate::admission::row_json_size(&row)
        };
        uncharged = uncharged.saturating_add(size);
        if uncharged >= CHARGE_BYTES {
            charged = charged.saturating_add(uncharged);
            let bytes = std::mem::take(&mut uncharged);
            charge(
                Some(prepare.held),
                bytes,
                prepare.max,
                "retained source materialization bytes",
            )?;
        }
        // A dropped record's key record is taken from it once it is converted.
        let kept = match keep.as_ref().filter(|_| !drop_rows) {
            Some(keep) => {
                let kept = key_record(&row, keep);
                let size = crate::admission::row_json_size(&kept);
                Some((kept, size))
            }
            None => None,
        };
        let row = if drop_rows {
            dropped.push(row);
            None
        } else {
            Some(row)
        };
        items.push(Item::Record {
            row,
            size,
            kept,
            end: text.len(),
        });
        Ok(())
    });
    debug_assert!(
        !drop_rows
            || items
                .iter()
                .all(|item| matches!(item, Item::Record { row: None, .. } | Item::Failed(_)))
    );
    if let Some(prepare) = prepare {
        charged = charged.saturating_add(uncharged);
        ended = ended.and(charge(
            Some(prepare.held),
            uncharged,
            prepare.max,
            "retained source materialization bytes",
        ));
        if prepare.convert {
            let converting = std::time::Instant::now();
            let rows = dropped
                .iter()
                .chain(items.iter().filter_map(|item| match item {
                    Item::Record { row, .. } => row.as_ref(),
                    Item::Failed(_) => None,
                }));
            ended = ended.and(typed_columns(&prepare.fields, rows).map(drop));
            prepare
                .conversion_us
                .fetch_add(micros(converting), Ordering::Relaxed);
        }
    }
    if let Some(keep) = keep.as_ref().filter(|_| drop_rows) {
        let records = items.iter_mut().filter_map(|item| match item {
            Item::Record { kept, .. } => Some(kept),
            Item::Failed(_) => None,
        });
        for (kept, row) in records.zip(dropped) {
            let key = take_key_record(row, keep);
            let size = crate::admission::row_json_size(&key);
            *kept = Some((key, size));
        }
    }
    Chunk {
        items,
        text,
        charged,
        held: prepare.map(|p| p.held),
        ended,
    }
}

/// Decode the records of `jobs`, consecutive parts of one source, on up to
/// `split.threads` threads and hand them to `sink` in source order. Whatever a
/// job decoded reaches the sink before the error that ended it, so a source
/// fails as it does when one thread decodes it.
pub(super) fn decode_records<J: Send>(
    split: Split<'_>,
    jobs: impl Iterator<Item = J>,
    decode: impl Fn(J, &mut dyn FnMut(Decoded) -> Result<()>) -> Result<()> + Sync,
    cancel: &AtomicBool,
    sink: &mut dyn RowSink,
) -> Result<()> {
    let mut failures = ValueFailures::default();
    let mut jobs = jobs;
    if split.threads < 2 {
        jobs.try_for_each(|job| {
            decode(job, &mut |record| match record {
                Ok(record) => sink.push(record.row),
                Err(failed) => failures.record(failed.0, &failed.1),
            })
        })?;
        return failures.finish(split.policy);
    }
    if let Some(prepare) = split.prepare {
        prepare
            .takes_rows
            .store(sink.takes_rows(), Ordering::Relaxed);
    }
    crate::parallel::ordered(
        split.threads,
        |job| decode_chunk(split, job, &decode),
        |submit| jobs.try_for_each(submit),
        |mut chunk: Chunk| {
            check_cancel(cancel)?;
            // The collector counts what it keeps of these records.
            if let Some(held) = chunk.held {
                held.fetch_sub(std::mem::take(&mut chunk.charged), Ordering::Relaxed);
            }
            let mut start = 0;
            for item in std::mem::take(&mut chunk.items) {
                match item {
                    Item::Record { row: Some(row), .. } if split.prepare.is_none() => {
                        sink.push(row)?
                    }
                    Item::Record {
                        row,
                        size,
                        kept,
                        end,
                    } => {
                        let prepare = split.prepare;
                        sink.push_ready(Ready {
                            row,
                            size: prepare.map(|_| size),
                            kept,
                            text: prepare.filter(|p| p.text).map(|_| &chunk.text[start..end]),
                            converted: prepare.is_some_and(|p| p.convert),
                        })?;
                        start = end;
                    }
                    Item::Failed(failed) => failures.record(failed.0, &failed.1)?,
                }
            }
            if let Some(prepare) = split.prepare {
                prepare
                    .takes_rows
                    .store(sink.takes_rows(), Ordering::Relaxed);
            }
            std::mem::replace(&mut chunk.ended, Ok(()))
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
    use std::sync::atomic::AtomicU64;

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
            fields: Vec::new(),
            keep: None,
            text: false,
            convert: false,
            takes_rows: AtomicBool::new(true),
            held: &held,
            max: usize::MAX,
            conversion_us: AtomicU64::new(0),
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
            0..64usize,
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
