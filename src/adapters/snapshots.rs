//! Files that several sources read. Each is read once, so that all of them see the
//! same bytes.
use super::{
    bindings::check_text_settings,
    budgets::limit,
    err,
    files::{open_permitted, read_bytes},
    io_error,
    json::json_preflight,
    micros,
    ndjson::json_document,
    sqlite, tag_source,
};
use crate::model::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One admitted immutable SQLite image for each exact declared path spelling.
pub(super) struct SqliteSnapshot {
    pub(super) owner: String,
    pub(super) access_us: u64,
    pub(super) bytes: Vec<u8>,
    pub(super) fingerprint: String,
    /// Queried by one thread at a time.
    pub(super) conn: Mutex<rusqlite::Connection>,
}

impl SqliteSnapshot {
    pub(super) fn conn(&self) -> MutexGuard<'_, rusqlite::Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) fn sqlite_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<BTreeMap<Vec<u8>, SqliteSnapshot>> {
    let mut snapshots = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter != Adapter::Sqlite {
            continue;
        }
        let admitted = || -> Result<()> {
            check_text_settings(binding)?;
            // Every binding is independently admitted even when its bytes are shared.
            let file = open_permitted(&binding.path, &policy.allowed_read_roots)?;
            limit(
                file.metadata().map_err(io_error)?.len() <= policy.limits.file_bytes as u64,
                "encoded file bytes",
            )
        };
        admitted().map_err(|e| tag_source(e, &source.id))?;
        let key = binding.path.as_os_str().as_encoded_bytes().to_vec();
        if !snapshots.contains_key(&key) {
            let accessed = std::time::Instant::now();
            let bytes = read_bytes(binding, policy, total, None, cancel)
                .map_err(|e| tag_source(e, &source.id))?;
            let fingerprint = crate::validation::hex(&Sha256::digest(&bytes));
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

pub(crate) fn document_key(binding: &Binding) -> DocumentKey {
    let path = binding.path.as_os_str().as_encoded_bytes();
    (binding.adapter, path.to_vec())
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
            groups
                .entry(document_key(binding))
                .or_default()
                .push(source);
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

pub(super) fn nested_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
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
    for (key, owner) in nested_owners(recipe, bindings) {
        let subject = |e| tag_source(e, &owner.id);
        let accessed = std::time::Instant::now();
        let binding = &bindings[&owner.id];
        let file = read_bytes(binding, policy, total, None, cancel).map_err(subject)?;
        let (size, fingerprint) = (file.len(), crate::validation::hex(&Sha256::digest(&file)));
        let bytes = json_document(binding, file, cancel).map_err(subject)?;
        let cuts = json_preflight(&bytes, &policy.limits, cancel).map_err(subject)?;
        snapshots.insert(
            key,
            JsonSnapshot {
                size,
                cuts,
                fingerprint,
                access_us: micros(accessed),
                bytes: Arc::new(bytes),
                owner: owner.id.clone(),
            },
        );
    }
    Ok(snapshots)
}
