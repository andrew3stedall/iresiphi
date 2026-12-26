//! Limits that the sources of a run share.
use super::err;
use crate::model::*;

pub(super) fn limit(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(err("RESOURCE_LIMIT", what))
    }
}

/// The size of each file of `binding`, or none for one that cannot be looked at.
pub(super) fn file_sizes(binding: &Binding) -> impl Iterator<Item = Option<u64>> {
    binding.path.iter().map(|file| match file {
        _ if super::files::cloud_uri(file).is_some() => Some(0),
        SourceFile::Path(path) => Some(std::fs::symlink_metadata(path).ok()?.len()),
        SourceFile::Document(document) => Some(document.bytes().len() as u64),
    })
}

/// What a file takes of the budgets that all files of a run share.
#[derive(Default, Clone, Copy)]
pub(super) struct FileUse {
    pub(super) input: usize,
    pub(super) expanded: usize,
}

impl FileUse {
    /// What a file takes that is read as it is.
    pub(super) fn of_input(input: usize) -> Self {
        Self { input, expanded: 0 }
    }
}

/// Running totals against the budgets all sources of a run share.
#[derive(Default, Clone, Copy)]
pub(super) struct Used {
    pub(super) input: usize,
    pub(super) expanded: usize,
    pub(super) retained: usize,
}

impl Used {
    /// Count a file that was read as though it were the only one.
    pub(super) fn count(&mut self, file: FileUse, limits: &Limits) -> Result<()> {
        self.input = self.input.saturating_add(file.input);
        limit(
            self.input <= limits.input_bytes,
            "aggregate encoded input bytes",
        )?;
        self.expanded = self.expanded.saturating_add(file.expanded);
        limit(
            self.expanded <= limits.xlsx_bytes,
            "aggregate actual XLSX decompression bytes",
        )
    }

    /// Count the memory that the records of a source take.
    pub(super) fn hold(&mut self, bytes: usize, limits: &Limits) -> Result<()> {
        self.retained = self.retained.saturating_add(bytes);
        check_held(self.retained, limits.retained_bytes)
    }
}

/// Fail when a run would hold `held` bytes where `limits.retained_bytes` allows `most`.
pub(super) fn check_held(held: usize, most: usize) -> Result<()> {
    if held <= most { Ok(()) } else { Err(no_room()) }
}

#[cold]
pub(super) fn no_room() -> Error {
    err(
        "RESOURCE_LIMIT",
        "the sources take more memory than limits.retained_bytes",
    )
}
