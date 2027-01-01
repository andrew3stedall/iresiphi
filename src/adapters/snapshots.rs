//! Files that several sources read. Each is read once, so that all of them see the
//! same bytes.
use super::{
    bindings::{check_settings, in_file},
    budgets::limit,
    err,
    files::{CloudInputs, open_permitted, read_bytes},
    io_error,
    json::json_preflight,
    ndjson::json_document,
    pdf_settings::{PdfAcquisition, pdf_settings},
    sqlite, tag_source,
};
use crate::model::*;
use bytes::Bytes;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Open the databases that sources of the run read, by the path that names each, unless the
/// sources in `read` have read them already.
pub(super) fn open_databases(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    read: &BTreeSet<String>,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<BTreeMap<Vec<u8>, sqlite::ImageConnection>> {
    let mut databases = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter != Adapter::Sqlite || read.contains(&source.id) {
            continue;
        }
        let subject = |error| tag_source(error, &source.id);
        let path = binding.path.first();
        let admitted = || -> Result<()> {
            check_settings(binding)?;
            // Every binding is independently admitted even when its bytes are shared.
            let file = open_permitted(path, &policy.allowed_read_roots)?;
            limit(
                file.metadata().map_err(io_error)?.len() <= policy.limits.file_bytes as u64,
                "encoded file bytes",
            )
        };
        admitted().map_err(subject)?;
        if let Entry::Vacant(database) =
            databases.entry(path.as_os_str().as_encoded_bytes().to_vec())
        {
            let file = path.clone().into();
            let read = || read_bytes(&file, policy, total, cancel);
            let bytes = sqlite::read_settled(path, &policy.allowed_read_roots, read);
            let bytes = bytes.map_err(subject)?;
            let image = Bytes::from(Arc::unwrap_or_clone(bytes));
            database.insert(sqlite::open(&image, &policy.limits).map_err(subject)?);
        }
    }
    Ok(databases)
}

/// What tells the documents of a run apart: the file, and how it is read.
pub(crate) type DocumentKey = (Adapter, Vec<u8>);

pub(super) fn document_key(binding: &Binding, file: &SourceFile) -> DocumentKey {
    (
        binding.adapter,
        file.name().as_os_str().as_encoded_bytes().to_vec(),
    )
}

/// The key of each file of `binding`.
pub(crate) fn document_keys(binding: &Binding) -> impl Iterator<Item = DocumentKey> {
    binding.path.iter().map(|path| document_key(binding, path))
}

/// What tells the layouts of PDF files apart: the file, and what is recognized in it.
pub(super) type PdfKey = (DocumentKey, PdfAcquisition);

/// The key of each file of a PDF binding. None for one that says something wrong.
pub(super) fn pdf_keys(binding: &Binding) -> Vec<PdfKey> {
    let Ok(settings) = pdf_settings(binding) else {
        return Vec::new();
    };
    let keys = document_keys(binding).map(|key| (key, settings.acquisition));
    keys.collect()
}

pub(crate) fn nested_owners<'a>(
    recipe: &'a Recipe,
    bindings: &Bindings,
) -> BTreeMap<DocumentKey, &'a Source> {
    let mut groups = BTreeMap::<DocumentKey, Vec<&Source>>::new();
    for source in &recipe.sources {
        let Some(binding) = bindings.get(&source.id) else {
            continue;
        };
        if binding.adapter.reads_json() {
            for document in document_keys(binding) {
                let readers = groups.entry(document).or_default();
                // Two inputs of one source can hold the same contents.
                if readers.last().is_none_or(|last| last.id != source.id) {
                    readers.push(source);
                }
            }
        }
    }
    groups
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .filter_map(|(path, sources)| {
            let owner = sources
                .into_iter()
                .filter(|s| !s.projection.each.is_empty())
                .max_by_key(|s| s.projection.each.len())?;
            Some((path, owner))
        })
        .collect()
}

/// Fail when a source reads the elements of nested arrays from files that have none.
pub(super) fn check_nested(recipe: &Recipe, bindings: &Bindings) -> Result<()> {
    for source in &recipe.sources {
        let binding = &bindings[&source.id];
        if !source.projection.each.is_empty() && !binding.adapter.reads_json() {
            return Err(tag_source(
                err(
                    "INVALID_PROJECTION",
                    "each requires a JSON or NDJSON binding",
                ),
                &source.id,
            ));
        }
    }
    Ok(())
}

/// Read each document that several sources read, one of them the elements of its nested
/// arrays, unless the sources in `read` have read it already. Its brackets and the length of
/// its values are within the limits then.
pub(super) fn nested_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    read: &BTreeSet<String>,
    total: &mut usize,
    cancel: &AtomicBool,
    cloud: &CloudInputs,
) -> Result<BTreeMap<DocumentKey, Bytes>> {
    check_nested(recipe, bindings)?;
    let mut snapshots = BTreeMap::new();
    let owners = nested_owners(recipe, bindings).into_iter();
    for (key, owner) in owners.filter(|(_, owner)| !read.contains(&owner.id)) {
        let binding = &bindings[&owner.id];
        let (number, path) = (1..)
            .zip(binding.path.iter())
            .find(|(_, path)| document_key(binding, path) == key)
            .expect("the document is a file of its owner");
        let subject = |e| tag_source(in_file(e, &binding.path, number), &owner.id);
        let file = cloud.read(path, policy, total, cancel).map_err(subject)?;
        let bytes = json_document(binding, file.bytes, cancel).map_err(subject)?;
        json_preflight(&bytes, &policy.limits, cancel).map_err(subject)?;
        snapshots.insert(key, bytes);
    }
    Ok(snapshots)
}
