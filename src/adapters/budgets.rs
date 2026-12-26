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

/// The size of each file of `binding` that can be looked at.
pub(super) fn file_sizes(binding: &Binding) -> impl Iterator<Item = u64> {
    binding.path.iter().filter_map(|file| match file {
        _ if super::files::cloud_uri(file).is_some() => Some(0),
        SourceFile::Path(path) => Some(std::fs::symlink_metadata(path).ok()?.len()),
        SourceFile::Document(document) => Some(document.bytes().len() as u64),
    })
}

/// Running totals against the budgets all sources of a run share.
#[derive(Default, Clone, Copy)]
pub(super) struct Used {
    pub(super) input: usize,
    pub(super) expanded: usize,
    pub(super) retained: usize,
}
