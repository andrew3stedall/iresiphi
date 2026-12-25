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

/// The largest file that one thread reads whole while others read the files beside it. The
/// records of a few such files for each thread wait in memory for their turn.
const WHOLE_FILE_BYTES: u64 = 2 << 20;

/// Whether to give each thread a file of its own, rather than read files of these sizes one
/// after another and split each. No file may be so large that the others wait for it.
pub(super) fn a_file_each(
    adapter: Adapter,
    count: usize,
    sizes: impl Iterator<Item = u64>,
) -> bool {
    if count < 2 || !matches!(adapter, Adapter::Json | Adapter::Ndjson | Adapter::Csv) {
        return false;
    }
    // The size of a file in remote storage, or one that cannot be opened, is not known.
    let (known, total, largest) = sizes.fold((0, 0u64, 0), |(known, total, largest), size| {
        (known + 1, total.saturating_add(size), size.max(largest))
    });
    let workers = crate::parallel::workers() as u64;
    known == count && total >= CONCURRENT_BYTES && largest <= WHOLE_FILE_BYTES.min(total / workers)
}

/// [`a_file_each`] for the files of `binding`.
pub(super) fn reads_a_file_each(binding: &Binding) -> bool {
    a_file_each(binding.adapter, binding.path.count(), file_sizes(binding))
}

/// Smallest total size for which files are read at the same time at all.
pub(super) const CONCURRENT_BYTES: u64 = 64 << 10;

/// How long the files of a source that are decoded on several threads take, relative to
/// other sources, from their size: a workbook is compressed.
pub(super) fn decode_weight(binding: &Binding) -> u64 {
    if reads_a_file_each(binding) {
        return file_sizes(binding).sum();
    }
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
    /// The memory that sources held by column take beyond what they count.
    pub(super) held: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_gets_a_file_of_its_own_only_when_the_files_are_many_and_small() {
        let each =
            |adapter, sizes: &[u64]| a_file_each(adapter, sizes.len(), sizes.iter().copied());
        assert!(each(Adapter::Json, &[20_000; 50]));
        assert!(each(Adapter::Csv, &[20_000; 50]));
        // Too little to share out, and a format with a limit on what files expand to.
        assert!(!each(Adapter::Json, &[20; 50]));
        assert!(!each(Adapter::Xlsx, &[20_000; 50]));
        // One file larger than the rest, or than may wait in memory, is split instead.
        assert!(
            !each(Adapter::Json, &[1_000_000, 100, 100, 100]) || crate::parallel::workers() == 1
        );
        assert!(!each(Adapter::Json, &[WHOLE_FILE_BYTES + 1; 50]));
        // The size of a file that cannot be looked at is not among them.
        assert!(!a_file_each(Adapter::Json, 51, [20_000; 50].into_iter()));
    }
}
