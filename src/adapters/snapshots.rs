//! Files that several sources read. Each is read once, so that all of them see the
//! same bytes.
use super::{
    bindings::{check_settings, in_file},
    budgets::limit,
    err,
    files::{open_permitted, read_bytes, read_bytes_observed},
    io_error,
    json::json_preflight,
    micros,
    ndjson::json_document,
    sqlite, tag_source,
};
use crate::model::*;
use bytes::Bytes;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One admitted immutable SQLite image for each exact declared path spelling. It is
/// held once: `conn` and the connections of later reads all read `bytes` in place.
pub(super) struct SqliteSnapshot {
    pub(super) owner: String,
    pub(super) access_us: u64,
    pub(super) bytes: Bytes,
    pub(super) fingerprint: String,
    /// Queried by one thread at a time.
    pub(super) conn: Mutex<sqlite::ImageConnection>,
}

impl SqliteSnapshot {
    pub(super) fn conn(&self) -> MutexGuard<'_, sqlite::ImageConnection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Open the databases that sources of the run read, unless the sources in `read` have read
/// them already.
pub(super) fn sqlite_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    read: &BTreeSet<String>,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<BTreeMap<Vec<u8>, SqliteSnapshot>> {
    let mut snapshots = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter != Adapter::Sqlite || read.contains(&source.id) {
            continue;
        }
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
        admitted().map_err(|e| tag_source(e, &source.id))?;
        let key = path.as_os_str().as_encoded_bytes().to_vec();
        if !snapshots.contains_key(&key) {
            let accessed = std::time::Instant::now();
            let bytes = read_bytes(&path.clone().into(), policy, total, None, cancel)
                .map_err(|e| tag_source(e, &source.id))?;
            let bytes = Bytes::from(Arc::unwrap_or_clone(bytes));
            let fingerprint = crate::digest::sha256_hex(&bytes);
            let conn = sqlite::open(&bytes).map_err(|e| tag_source(e, &source.id))?;
            snapshots.insert(
                key,
                SqliteSnapshot {
                    owner: source.id.clone(),
                    access_us: micros(accessed),
                    bytes,
                    fingerprint,
                    conn: Mutex::new(conn),
                },
            );
        }
    }
    Ok(snapshots)
}

/// Projections of the same nested document must see identical bytes.
/// The deepest projection validates every subtree. Other projections can
/// skip unselected subtrees because publication requires all reads to pass.
pub(super) struct JsonSnapshot {
    pub(super) object_version: Option<serde_json::Value>,
    /// Bytes of the file.
    pub(super) size: usize,
    pub(super) cuts: Vec<(usize, usize)>,
    pub(super) access_us: u64,
    pub(super) bytes: Arc<Vec<u8>>,
    pub(super) fingerprint: String,
    pub(super) owner: String,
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

/// Read each document that several sources read, one of them the elements of its nested
/// arrays, unless the sources in `read` have read it already.
pub(super) fn nested_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    read: &BTreeSet<String>,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<BTreeMap<DocumentKey, JsonSnapshot>> {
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
    let mut snapshots = BTreeMap::new();
    let owners = nested_owners(recipe, bindings).into_iter();
    for (key, owner) in owners.filter(|(_, owner)| !read.contains(&owner.id)) {
        let accessed = std::time::Instant::now();
        let binding = &bindings[&owner.id];
        let (number, path) = (1..)
            .zip(binding.path.iter())
            .find(|(_, path)| document_key(binding, path) == key)
            .expect("the document is a file of its owner");
        let subject = |e| tag_source(in_file(e, &binding.path, number), &owner.id);
        let file = read_bytes_observed(path, policy, total, None, cancel).map_err(subject)?;
        let size = file.bytes.len();
        let bytes = json_document(binding, file.bytes, cancel).map_err(subject)?;
        let cuts = json_preflight(&bytes, &policy.limits, cancel).map_err(subject)?;
        snapshots.insert(
            key,
            JsonSnapshot {
                object_version: file.object_version,
                size,
                cuts,
                fingerprint: file.fingerprint,
                access_us: micros(accessed),
                bytes,
                owner: owner.id.clone(),
            },
        );
    }
    Ok(snapshots)
}
