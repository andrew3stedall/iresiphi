//! Limits that the sources of a run share, also while several are read at once.
use super::{decode::SPLIT_BYTES, err};
use crate::model::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn limit(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(err("RESOURCE_LIMIT", what))
    }
}

/// Add `bytes` to a meter that sources read at the same time share, so that
/// together they hold no more than one limit allows.
pub(super) fn charge(
    meter: Option<&AtomicUsize>,
    bytes: usize,
    max: usize,
    what: &str,
) -> Result<()> {
    match meter {
        Some(meter) => limit(
            meter
                .fetch_add(bytes, Ordering::Relaxed)
                .saturating_add(bytes)
                <= max,
            what,
        ),
        None => Ok(()),
    }
}

/// What the sources read at the same time hold between them.
#[derive(Default)]
pub(super) struct Meters {
    pub(super) input: AtomicUsize,
    pub(super) retained: AtomicUsize,
    /// Workbooks are expanded one at a time.
    pub(super) workbook: Mutex<()>,
    /// [`decode_weight`] of the sources large enough to decode on several
    /// threads, which share the workers in proportion to it.
    pub(super) decoding: u64,
}

/// The size of each file of `binding` that can be looked at.
pub(super) fn file_sizes(binding: &Binding) -> impl Iterator<Item = u64> {
    binding.path.iter().filter_map(|file| match file {
        SourceFile::Path(path) => Some(std::fs::symlink_metadata(path).ok()?.len()),
        SourceFile::Document(document) => Some(document.bytes().len() as u64),
    })
}

/// How long the files of a source that are decoded on several threads take, relative to
/// other sources, from their size: a workbook is compressed.
pub(super) fn decode_weight(binding: &Binding) -> u64 {
    let large = file_sizes(binding).filter(|bytes| *bytes >= SPLIT_BYTES as u64);
    large.sum::<u64>().saturating_mul(match binding.adapter {
        Adapter::Xlsx => 4,
        _ => 1,
    })
}

/// Running totals against the budgets all sources of a run share.
#[derive(Default, Clone, Copy)]
pub(super) struct Used {
    pub(super) input: usize,
    pub(super) expanded: usize,
    pub(super) retained: usize,
    /// The most a collector counted towards `limits.retained_bytes`.
    pub(super) peak: usize,
}
