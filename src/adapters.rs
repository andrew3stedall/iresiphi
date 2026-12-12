//! Local adapters preserve source observations and enforce admission before publication.
use crate::{
    model::*,
    scalar::{Decimal, MAX_PRECISION, Rounding},
};
use calamine::{Data, Reader, Xlsx};
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
    fmt,
    fs::File,
    io::{Cursor, Read},
    path::{Component, Path},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
#[cfg(unix)]
use std::{
    ffi::CString,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::MetadataExt,
};

#[path = "json_source.rs"]
mod json_source;
#[path = "sqlite.rs"]
mod sqlite;
#[path = "xlsx_inline.rs"]
mod xlsx_inline;

fn err(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, "source", message)
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(err("CANCELLED", "source read cancelled"))
    } else {
        Ok(())
    }
}
fn limit(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(err("RESOURCE_LIMIT", what))
    }
}
fn io_error(e: impl fmt::Display) -> Error {
    err("SOURCE_ACCESS", e.to_string())
}
/// Why a bound file cannot be opened. Diagnostics name the source, never its path.
pub(crate) fn unreadable(cause: &std::io::Error) -> String {
    match cause.kind() {
        std::io::ErrorKind::NotFound => "the bound file does not exist".into(),
        _ => format!("cannot open the bound file: {cause}"),
    }
}
fn access_error(cause: std::io::Error) -> Error {
    err("SOURCE_ACCESS", unreadable(&cause))
}
/// The real path of an allowed root. A root may be the source file itself, and then what is
/// wrong with it is what is wrong with the source.
fn read_root(root: &Path, source: &Path) -> Result<std::path::PathBuf> {
    std::fs::canonicalize(root).map_err(|cause| {
        if root == source {
            return access_error(cause);
        }
        err(
            "SOURCE_ACCESS",
            format!("cannot open an allowed read root: {cause}"),
        )
        .with_remediation("List only existing files and directories in allowed_read_roots.")
    })
}

/// Add `bytes` to a meter that sources read at the same time share, so that
/// together they hold no more than one limit allows.
fn charge(meter: Option<&AtomicUsize>, bytes: usize, max: usize, what: &str) -> Result<()> {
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
struct Meters {
    input: AtomicUsize,
    retained: AtomicUsize,
    /// Workbooks are expanded one at a time.
    workbook: Mutex<()>,
    /// [`decode_weight`] of the sources large enough to decode on several
    /// threads, which share the workers in proportion to it.
    decoding: u64,
}

/// How long a file takes to decode, relative to other files, from its size: a
/// workbook is compressed.
fn decode_weight(binding: &Binding, bytes: u64) -> u64 {
    if binding.adapter == "xlsx" {
        bytes.saturating_mul(4)
    } else {
        bytes
    }
}

/// Open below an approved root without following any path-component symlink.
#[cfg(unix)]
fn open_permitted(path: &Path, roots: &[std::path::PathBuf]) -> Result<File> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir().map_err(io_error)?.join(path)
    };
    if absolute
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err("POLICY_DENIED", "parent path components are forbidden"));
    }
    for root in roots {
        let root = read_root(root, &absolute)?;
        let Ok(relative) = absolute.strip_prefix(&root) else {
            continue;
        };
        // A root that is the source itself is opened from the directory that holds it.
        let (root, relative) = match (root.parent(), root.file_name()) {
            (Some(parent), Some(name)) if relative.as_os_str().is_empty() => {
                (parent.to_owned(), Path::new(name))
            }
            _ => (root, relative),
        };
        let root_c = CString::new(root.as_os_str().as_encoded_bytes()).map_err(io_error)?;
        let fd = unsafe {
            libc::open(
                root_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let parts: Vec<_> = relative
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect();
        if parts.is_empty() {
            return Err(err("SOURCE_ACCESS", "source must be a regular file"));
        }
        for (index, part) in parts.iter().enumerate() {
            let Component::Normal(name) = part else {
                return Err(err("POLICY_DENIED", "invalid source path"));
            };
            let name = CString::new(name.as_encoded_bytes()).map_err(io_error)?;
            let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
            if index + 1 < parts.len() {
                flags |= libc::O_DIRECTORY;
            }
            let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                let cause = std::io::Error::last_os_error();
                // The policy refuses a symlink; anything else is the disk's answer.
                if crate::sink::refused_symlink(&cause, file.as_raw_fd(), &name) {
                    return Err(err("POLICY_DENIED", "source path contains symlink"));
                }
                return Err(access_error(cause));
            }
            file = unsafe { File::from_raw_fd(fd) };
        }
        if !file.metadata().map_err(io_error)?.is_file() {
            return Err(err("SOURCE_ACCESS", "source must be a regular file"));
        }
        return Ok(file);
    }
    Err(err(
        "POLICY_DENIED",
        "source lies outside allowed read roots",
    ))
}

/// Open a source from an approved Windows root. The handle is opened with
/// `OPEN_REPARSE_POINT`, then checked by its final path so a junction or other
/// reparse point cannot redirect the read outside the approved root.
#[cfg(windows)]
fn open_permitted(path: &Path, roots: &[std::path::PathBuf]) -> Result<File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN, FILE_NAME_NORMALIZED,
        GetFinalPathNameByHandleW,
    };

    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir().map_err(io_error)?.join(path)
    };
    if absolute
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err("POLICY_DENIED", "parent path components are forbidden"));
    }
    for root in roots {
        let root = read_root(root, &absolute)?;
        if !absolute.starts_with(&root) {
            continue;
        }
        let relative = absolute.strip_prefix(&root).map_err(io_error)?;
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(err("SOURCE_ACCESS", "source must be a regular file"));
        }
        let mut current = root.clone();
        for component in relative.components() {
            current.push(component.as_os_str());
            let metadata = std::fs::symlink_metadata(&current).map_err(access_error)?;
            if metadata.file_type().is_symlink() || is_windows_reparse(&metadata) {
                return Err(err("POLICY_DENIED", "source path contains a reparse point"));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN);
        let file = options.open(&absolute).map_err(access_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        if !metadata.is_file() || is_windows_reparse(&metadata) {
            return Err(err("SOURCE_ACCESS", "source must be a regular file"));
        }

        let mut final_path = vec![0u16; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                final_path.as_mut_ptr(),
                final_path.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        } as usize;
        if length == 0 || length >= final_path.len() {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let mut final_path = std::ffi::OsString::from_wide(&final_path[..length]);
        let text = final_path.to_string_lossy().into_owned();
        let normalized = text
            .strip_prefix("\\\\?\\UNC\\")
            .map(|tail| format!("\\\\{tail}"))
            .or_else(|| text.strip_prefix("\\\\?\\").map(str::to_owned))
            .unwrap_or(text);
        final_path = normalized.into();
        let final_text = final_path.to_string_lossy();
        let root_folded = root
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase();
        let final_folded = final_text.to_lowercase();
        let contained = final_folded == root_folded
            || (final_folded.starts_with(&root_folded)
                && final_folded
                    .as_bytes()
                    .get(root_folded.len())
                    .is_some_and(|byte| *byte == b'\\' || *byte == b'/'));
        if !contained {
            return Err(err(
                "POLICY_DENIED",
                "source lies outside allowed read roots",
            ));
        }
        return Ok(file);
    }
    Err(err(
        "POLICY_DENIED",
        "source lies outside allowed read roots",
    ))
}

#[cfg(windows)]
fn is_windows_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn read_bytes(
    binding: &Binding,
    policy: &Policy,
    total: &mut usize,
    meter: Option<&AtomicUsize>,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut file = open_permitted(&binding.path, &policy.allowed_read_roots)?;
    let before = file.metadata().map_err(io_error)?;
    #[cfg(unix)]
    let before_signature = (
        before.len(),
        before.mtime(),
        before.mtime_nsec(),
        before.ctime(),
        before.ctime_nsec(),
    );
    #[cfg(windows)]
    let before_signature = {
        use std::os::windows::fs::MetadataExt;
        (before.file_size(), before.last_write_time())
    };
    limit(
        before.len() <= policy.limits.file_bytes as u64,
        "encoded file bytes",
    )?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        check_cancel(cancel)?;
        let n = file.read(&mut chunk).map_err(io_error)?;
        if n == 0 {
            break;
        }
        limit(
            bytes.len().saturating_add(n) <= policy.limits.file_bytes,
            "encoded file bytes",
        )?;
        *total = total.saturating_add(n);
        limit(
            *total <= policy.limits.input_bytes,
            "aggregate encoded input bytes",
        )?;
        charge(
            meter,
            n,
            policy.limits.input_bytes,
            "aggregate encoded input bytes",
        )?;
        bytes.extend_from_slice(&chunk[..n]);
    }
    let after = file.metadata().map_err(io_error)?;
    #[cfg(unix)]
    let after_signature = (
        after.len(),
        after.mtime(),
        after.mtime_nsec(),
        after.ctime(),
        after.ctime_nsec(),
    );
    #[cfg(windows)]
    let after_signature = {
        use std::os::windows::fs::MetadataExt;
        (after.file_size(), after.last_write_time())
    };
    if before_signature != after_signature {
        return Err(err(
            "SOURCE_CHANGED",
            "source changed while reading; materialization is not certified",
        ));
    }
    Ok(bytes)
}

/// A stable, path-free identity for one binding: a digest of its adapter, supplied
/// location and declared settings. Rebinding the same bytes elsewhere yields a new identity.
fn binding_identity(binding: &Binding) -> Result<String> {
    let declared = serde_json::to_vec(&(
        &binding.adapter,
        binding.path.as_os_str().as_encoded_bytes(),
        &binding.settings,
    ))
    .map_err(io_error)?;
    Ok(format!(
        "binding:{}",
        &crate::validation::hex(&Sha256::digest(&declared))[..32]
    ))
}

/// JSON and CSV dialects are explicit: an unknown (for example misspelt) setting fails
/// rather than silently falling back to a default.
fn check_text_settings(binding: &Binding) -> Result<()> {
    let allowed: &[&str] = match binding.adapter.as_str() {
        "json" => &[],
        "csv" => &["delimiter", "quote", "null_tokens"],
        "sqlite" => &["table"],
        _ => return Ok(()),
    };
    match binding
        .settings
        .keys()
        .find(|k| !allowed.contains(&k.as_str()))
    {
        Some(key) => Err(err(
            "INVALID_BINDING",
            format!("unsupported {} setting {key}", binding.adapter),
        )),
        None => Ok(()),
    }
}

/// One admitted immutable SQLite image for each exact declared path spelling.
struct SqliteSnapshot {
    owner: String,
    access_us: u64,
    bytes: Vec<u8>,
    fingerprint: String,
    /// Queried by one thread at a time.
    conn: Mutex<rusqlite::Connection>,
}
impl SqliteSnapshot {
    fn conn(&self) -> MutexGuard<'_, rusqlite::Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
fn sqlite_snapshots(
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
        if binding.adapter != "sqlite" {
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

/// One source's read: what the run keeps of it.
struct Load {
    rows: Vec<Row>,
    read: SourceRead,
    spill: Option<Store>,
    eligible: BTreeMap<String, Eligible>,
    periods: BTreeMap<(String, String), Periods>,
    reference: SourceReference,
    admission: Policy,
    /// The bytes a streamed anchor is read again from.
    bytes: Arc<Vec<u8>>,
    /// What a read made alone used of the aggregate budgets.
    used: Used,
}

/// Running totals against the budgets all sources of a run share.
#[derive(Default, Clone, Copy)]
struct Used {
    input: usize,
    expanded: usize,
    retained: usize,
    /// The most a collector counted towards `limits.retained_bytes`.
    peak: usize,
}

/// Projections of the same nested document must see identical bytes.
/// The deepest projection validates every subtree. Other projections can
/// skip unselected subtrees because publication requires all reads to pass.
struct JsonSnapshot {
    cuts: Vec<(usize, usize)>,
    access_us: u64,
    bytes: Arc<Vec<u8>>,
    fingerprint: std::sync::OnceLock<String>,
    owner: String,
}

pub(crate) fn nested_owners<'a>(
    recipe: &'a Recipe,
    bindings: &Bindings,
) -> BTreeMap<Vec<u8>, &'a Source> {
    let mut groups = BTreeMap::<Vec<u8>, Vec<&Source>>::new();
    for source in &recipe.sources {
        let Some(binding) = bindings.get(&source.id) else {
            continue;
        };
        if binding.adapter == "json" {
            groups
                .entry(binding.path.as_os_str().as_encoded_bytes().to_vec())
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

fn nested_snapshots(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<BTreeMap<Vec<u8>, JsonSnapshot>> {
    for source in &recipe.sources {
        let binding = &bindings[&source.id];
        if !source.projection.each.is_empty() && binding.adapter != "json" {
            return Err(tag_source(
                err("INVALID_PROJECTION", "each requires a JSON binding"),
                &source.id,
            ));
        }
    }
    let mut snapshots = BTreeMap::new();
    for (path, owner) in nested_owners(recipe, bindings) {
        let subject = |e| tag_source(e, &owner.id);
        let accessed = std::time::Instant::now();
        let bytes =
            read_bytes(&bindings[&owner.id], policy, total, None, cancel).map_err(subject)?;
        let cuts = json_preflight(&bytes, &policy.limits, cancel).map_err(subject)?;
        snapshots.insert(
            path,
            JsonSnapshot {
                cuts,
                fingerprint: std::sync::OnceLock::new(),
                access_us: micros(accessed),
                bytes: Arc::new(bytes),
                owner: owner.id.clone(),
            },
        );
    }
    Ok(snapshots)
}

/// What reading any one source of a run needs.
struct SourceReader<'a> {
    recipe: &'a Recipe,
    bindings: &'a Bindings,
    policy: &'a Policy,
    plan: &'a crate::placement::Plan,
    snapshots: &'a BTreeMap<Vec<u8>, SqliteSnapshot>,
    json: &'a BTreeMap<Vec<u8>, JsonSnapshot>,
    fallbacks: &'a BTreeMap<String, sqlite::Fallback>,
    streamed: &'a BTreeSet<String>,
    spillable: &'a BTreeSet<String>,
    periods_only: &'a BTreeSet<String>,
    cancel: &'a AtomicBool,
}
impl SourceReader<'_> {
    /// Read, check and collect `source`, counting on from `used`. `delivered`
    /// holds the records a transfer takes its keys from. With `meters`, other
    /// sources are being read at the same time.
    fn load(
        &self,
        source: &Source,
        binding: &Binding,
        delivered: Option<&BTreeMap<String, Vec<Row>>>,
        used: &mut Used,
        meters: Option<&Meters>,
    ) -> Result<Load> {
        let SourceReader {
            recipe,
            bindings,
            policy,
            plan,
            streamed,
            spillable,
            periods_only,
            cancel,
            ..
        } = *self;
        let subject = |e: Error| tag_source(e, &source.id);
        check_text_settings(binding).map_err(subject)?;
        // Build the transferred key condition, or the reason it stays local.
        let mut transferred = None;
        let mut transfer_fallback = None;
        let mut transfer_pushed = None;
        if let Some(transfer) = plan.transfers.get(&source.id) {
            let from: &Vec<Row> =
                delivered
                    .and_then(|d| d.get(&transfer.from))
                    .ok_or_else(|| {
                        err(
                            "MISSING_BINDING",
                            format!("missing binding {}", transfer.from),
                        )
                    })?;
            let keys = transfer.keys(from).map_err(subject)?;
            let values = keys.len().saturating_mul(transfer.from_keys.len());
            let allowed = policy
                .limits
                .transfer_keys
                .min(crate::placement::TRANSFER_PARAMETERS);
            if values > allowed {
                let reason = format!(
                    "the transfer {} would send {values} key values, above limits.transfer_keys ({allowed})",
                    transfer.id
                );
                if policy.placement == Placement::RequireSource {
                    return Err(Error::new(
                        "PLACEMENT_INFEASIBLE",
                        "source",
                        format!(
                            "policy placement require_source cannot be met for {}: {reason}",
                            transfer.stage
                        ),
                    )
                    .with_subject(transfer.stage.clone())
                    .with_remediation(
                        "Raise limits.transfer_keys, or use placement prefer_source or local, or transfers none; the policy is not overridden.",
                    ));
                }
                transfer_pushed = Some(transfer.pushed(Default::default()));
                transfer_fallback = Some(sqlite::Fallback::Data(reason));
            } else {
                transferred = Some(serde_json::json!({
                    "id": transfer.id,
                    "from": format!("source:{}", transfer.from),
                    "keys": keys.len(),
                    "key_values": values,
                    "mechanism": "bound query parameters on the in-memory snapshot; nothing was written or staged",
                }));
                transfer_pushed = Some(transfer.pushed(keys));
            }
        }
        let accessed = std::time::Instant::now();
        let snapshot = self
            .snapshots
            .get(binding.path.as_os_str().as_encoded_bytes())
            .filter(|_| binding.adapter == "sqlite");
        let shared = self
            .json
            .get(binding.path.as_os_str().as_encoded_bytes())
            .filter(|_| binding.adapter == "json");
        let owned_bytes = if let Some(doc) = shared {
            Arc::clone(&doc.bytes)
        } else if snapshot.is_some() {
            Arc::default()
        } else {
            let meter = meters.map(|m| &m.input);
            Arc::new(read_bytes(binding, policy, &mut used.input, meter, cancel).map_err(subject)?)
        };
        let bytes: &[u8] = match snapshot {
            Some(snapshot) => &snapshot.bytes,
            None => &owned_bytes,
        };
        let digest = || crate::validation::hex(&Sha256::digest(bytes));
        let fingerprint = snapshot
            .map(|s| s.fingerprint.clone())
            .or_else(|| shared.map(|s| s.fingerprint.get_or_init(digest).clone()))
            .unwrap_or_else(digest);
        let access_us = snapshot
            .map(|s| (&s.owner, s.access_us))
            .or_else(|| {
                shared.map(|doc| (&doc.owner, doc.access_us.saturating_add(micros(accessed))))
            })
            .map_or_else(
                || micros(accessed),
                |(owner, time)| if *owner == source.id { time } else { 0 },
            );
        let parsed = std::time::Instant::now();
        let reference = SourceReference {
            source: source.id.as_str().into(),
            binding: binding_identity(binding)?.into(),
            fingerprint: fingerprint.into(),
            location: String::new(),
        };
        let max = if recipe
            .outputs
            .iter()
            .any(|o| o.anchor == source.id && !o.detail)
        {
            policy.limits.anchor_rows
        } else if recipe
            .relationships
            .iter()
            .any(|r| r.to == source.id && r.cardinality == Cardinality::OneToMany)
        {
            policy.limits.component_rows
        } else {
            policy.limits.lookup_rows
        };
        let mut admission = policy.clone();
        admission.limits.lookup_rows = max;
        admission.limits.retained_bytes =
            policy.limits.retained_bytes.saturating_sub(used.retained);
        let mut scan = None;
        // A streamed anchor keeps only its key records (docs/spec/slice-7.md, phase 3).
        let streaming = streamed.contains(&source.id);
        // A lookup target or a one-to-many detail over limits.target_bytes
        // keeps only its key records (docs/spec/slice-7.md, phases 4 and 5).
        // A SQLite target is queried again at its snapshot when placement
        // allows work at the source.
        let spilling = !streaming && spillable.contains(&source.id);
        // A source read only for a population's periods keeps only its
        // distinct periods (phase 6). Its first read checks every record and
        // keeps key records until those periods are taken.
        let period_only = !streaming && !spilling && periods_only.contains(&source.id);
        let at_source = binding.adapter == "sqlite" && policy.placement != Placement::Local;
        let meter = meters.map(|m| &m.retained);
        let mut held = RowCollector::new(&admission);
        held.meter = meter;
        let mut keyed =
            (streaming || period_only).then(|| KeyCollector::new(recipe, source, &admission));
        if let Some(keyed) = keyed.as_mut() {
            keyed.meter = meter;
        }
        let mut target =
            spilling.then(|| TargetCollector::new(recipe, source, &admission, at_source));
        if let Some(target) = target.as_mut() {
            target.meter = meter;
        }
        // A large file of a source read speculatively is decoded on several
        // threads, which also do each record's share of its collector's work.
        let threads = match meters.filter(|_| bytes.len() >= SPLIT_BYTES) {
            Some(meters) => {
                let workers = crate::parallel::workers();
                let share = decode_weight(binding, bytes.len() as u64)
                    .saturating_mul(workers as u64)
                    .div_ceil(meters.decoding.max(1));
                if shared.is_some_and(|doc| doc.owner == source.id) {
                    workers
                } else {
                    (share as usize).max(2).min(workers)
                }
            }
            None => 1,
        };
        let prepare = meters.filter(|_| threads > 1).map(|m| {
            let spills = spilling && bytes.len() > policy.limits.target_bytes / 16;
            Prepare {
                fields: source
                    .projection
                    .fields
                    .iter()
                    .map(|(n, f)| (n.clone(), f.clone()))
                    .collect(),
                keep: if streaming || period_only {
                    Some(key_fields(recipe, source))
                } else {
                    spills.then(|| target_key_fields(recipe, source))
                },
                text: spills && !at_source,
                // Collectors that keep key records convert whole records.
                convert: streaming || period_only || spills,
                takes_rows: AtomicBool::new(true),
                held: &m.retained,
                max: policy.limits.retained_bytes,
                conversion_us: AtomicU64::new(0),
            }
        });
        let split = Split {
            policy,
            threads,
            beside: threads > 1,
            prepare: prepare.as_ref(),
        };
        if let (Some(target), Some(prepare)) = (target.as_mut(), prepare.as_ref()) {
            target.encoded = prepare.text && prepare.keep.is_some() && prepare.convert;
        }
        let sink: &mut dyn RowSink = match (keyed.as_mut(), target.as_mut()) {
            (Some(keyed), _) => keyed,
            (None, Some(target)) => target,
            (None, None) => &mut held,
        };

        // Workbook expansion is bounded across the sources read at once by
        // reading one workbook at a time.
        let _workbook = meters
            .filter(|_| binding.adapter == "xlsx")
            .map(|m| m.workbook.lock().unwrap_or_else(PoisonError::into_inner));
        if !matches!(binding.adapter.as_str(), "sqlite" | "json" | "csv" | "xlsx") {
            return Err(err("UNSUPPORTED_CAPABILITY", "unsupported source adapter"));
        }
        if binding.adapter == "sqlite" {
            sqlite::read(
                source,
                binding,
                &snapshot.unwrap().conn(),
                &reference,
                &admission,
                cancel,
                transfer_pushed.as_ref().or(plan.pushed.get(&source.id)),
                transfer_fallback
                    .as_ref()
                    .or(self.fallbacks.get(&source.id)),
                sink,
            )
            .map(|mut read| {
                if let (Some(placement), Some(transferred)) = (&mut read.placement, transferred) {
                    if placement["scan"] == "source" {
                        placement["reduction"] = serde_json::json!("transferred_keys");
                        placement["transfer"] = transferred;
                    }
                }
                scan = Some((read.total_rows, read.placement));
            })
        } else {
            match binding.adapter.as_str() {
                "json" => read_json(
                    source,
                    bytes,
                    &reference,
                    match shared {
                        Some(doc) => JsonRead::Shared {
                            max_rows: admission.limits.lookup_rows,
                            validate_all: doc.owner == source.id,
                            cuts: &doc.cuts,
                        },
                        None => JsonRead::Independent(&admission.limits),
                    },
                    cancel,
                    split,
                    sink,
                ),
                "csv" => read_csv(
                    source, binding, bytes, &reference, &admission, cancel, split, sink,
                ),
                "xlsx" => read_xlsx(
                    source,
                    binding,
                    bytes,
                    &reference,
                    &admission,
                    &mut used.expanded,
                    cancel,
                    split,
                    sink,
                ),
                _ => unreachable!("the adapter was checked above"),
            }
        }
        .map_err(subject)?;
        let mut spill = None;
        let mut eligible = BTreeMap::new();
        let peak = match (&keyed, &target) {
            (Some(keyed), _) => keyed.bytes,
            (None, Some(target)) => target.peak(),
            (None, None) => held.bytes,
        };
        used.peak = used.retained.saturating_add(peak);
        let workers_us = prepare.map_or(0, |p| p.conversion_us.into_inner() / threads as u64);
        let (rows, conversion_us) = match (keyed, target) {
            (Some(keyed), _) => keyed.finish().map_err(subject)?,
            (None, Some(target)) => {
                let (rows, conversion_us, store, kept) = target.finish().map_err(subject)?;
                spill = store;
                eligible = kept;
                (rows, conversion_us)
            }
            (None, None) => (held.rows, 0),
        };
        let conversion_us = conversion_us.saturating_add(workers_us);
        let max = if recipe
            .outputs
            .iter()
            .any(|o| o.anchor == source.id && !o.detail)
        {
            policy.limits.anchor_rows
        } else if recipe
            .relationships
            .iter()
            .any(|r| r.to == source.id && r.cardinality == Cardinality::OneToMany)
        {
            policy.limits.component_rows
        } else {
            policy.limits.lookup_rows
        };
        limit(rows.len() <= max, "source row count").map_err(subject)?;
        // Workers hand over a hash of each identity, so that its text never
        // leaves the thread that made it. Equal hashes are looked into below.
        let hashing = ahash::RandomState::new();
        let mut seen = HashSet::with_capacity(rows.len());
        let mut repeated = false;
        let mut null_identities = Vec::new();
        let mut batch_bytes = 0usize;
        let identity = |row: &Row| {
            crate::scalar::canonical_key(
                source
                    .identity
                    .iter()
                    .map(|id| row.fields.get(id).unwrap_or(&Value::Null)),
            )
        };
        crate::parallel::ordered(
            if meters.is_some() && rows.len() > CHUNK_ROWS {
                crate::parallel::workers()
            } else {
                1
            },
            |(first, chunk): (usize, &[Row])| {
                let measured: Vec<_> = chunk
                    .iter()
                    .map(|row| {
                        check_cancel(cancel).map_err(subject)?;
                        let key =
                            crate::scalar::match_key(row, &source.identity).map_err(subject)?;
                        let key = key.map(|key| hashing.hash_one(key));
                        let size = crate::admission::row_json_size(row);
                        Ok::<_, Error>((key, size))
                    })
                    .collect();
                (first, measured)
            },
            |submit| {
                rows.chunks(CHUNK_ROWS)
                    .enumerate()
                    .try_for_each(|(n, chunk)| submit((n * CHUNK_ROWS, chunk)))
            },
            |(first, measured)| {
                for (i, measured) in (first..).zip(measured) {
                    let (key, size) = measured?;
                    match key {
                        None => null_identities.push(i),
                        Some(key) => repeated |= !seen.insert(key),
                    }
                    limit(
                        size <= policy.limits.batch_bytes,
                        "single decoded record bytes",
                    )?;
                    if i % policy.limits.batch_rows.max(1) == 0 {
                        batch_bytes = 0;
                    }
                    batch_bytes = batch_bytes.saturating_add(size);
                    limit(
                        batch_bytes <= policy.limits.batch_bytes,
                        "decoded batch bytes",
                    )?;
                    if !period_only {
                        used.retained = used.retained.saturating_add(size);
                        limit(
                            used.retained <= policy.limits.retained_bytes,
                            "retained source materialization bytes",
                        )?;
                    }
                }
                Ok(())
            },
        )?;
        // Which records share an identity is only worked out when some may.
        let mut duplicates = Vec::new();
        if repeated {
            let mut identities: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (i, row) in rows.iter().enumerate() {
                if let Some(key) = identity(row).map_err(subject)? {
                    identities.entry(key).or_default().push(i);
                }
            }
            duplicates = identities
                .into_values()
                .filter(|rows| rows.len() > 1)
                .flatten()
                .collect();
        }
        for (code, affected, what) in [
            (
                "NULL_IDENTITY",
                &null_identities,
                "a null identity component",
            ),
            ("DUPLICATE_IDENTITY", &duplicates, "a duplicated identity"),
        ] {
            if affected.is_empty() {
                continue;
            }
            let values = affected
                .iter()
                .take(Error::SAMPLE_CAP)
                .map(|&i| identity_values(&rows[i], &source.identity))
                .collect();
            return Err(err(
                code,
                format!(
                    "{} records of {} have {what}; identity must be present and unique",
                    affected.len(),
                    source.id
                ),
            )
            .with_subject(format!("source:{}", source.id))
            .with_check("data.identity")
            .with_affected(affected.len(), affected.iter().map(|&i| &rows[i].reference))
            .with_values(policy.diagnostic_values, values));
        }
        let mut periods = BTreeMap::new();
        for field in period_fields(recipe, &source.id) {
            periods
                .entry((source.id.clone(), field.clone()))
                .or_insert_with(|| Periods::from_rows(&rows, field));
        }
        let read = SourceRead {
            adapter: binding.adapter.clone(),
            capabilities: adapter_capabilities(&binding.adapter, shared.is_some()),
            binding: reference.binding.to_string(),
            fingerprint: reference.fingerprint.to_string(),
            bytes_read: if shared.is_some_and(|doc| doc.owner != source.id) {
                0
            } else {
                bytes.len()
            },
            shared_read: recipe
                .sources
                .iter()
                .filter(|s| {
                    s.id != source.id
                        && bindings
                            .get(&s.id)
                            .is_some_and(|b| {
                                crate::placement::colocated(binding, b)
                                    || (shared.is_some()
                                        && b.adapter == "json"
                                        && b.path.as_os_str() == binding.path.as_os_str())
                            })
                })
                .map(|s| s.id.clone())
                .collect(),
            rows: scan.as_ref().map_or(rows.len(), |(total, _)| *total),
            scanned_rows: scan
                .as_ref()
                .filter(|(_, placement)| placement.is_some())
                .map(|_| rows.len()),
            placement: scan.and_then(|(_, placement)| placement),
            access_us,
            parse_us: micros(parsed).saturating_sub(conversion_us),
            conversion_us,
            streamed: streaming.then(|| {
                serde_json::json!({
                    "kept_fields": key_fields(recipe, source).to_vec(),
                    "reads": 1 + recipe
                        .outputs
                        .iter()
                        .filter(|o| o.anchor == source.id)
                        .count(),
                    "batch_rows": policy.limits.batch_rows.max(1),
                    "statement": "Only the identity and relationship key fields of each record and its reference are held; each output anchored here decodes the same bytes again in batches.",
                })
            }),
            spilled: spill
                .as_ref()
                .map(|store| store.describe(recipe, source, rows.len(), policy)),
            periods: period_only.then(|| {
                serde_json::json!({
                    "distinct": period_fields(recipe, &source.id)
                        .map(|field| {
                            let found = &periods[&(source.id.clone(), field.clone())];
                            (field.clone(), serde_json::json!(found.distinct.len()))
                        })
                        .collect::<serde_json::Map<_, _>>(),
                    "statement": "The source is read only for a population's periods. Every record was checked as a held source's would be; only the distinct periods are kept.",
                })
            }),
        };
        Ok(Load {
            rows,
            read,
            spill,
            eligible,
            periods,
            reference,
            admission,
            bytes: if streaming {
                owned_bytes
            } else {
                Arc::default()
            },
            used: Used::default(),
        })
    }
}

/// Read immutable materializations. The public executor converts these owned rows to typed batches.
/// This adapter boundary is bounded materialization, not a zero-copy or streaming guarantee.
/// Independent files are read at the same time, with the results of reading them in order.
fn materialize_sources(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
    mut reads: Option<&mut BTreeMap<String, SourceRead>>,
    streamed: &BTreeSet<String>,
    spillable: &BTreeSet<String>,
    periods_only: &BTreeSet<String>,
) -> Result<(BTreeMap<String, Vec<Row>>, Streams)> {
    let mut result = BTreeMap::new();
    let mut deferred = BTreeMap::new();
    let mut targets = BTreeMap::new();
    let mut periods = BTreeMap::new();
    let mut period_records = 0usize;
    let mut eligible = BTreeMap::new();
    let mut total = 0;
    let mut expanded = 0usize;
    let mut retained = 0usize;
    // Placement is decided from declarations and policy before any source opens.
    let plan = crate::placement::plan(recipe, bindings, policy)?;
    let snapshots = sqlite_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    let json = nested_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    let mut fallbacks = BTreeMap::<String, sqlite::Fallback>::new();
    // Connected candidate groups include all sibling targets, even a candidate
    // kept local by static planning. Finish every check before delivering rows.
    let mut remaining = plan.candidates.clone();
    while let Some((a, b)) = remaining.pop() {
        let mut group = BTreeSet::from([a, b]);
        loop {
            let before = group.len();
            remaining.retain(|(a, b)| {
                if group.contains(a) || group.contains(b) {
                    group.insert(a.clone());
                    group.insert(b.clone());
                    false
                } else {
                    true
                }
            });
            if group.len() == before {
                break;
            }
        }
        if !group.iter().any(|id| plan.reductions.contains_key(id)) {
            continue;
        }
        let mut fallback = None;
        for source in recipe.sources.iter().filter(|s| group.contains(&s.id)) {
            check_cancel(cancel)?;
            let binding = &bindings[&source.id];
            let snapshot = &snapshots[binding.path.as_os_str().as_encoded_bytes()];
            if let Some(reason) =
                sqlite::preflight(&snapshot.conn(), source, binding, policy, cancel)
                    .map_err(|e| tag_source(e, &source.id))?
            {
                if policy.placement == Placement::RequireSource && reason.is_encoding() {
                    let pushed = group
                        .iter()
                        .filter(|id| plan.reductions.contains_key(*id))
                        .find_map(|id| plan.pushed.get(id))
                        .unwrap();
                    return Err(Error::new(
                        "PLACEMENT_INFEASIBLE",
                        "source",
                        format!(
                            "policy placement require_source cannot be met for {}: {reason}",
                            pushed.stage
                        ),
                    )
                    .with_subject(pushed.stage.clone())
                    .with_remediation(
                        "Use placement prefer_source or local; the policy is not overridden.",
                    ));
                }
                fallback.get_or_insert(reason);
            }
        }
        if let Some(reason) = fallback {
            for id in group {
                fallbacks.insert(id, reason.clone());
            }
        }
    }
    // A transfer target is read after every other source, so the keys of its
    // delivered from records exist before its scan (docs/spec/slice-5.md).
    let ordered: Vec<&Source> = recipe
        .sources
        .iter()
        .filter(|s| !plan.transfers.contains_key(&s.id))
        .chain(
            recipe
                .sources
                .iter()
                .filter(|s| plan.transfers.contains_key(&s.id)),
        )
        .collect();
    let reader = SourceReader {
        recipe,
        bindings,
        policy,
        plan: &plan,
        snapshots: &snapshots,
        json: &json,
        fallbacks: &fallbacks,
        streamed,
        spillable,
        periods_only,
        cancel,
    };
    // Independent files are read at the same time, each as though it were the
    // first. Sources are then taken in order: a read that fits what is left of
    // every aggregate budget is what reading in order would have produced, and
    // any other, failed ones included, is done again in order for its result.
    let independent = |source: &Source| {
        !plan.transfers.contains_key(&source.id)
            && bindings
                .get(&source.id)
                .is_some_and(|b| b.adapter != "sqlite")
    };
    let sizes: Vec<(&Binding, u64)> = ordered
        .iter()
        .filter(|s| independent(s))
        .filter_map(|s| {
            let binding = &bindings[&s.id];
            let size = std::fs::symlink_metadata(&binding.path).ok()?.len();
            Some((binding, size))
        })
        .collect();
    let files: u64 = sizes.iter().map(|(_, size)| size).sum();
    let threads = if files >= CONCURRENT_BYTES {
        crate::parallel::workers()
    } else {
        1
    };
    let meters = Meters {
        decoding: sizes
            .iter()
            .filter(|(_, size)| *size >= SPLIT_BYTES as u64)
            .map(|(binding, size)| decode_weight(binding, *size))
            .sum(),
        ..Meters::default()
    };
    meters.input.store(total, Ordering::Relaxed);
    let speculate = |source: &Source| -> Option<Result<Load>> {
        (threads > 1 && independent(source)).then(|| {
            let mut used = Used::default();
            reader
                .load(
                    source,
                    &bindings[&source.id],
                    None,
                    &mut used,
                    Some(&meters),
                )
                .map(|load| Load { used, ..load })
        })
    };
    crate::parallel::ordered(
        threads,
        |source: &Source| (source, speculate(source)),
        |submit| ordered.iter().try_for_each(|source| submit(*source)),
        |(source, speculated): (&Source, Option<Result<Load>>)| {
            check_cancel(cancel).map_err(|e| tag_source(e, &source.id))?;
            let load = match speculated {
                Some(Ok(load))
                    if total.saturating_add(load.used.input) <= policy.limits.input_bytes
                        && expanded.saturating_add(load.used.expanded)
                            <= policy.limits.xlsx_bytes
                        && retained.saturating_add(load.used.peak)
                            <= policy.limits.retained_bytes =>
                {
                    total += load.used.input;
                    expanded += load.used.expanded;
                    let mut load = load;
                    load.admission.limits.retained_bytes = policy.limits.retained_bytes - retained;
                    retained += load.used.retained;
                    load
                }
                _ => {
                    let binding = bindings.get(&source.id).ok_or_else(|| {
                        err("MISSING_BINDING", format!("missing binding {}", source.id))
                    })?;
                    let mut used = Used {
                        input: total,
                        expanded,
                        retained,
                        peak: 0,
                    };
                    let load = reader.load(source, binding, Some(&result), &mut used, None)?;
                    total = used.input;
                    expanded = used.expanded;
                    retained = used.retained;
                    load
                }
            };
            let Load {
                rows,
                read,
                spill,
                eligible: kept,
                periods: found,
                reference,
                admission,
                bytes,
                used: _,
            } = load;
            let binding = &bindings[&source.id];
            eligible.extend(kept);
            periods.extend(found);
            if let Some(reads) = reads.as_deref_mut() {
                reads.insert(source.id.clone(), read);
            }
            if let Some(store) = spill {
                targets.insert(
                    source.id.clone(),
                    Target {
                        names: projected_names(source),
                        source: source.clone(),
                        binding: binding.clone(),
                        reference: reference.clone(),
                        admission: admission.clone(),
                        store,
                    },
                );
            }
            let mut rows = rows;
            if streamed.contains(&source.id) {
                deferred.insert(
                    source.id.clone(),
                    Deferred {
                        source: source.clone(),
                        binding: binding.clone(),
                        bytes,
                        reference,
                        admission,
                        pushed: plan.pushed.get(&source.id).cloned(),
                        fallback: fallbacks.get(&source.id).cloned(),
                        rows: rows.len(),
                    },
                );
            } else if !spillable.contains(&source.id) && periods_only.contains(&source.id) {
                period_records += rows.len();
                rows = Vec::new();
            }
            result.insert(source.id.clone(), rows);
            Ok(())
        },
    )?;
    // A streamed SQLite anchor, and a target queried at its source, read the
    // open snapshot again.
    let snapshots = if deferred
        .values()
        .any(|d: &Deferred| d.binding.adapter == "sqlite")
        || targets
            .values()
            .any(|t: &Target| matches!(t.store, Store::Snapshot))
    {
        snapshots
    } else {
        BTreeMap::new()
    };
    Ok((
        result,
        Streams {
            sources: deferred,
            targets,
            snapshots,
            periods,
            period_records,
            eligible,
        },
    ))
}

/// What one run actually read for a source: its safe (path-free) binding identity,
/// the fingerprint of the bytes read, the byte count and the admitted row count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SourceRead {
    pub adapter: String,
    #[serde(default)]
    pub capabilities: serde_json::Value,
    pub binding: String,
    pub fingerprint: String,
    pub bytes_read: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_read: Vec<String>,
    /// Records in the source. Under a pushed predicate this still counts every
    /// record of the table; `scanned_rows` counts those that were read.
    pub rows: usize,
    /// Records that crossed into the executor, when a predicate was planned
    /// for this source's scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_rows: Option<usize>,
    /// Where the planned predicate ran, and what the source-side checks covered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<serde_json::Value>,
    /// Opening, reading and fingerprinting the bytes, in microseconds.
    #[serde(default)]
    pub access_us: u64,
    /// Decoding the bytes into typed, identity-checked observations.
    #[serde(default)]
    pub parse_us: u64,
    /// Converting the observations to typed Arrow batches and back.
    #[serde(default)]
    pub conversion_us: u64,
    /// Present when the executor streamed this source as an output anchor: the
    /// fields it held of each record and how many times it read the source
    /// (docs/spec/slice-7.md, phase 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<serde_json::Value>,
    /// Present when this relationship target exceeded `limits.target_bytes`: the
    /// fields it held of each record and where its records were read again
    /// (docs/spec/slice-7.md, phase 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spilled: Option<serde_json::Value>,
    /// Present when the source was read only for a population's periods: the
    /// number of distinct periods each field gave (docs/spec/slice-7.md,
    /// phase 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub periods: Option<serde_json::Value>,
}

/// Concrete capabilities of the built-in source readers. Describing a reader
/// never opens its binding or implies that it supports executor pushdown.
pub(crate) fn adapter_capabilities(adapter: &str, shared: bool) -> serde_json::Value {
    if ["json", "csv", "xlsx"].contains(&adapter) {
        serde_json::json!({
            "location": "local", "typed_read": true,
            "pushdown": false, "streaming": false,
            "materialization": "bounded", "snapshot": if shared && adapter=="json" {"bytes_read"} else {"none"},
            "source_identity": "fingerprint_bytes_read",
        })
    } else if adapter == "sqlite" {
        serde_json::json!({
            "location": "local", "typed_read": true,
            "pushdown": true,
            "pushdown_operations": ["anchor_eligibility_filter", "relationship_target_reduction", "relationship_target_key_transfer"],
            "transfers_accepted": ["keys"],
            "co_location": "equal declared path spelling, byte-for-byte",
            "pushdown_types": ["int64", "string", "date", "boolean"],
            "streaming": false,
            "materialization": "bounded", "snapshot": "bytes_read",
            "source_identity": "fingerprint_bytes_read",
        })
    } else {
        serde_json::Value::Null
    }
}

/// Microseconds elapsed since `started`, saturating.
pub(crate) fn micros(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Attribute a diagnostic to the source being read unless it already names one.
fn tag_source(mut e: Error, source: &str) -> Error {
    if e.subject.is_none() {
        e.subject = Some(format!("source:{source}"));
    }
    e
}

/// Identity components as plain JSON scalars, for opted-in diagnostic values.
fn identity_values(row: &Row, keys: &[String]) -> serde_json::Value {
    serde_json::Value::Object(
        keys.iter()
            .map(|k| {
                (
                    k.clone(),
                    plain_value(row.fields.get(k).unwrap_or(&Value::Null)),
                )
            })
            .collect(),
    )
}

/// A typed value as a plain JSON scalar (numbers stay exact text).
pub fn plain_value(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Boolean { value } => serde_json::Value::Bool(*value),
        Value::Int64 { value }
        | Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Date { value } => serde_json::Value::String(value.clone()),
    }
}

/// Value failures collected across a whole source, so the diagnostic carries the
/// exact number of affected records and bounded references, not only the first.
/// Structural, policy and budget errors still stop reading at once.
#[derive(Default)]
struct ValueFailures {
    first: Option<Error>,
    codes: BTreeSet<String>,
    count: usize,
    samples: Vec<SourceReference>,
    /// What each sample holds, for a policy that asks for diagnostic values.
    values: Vec<serde_json::Value>,
}
impl ValueFailures {
    /// Codes that describe one record's value rather than the source's structure.
    const CODES: [&'static str; 6] = [
        "INVALID_VALUE",
        "INVALID_DECIMAL",
        "PRECISION_OVERFLOW",
        "INVALID_DATE",
        "NULL_REQUIRED",
        "XLSX_CELL_ERROR",
    ];
    /// Count a record whose value failed, or return any other error unchanged.
    fn record(&mut self, mut error: Error, reference: &SourceReference) -> Result<()> {
        if !Self::CODES.contains(&error.code.as_str()) {
            return Err(error);
        }
        self.count += 1;
        self.codes.insert(error.code.clone());
        if self.samples.len() < Error::SAMPLE_CAP {
            self.samples.push(reference.clone());
            self.values.push(error.found.take().unwrap_or_default());
        }
        self.first.get_or_insert(error);
        Ok(())
    }
    /// One error for the source: what is wrong with the first record that
    /// failed, where it is, and how many failed. Its code is kept when every
    /// failure has it; mixed kinds get a source-wide code and are listed.
    fn finish(self, policy: &Policy) -> Result<()> {
        let Some(mut error) = self.first else {
            return Ok(());
        };
        // `record:2`, `rowid:2`, `Sheet!2` or a JSON pointer, as text.
        let at = self.samples[0].location.as_str();
        let place = if at.is_empty() {
            String::new()
        } else if at.starts_with('/') {
            format!("{at}, ")
        } else if let Some((sheet, row)) = at.rsplit_once('!') {
            format!("{sheet} row {row}, ")
        } else {
            format!("{}, ", at.replacen(':', " ", 1))
        };
        error.message.insert_str(0, &place);
        if self.count > 1 {
            error.message += &format!("; {} records failed", self.count);
        }
        if self.codes.len() > 1 {
            let codes: Vec<_> = self.codes.into_iter().collect();
            error.message += &format!(", with {}", codes.join(", "));
            error.code = "INVALID_VALUE".into();
        }
        Err(error
            .with_affected(self.count, self.samples.iter())
            .with_values(policy.diagnostic_values, self.values))
    }
}

/// Field names shared by every record a source projection reads.
pub(crate) fn projected_names(source: &Source) -> crate::record::FieldNames {
    std::sync::Arc::new(source.projection.fields.keys().cloned().collect())
}
/// An empty record of a projection; filling its fields in name order keeps
/// the shared name list (docs/spec/slice-7.md).
pub(crate) fn blank_row(names: &crate::record::FieldNames, reference: &SourceReference) -> Row {
    Row {
        fields: crate::record::FieldMap::with_names(names.clone()),
        // Allocated on the first original; records spilled as text have none.
        raw: crate::record::FieldMap::empty(names.clone()),
        reference: reference.clone(),
    }
}
/// Where an adapter delivers the records it decodes, in source order.
pub(crate) trait RowSink {
    fn push(&mut self, row: Row) -> Result<()>;
    /// [`RowSink::push`] of a record a worker has done this sink's share of
    /// work on.
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        match ready.row {
            Some(row) => self.push(row),
            None => Err(err("INTERNAL_ERROR", "a decoded record was not kept")),
        }
    }
    /// Whether [`RowSink::push_ready`] reads the whole record. Once false it
    /// stays false, and workers drop the records they have worked on.
    fn takes_rows(&self) -> bool {
        true
    }
}

/// A record a worker decoded, with what it worked out so that the thread
/// collecting the records in source order only has to count and keep them.
/// Whatever is absent the collector works out itself.
pub(crate) struct Ready<'a> {
    /// The record, unless the collector no longer takes whole records.
    row: Option<Row>,
    /// Serialized size of the record.
    size: Option<usize>,
    /// Its key record, and that record's serialized size.
    kept: Option<(Row, usize)>,
    /// Its serialized form, as a spill file holds it.
    text: Option<&'a [u8]>,
    /// Whether it has passed typed conversion.
    converted: bool,
}
impl Ready<'_> {
    /// A record nothing has been worked out about.
    fn only(row: Row) -> Self {
        Self {
            row: Some(row),
            size: None,
            kept: None,
            text: None,
            converted: false,
        }
    }
}

/// What decoding workers do for the collector of one speculative read. Such a
/// read is repeated in order when it fails, so which error a worker returns
/// does not matter, only that it fails when the read in order would.
struct Prepare<'a> {
    fields: Vec<(String, Field)>,
    /// The fields of the key records the collector keeps, if it keeps any.
    keep: Option<crate::record::FieldNames>,
    /// Whether the collector writes records to a spill file.
    text: bool,
    /// Whether the collector discards records, which must be converted first.
    convert: bool,
    /// [`RowSink::takes_rows`] of the collector.
    takes_rows: AtomicBool,
    /// Bytes of decoded records the sources being read at the same time hold,
    /// those still waiting for their collector included.
    held: &'a AtomicUsize,
    max: usize,
    conversion_us: AtomicU64,
}

/// Records of one source a worker decodes at a time, and the smallest file
/// decoded on more than one thread.
const CHUNK_ROWS: usize = 512;
const SPLIT_BYTES: usize = 256 << 10;
/// Bytes a worker decodes between charges of the shared meter.
const CHARGE_BYTES: usize = 64 << 10;

/// How one read of a source spreads over threads.
#[derive(Clone, Copy)]
struct Split<'a> {
    policy: &'a Policy,
    /// Threads decoding records.
    threads: usize,
    /// Whether the two passes a JSON document or a worksheet is read in run at
    /// the same time.
    beside: bool,
    prepare: Option<&'a Prepare<'a>>,
}

/// What the records of one source share. Each job's records share a copy of
/// their own, so that workers do not contend for one set of reference counts.
struct Shared {
    names: crate::record::FieldNames,
    reference: SourceReference,
}
impl Shared {
    fn new(source: &Source, reference: &SourceReference) -> Self {
        Self {
            names: projected_names(source),
            reference: reference.clone(),
        }
    }
    fn copy(&self) -> Self {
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
    fn blank(&self) -> Row {
        blank_row(&self.names, &self.reference)
    }
}

/// Decoded record and, when originals were encoded directly, its spill bytes
/// and exact size in the JSON transport.
struct DecodedRow {
    row: Row,
    spill: Option<(Vec<u8>, usize)>,
}
impl From<Row> for DecodedRow {
    fn from(row: Row) -> Self {
        Self { row, spill: None }
    }
}
type Decoded = std::result::Result<DecodedRow, Box<(Error, SourceReference)>>;

/// One record of a [`Chunk`].
enum Item {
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
struct Chunk<'a> {
    items: Vec<Item>,
    text: Vec<u8>,
    /// Bytes charged to `held` for these records, given back when the chunk is
    /// collected or dropped unread after an earlier chunk failed.
    charged: usize,
    held: Option<&'a AtomicUsize>,
    ended: Result<()>,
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
fn decode_records<J: Send>(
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
fn runs(count: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    (0..count)
        .step_by(CHUNK_ROWS)
        .map(move |first| first..count.min(first.saturating_add(CHUNK_ROWS)))
}

/// Holds every admitted record of a source.
struct RowCollector<'a> {
    rows: Vec<Row>,
    bytes: usize,
    batch_bytes: usize,
    policy: &'a Policy,
    meter: Option<&'a AtomicUsize>,
}
impl<'a> RowCollector<'a> {
    fn new(policy: &'a Policy) -> Self {
        Self {
            rows: Vec::new(),
            bytes: 0,
            batch_bytes: 0,
            policy,
            meter: None,
        }
    }
}
impl RowSink for RowCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let Some(row) = ready.row else {
            return Err(err("INTERNAL_ERROR", "a decoded record was not kept"));
        };
        limit(
            self.rows.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(&row),
        };
        if self.rows.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        self.rows.push(row);
        Ok(())
    }
}

/// Source `id` and the populations that take their recipients from it. A
/// member carries its recipient's fields, so the recipient source keeps the
/// fields that relationships from or to such a population key on
/// (docs/spec/slice-7.md, phase 7).
fn with_populations<'r>(recipe: &'r Recipe, id: &'r str) -> Vec<&'r str> {
    std::iter::once(id)
        .chain(
            recipe
                .populations
                .iter()
                .filter(|p| p.recipients == id)
                .map(|p| p.id.as_str()),
        )
        .collect()
}

/// Fields a streamed anchor keeps of each record: its identity, the fields
/// its relationships key on (docs/spec/slice-7.md, phase 3), including those
/// of the populations it gives recipients to (phase 7), and the fields a
/// population takes its periods from (phase 6). Lookups, transfers, identity
/// checks, detail parents and period sets read nothing else of an anchor
/// record.
pub(crate) fn key_fields(recipe: &Recipe, source: &Source) -> crate::record::FieldNames {
    let mut names: BTreeSet<&String> = source.identity.iter().collect();
    names.extend(source.unique.iter().flat_map(|u| u.keys.iter()));
    let ids = with_populations(recipe, &source.id);
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| ids.contains(&r.from.as_str()))
    {
        names.extend(rel.from_keys.iter());
        names.extend(rel.range_keys.iter().map(|rk| &rk.value));
        names.extend(rel.validity.as_ref().map(|v| &v.date));
        names.extend(rel.period.as_ref().map(|p| &p.key));
    }
    names.extend(period_fields(recipe, &source.id));
    std::sync::Arc::new(
        names
            .into_iter()
            .filter(|name| source.projection.fields.contains_key(*name))
            .cloned()
            .collect(),
    )
}

/// The fields of `row` named in `keep`, and its reference.
fn key_record(row: &Row, keep: &crate::record::FieldNames) -> Row {
    let mut kept = Row {
        fields: crate::record::FieldMap::with_names(keep.clone()),
        raw: crate::record::FieldMap::empty(keep.clone()),
        reference: row.reference.clone(),
    };
    for name in keep.iter() {
        if let Some(value) = row.fields.get(name) {
            kept.fields.insert_borrowed(name, value.clone());
        }
    }
    kept
}

/// [`key_record`] of a record that is no longer needed, moving its values.
fn take_key_record(row: Row, keep: &crate::record::FieldNames) -> Row {
    let Row {
        fields, reference, ..
    } = row;
    Row {
        fields: fields.retain_names(keep),
        raw: crate::record::FieldMap::empty(keep.clone()),
        reference,
    }
}

/// Fields of source `id` that populations take their periods from.
fn period_fields<'r>(recipe: &'r Recipe, id: &str) -> impl Iterator<Item = &'r String> {
    recipe
        .populations
        .iter()
        .filter_map(|p| p.period.from.as_ref())
        .filter(move |from| from.source == id)
        .map(|from| &from.field)
}

/// The period set one field of a source gives a population
/// (docs/spec/slice-7.md, phase 6): its distinct calendar months, and the
/// records whose value is not one, counted with capped samples.
#[derive(Debug, Default)]
pub(crate) struct Periods {
    pub(crate) distinct: BTreeSet<String>,
    pub(crate) invalid: usize,
    pub(crate) samples: Vec<SourceReference>,
}
impl Periods {
    fn from_rows(rows: &[Row], field: &str) -> Self {
        let mut periods = Self::default();
        for row in rows {
            match row.fields.get(field) {
                Some(Value::String { value }) if crate::validation::calendar_month(value) => {
                    if !periods.distinct.contains(value) {
                        periods.distinct.insert(value.clone());
                    }
                }
                _ => {
                    periods.invalid += 1;
                    if periods.samples.len() < Error::SAMPLE_CAP {
                        periods.samples.push(row.reference.clone());
                    }
                }
            }
        }
        periods
    }
}

/// Fields a relationship target over `limits.target_bytes` keeps of each
/// record (docs/spec/slice-7.md, phases 4 and 5): what a streamed anchor keeps
/// (identity and the keys of its own relationships, so a spilled detail can be
/// a parent), the fields relationships into it key on (`to_keys`, validity
/// interval, period date) and the fields a dotted key of a later relationship
/// reads from it, counting a population it gives recipients to as itself
/// (phase 7). Matching, cardinality, interval, identity and detail parent
/// checks read nothing else of it.
pub(crate) fn target_key_fields(recipe: &Recipe, source: &Source) -> crate::record::FieldNames {
    let mut names: BTreeSet<String> = key_fields(recipe, source).iter().cloned().collect();
    let ids = with_populations(recipe, &source.id);
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| ids.contains(&r.to.as_str()))
    {
        names.extend(rel.to_keys.iter().cloned());
        for rk in &rel.range_keys {
            names.insert(rk.lower.clone());
            names.insert(rk.upper.clone());
        }
        if let Some(v) = &rel.validity {
            names.insert(v.valid_from.clone());
            names.insert(v.valid_to.clone());
        }
        names.extend(rel.period.as_ref().map(|p| p.date.clone()));
    }
    for rel in &recipe.relationships {
        for key in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            let (path, field) = crate::validation::key_path(recipe, &rel.from, key);
            if let Some(&dependency) = path.last() {
                if recipe
                    .relationships
                    .iter()
                    .any(|prior| prior.id == dependency && ids.contains(&prior.to.as_str()))
                {
                    names.insert(field.to_owned());
                }
            }
        }
    }
    std::sync::Arc::new(
        names
            .into_iter()
            .filter(|name| source.projection.fields.contains_key(name))
            .collect(),
    )
}

/// First read of a relationship target that may exceed `limits.target_bytes`
/// (docs/spec/slice-7.md, phases 4 and 5). Records are held as a held source's are
/// until their serialized bytes pass the budget. From then on every record,
/// including those already held, goes to the spill store (a temporary file,
/// or nothing when the SQLite snapshot is queried again), crosses the
/// typed-batch boundary in batches, and only its key record is kept.
/// `limits.retained_bytes` counts what is kept. A population's recipient
/// source evaluates the population's filter on every full record and keeps
/// the positions of the eligible ones (phase 7).
struct TargetCollector<'a> {
    policy: &'a Policy,
    recipe: &'a Recipe,
    /// Populations that take their recipients from this source, and the
    /// positions of the records their filter keeps.
    populations: Vec<(&'a Population, Eligible)>,
    /// Position of the next record.
    position: usize,
    fields: Vec<(String, Field)>,
    keep: crate::record::FieldNames,
    at_source: bool,
    /// Held records, or key records once spilling.
    rows: Vec<Row>,
    spilling: bool,
    file: Option<std::io::BufWriter<File>>,
    /// Start of each written record, and the end of the last.
    offsets: Vec<u64>,
    buffer: Vec<u8>,
    pending: Vec<Row>,
    decoded_bytes: usize,
    bytes: usize,
    batch_bytes: usize,
    conversion_us: u64,
    meter: Option<&'a AtomicUsize>,
    /// The most `bytes` reached before spilling replaced the held records.
    held_peak: usize,
    /// Whether workers convert this source's records.
    converted: bool,
    /// Whether workers hand over each record's spill encoding and key record
    /// in place of the record. Records are then held in that encoding until
    /// spilling begins, and decoded again only if it never does.
    encoded: bool,
    /// Spill encodings of the held records, one after another.
    held: Vec<u8>,
    /// End of each held record in `held`, and its key record and that
    /// record's size.
    held_ends: Vec<(usize, Row, usize)>,
    /// Field names of the held encodings, to decode them.
    names: crate::record::FieldNames,
}
impl<'a> TargetCollector<'a> {
    fn new(recipe: &'a Recipe, source: &Source, policy: &'a Policy, at_source: bool) -> Self {
        Self {
            policy,
            recipe,
            populations: recipe
                .populations
                .iter()
                .filter(|p| p.recipients == source.id)
                .map(|p| (p, Ok(Vec::new())))
                .collect(),
            position: 0,
            fields: source
                .projection
                .fields
                .iter()
                .map(|(n, f)| (n.clone(), f.clone()))
                .collect(),
            keep: target_key_fields(recipe, source),
            at_source,
            rows: Vec::new(),
            spilling: false,
            file: None,
            offsets: vec![0],
            buffer: Vec::new(),
            pending: Vec::new(),
            decoded_bytes: 0,
            bytes: 0,
            batch_bytes: 0,
            conversion_us: 0,
            meter: None,
            held_peak: 0,
            converted: false,
            encoded: false,
            held: Vec::new(),
            held_ends: Vec::new(),
            names: projected_names(source),
        }
    }
    /// The most `limits.retained_bytes` this collector counted.
    fn peak(&self) -> usize {
        self.held_peak.max(self.bytes)
    }
    /// Switch to spilling: every record held so far is spilled in order.
    fn begin(&mut self) -> Result<()> {
        self.spilling = true;
        if !self.at_source {
            self.file = Some(std::io::BufWriter::with_capacity(
                SPILL_BUFFER_BYTES,
                spill_file(self.policy)?,
            ));
        }
        self.held_peak = self.bytes;
        if let Some(meter) = self.meter {
            meter.fetch_sub(self.bytes, Ordering::Relaxed);
        }
        self.bytes = 0;
        for row in std::mem::take(&mut self.rows) {
            self.spill(Ready {
                converted: self.converted,
                ..Ready::only(row)
            })?;
        }
        let held = std::mem::take(&mut self.held);
        let mut start = 0;
        for (end, kept, size) in std::mem::take(&mut self.held_ends) {
            self.spill(Ready {
                row: None,
                size: None,
                kept: Some((kept, size)),
                text: Some(&held[start..end]),
                converted: true,
            })?;
            start = end;
        }
        Ok(())
    }
    fn spill(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        let row = ready.row;
        if let Some(file) = &mut self.file {
            use std::io::Write;
            let text = match ready.text {
                Some(text) => text,
                None => {
                    self.buffer.clear();
                    crate::spill::encode(&mut self.buffer, row.as_ref().ok_or_else(lost)?);
                    &self.buffer
                }
            };
            file.write_all(text)
                .map_err(|e| spill_write_error(&e, &spill_directory(self.policy)))?;
            let end = self.offsets[self.offsets.len() - 1] + text.len() as u64;
            self.offsets.push(end);
        }
        let (kept, size) = match ready.kept {
            Some(kept) => kept,
            None => {
                let kept = key_record(row.as_ref().ok_or_else(lost)?, &self.keep);
                let size = crate::admission::row_json_size(&kept);
                (kept, size)
            }
        };
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        self.rows.push(kept);
        if !ready.converted {
            self.pending.push(row.ok_or_else(lost)?);
            if self.pending.len() >= self.policy.limits.batch_rows.max(1) {
                self.convert()?;
            }
        }
        Ok(())
    }
    fn convert(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let converted = std::time::Instant::now();
        typed_batch(&self.fields, std::mem::take(&mut self.pending))?;
        self.conversion_us = self.conversion_us.saturating_add(micros(converted));
        Ok(())
    }
    /// The held records, or the key records and the spill store, the time
    /// spent converting (held records are converted by the caller), and the
    /// eligible recipients of each population.
    fn finish(mut self) -> Result<Collected> {
        self.convert()?;
        let eligible = self
            .populations
            .into_iter()
            .map(|(p, eligible)| (p.id.clone(), eligible))
            .collect();
        if !self.spilling {
            let mut start = 0;
            for (end, kept, _) in std::mem::take(&mut self.held_ends) {
                let row = crate::spill::decode(
                    &self.held[start..end],
                    &self.names,
                    &kept.reference,
                    None,
                )
                .ok_or_else(|| err("INTERNAL_ERROR", "a held record did not decode"))?;
                self.rows.push(row);
                start = end;
            }
            return Ok((self.rows, 0, None, eligible));
        }
        let store = match self.file {
            Some(writer) => Store::File {
                file: writer
                    .into_inner()
                    .map_err(|e| spill_write_error(e.error(), &spill_directory(self.policy)))?,
                offsets: self.offsets,
            },
            None => Store::Snapshot,
        };
        Ok((self.rows, self.conversion_us, Some(store), eligible))
    }
}

/// What a [`TargetCollector`] leaves: held or key records, conversion time,
/// the spill store, and the eligible recipients of each population by id.
type Collected = (Vec<Row>, u64, Option<Store>, BTreeMap<String, Eligible>);

/// Positions of the recipient records a population's filter keeps, in read
/// order, or the error its first failing evaluation raised.
pub(crate) type Eligible = std::result::Result<Vec<usize>, Error>;

impl RowSink for TargetCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    /// Spilled records are read again from the spill; only a population's
    /// filter still needs them whole.
    fn takes_rows(&self) -> bool {
        (!self.spilling && !self.encoded) || !self.populations.is_empty()
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        limit(
            self.rows.len() + self.held_ends.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let position = self.position;
        self.position += 1;
        self.converted |= ready.converted;
        for (population, eligible) in &mut self.populations {
            if let Ok(positions) = eligible {
                let row = ready.row.as_ref().ok_or_else(lost)?;
                match crate::engine::recipient_eligible(self.recipe, *population, row) {
                    Ok(true) => positions.push(position),
                    Ok(false) => {}
                    Err(e) => *eligible = Err(e),
                }
            }
        }
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(ready.row.as_ref().ok_or_else(lost)?),
        };
        if self.rows.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        self.decoded_bytes = self.decoded_bytes.saturating_add(size);
        if !self.spilling && self.decoded_bytes > self.policy.limits.target_bytes {
            self.begin()?;
        }
        if self.spilling {
            return self.spill(ready);
        }
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        if !self.encoded {
            self.rows.push(ready.row.ok_or_else(lost)?);
            return Ok(());
        }
        // Held in the spill encoding, in order with the records before it.
        let kept = match (ready.text, ready.kept, ready.row) {
            (Some(text), Some(kept), _) if ready.converted => {
                self.held.extend_from_slice(text);
                kept
            }
            (_, kept, row) => {
                let row = row.ok_or_else(lost)?;
                crate::spill::encode(&mut self.held, &row);
                let kept = kept.unwrap_or_else(|| {
                    let kept = key_record(&row, &self.keep);
                    let size = crate::admission::row_json_size(&kept);
                    (kept, size)
                });
                if !ready.converted {
                    self.pending.push(row);
                    if self.pending.len() >= self.policy.limits.batch_rows.max(1) {
                        self.convert()?;
                    }
                }
                kept
            }
        };
        self.held_ends.push((self.held.len(), kept.0, kept.1));
        Ok(())
    }
}

/// Bytes of spilled records gathered before each write to the spill file.
const SPILL_BUFFER_BYTES: usize = 256 << 10;

fn spill_error(e: impl fmt::Display) -> Error {
    err(
        "RESOURCE_LIMIT",
        format!("temporary file for a source over limits.target_bytes: {e}"),
    )
}

/// The directory spill files are created in: the policy's
/// `spill_directory`, or the system temporary directory.
fn spill_directory(policy: &Policy) -> std::path::PathBuf {
    policy
        .spill_directory
        .clone()
        .unwrap_or_else(std::env::temp_dir)
}

/// A failure creating or writing a spill file in `directory`. A full disk or
/// an exhausted quota is `SPILL_NO_SPACE` naming the directory; anything else
/// is the generic temporary file failure.
fn spill_write_error(e: &std::io::Error, directory: &std::path::Path) -> Error {
    #[cfg(unix)]
    let out_of_space = matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT));
    #[cfg(windows)]
    let out_of_space = matches!(e.raw_os_error(), Some(39 | 112 | 1816));
    if out_of_space {
        err(
            "SPILL_NO_SPACE",
            format!(
                "no space for the temporary file of a source over limits.target_bytes in {}: {e}",
                directory.display()
            ),
        )
    } else {
        spill_error(e)
    }
}

#[cfg(unix)]
fn spill_file(policy: &Policy) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!(
        "iresiphi-spill-{}-{}-{stamp}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let Some(directory) = &policy.spill_directory else {
        let directory = std::env::temp_dir();
        let path = directory.join(name);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| spill_write_error(&e, &directory))?;
        std::fs::remove_file(&path).map_err(spill_error)?;
        return Ok(file);
    };
    let handle = crate::sink::open_spill_directory(directory, policy)?;
    let name = std::ffi::CString::new(name).map_err(spill_error)?;
    let fd = unsafe {
        libc::openat(
            handle.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(spill_write_error(
            &std::io::Error::last_os_error(),
            directory,
        ));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if unsafe { libc::unlinkat(handle.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(spill_error(std::io::Error::last_os_error()));
    }
    Ok(file)
}

#[cfg(windows)]
fn spill_file(policy: &Policy) -> Result<File> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!(
        "iresiphi-spill-{}-{}-{stamp}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let directory = policy
        .spill_directory
        .clone()
        .unwrap_or_else(std::env::temp_dir);
    if policy.spill_directory.is_some() {
        crate::sink::open_spill_directory(&directory, policy)?;
    }
    crate::sink::create_private_temporary_file(&directory.join(name))
        .map_err(|error| spill_write_error(&error, &directory))
}

/// Where a spilled source's records are read again.
pub(crate) enum Store {
    /// Each record's serialized form in a delete-on-close temporary file; record `i`
    /// is the bytes `offsets[i]..offsets[i + 1]`.
    File { file: File, offsets: Vec<u64> },
    /// The SQLite snapshot the first read queried, by rowid.
    Snapshot,
}
impl Store {
    fn describe(
        &self,
        recipe: &Recipe,
        source: &Source,
        records: usize,
        policy: &Policy,
    ) -> serde_json::Value {
        let mut described = serde_json::json!({
            "kept_fields": target_key_fields(recipe, source).to_vec(),
            "records": records,
            "target_bytes": policy.limits.target_bytes,
        });
        match self {
            Store::File { offsets, .. } => {
                described["store"] = "temporary_file".into();
                described["spilled_bytes"] = offsets[offsets.len() - 1].into();
                #[cfg(unix)]
                let statement = "The target's records exceeded limits.target_bytes. Only the identity and relationship key fields of each record and its reference are held; every record was written to a temporary file that has no name in any directory, and each batch of anchor records reads the records it needs from there: its own when an output is anchored here, and those it reached through relationships.";
                #[cfg(windows)]
                let statement = "The target's records exceeded limits.target_bytes. Only the identity and relationship key fields of each record and its reference are held; every record was written to a private delete-on-close temporary file, and each batch of anchor records reads the records it needs from there: its own when an output is anchored here, and those it reached through relationships.";
                described["statement"] = statement.into();
            }
            Store::Snapshot => {
                described["store"] = "source".into();
                described["statement"] = "The target's records exceeded limits.target_bytes. Only the identity and relationship key fields of each record and its reference are held; each batch of anchor records queries the records it needs from the source's snapshot by rowid: its own when an output is anchored here, and those it reached through relationships.".into();
            }
        }
        described
    }
}

/// A spilled relationship target of one run (docs/spec/slice-7.md, phases 4
/// and 5).
struct Target {
    names: crate::record::FieldNames,
    source: Source,
    binding: Binding,
    reference: SourceReference,
    admission: Policy,
    store: Store,
}

/// First read of a streamed anchor. Every record is admitted and crosses the
/// typed-batch boundary as a held record would; then only its key fields and
/// its reference are kept. `limits.retained_bytes` counts what is kept.
struct KeyCollector<'a> {
    meter: Option<&'a AtomicUsize>,
    policy: &'a Policy,
    fields: Vec<(String, Field)>,
    keep: crate::record::FieldNames,
    /// Decoded records waiting for typed conversion; at most one batch.
    pending: Vec<Row>,
    rows: Vec<Row>,
    bytes: usize,
    batch_bytes: usize,
    conversion_us: u64,
}
impl<'a> KeyCollector<'a> {
    fn new(recipe: &Recipe, source: &Source, policy: &'a Policy) -> Self {
        Self {
            meter: None,
            policy,
            fields: source
                .projection
                .fields
                .iter()
                .map(|(n, f)| (n.clone(), f.clone()))
                .collect(),
            keep: key_fields(recipe, source),
            pending: Vec::new(),
            rows: Vec::new(),
            bytes: 0,
            batch_bytes: 0,
            conversion_us: 0,
        }
    }
    fn convert(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let converted = std::time::Instant::now();
        typed_batch(&self.fields, std::mem::take(&mut self.pending))?;
        self.conversion_us = self.conversion_us.saturating_add(micros(converted));
        Ok(())
    }
    /// The kept records, in source order, and the time spent converting.
    fn finish(mut self) -> Result<(Vec<Row>, u64)> {
        self.convert()?;
        Ok((self.rows, self.conversion_us))
    }
}
impl RowSink for KeyCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    fn takes_rows(&self) -> bool {
        false
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        let row = ready.row;
        limit(
            self.rows.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(row.as_ref().ok_or_else(lost)?),
        };
        if self.rows.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        let (kept, size) = match ready.kept {
            Some(kept) => kept,
            None => {
                let kept = key_record(row.as_ref().ok_or_else(lost)?, &self.keep);
                let size = crate::admission::row_json_size(&kept);
                (kept, size)
            }
        };
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        self.rows.push(kept);
        if !ready.converted {
            self.pending.push(row.ok_or_else(lost)?);
            if self.pending.len() >= self.policy.limits.batch_rows.max(1) {
                self.convert()?;
            }
        }
        Ok(())
    }
}

/// A later read of a streamed anchor: records reach `each` in batches, with the
/// position of each batch's first record.
struct Batches<'a> {
    rows: Vec<Row>,
    size: usize,
    first: usize,
    each: &'a mut dyn FnMut(usize, Vec<Row>) -> Result<()>,
}
impl Batches<'_> {
    fn flush(&mut self) -> Result<()> {
        if !self.rows.is_empty() {
            let rows = std::mem::replace(&mut self.rows, Vec::with_capacity(self.size));
            let read = rows.len();
            (self.each)(self.first, rows)?;
            self.first += read;
        }
        Ok(())
    }
}
impl RowSink for Batches<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.rows.push(row);
        if self.rows.len() >= self.size {
            self.flush()?;
        }
        Ok(())
    }
}

/// Smallest bound files for which sources are read at the same time at all.
const CONCURRENT_BYTES: u64 = 64 << 10;

/// What a later read of one streamed anchor needs: its declarations, the bytes
/// the first read fingerprinted (a SQLite source reads its open snapshot), the
/// admission and the placement that read used.
struct Deferred {
    source: Source,
    binding: Binding,
    bytes: Arc<Vec<u8>>,
    reference: SourceReference,
    admission: Policy,
    pushed: Option<crate::placement::Pushed>,
    fallback: Option<sqlite::Fallback>,
    rows: usize,
}

/// What a run's first read leaves for later reads (docs/spec/slice-7.md):
/// streamed anchors (phase 3), whose key records the executor holds and whose
/// records each output reads again from here in batches; spilled relationship
/// targets (phases 4 and 5); and the period sets of population period sources
/// (phase 6). Every read decodes the same bytes, so every read sees the
/// records the first read checked.
#[derive(Default)]
pub(crate) struct Streams {
    sources: BTreeMap<String, Deferred>,
    /// Relationship targets over `limits.target_bytes` (phases 4 and 5).
    targets: BTreeMap<String, Target>,
    snapshots: BTreeMap<Vec<u8>, SqliteSnapshot>,
    /// Period sets taken by the first read, by source and field (phase 6).
    periods: BTreeMap<(String, String), Periods>,
    /// Records of sources read only for periods, which are not kept.
    period_records: usize,
    /// Eligible recipients of each population whose recipient source was
    /// read as a possible spill, by population (phase 7).
    eligible: BTreeMap<String, Eligible>,
}
impl Streams {
    /// The eligible recipients of population `id`, when its recipient
    /// source's first read evaluated the population's filter.
    pub(crate) fn eligible(&self, id: &str) -> Option<&Eligible> {
        self.eligible.get(id)
    }
    /// The period set field `field` of source `source` gave its first read.
    pub(crate) fn periods(&self, source: &str, field: &str) -> Option<&Periods> {
        self.periods.get(&(source.to_owned(), field.to_owned()))
    }
    /// Records read only for periods; the executor holds none of them.
    pub(crate) fn period_records(&self) -> usize {
        self.period_records
    }
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.sources.contains_key(id)
    }
    /// Whether any source of this run was spilled.
    pub(crate) fn spills(&self) -> bool {
        !self.targets.is_empty()
    }
    /// Whether source `id` was spilled; the executor holds its key records.
    pub(crate) fn spilled(&self, id: &str) -> bool {
        self.targets.contains_key(id)
    }
    /// Select calculations' fields for a temporary file. Snapshot reads use
    /// the source adapter's projection.
    pub(crate) fn spill_projection(
        &self,
        id: &str,
        needed: impl FnMut(&str) -> bool,
    ) -> Option<crate::spill::Projection> {
        let target = self.targets.get(id)?;
        matches!(&target.store, Store::File { .. })
            .then(|| crate::spill::Projection::new(&target.names, needed))
    }
    /// The records of spilled target `id` at `positions` (ascending, distinct).
    /// `keys` are its key records. A projected file read omits originals.
    pub(crate) fn fetch(
        &self,
        id: &str,
        keys: &[Row],
        positions: &[usize],
        projection: Option<&crate::spill::Projection>,
        cancel: &AtomicBool,
    ) -> Result<Vec<Row>> {
        let target = self
            .targets
            .get(id)
            .ok_or_else(|| err("INVALID_SOURCE", format!("{id} is not spilled")))?;
        let changed = |what: String| {
            err(
                "SOURCE_CHANGED",
                format!("a record of {id} read again {what}"),
            )
            .with_subject(format!("source:{id}"))
        };
        let rows = match &target.store {
            Store::File { file, offsets } => {
                // Reads at an offset: workers share the file.
                let mut rows = Vec::with_capacity(positions.len());
                let mut buffer = Vec::new();
                let mut i = 0;
                // A batch often reaches alternating records. Reading through
                // small gaps saves a separate file read for each record.
                const MAX_GAP: u64 = 4096;
                const MAX_READ: u64 = 1 << 20;
                while i < positions.len() {
                    check_cancel(cancel)?;
                    let start = offsets[positions[i]];
                    let mut end = i + 1;
                    while end < positions.len()
                        && offsets[positions[end]] - offsets[positions[end - 1] + 1] <= MAX_GAP
                        && offsets[positions[end] + 1] - start <= MAX_READ
                    {
                        end += 1;
                    }
                    let last = positions[end - 1];
                    buffer.resize((offsets[last + 1] - start) as usize, 0);
                    read_exact_at(file, &mut buffer, start).map_err(spill_error)?;
                    for &position in &positions[i..end] {
                        let span = (offsets[position] - start) as usize
                            ..(offsets[position + 1] - start) as usize;
                        let row = crate::spill::decode(
                            &buffer[span],
                            &target.names,
                            &target.reference,
                            projection,
                        )
                        .ok_or_else(|| changed("has an invalid record format".into()))?;
                        rows.push(row);
                    }
                    i = end;
                }
                rows
            }
            Store::Snapshot => {
                let rowids = positions
                    .iter()
                    .map(|&p| {
                        keys[p]
                            .reference
                            .location
                            .strip_prefix("rowid:")
                            .and_then(|n| n.parse::<i64>().ok())
                            .ok_or_else(|| changed("has no rowid".into()))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let snapshot = self
                    .snapshots
                    .get(target.binding.path.as_os_str().as_encoded_bytes())
                    .ok_or_else(|| err("SOURCE_ACCESS", "SQLite snapshot is not open"))?;
                sqlite::fetch(
                    &target.source,
                    &target.binding,
                    &snapshot.conn(),
                    &target.reference,
                    &target.admission,
                    cancel,
                    &rowids,
                )
                .map_err(|e| tag_source(e, id))?
            }
        };
        for (row, &p) in rows.iter().zip(positions) {
            if row.reference.location != keys[p].reference.location {
                return Err(changed(format!(
                    "is at {}, not {}",
                    row.reference.location, keys[p].reference.location
                )));
            }
        }
        Ok(rows)
    }
    /// Decode streamed anchor `id` again and hand its records to `each` in
    /// batches of at most `size`. Errors from `each` are returned unchanged.
    pub(crate) fn read(
        &self,
        id: &str,
        size: usize,
        cancel: &AtomicBool,
        each: &mut dyn FnMut(usize, Vec<Row>) -> Result<()>,
    ) -> Result<()> {
        let deferred = self
            .sources
            .get(id)
            .ok_or_else(|| err("INVALID_SOURCE", format!("{id} is not streamed")))?;
        let mut batches = Batches {
            rows: Vec::with_capacity(size.max(1)),
            size: size.max(1),
            first: 0,
            each,
        };
        let (source, binding, reference, policy) = (
            &deferred.source,
            &deferred.binding,
            &deferred.reference,
            &deferred.admission,
        );
        // A later read never charges the workbook expansion budget again.
        let mut expanded = 0;
        // Its records are decoded in order on this thread, beside the workers
        // building output lines.
        let alongside = deferred.bytes.len() >= SPLIT_BYTES && crate::parallel::workers() > 1;
        let split = Split {
            policy,
            threads: if alongside && binding.adapter == "json" {
                2
            } else {
                1
            },
            beside: alongside,
            prepare: None,
        };
        let read = match binding.adapter.as_str() {
            "sqlite" => {
                let snapshot = self
                    .snapshots
                    .get(binding.path.as_os_str().as_encoded_bytes())
                    .ok_or_else(|| err("SOURCE_ACCESS", "SQLite snapshot is not open"))?;
                // Batches query targets in this file, and another output may
                // read this anchor, while this read is still under way: it has
                // a connection of its own on the same bytes, and holds no lock.
                let own = sqlite::open(&snapshot.bytes)?;
                sqlite::read(
                    source,
                    binding,
                    &own,
                    reference,
                    policy,
                    cancel,
                    deferred.pushed.as_ref(),
                    deferred.fallback.as_ref(),
                    &mut batches,
                )
                .map(|_| ())
            }
            "json" => read_json(
                source,
                &deferred.bytes,
                reference,
                JsonRead::Replay,
                cancel,
                split,
                &mut batches,
            ),
            "csv" => read_csv(
                source,
                binding,
                &deferred.bytes,
                reference,
                policy,
                cancel,
                split,
                &mut batches,
            ),
            "xlsx" => read_xlsx(
                source,
                binding,
                &deferred.bytes,
                reference,
                policy,
                &mut expanded,
                cancel,
                split,
                &mut batches,
            ),
            _ => Err(err("UNSUPPORTED_CAPABILITY", "unsupported source adapter")),
        };
        read.and_then(|()| batches.flush()).map_err(|e| {
            // Cancellation noticed by the reader is the run's cancellation.
            if e.code == "CANCELLED" {
                Error::new("CANCELLED", "execution", "run cancelled")
            } else {
                e
            }
        })?;
        if batches.first != deferred.rows {
            return Err(err(
                "SOURCE_CHANGED",
                format!(
                    "a later read of {id} decoded {} records, the first read {}",
                    batches.first, deferred.rows
                ),
            )
            .with_subject(format!("source:{id}")));
        }
        Ok(())
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buffer, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buffer.is_empty() {
        let read = file.seek_read(buffer, offset)?;
        if read == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        offset += read as u64;
        buffer = &mut buffer[read..];
    }
    Ok(())
}

/// What a field of this type accepts, as an error names it.
fn expected(data_type: &Type) -> &'static str {
    match data_type {
        Type::String => "text",
        Type::Boolean => "true or false",
        Type::Int64 => "a whole number",
        Type::Decimal => "a decimal number such as 12.50",
        Type::Date => "a date written YYYY-MM-DD",
    }
}

/// The error for a stored value that does not fit its field. `instead` says
/// what kind of thing is stored there, without quoting it: the value itself
/// stays in `found`, which only a policy with diagnostic values publishes.
#[cold]
fn misfit(name: &str, field: &Field, instead: &str, found: impl Into<String>) -> Error {
    let expected = expected(&field.data_type);
    let mut error = err(
        "INVALID_VALUE",
        match instead {
            "" => format!("field {name}: expected {expected}"),
            _ => format!("field {name}: expected {expected}, not {instead}"),
        },
    )
    .with_remediation(
        "Correct the value in the file, or declare the field with the type that the file holds.",
    );
    error.found = Some(serde_json::json!({ name: found.into() }));
    error
}

#[inline]
fn value_from_text(text: Option<&str>, field_name: &str, field: &Field) -> Result<Value> {
    let Some(text) = text else {
        return if field.nullable {
            Ok(Value::Null)
        } else {
            Err(err(
                "NULL_REQUIRED",
                format!("field {field_name}: the value is missing, and the field is not nullable"),
            )
            .with_remediation("Supply the value in the file, or declare the field nullable."))
        };
    };
    let bad = || {
        if !text.is_empty() {
            return misfit(field_name, field, "", text);
        }
        misfit(field_name, field, "empty text", text).with_remediation(
            "Empty text is not a missing value. Where the value is missing, write a null: \\N or one of the null_tokens in CSV, null in JSON, an empty cell in XLSX. Then declare the field nullable.",
        )
    };
    Ok(match field.data_type {
        Type::String => Value::String { value: text.into() },
        Type::Boolean => Value::Boolean {
            value: match text {
                "true" => true,
                "false" => false,
                _ => return Err(bad()),
            },
        },
        Type::Int64 => {
            if text.is_empty() || text.trim() != text {
                return Err(bad());
            }
            let n = text.parse::<i64>().map_err(|_| bad())?;
            Value::Int64 {
                value: n.to_string(),
            }
        }
        Type::Decimal => Value::Decimal {
            value: match normalize_decimal_core::<String, true>(text) {
                Ok(value) => value,
                // "ten" has an e, so which part failed to parse says little.
                Err(
                    DecimalError::Malformed
                    | DecimalError::InvalidExponentMantissa
                    | DecimalError::InvalidExponent,
                ) => {
                    let mut error = bad();
                    error.code = "INVALID_DECIMAL".into();
                    return Err(error);
                }
                Err(cause) => {
                    let mut error = decimal_error(field_name, cause);
                    error.found = Some(serde_json::json!({ field_name: text }));
                    return Err(error);
                }
            },
        },
        Type::Date => {
            if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
                return Err(bad());
            }
            let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| bad())?;
            if date.format("%Y-%m-%d").to_string() != text {
                return Err(bad());
            }
            Value::Date { value: text.into() }
        }
    })
}

fn expand_decimal<'a>(text: &'a str, field_name: &str) -> Result<Cow<'a, str>> {
    // XLSX numeric cells can round to a representable decimal after expansion.
    normalize_decimal_core::<Cow<'a, str>, false>(text)
        .map_err(|cause| decimal_error(field_name, cause))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecimalError {
    Malformed,
    InvalidExponentMantissa,
    InvalidExponent,
    ExponentOverflow,
    ScaleOverflow,
    PrecisionOverflow,
}

#[cold]
#[inline(never)]
fn decimal_error(field_name: &str, cause: DecimalError) -> Error {
    let (code, message) = match cause {
        DecimalError::Malformed => ("INVALID_DECIMAL", "malformed decimal"),
        DecimalError::InvalidExponentMantissa => ("INVALID_DECIMAL", "invalid exponent mantissa"),
        DecimalError::InvalidExponent => ("INVALID_DECIMAL", "invalid exponent"),
        DecimalError::ExponentOverflow => (
            "PRECISION_OVERFLOW",
            "decimal exponent exceeds representable range",
        ),
        DecimalError::ScaleOverflow => {
            ("PRECISION_OVERFLOW", "decimal scale exceeds maximum of 38")
        }
        DecimalError::PrecisionOverflow => (
            "PRECISION_OVERFLOW",
            "decimal exceeds maximum precision of 38 digits",
        ),
    };
    err(code, format!("field {field_name}: {message}"))
}

fn split_decimal_digits(text: &str) -> (&str, &str) {
    let end = text
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(text.len());
    text.split_at(end)
}

/// Classify any syntactically invalid decimal or out-of-range exponent with
/// exact error precedence (doubled leading signs before exponent checks,
/// exponent range before other mantissa errors).
#[cold]
#[inline(never)]
fn classify_syntax_error(text: &str) -> DecimalError {
    let unsigned = match text.as_bytes().first() {
        Some(b'-' | b'+') => &text[1..],
        _ => text,
    };
    let (integer, tail) = split_decimal_digits(unsigned);
    let (fraction, tail) = match tail.strip_prefix('.') {
        Some(tail) => {
            let (fraction, tail) = split_decimal_digits(tail);
            (Some(fraction), tail)
        }
        None => (None, tail),
    };
    let exponent_at = tail.bytes().position(|b| matches!(b, b'e' | b'E'));
    let invalid_mantissa = if exponent_at.is_some() {
        DecimalError::InvalidExponentMantissa
    } else {
        DecimalError::Malformed
    };
    if integer.is_empty() && matches!(unsigned.as_bytes().first(), Some(b'+' | b'-')) {
        return invalid_mantissa;
    }
    if let Some(at) = exponent_at {
        let Ok(shift) = tail[at + 1..].parse::<i32>() else {
            return DecimalError::InvalidExponent;
        };
        if shift.unsigned_abs() > 1024 {
            return DecimalError::ExponentOverflow;
        }
    }
    debug_assert!(
        integer.is_empty() || fraction == Some("") || (!tail.is_empty() && exponent_at != Some(0))
    );
    invalid_mantissa
}

#[cold]
#[inline(never)]
fn parse_long_exponent(
    bytes: &[u8],
    j: usize,
    text: &str,
) -> std::result::Result<u32, DecimalError> {
    if j >= bytes.len() {
        return Err(classify_syntax_error(text));
    }
    let mut exp_abs: u32 = 0;
    for &b in &bytes[j..] {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return Err(classify_syntax_error(text));
        }
        exp_abs = exp_abs * 10 + d as u32;
        if exp_abs > 1024 {
            return Err(classify_syntax_error(text));
        }
    }
    Ok(exp_abs)
}

/// Return the index of the first non-ASCII-digit byte in `bytes[start..]`,
/// scanning 8 bytes at a time via SWAR when at least 8 bytes remain.
#[inline(always)]
fn scan_digits(bytes: &[u8], start: usize) -> usize {
    #[inline(always)]
    fn first_non_digit(chunk: &[u8; 8]) -> Option<usize> {
        let word = u64::from_le_bytes(*chunk);
        let a = word.wrapping_add(0x4646_4646_4646_4646);
        let b = word.wrapping_sub(0x3030_3030_3030_3030);
        let bad = (a | b) & 0x8080_8080_8080_8080;
        (bad != 0).then(|| (bad.trailing_zeros() >> 3) as usize)
    }

    let mut i = start;
    let rest = &bytes[start..];
    if rest.len() >= 8 {
        let mut rem = rest;
        while let Some((chunk, next)) = rem.split_first_chunk::<8>() {
            if let Some(offset) = first_non_digit(chunk) {
                return i + offset;
            }
            i += 8;
            rem = next;
        }
        if !rem.is_empty()
            && let Some(chunk) = rest.last_chunk::<8>()
            && let Some(offset) = first_non_digit(chunk)
        {
            return bytes.len() - 8 + offset;
        }
        return bytes.len();
    }
    for &b in rest {
        if !b.is_ascii_digit() {
            break;
        }
        i += 1;
    }
    i
}

/// Single cache-line prefix table: `"-0."` followed by 61 ASCII `'0'` bytes.
/// Offset 0 gives `"-0.00..."`, offset 1 gives `"0.00..."`, offset 3 gives `"00..."`.
const NEG_ZERO_PREFIX: &[u8; 64] =
    b"-0.0000000000000000000000000000000000000000000000000000000000000";

// `BOUNDED` copies assume a validated decimal (sign, `0.` and up to
// `MAX_PRECISION` digits) fits the 48-byte inline copy limit.
const _: () = assert!(MAX_PRECISION as usize + 3 <= 48);

/// Copy `len > 8` bytes from `src` to non-overlapping `dst`, keeping copies up
/// to 48 bytes inline (covering every 38-digit decimal without a `memcpy` call).
///
/// # Safety
/// `len > 8`, `src` and `dst` must be valid for `len` bytes and non-overlapping.
/// When `BOUNDED` is true, `len <= 48`.
#[inline(always)]
unsafe fn copy_bytes_gt8<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len <= 16 {
            let a = src.cast::<u64>().read_unaligned();
            let b = src.add(len - 8).cast::<u64>().read_unaligned();
            dst.cast::<u64>().write_unaligned(a);
            dst.add(len - 8).cast::<u64>().write_unaligned(b);
        } else if BOUNDED || len <= 48 {
            debug_assert!(len <= 48);
            let a = src.cast::<u128>().read_unaligned();
            let b = src.add(len - 16).cast::<u128>().read_unaligned();
            dst.cast::<u128>().write_unaligned(a);
            if len > 32 {
                dst.add(16)
                    .cast::<u128>()
                    .write_unaligned(src.add(16).cast::<u128>().read_unaligned());
            }
            dst.add(len - 16).cast::<u128>().write_unaligned(b);
        } else {
            copy_bytes_long(src, dst, len);
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn copy_bytes_gt8_cold<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        copy_bytes_gt8::<BOUNDED>(src, dst, len);
    }
}

/// Copy `len <= 8` bytes from `src` to non-overlapping `dst`.
///
/// # Safety
/// `len <= 8`, `src` and `dst` must be valid for `len` bytes and non-overlapping.
#[inline(always)]
unsafe fn copy_bytes_le8(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len >= 4 {
            let a = src.cast::<u32>().read_unaligned();
            let b = src.add(len - 4).cast::<u32>().read_unaligned();
            dst.cast::<u32>().write_unaligned(a);
            dst.add(len - 4).cast::<u32>().write_unaligned(b);
        } else if len >= 2 {
            let a = src.cast::<u16>().read_unaligned();
            let b = src.add(len - 2).cast::<u16>().read_unaligned();
            dst.cast::<u16>().write_unaligned(a);
            dst.add(len - 2).cast::<u16>().write_unaligned(b);
        } else if len == 1 {
            *dst = *src;
        }
    }
}

/// Copy `len` bytes from `src` to non-overlapping `dst`, keeping copies up to
/// 48 bytes inline.
///
/// # Safety
/// `src` and `dst` must be valid for `len` bytes and non-overlapping.
/// When `BOUNDED` is true, `len <= 48`.
#[inline(always)]
unsafe fn copy_bytes<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len <= 8 {
            copy_bytes_le8(src, dst, len);
        } else {
            copy_bytes_gt8::<BOUNDED>(src, dst, len);
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn copy_bytes_long(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        std::ptr::copy_nonoverlapping(src, dst, len);
    }
}

/// Fill `len` bytes at `dst` with ASCII `'0'`.
///
/// # Safety
/// `dst` must be valid for writes of `len` bytes. When `BOUNDED` is true,
/// `len <= 48`.
#[inline(always)]
unsafe fn fill_zeros<const BOUNDED: bool>(dst: *mut u8, len: usize) {
    unsafe {
        if BOUNDED || len <= 48 {
            copy_bytes::<true>(NEG_ZERO_PREFIX.as_ptr().add(3), dst, len);
        } else {
            fill_zeros_long(dst, len);
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn fill_zeros_long(dst: *mut u8, len: usize) {
    unsafe {
        std::ptr::write_bytes(dst, b'0', len);
    }
}

/// Copy `src` into `*p` and advance `*p`, keeping the common `<= 8` byte
/// mantissa slices inline and outlining longer slices to keep code compact.
///
/// # Safety
/// `*p` must be valid for writes of `src.len()` bytes non-overlapping with `src`.
/// When `BOUNDED` is true, `src.len() <= 48`.
#[inline(always)]
unsafe fn write_slice<const BOUNDED: bool>(p: &mut *mut u8, src: &[u8]) {
    let len = src.len();
    unsafe {
        if len <= 8 {
            copy_bytes_le8(src.as_ptr(), *p, len);
        } else {
            copy_bytes_gt8_cold::<BOUNDED>(src.as_ptr(), *p, len);
        }
        *p = p.add(len);
    }
}

trait DecimalOutput<'a>: Sized {
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self;
    fn zero() -> Self;
    fn owned(value: String) -> Self;
}

impl<'a> DecimalOutput<'a> for String {
    #[inline(always)]
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self {
        let slice = &text.as_bytes()[start..end];
        let mut out = Vec::with_capacity(slice.len());
        // SAFETY: `out` has capacity `slice.len()`, and `slice` is verified ASCII.
        unsafe {
            copy_bytes::<BOUNDED>(slice.as_ptr(), out.as_mut_ptr(), slice.len());
            out.set_len(slice.len());
            String::from_utf8_unchecked(out)
        }
    }

    #[inline(always)]
    fn zero() -> Self {
        let mut out = Vec::with_capacity(1);
        // SAFETY: capacity is 1, and b'0' is valid ASCII/UTF-8.
        unsafe {
            *out.as_mut_ptr() = b'0';
            out.set_len(1);
            String::from_utf8_unchecked(out)
        }
    }

    #[inline(always)]
    fn owned(value: String) -> Self {
        value
    }
}

impl<'a> DecimalOutput<'a> for Cow<'a, str> {
    #[inline(always)]
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self {
        // SAFETY: `start..end` spans verified ASCII decimal bytes inside `text`.
        Cow::Borrowed(unsafe { text.get_unchecked(start..end) })
    }

    #[inline(always)]
    fn zero() -> Self {
        Cow::Borrowed("0")
    }

    #[inline(always)]
    fn owned(value: String) -> Self {
        Cow::Owned(value)
    }
}

#[inline(always)]
fn finish_unshifted<'a, O: DecimalOutput<'a>, const BOUNDED: bool>(
    text: &'a str,
    negative: bool,
    unsigned_start: usize,
    slice_start: usize,
    end: usize,
) -> O {
    if !negative {
        O::borrowed::<BOUNDED>(text, slice_start, end)
    } else if slice_start == unsigned_start {
        O::borrowed::<BOUNDED>(text, 0, end)
    } else {
        let slice = &text.as_bytes()[slice_start..end];
        let out_len = 1 + slice.len();
        let mut out = Vec::with_capacity(out_len);
        // SAFETY: `out` has capacity `1 + slice.len()`, and `b'-'` plus verified ASCII bytes are UTF-8.
        unsafe {
            let p = out.as_mut_ptr();
            *p = b'-';
            copy_bytes::<BOUNDED>(slice.as_ptr(), p.add(1), slice.len());
            out.set_len(out_len);
            O::owned(String::from_utf8_unchecked(out))
        }
    }
}

#[inline]
fn format_shifted_decimal<const BOUNDED: bool>(
    negative: bool,
    sig_int: &[u8],
    sig_frac: &[u8],
    scale: usize,
    digits: usize,
    trailing_zeros: usize,
) -> String {
    let neg = usize::from(negative);
    let out_len = if scale == 0 {
        neg + digits
    } else if digits <= scale {
        neg + 2 + scale
    } else {
        neg + digits + 1
    };
    let mut out = Vec::with_capacity(out_len);
    // SAFETY: `out` has exact capacity `out_len >= 1`, and every branch writes
    // exactly `out_len` verified ASCII bytes.
    unsafe {
        let mut p = out.as_mut_ptr();
        if scale == 0 {
            *p = b'-';
            p = p.add(neg);
            write_slice::<BOUNDED>(&mut p, sig_int);
            write_slice::<BOUNDED>(&mut p, sig_frac);
            if trailing_zeros != 0 {
                fill_zeros::<BOUNDED>(p, trailing_zeros);
            }
        } else if digits <= scale {
            let pad = scale - digits;
            let prefix_len = neg + 2 + pad;
            if BOUNDED || prefix_len <= 48 {
                let src = NEG_ZERO_PREFIX.as_ptr().add(usize::from(!negative));
                copy_bytes::<true>(src, p, prefix_len);
                p = p.add(prefix_len);
            } else {
                *p = b'-';
                p = p.add(neg);
                p.cast::<u16>()
                    .write_unaligned(u16::from_ne_bytes([b'0', b'.']));
                p = p.add(2);
                fill_zeros_long(p, pad);
                p = p.add(pad);
            }
            write_slice::<BOUNDED>(&mut p, sig_int);
            write_slice::<BOUNDED>(&mut p, sig_frac);
        } else {
            *p = b'-';
            p = p.add(neg);
            let point = digits - scale;
            if point < sig_int.len() {
                write_slice::<BOUNDED>(&mut p, &sig_int[..point]);
                *p = b'.';
                p = p.add(1);
                write_slice::<BOUNDED>(&mut p, &sig_int[point..]);
                write_slice::<BOUNDED>(&mut p, sig_frac);
            } else {
                let rest = point - sig_int.len();
                write_slice::<BOUNDED>(&mut p, sig_int);
                write_slice::<BOUNDED>(&mut p, &sig_frac[..rest]);
                *p = b'.';
                p = p.add(1);
                write_slice::<BOUNDED>(&mut p, &sig_frac[rest..]);
            }
        }
        out.set_len(out_len);
        String::from_utf8_unchecked(out)
    }
}

/// Validate decimal text and write its fixed-point form, preserving the scale
/// of nonzero values and of zeros written without an exponent.
#[inline]
fn normalize_decimal_core<'a, O: DecimalOutput<'a>, const CHECK_PRECISION: bool>(
    text: &'a str,
) -> std::result::Result<O, DecimalError> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return Err(classify_syntax_error(text));
    }
    let first = bytes[0];
    let negative = first == b'-';
    let unsigned_start = usize::from(negative || first == b'+');
    if unsigned_start >= len {
        return Err(classify_syntax_error(text));
    }

    let mut i = unsigned_start;
    let int_sig_start = if bytes[i] == b'0' {
        i += 1;
        for &b in &bytes[i..] {
            if b != b'0' {
                break;
            }
            i += 1;
        }
        i
    } else {
        i
    };
    i = scan_digits(bytes, i);
    let int_end = i;
    if int_end == unsigned_start {
        return Err(classify_syntax_error(text));
    }

    // Plain integer without fractional part or exponent.
    if i == len {
        let sig_int_len = int_end - int_sig_start;
        if CHECK_PRECISION && sig_int_len > usize::from(MAX_PRECISION) {
            return Err(DecimalError::PrecisionOverflow);
        }
        if sig_int_len == 0 {
            return Ok(O::zero());
        }
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative,
            unsigned_start,
            int_sig_start,
            len,
        ));
    }

    let (frac_start, frac_sig_start, frac_end) = if bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        let frac_sig_start = if int_sig_start == int_end {
            for &b in &bytes[i..] {
                if b != b'0' {
                    break;
                }
                i += 1;
            }
            i
        } else {
            i
        };
        i = scan_digits(bytes, i);
        if i == frac_start {
            return Err(classify_syntax_error(text));
        }
        (frac_start, frac_sig_start, i)
    } else {
        (i, i, i)
    };

    // Plain fixed-point decimal without exponent.
    if i == len {
        let frac_len = frac_end - frac_start;
        let digits = (int_end - int_sig_start) + (frac_end - frac_sig_start);
        if CHECK_PRECISION && frac_len.max(digits) > usize::from(MAX_PRECISION) {
            return Err(if frac_len > usize::from(MAX_PRECISION) {
                DecimalError::ScaleOverflow
            } else {
                DecimalError::PrecisionOverflow
            });
        }
        let slice_start = int_sig_start.min(int_end - 1);
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative && digits != 0,
            unsigned_start,
            slice_start,
            len,
        ));
    }

    if (bytes[i] | 0x20) != b'e' {
        return Err(classify_syntax_error(text));
    }
    let mut j = i + 1;
    if j >= len {
        return Err(classify_syntax_error(text));
    }
    let exp_first = bytes[j];
    let exp_neg = exp_first == b'-';
    j += usize::from(exp_neg || exp_first == b'+');
    let exp_abs = match len - j {
        1 => {
            let d0 = bytes[j].wrapping_sub(b'0');
            if d0 > 9 {
                return Err(classify_syntax_error(text));
            }
            d0 as u32
        }
        2 => {
            let d0 = bytes[j].wrapping_sub(b'0');
            let d1 = bytes[j + 1].wrapping_sub(b'0');
            if d0.max(d1) > 9 {
                return Err(classify_syntax_error(text));
            }
            (d0 as u32) * 10 + (d1 as u32)
        }
        _ => parse_long_exponent(bytes, j, text)?,
    };

    let sig_int = &bytes[int_sig_start..int_end];
    let sig_frac = &bytes[frac_sig_start..frac_end];
    let raw_digits = sig_int.len() + sig_frac.len();
    if raw_digits == 0 {
        return Ok(O::zero());
    }

    let frac_len = frac_end - frac_start;
    let exp = exp_abs as usize;
    let (scale, trailing_zeros) = if exp_neg {
        (frac_len + exp, 0)
    } else {
        (frac_len.saturating_sub(exp), exp.saturating_sub(frac_len))
    };
    let digits = raw_digits + trailing_zeros;
    if CHECK_PRECISION && scale.max(digits) > usize::from(MAX_PRECISION) {
        return Err(if scale > usize::from(MAX_PRECISION) {
            DecimalError::ScaleOverflow
        } else {
            DecimalError::PrecisionOverflow
        });
    }

    if exp_abs == 0 {
        let slice_start = int_sig_start.min(int_end - 1);
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative,
            unsigned_start,
            slice_start,
            i,
        ));
    }

    Ok(O::owned(format_shifted_decimal::<CHECK_PRECISION>(
        negative,
        sig_int,
        sig_frac,
        scale,
        digits,
        trailing_zeros,
    )))
}

/// Index of the first `"` or `\\` at or after `from`, or `bytes.len()`. Scans
/// eight bytes at a time; on little-endian words the lowest flagged byte of the
/// zero-byte test is exact.
fn string_stop(bytes: &[u8], mut from: usize) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let zero = |v: u64| v.wrapping_sub(ONES) & !v & HIGHS;
    while let Some(word) = bytes.get(from..from + 8) {
        let word = u64::from_le_bytes(word.try_into().expect("eight bytes"));
        let found = zero(word ^ (ONES * u64::from(b'"'))) | zero(word ^ (ONES * u64::from(b'\\')));
        if found != 0 {
            return from + (found.trailing_zeros() / 8) as usize;
        }
        from += 8;
    }
    bytes
        .get(from..)
        .unwrap_or_default()
        .iter()
        .position(|&b| b == b'"' || b == b'\\')
        .map_or(bytes.len(), |at| from + at)
}
/// Bound nesting depth and token bytes before any parser allocates. A string's
/// token is its raw content between the quotes, escapes included; any other
/// token is a run of bytes between structural characters and whitespace.
/// Return (byte offset of separator, next outer element index) pairs.
fn json_preflight(
    bytes: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, usize)>> {
    let mut cuts = Vec::new();
    let mut first = 0;
    let mut index = 0;
    const CHECK_EVERY: usize = 65536;
    let (mut depth, mut token) = (0usize, 0usize);
    let mut next_check = 0;
    let mut i = 0;
    while i < bytes.len() {
        if i >= next_check {
            check_cancel(cancel)?;
            next_check = i + CHECK_EVERY;
        }
        match bytes[i] {
            b'"' => {
                // Find the closing quote, stepping over each escaped byte.
                let start = i + 1;
                let mut at = start;
                let close = loop {
                    at = string_stop(bytes, at);
                    match bytes.get(at) {
                        Some(b'\\') => at += 2,
                        Some(_) => break Some(at),
                        None => break None,
                    }
                };
                let end = close.unwrap_or(bytes.len());
                limit(end - start <= limits.field_bytes, "JSON token bytes")?;
                token = 0;
                i = end + 1;
                continue;
            }
            b'{' | b'[' => {
                depth += 1;
                token = 0;
                limit(depth <= limits.json_depth, "JSON nesting depth")?
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                token = 0
            }
            b',' if depth == 1 => {
                index += 1;
                token = 0;
                // Replace only separators between complete objects. This
                // cannot hide a leading, doubled or trailing comma.
                if i - first >= 64 << 10
                    && bytes[..i].trim_ascii_end().ends_with(b"}")
                    && bytes[i + 1..].trim_ascii_start().starts_with(b"{")
                {
                    cuts.push((i, index));
                    first = i;
                }
            }
            b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' => token = 0,
            _ => {
                token += 1;
                limit(token <= limits.field_bytes, "JSON token bytes")?;
            }
        }
        i += 1;
    }
    Ok(cuts)
}
/// Split an RFC 6901 pointer into unescaped reference tokens. A path that is not a
/// pointer is a projection error, never a silently missing (null) field.
fn json_pointer_tokens(pointer: &str) -> Result<Vec<String>> {
    if pointer.is_empty() {
        return Ok(vec![]);
    }
    let invalid = || {
        err(
            "INVALID_PROJECTION",
            format!("{pointer:?} is not a JSON pointer"),
        )
    };
    let rest = pointer.strip_prefix('/').ok_or_else(|| {
        err(
            "INVALID_PROJECTION",
            format!(
                "the recipe reads a column named {pointer:?}, and JSON has no columns; give the \
                 source an array, such as array=\"\" when the file is an array of records"
            ),
        )
    })?;
    rest.split('/')
        .map(|token| {
            let mut out = String::with_capacity(token.len());
            let mut chars = token.chars();
            while let Some(c) = chars.next() {
                out.push(match c {
                    '~' => match chars.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => return Err(invalid()),
                    },
                    c => c,
                });
            }
            Ok(out)
        })
        .collect()
}
/// Inspect pointers using borrowed JSON spans. Array records remain raw spans;
/// schema-only validation never allocates their objects or decodes their values.
fn raw_json_lookup<'a>(
    root: &'a serde_json::value::RawValue,
    pointer: &str,
) -> Result<Option<&'a serde_json::value::RawValue>> {
    let mut current = root;
    for token in json_pointer_tokens(pointer)? {
        current = match current.get().trim_start().as_bytes().first() {
            Some(b'{') => {
                let fields: BTreeMap<String, &serde_json::value::RawValue> =
                    serde_json::from_str(current.get())
                        .map_err(|e| err("INVALID_JSON", e.to_string()))?;
                match fields.get(&token).copied() {
                    Some(value) => value,
                    None => return Ok(None),
                }
            }
            Some(b'[') => {
                let index = (!token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_digit())
                    && (token == "0" || !token.starts_with('0')))
                .then(|| token.parse::<usize>().ok())
                .flatten()
                .ok_or_else(|| {
                    err(
                        "INVALID_VALUE",
                        format!("{pointer} indexes an array with {token:?}"),
                    )
                })?;
                let values: Vec<&serde_json::value::RawValue> = serde_json::from_str(current.get())
                    .map_err(|e| err("INVALID_JSON", e.to_string()))?;
                match values.get(index).copied() {
                    Some(value) => value,
                    None => return Ok(None),
                }
            }
            Some(b'n') => return Ok(None),
            _ => {
                return Err(err(
                    "INVALID_VALUE",
                    format!("{pointer} descends into a JSON scalar"),
                ));
            }
        };
    }
    Ok(Some(current))
}
impl crate::model::Projection {
    pub(crate) fn check_json_projection(&self) -> Result<()> {
        for path in self
            .array
            .iter()
            .chain(self.fields.values().map(|f| &f.path))
        {
            json_pointer_tokens(path)?;
        }
        let mut inherited = HashSet::new();
        for step in &self.each {
            if self.array.is_none() {
                return Err(err("INVALID_PROJECTION", "each requires a JSON array"));
            }
            json_pointer_tokens(&step.path)?;
            for key in &step.inherit {
                if !inherited.insert(key) || self.fields.get(key).is_none_or(|f| f.header) {
                    return Err(err(
                        "INVALID_PROJECTION",
                        format!("invalid inherited field {key}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

enum JsonRead<'a> {
    Independent(&'a Limits),
    Shared {
        max_rows: usize,
        validate_all: bool,
        cuts: &'a [(usize, usize)],
    },
    Replay,
}

fn read_json(
    source: &Source,
    bytes: &[u8],
    reference: &SourceReference,
    read: JsonRead<'_>,
    cancel: &AtomicBool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<()> {
    source.projection.check_json_projection()?;
    let scan = match read {
        JsonRead::Independent(limits) => {
            let cuts = json_preflight(bytes, limits, cancel)?;
            Some(json_source::Scan {
                cuts: Cow::Owned(cuts),
                max_rows: limits.lookup_rows,
                skip_unselected: false,
            })
        }
        JsonRead::Shared {
            max_rows,
            validate_all,
            cuts,
        } => Some(json_source::Scan {
            cuts: Cow::Borrowed(cuts),
            max_rows,
            skip_unselected: !validate_all,
        }),
        JsonRead::Replay => None,
    };
    json_source::decode(source, bytes, reference, cancel, scan, split, rows)
}

fn setting_byte(binding: &Binding, key: &str, default: u8) -> Result<u8> {
    match binding.settings.get(key) {
        None => Ok(default),
        Some(serde_json::Value::String(s)) if s.len() == 1 && s.is_ascii() => Ok(s.as_bytes()[0]),
        _ => Err(err(
            "INVALID_BINDING",
            format!("{key} must be one ASCII byte"),
        )),
    }
}

/// Explicit CSV dialect: UTF-8, one header record, RFC 4180 quoting, LF or CRLF endings.
struct CsvDialect {
    delimiter: u8,
    quote: u8,
    nulls: Vec<String>,
}
impl CsvDialect {
    fn from_binding(binding: &Binding) -> Result<Self> {
        let delimiter = setting_byte(binding, "delimiter", b',')?;
        let quote = setting_byte(binding, "quote", b'"')?;
        let reserved = [b'\r', b'\n', b'\\'];
        if delimiter == quote || reserved.contains(&delimiter) || reserved.contains(&quote) {
            return Err(err(
                "INVALID_BINDING",
                "CSV delimiter and quote must differ and must not be a line ending or backslash",
            ));
        }
        let nulls = match binding.settings.get("null_tokens") {
            None => vec!["\\N".to_owned()],
            Some(serde_json::Value::Array(tokens)) => tokens
                .iter()
                .map(|t| match t.as_str() {
                    Some(t) if !t.is_empty() => Ok(t.to_owned()),
                    _ => Err(err(
                        "INVALID_BINDING",
                        "null_tokens must be non-empty strings; empty text is never null",
                    )),
                })
                .collect::<Result<_>>()?,
            Some(_) => {
                return Err(err(
                    "INVALID_BINDING",
                    "null_tokens must be an array of strings",
                ));
            }
        };
        Ok(Self {
            delimiter,
            quote,
            nulls,
        })
    }
}

/// Strict RFC 4180 record reader. Unlike lenient readers it rejects unterminated or
/// stray quotes, text after a closing quote and bare carriage returns, and it never
/// skips blank lines (they are one-field records, so they fail the width check).
/// Field bytes are bounded while scanning and cancellation is checked between chunks.
struct CsvRecords<'a> {
    bytes: &'a [u8],
    pos: usize,
    dialect: &'a CsvDialect,
    field_bytes: usize,
    cancel: &'a AtomicBool,
    next_check: usize,
}
impl<'a> CsvRecords<'a> {
    fn new(
        bytes: &'a [u8],
        dialect: &'a CsvDialect,
        field_bytes: usize,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            bytes: bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes),
            pos: 0,
            dialect,
            field_bytes,
            cancel,
            next_check: 0,
        }
    }
    fn invalid(&self, what: &str) -> Error {
        err("INVALID_CSV", format!("{what} at byte {}", self.pos))
    }
    fn push(&self, field: &mut Vec<u8>, b: u8) -> Result<()> {
        limit(field.len() < self.field_bytes, "CSV field bytes")?;
        field.push(b);
        Ok(())
    }
    fn next_record(&mut self) -> Result<Option<smallvec::SmallVec<[Cow<'a, str>; 8]>>> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let (delimiter, quote) = (self.dialect.delimiter, self.dialect.quote);
        let mut record = smallvec::SmallVec::new();
        loop {
            let mut field = Vec::new();
            let start = self.pos;
            let mut quoted = false;
            if self.bytes.get(self.pos) == Some(&quote) {
                quoted = true;
                self.pos += 1;
                loop {
                    if self.pos >= self.next_check {
                        check_cancel(self.cancel)?;
                        self.next_check = self.pos + 65536;
                    }
                    match self.bytes.get(self.pos) {
                        None => return Err(self.invalid("unterminated quoted field")),
                        Some(&b) if b == quote => {
                            if self.bytes.get(self.pos + 1) == Some(&quote) {
                                self.push(&mut field, quote)?;
                                self.pos += 2;
                            } else {
                                self.pos += 1;
                                break;
                            }
                        }
                        Some(&b) => {
                            self.push(&mut field, b)?;
                            self.pos += 1;
                        }
                    }
                }
            }
            // After an unquoted run or a closing quote: delimiter, line ending or EOF.
            let (end_of_record, end) = loop {
                if self.pos >= self.next_check {
                    check_cancel(self.cancel)?;
                    self.next_check = self.pos + 65536;
                }
                match self.bytes.get(self.pos) {
                    None => break (true, self.pos),
                    Some(&b) if b == delimiter => {
                        self.pos += 1;
                        break (false, self.pos - 1);
                    }
                    Some(b'\n') => {
                        self.pos += 1;
                        break (true, self.pos - 1);
                    }
                    Some(b'\r') if self.bytes.get(self.pos + 1) == Some(&b'\n') => {
                        self.pos += 2;
                        break (true, self.pos - 2);
                    }
                    Some(b'\r') => return Err(self.invalid("bare carriage return")),
                    Some(_) if quoted => return Err(self.invalid("text after closing quote")),
                    Some(&b) if b == quote => return Err(self.invalid("quote in unquoted field")),
                    Some(_) => {
                        limit(self.pos - start < self.field_bytes, "CSV field bytes")?;
                        self.pos += 1;
                    }
                }
            };
            let field = if quoted {
                Cow::Owned(String::from_utf8(field).map_err(|_| self.invalid("invalid UTF-8"))?)
            } else {
                Cow::Borrowed(
                    std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| self.invalid("invalid UTF-8"))?,
                )
            };
            record.push(field);
            if end_of_record {
                return Ok(Some(record));
            }
        }
    }
}

fn read_csv(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<()> {
    let dialect = CsvDialect::from_binding(binding)?;
    let mut reader = CsvRecords::new(bytes, &dialect, policy.limits.field_bytes, cancel);
    let headers = reader
        .next_record()?
        .ok_or_else(|| err("INVALID_CSV", "CSV header record is required"))?;
    let mut seen = BTreeSet::new();
    if headers.iter().any(|h| !seen.insert(h)) {
        return Err(err("INVALID_CSV", "duplicate header"));
    }
    let columns: Vec<_> = source
        .projection
        .fields
        .iter()
        .map(|(name, f)| {
            let path = f.path.strip_prefix('/').unwrap_or(&f.path);
            headers
                .iter()
                .position(|h| h == path)
                .map(|i| (name, f, i))
                .ok_or_else(|| err("INVALID_PROJECTION", format!("missing CSV column {path}")))
        })
        .collect::<Result<_>>()?;
    let shared = Shared::new(source, reference);
    let build = |shared: &Shared,
                 number: usize,
                 record: smallvec::SmallVec<[Cow<'_, str>; 8]>,
                 emit: &mut dyn FnMut(Decoded) -> Result<()>|
     -> Result<()> {
        check_cancel(cancel)?;
        if record.len() != headers.len() {
            return Err(err(
                "INVALID_CSV",
                format!(
                    "record {number} has {} fields; header declares {}",
                    record.len(),
                    headers.len()
                ),
            ));
        }
        let mut row = shared.blank();
        row.reference.location = format!("record:{number}");
        let filled = (|| -> Result<()> {
            for (name, field, col) in &columns {
                let original = record[*col].as_ref();
                let decoded = if original.starts_with("\\\\") {
                    &original[1..]
                } else {
                    original
                };
                let text = if dialect.nulls.iter().any(|n| n == original) {
                    None
                } else {
                    Some(decoded)
                };
                row.fields
                    .insert_borrowed(name, value_from_text(text, name, field)?);
                row.raw
                    .insert_borrowed(name, serde_json::Value::String(original.into()));
            }
            Ok(())
        })();
        emit(match filled {
            Ok(()) => Ok(row.into()),
            Err(error) => Err(Box::new((error, row.reference))),
        })
    };
    // One job reads on from the header; several read parts of the file that end
    // with a line ending. A part that reads without error ended between two
    // records, which is where the next one starts.
    let jobs = if split.threads < 2 {
        vec![(reader, 0, None)]
    } else {
        let data = &reader.bytes[reader.pos..];
        csv_parts(data, dialect.quote, cancel)?
            .into_iter()
            .map(|part| {
                let reader = CsvRecords {
                    bytes: &data[part.bytes],
                    pos: 0,
                    dialect: &dialect,
                    field_bytes: policy.limits.field_bytes,
                    cancel,
                    next_check: 0,
                };
                (reader, part.first, Some(part.records))
            })
            .collect()
    };
    decode_records(
        split,
        jobs.into_iter(),
        |(mut reader, first, records): (CsvRecords<'_>, usize, Option<usize>), emit| {
            let shared = shared.copy();
            let mut read = 0;
            while let Some(record) = reader.next_record()? {
                // The header is record 1.
                build(&shared, first + read + 2, record, emit)?;
                read += 1;
            }
            if records.is_some_and(|records| records != read) {
                return Err(reader.invalid("a part of the file did not split into its records"));
            }
            Ok(())
        },
        cancel,
        rows,
    )
}

/// A run of whole records of a CSV file.
struct CsvPart {
    bytes: std::ops::Range<usize>,
    /// Position of its first record among all data records, and how many it has.
    first: usize,
    records: usize,
}

/// Cut `data` into parts of [`CHUNK_ROWS`] records. A line ending outside quotes ends a
/// record; in a file [`CsvRecords`] rejects the parts may be wrong, and reading
/// them fails.
fn csv_parts(data: &[u8], quote: u8, cancel: &AtomicBool) -> Result<Vec<CsvPart>> {
    let mut parts = Vec::new();
    let (mut start, mut first, mut records) = (0, 0, 0);
    let mut quoted = false;
    for (n, block) in data.chunks(1 << 16).enumerate() {
        check_cancel(cancel)?;
        for (i, &b) in block.iter().enumerate() {
            if b == quote {
                quoted = !quoted;
            } else if b == b'\n' && !quoted {
                records += 1;
                if records == CHUNK_ROWS {
                    let end = (n << 16) + i + 1;
                    parts.push(CsvPart {
                        bytes: start..end,
                        first,
                        records,
                    });
                    (start, first, records) = (end, first + records, 0);
                }
            }
        }
    }
    if start < data.len() {
        // The last record may have no line ending.
        records += usize::from(data.last() != Some(&b'\n'));
        parts.push(CsvPart {
            bytes: start..data.len(),
            first,
            records,
        });
    }
    Ok(parts)
}

fn xml_attr<'a>(
    event: &'a quick_xml::events::BytesStart<'_>,
    name: &str,
) -> Result<Option<Cow<'a, str>>> {
    for attribute in event.attributes() {
        let a = attribute.map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        if a.key.as_ref() == name {
            return a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(Some)
                .map_err(xlsx_xml_error);
        }
    }
    Ok(None)
}

fn xlsx_xml_error(error: quick_xml::Error) -> Error {
    use quick_xml::escape::{EscapeError, ParseCharRefError};
    let message = match error {
        quick_xml::Error::Escape(EscapeError::UnrecognizedEntity(range, _)) => {
            format!("unrecognized XML entity at {range:?}")
        }
        quick_xml::Error::Escape(EscapeError::InvalidCharRef(
            ParseCharRefError::InvalidCodepoint(_),
        )) => "invalid Unicode code point in XML character reference".into(),
        _ => error.to_string(),
    };
    err("INVALID_XLSX", message)
}

fn xlsx_reader_error(error: calamine::XlsxError) -> Error {
    use calamine::XlsxError;
    match error {
        XlsxError::CellError(_) => err("INVALID_XLSX", "unsupported cell error value"),
        XlsxError::Unrecognized {
            typ: "boolean cell value",
            ..
        } => err("INVALID_XLSX", "unrecognized boolean cell value"),
        XlsxError::Xml(error) => xlsx_xml_error(error),
        _ => err("INVALID_XLSX", error.to_string()),
    }
}

fn coordinate(text: &str) -> Result<(usize, usize)> {
    let mut col = 0usize;
    let mut split = 0;
    for b in text.bytes() {
        if b.is_ascii_uppercase() {
            col = col
                .checked_mul(26)
                .and_then(|x| x.checked_add((b - b'A' + 1) as usize))
                .ok_or_else(|| err("RESOURCE_LIMIT", "worksheet coordinate overflow"))?;
            split += 1;
        } else {
            break;
        }
    }
    let row = text[split..]
        .parse::<usize>()
        .map_err(|_| err("INVALID_XLSX", "invalid cell coordinate"))?;
    if col == 0 || row == 0 {
        return Err(err("INVALID_XLSX", "invalid cell coordinate"));
    }
    Ok((row, col))
}
/// Workbook facts established by preflight that calamine does not expose.
struct XlsxPreflight {
    has_formulas: bool,
    /// A workbook part asks consumers to recalculate on load, so stored formula
    /// results are placeholders whose presence cannot be trusted.
    full_calc_on_load: bool,
    inline_sheet: Option<xlsx_inline::InlineSheet>,
}
/// Decoded byte length of an XML entity or character reference.
fn xlsx_reference_bytes(reference: &quick_xml::events::BytesRef<'_>) -> Result<usize> {
    if reference.is_char_ref() {
        return reference
            .resolve_char_ref()
            .map_err(xlsx_xml_error)?
            .map(char::len_utf8)
            .ok_or_else(|| err("INVALID_XLSX", "invalid XML character reference"));
    }
    Ok(1)
}
/// Inspect archive actual decompression and sparse-cell extents before calamine allocates a range.
///
/// Every entry is fully decompressed and counted against the aggregate budget. Worksheets
/// are identified by their root element, not by a conventional part name, so relocating a
/// sheet (calamine follows package relationships) cannot bypass cell/range accounting.
/// Parts that are not named `.xml` are inspected only when their content is a worksheet.
fn xlsx_preflight(
    bytes: &[u8],
    limits: &Limits,
    expanded: &mut usize,
    cancel: &AtomicBool,
    selected_sheet: Option<&str>,
) -> Result<XlsxPreflight> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("INVALID_XLSX", e.to_string()))?;
    let mut full_calc_on_load = false;
    let mut has_formulas = false;
    let inline = selected_sheet
        .is_some_and(|sheet| xlsx_inline::selects_inline_part(&mut archive, sheet, limits));
    let mut inline_sheet = None;
    for i in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive
            .by_index(i)
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        limit(
            entry.size() <= limits.xlsx_bytes as u64,
            "XLSX advertised entry bytes",
        )?;
        let name = entry
            .name()
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?
            .into_owned();
        let mut data = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            check_cancel(cancel)?;
            let n = entry
                .read(&mut chunk)
                .map_err(|e| err("INVALID_XLSX", e.to_string()))?;
            if n == 0 {
                break;
            }
            *expanded = expanded.saturating_add(n);
            limit(
                *expanded <= limits.xlsx_bytes,
                "aggregate actual XLSX decompression bytes",
            )?;
            data.extend_from_slice(&chunk[..n]);
        }
        if inline && name == xlsx_inline::SHEET_PART {
            data = match xlsx_inline::InlineSheet::inspect(data, limits, cancel) {
                Ok(sheet) => {
                    inline_sheet = Some(sheet);
                    continue;
                }
                Err(data) => data,
            };
        }
        // Malformed `.xml` parts fail; other parts only matter if they hold a worksheet.
        let strict = name.to_ascii_lowercase().ends_with(".xml");
        let starts_xml = data
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(&data)
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            == Some(&b'<');
        if !strict && !starts_xml {
            continue;
        }
        let mut reader = quick_xml::Reader::from_reader(data.as_slice());
        let (mut worksheet, mut workbook, mut root_seen) = (false, false, false);
        let (mut max_row, mut max_col, mut cells) = (0usize, 0usize, 0usize);
        let mut formula_may_cache_empty_string = false;
        let (mut in_cell, mut formula, mut cache, mut cache_text, mut in_value) =
            (false, false, false, false, false);
        // Bytes of the current text-bearing field. Rich-text runs inside a shared or
        // inline string (`si`/`is`) form one field; other elements each start a new token.
        let (mut token, mut rich) = (0usize, false);
        loop {
            check_cancel(cancel)?;
            let event = match reader.read_event() {
                Ok(event) => event,
                Err(e) if strict || root_seen => return Err(xlsx_xml_error(e)),
                Err(_) => break,
            };
            use quick_xml::events::Event;
            let text_bytes = match &event {
                Event::Text(e) => Some(e.len()),
                Event::CData(e) => Some(e.len()),
                Event::GeneralRef(e) => Some(xlsx_reference_bytes(e)?),
                _ => None,
            };
            if let Some(n) = text_bytes {
                token = token.saturating_add(n);
                limit(token <= limits.field_bytes, "XLSX field/token bytes")?;
                if in_value && n > 0 {
                    cache_text = true;
                }
            }
            match event {
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let empty = matches!(event, Event::Empty(_));
                    let local = e.local_name();
                    let local = local.as_ref();
                    if local == "si" || local == "is" {
                        rich = !empty;
                        token = 0;
                    } else if !rich {
                        token = 0;
                    }
                    if !root_seen {
                        root_seen = true;
                        worksheet = matches!(local, "worksheet" | "dialogsheet");
                        workbook = local == "workbook";
                        if !strict && !worksheet {
                            break;
                        }
                    }
                    match local {
                        "calcPr" if workbook => {
                            if matches!(
                                xml_attr(e, "fullCalcOnLoad")?.as_deref(),
                                Some("1" | "true")
                            ) {
                                full_calc_on_load = true;
                            }
                        }
                        "dimension" if worksheet => {
                            if let Some(reference) = xml_attr(e, "ref")? {
                                let end = reference.rsplit(':').next().unwrap_or(&reference);
                                let (r, c) = coordinate(end)?;
                                limit(
                                    r.checked_mul(c)
                                        .is_some_and(|n| n <= limits.worksheet_cells),
                                    "worksheet declared range cells",
                                )?;
                            }
                        }
                        "c" if worksheet => {
                            in_cell = !empty;
                            formula = false;
                            cache = false;
                            cache_text = false;
                            in_value = false;
                            formula_may_cache_empty_string =
                                xml_attr(e, "t")?.as_deref() == Some("str");
                            cells += 1;
                            let reference = xml_attr(e, "r")?.ok_or_else(|| {
                                err(
                                    "INVALID_XLSX",
                                    "cell coordinates required for bounded range preflight",
                                )
                            })?;
                            let (r, c) = coordinate(&reference)?;
                            max_row = max_row.max(r);
                            max_col = max_col.max(c);
                            limit(
                                cells <= limits.worksheet_cells
                                    && max_row
                                        .checked_mul(max_col)
                                        .is_some_and(|n| n <= limits.worksheet_cells),
                                "worksheet cell/range limit",
                            )?;
                        }
                        "f" => {
                            has_formulas = true;
                            formula |= in_cell;
                        }
                        // An empty `<v/>` holds no stored value.
                        "v" if in_cell && !empty => {
                            cache = true;
                            in_value = true;
                        }
                        _ => {}
                    }
                }
                Event::End(ref e) => {
                    let local = e.local_name();
                    match local.as_ref() {
                        "si" | "is" => {
                            rich = false;
                            token = 0;
                        }
                        _ if !rich => token = 0,
                        _ => {}
                    }
                    match local.as_ref() {
                        "v" => in_value = false,
                        "c" if in_cell => {
                            if formula
                                && (!cache || (!cache_text && !formula_may_cache_empty_string))
                            {
                                return Err(err(
                                    "FORMULA_CACHE_MISSING",
                                    "formula requires an unambiguous stored cached value; formulas are not evaluated",
                                ));
                            }
                            in_cell = false;
                        }
                        _ => {}
                    }
                }
                Event::DocType(_) => {
                    return Err(err("INVALID_XLSX", "XML document types are forbidden"));
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    Ok(XlsxPreflight {
        full_calc_on_load,
        has_formulas,
        inline_sheet,
    })
}
/// Letters of the zero-based column, as in `AB`.
fn column_letters(mut col: u32) -> String {
    let mut label = String::new();
    loop {
        label.insert(0, (b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    label
}
fn excel_date(field_name: &str, serial: f64, epoch1904: bool) -> Result<Value> {
    let invalid = |problem: &str| {
        let mut error = err("INVALID_DATE", format!("field {field_name}: {problem}"));
        error.found = Some(serde_json::json!({ field_name: serial.to_string() }));
        error
    };
    if !serial.is_finite()
        || serial.fract() != 0.0
        // Serial 0 in the 1900 system is the fictitious 1900-01-00.
        || serial < if epoch1904 { 0.0 } else { 1.0 }
        || serial > 3_000_000.0
        || (!epoch1904 && serial == 60.0)
    {
        return Err(invalid(
            "the number is not a whole day of the Excel calendar",
        ));
    }
    let epoch = chrono::NaiveDate::from_ymd_opt(
        if epoch1904 { 1904 } else { 1899 },
        if epoch1904 { 1 } else { 12 },
        if epoch1904 { 1 } else { 31 },
    )
    .unwrap();
    let days = serial as i64 - if !epoch1904 && serial > 60.0 { 1 } else { 0 };
    let date = epoch
        .checked_add_signed(chrono::Duration::days(days))
        .ok_or_else(|| invalid("Excel date out of range"))?;
    let text = date.format("%Y-%m-%d").to_string();
    if text.len() != 10 {
        return Err(invalid("Excel date outside ISO four-digit year range"));
    }
    Ok(Value::Date { value: text })
}
/// Declared conversion rule for binary-double numeric cells of an XLSX decimal field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
struct XlsxQuantization {
    scale: u8,
    rounding: Rounding,
}

/// Convert a finite stored double to its shortest round-trip decimal text, then apply
/// the declared checked quantization. This does not recover an originally intended decimal.
fn numeric_decimal(number: f64, field_name: &str, policy: XlsxQuantization) -> Result<Value> {
    if !number.is_finite() {
        return Err(err(
            "INVALID_DECIMAL",
            format!("field {field_name}: nonfinite XLSX numeric cell"),
        ));
    }
    let observed = number.to_string();
    let text = expand_decimal(&observed, field_name)?;
    let source_scale = text.split('.').nth(1).map(str::len).unwrap_or(0);
    let scale = policy.scale;
    let digits = text.replace('.', "");
    let mut coefficient =
        num_bigint::BigInt::parse_bytes(digits.as_bytes(), 10).ok_or_else(|| {
            err(
                "INVALID_DECIMAL",
                format!("field {field_name}: invalid observed number"),
            )
        })?;
    if source_scale > scale as usize {
        let divisor = num_bigint::BigInt::from(10).pow((source_scale - scale as usize) as u32);
        coefficient = crate::scalar::div_round(&coefficient, &divisor, policy.rounding);
    } else {
        coefficient *= num_bigint::BigInt::from(10).pow((scale as usize - source_scale) as u32);
    }
    let decimal = Decimal::from_big(coefficient, scale).map_err(|e| {
        let code = if e.is_overflow() {
            "PRECISION_OVERFLOW"
        } else {
            "INVALID_DECIMAL"
        };
        err(code, format!("field {field_name}: {e}"))
    })?;
    Ok(Value::Decimal {
        value: decimal.to_string(),
    })
}
/// Explicit XLSX binding policy, validated before the workbook is opened.
struct XlsxSettings {
    sheet: String,
    /// Zero-based worksheet row holding the declared column names.
    header_row: u32,
    /// Declared scale and rounding for numeric cells of decimal fields, keyed by field name.
    quantization: BTreeMap<String, XlsxQuantization>,
    /// Date fields whose numeric cells are declared to be Excel date serials.
    excel_dates: BTreeSet<String>,
}
fn xlsx_settings(source: &Source, binding: &Binding) -> Result<XlsxSettings> {
    let invalid = |message: String| err("INVALID_BINDING", message);
    for key in binding.settings.keys() {
        if !["sheet", "header_row", "decimal_quantization", "excel_dates"].contains(&key.as_str()) {
            return Err(invalid(format!("unknown XLSX binding setting {key}")));
        }
    }
    let sheet = binding
        .settings
        .get("sheet")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("XLSX sheet must be explicitly named".into()))?
        .to_owned();
    let header_row = binding
        .settings
        .get("header_row")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid("XLSX one-based header_row must be declared".into()))?;
    if header_row == 0 || header_row > u32::MAX as u64 {
        return Err(invalid("header_row out of range".into()));
    }
    let fields = &source.projection.fields;
    let mut quantization = BTreeMap::new();
    if let Some(value) = binding.settings.get("decimal_quantization") {
        let policies = value.as_object().ok_or_else(|| {
            invalid(
                "decimal_quantization must map decimal field names to {\"scale\": <0..=38>, \"rounding\": ...}"
                    .into(),
            )
        })?;
        for (name, rule) in policies {
            if !matches!(fields.get(name).map(|f| &f.data_type), Some(Type::Decimal)) {
                return Err(invalid(format!(
                    "decimal_quantization names {name}, which is not a declared decimal field"
                )));
            }
            let obj = rule.as_object().ok_or_else(|| {
                invalid(format!(
                    "decimal_quantization for {name} must be an object with \"scale\" and \"rounding\""
                ))
            })?;
            for key in obj.keys() {
                if !["scale", "rounding"].contains(&key.as_str()) {
                    return Err(invalid(format!(
                        "unknown decimal_quantization key {key} for {name}"
                    )));
                }
            }
            let scale = obj
                .get("scale")
                .and_then(|v| v.as_u64())
                .and_then(|s| u8::try_from(s).ok())
                .filter(|&s| s <= crate::scalar::MAX_PRECISION)
                .ok_or_else(|| {
                    invalid(format!(
                        "decimal_quantization for {name} requires an integer scale between 0 and 38"
                    ))
                })?;
            let rounding = match obj.get("rounding").and_then(|v| v.as_str()) {
                Some("half_even") => Rounding::HalfEven,
                Some("toward_zero") => Rounding::TowardZero,
                Some("ceiling") => Rounding::Ceiling,
                Some("away_from_zero") => Rounding::AwayFromZero,
                _ => {
                    return Err(invalid(
                        "numeric XLSX decimal rounding must be half_even, toward_zero, ceiling or away_from_zero".into(),
                    ));
                }
            };
            quantization.insert(name.clone(), XlsxQuantization { scale, rounding });
        }
    }
    let mut excel_dates = BTreeSet::new();
    if let Some(value) = binding.settings.get("excel_dates") {
        let names = value
            .as_array()
            .ok_or_else(|| invalid("excel_dates must list declared date fields".into()))?;
        for name in names {
            let name = name
                .as_str()
                .filter(|n| matches!(fields.get(*n).map(|f| &f.data_type), Some(Type::Date)))
                .ok_or_else(|| invalid("excel_dates must list declared date fields".into()))?;
            excel_dates.insert(name.to_owned());
        }
    }
    Ok(XlsxSettings {
        sheet,
        header_row: header_row as u32 - 1,
        quantization,
        excel_dates,
    })
}
/// Stable cell-kind name and observed representation recorded as source evidence.
/// Numbers use Rust's shortest round-trip formatting of the stored binary value.
fn xlsx_observed(cell: &Data) -> (&'static str, String) {
    match cell {
        Data::Empty => ("blank", String::new()),
        Data::String(text) => ("string", text.clone()),
        Data::Float(number) => ("number", format!("{number}")),
        Data::Int(number) => ("number", number.to_string()),
        Data::Bool(value) => ("boolean", value.to_string()),
        Data::Error(error) => ("error", error.to_string()),
        Data::DateTime(serial) => ("date_serial", format!("{}", serial.as_f64())),
        Data::DateTimeIso(text) => ("iso_date", text.clone()),
        Data::DurationIso(text) => ("iso_duration", text.clone()),
    }
}
/// The cells of the declared worksheet: calamine's range, or a dense sheet
/// of plain text read in place.
enum Cells {
    Range(calamine::Range<Data>),
    Inline(xlsx_inline::InlineSheet),
}
/// One cell of [`Cells`]. Text cells of either kind are [`Cell::Text`].
#[derive(Clone, Copy)]
enum Cell<'a> {
    Text(&'a str),
    Data(&'a Data),
}
impl Cells {
    fn end(&self) -> Option<(u32, u32)> {
        match self {
            Cells::Range(range) => range.end(),
            Cells::Inline(sheet) => Some(sheet.end()),
        }
    }
    fn get(&self, row: u32, col: u32) -> Cell<'_> {
        match self {
            Cells::Range(range) => match range.get_value((row, col)) {
                Some(Data::String(text)) => Cell::Text(text),
                Some(data) => Cell::Data(data),
                None => Cell::Data(&Data::Empty),
            },
            Cells::Inline(sheet) => sheet
                .text(row, col)
                .map_or(Cell::Data(&Data::Empty), Cell::Text),
        }
    }
}
/// Append the decimal digits of `n`.
fn push_number(text: &mut String, n: u32) {
    let mut digits = [0u8; 10];
    text.push_str(crate::spill::decimal_digits(n, &mut digits));
}
fn read_xlsx(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    expanded: &mut usize,
    cancel: &AtomicBool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<()> {
    let settings = xlsx_settings(source, binding)?;
    let preflight = xlsx_preflight(
        bytes,
        &policy.limits,
        expanded,
        cancel,
        Some(&settings.sheet),
    )?;
    let sheet = settings.sheet.as_str();
    let header_row = settings.header_row;
    let mut book: Xlsx<_> =
        calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(xlsx_reader_error)?;
    if !book.sheet_names().iter().any(|name| name == sheet) {
        return Err(err(
            "INVALID_BINDING",
            format!("declared XLSX sheet {sheet} does not exist"),
        ));
    }
    // The date system of the workbook part calamine actually designates and reads.
    let epoch1904 = book.has_1904_epoch();
    check_cancel(cancel)?;
    let (range, formulas) = if preflight.has_formulas {
        let (range, formulas) = xlsx_cells(&mut book, bytes, sheet, cancel, split.beside)?;
        (Cells::Range(range), Some(formulas))
    } else if let Some(inline) = preflight.inline_sheet {
        (Cells::Inline(inline), None)
    } else {
        let range = book.worksheet_range(sheet).map_err(xlsx_reader_error)?;
        check_cancel(cancel)?;
        (Cells::Range(range), None)
    };
    let Some((_, end_col)) = range.end() else {
        return Err(err("INVALID_PROJECTION", "worksheet has no header"));
    };
    let mut headers = BTreeMap::new();
    for col in 0..=end_col {
        if let Cell::Text(name) = range.get(header_row, col) {
            if headers.insert(name.to_owned(), col).is_some() {
                return Err(err("INVALID_XLSX", "duplicate worksheet header"));
            }
        }
    }
    let columns: Vec<_> = source
        .projection
        .fields
        .iter()
        .map(|(name, f)| {
            let header = f.path.strip_prefix('/').unwrap_or(&f.path);
            headers
                .get(header)
                .map(|&col| (name, f, col))
                .ok_or_else(|| {
                    err(
                        "INVALID_PROJECTION",
                        format!("missing XLSX column {header}"),
                    )
                })
        })
        .collect::<Result<_>>()?;
    let shared = Shared::new(source, reference);
    let end_row = range.end().unwrap().0;
    let date_system = if epoch1904 { "1904" } else { "1900" };
    // Each projected column's address up to its row number, and that text's
    // size as a JSON string.
    let labels: Vec<(String, u128)> = columns
        .iter()
        .map(|(_, _, col)| {
            let prefix = format!("{sheet}!{}", column_letters(*col));
            let size = crate::admission::string_size(&prefix);
            (prefix, size)
        })
        .collect();
    let sheet_prefix = &format!("{sheet}!");
    let address = |prefix: &str, row_index: u32| {
        let mut text = String::with_capacity(prefix.len() + 10);
        text.push_str(prefix);
        push_number(&mut text, row_index + 1);
        text
    };
    let build = |shared: &Shared,
                 row_index: u32,
                 emit: &mut dyn FnMut(Decoded) -> Result<()>|
     -> Result<()> {
        check_cancel(cancel)?;
        let mut row = shared.blank();
        row.reference.location = address(sheet_prefix, row_index);
        let encode_text_cells = split.threads > 1
            && split
                .prepare
                .is_some_and(|prepare| prepare.text && !prepare.takes_rows.load(Ordering::Relaxed))
            && formulas.is_none()
            && settings.quantization.is_empty()
            && columns
                .iter()
                .all(|(_, _, col)| matches!(range.get(row_index, *col), Cell::Text(_)));
        let filled = (|| -> Result<()> {
            for ((name, field, col), (prefix, _)) in columns.iter().zip(&labels) {
                let cell = range.get(row_index, *col);
                let formula = formulas
                    .as_ref()
                    .and_then(|formulas| formulas.get_value((row_index, *col)))
                    .filter(|s| !s.is_empty());
                if formula.is_some() {
                    if matches!(cell, Cell::Data(Data::Empty)) {
                        return Err(err(
                            "FORMULA_CACHE_MISSING",
                            format!(
                                "field {name}: formula requires a stored cached value; formulas are not evaluated"
                            ),
                        ));
                    }
                    if preflight.full_calc_on_load {
                        return Err(err(
                            "FORMULA_CACHE_UNCERTAIN",
                            "workbook requests recalculation on load, so stored formula results are not established",
                        ));
                    }
                }
                let quant_policy = settings.quantization.get(name.as_str()).copied();
                let quantization = || {
                    quant_policy.ok_or_else(|| {
                        err(
                            "XLSX_QUANTIZATION_REQUIRED",
                            format!(
                                "field {name}: a decimal read from a number cell needs its scale and rounding in decimal_quantization"
                            ),
                        )
                    })
                };
                let declared_date = || {
                    if settings.excel_dates.contains(name.as_str()) {
                        Ok(())
                    } else {
                        Err(err(
                            "INVALID_BINDING",
                            format!(
                                "field {name}: a date read from a number cell must be listed in excel_dates"
                            ),
                        ))
                    }
                };
                let mut conversion = None;
                let value = match cell {
                    Cell::Text(text) => {
                        limit(text.len() <= policy.limits.field_bytes, "XLSX field bytes")?;
                        value_from_text(Some(text), name, field)?
                    }
                    Cell::Data(data) => match data {
                        Data::Empty => value_from_text(None, name, field)?,
                        Data::Error(_) => {
                            return Err(err(
                                "XLSX_CELL_ERROR",
                                format!("field {name}: the cell holds a spreadsheet error"),
                            )
                            .with_remediation(
                                "Correct the cell, or the formula that fills it, and save the workbook again.",
                            ));
                        }
                        Data::Bool(value) if field.data_type == Type::Boolean => {
                            Value::Boolean { value: *value }
                        }
                        Data::Int(value) if field.data_type == Type::Int64 => Value::Int64 {
                            value: value.to_string(),
                        },
                        Data::Float(value) if field.data_type == Type::Int64 => {
                            // Beyond 2^53 a stored double no longer identifies one integer.
                            if !value.is_finite()
                                || value.fract() != 0.0
                                || value.abs() >= 9007199254740992.0
                            {
                                return Err(misfit(
                                    name,
                                    field,
                                    "a fraction or a number too large to be stored exactly",
                                    value.to_string(),
                                ));
                            }
                            Value::Int64 {
                                value: (*value as i64).to_string(),
                            }
                        }
                        Data::Int(value) if field.data_type == Type::Decimal => {
                            let q = quantization()?;
                            let scaled = num_bigint::BigInt::from(*value)
                                * num_bigint::BigInt::from(10).pow(u32::from(q.scale));
                            let d = Decimal::from_big(scaled, q.scale).map_err(|e| {
                                err("PRECISION_OVERFLOW", format!("field {name}: {e}"))
                            })?;
                            Value::Decimal {
                                value: d.to_string(),
                            }
                        }
                        Data::Float(value) if field.data_type == Type::Decimal => {
                            let q = quantization()?;
                            conversion = Some("shortest_roundtrip_decimal");
                            numeric_decimal(*value, name, q)?
                        }
                        Data::DateTime(value) if field.data_type == Type::Date => {
                            declared_date()?;
                            if value.is_duration() {
                                return Err(misfit(
                                    name,
                                    field,
                                    "a duration",
                                    value.as_f64().to_string(),
                                ));
                            }
                            excel_date(name, value.as_f64(), epoch1904)?
                        }
                        Data::DateTimeIso(value) if field.data_type == Type::Date => {
                            value_from_text(Some(value), name, field)?
                        }
                        Data::Int(value) if field.data_type == Type::Date => {
                            declared_date()?;
                            excel_date(name, *value as f64, epoch1904)?
                        }
                        Data::Float(value) if field.data_type == Type::Date => {
                            declared_date()?;
                            excel_date(name, *value, epoch1904)?
                        }
                        _ => {
                            let (cell_type, observed) = xlsx_observed(data);
                            return Err(misfit(
                                name,
                                field,
                                &format!("a {} cell", cell_type.replace('_', " ")),
                                observed,
                            ));
                        }
                    },
                };
                row.fields.insert_borrowed(name, value);
                if encode_text_cells {
                    continue;
                }
                let (cell_type, observed) = match cell {
                    Cell::Text(text) => ("string", text.to_owned()),
                    Cell::Data(data) => xlsx_observed(data),
                };
                use serde_json::Value as Json;
                let original = serde_json::Map::from_iter([
                    ("cell".into(), Json::String(address(prefix, row_index))),
                    ("cell_type".into(), Json::from(cell_type)),
                    ("observed".into(), Json::String(observed)),
                    (
                        "formula".into(),
                        formula.map_or(Json::Null, |s| Json::String(s.clone())),
                    ),
                    ("quantization".into(), serde_json::json!(quant_policy)),
                    (
                        "conversion".into(),
                        conversion.map_or(Json::Null, Json::from),
                    ),
                    ("date_system".into(), Json::from(date_system)),
                ]);
                row.raw.insert_borrowed(name, Json::Object(original));
            }
            Ok(())
        })();
        emit(match filled {
            Ok(()) => {
                let spill = encode_text_cells.then(|| {
                    let cells = columns
                        .iter()
                        .zip(&labels)
                        .map(|((_, _, col), (prefix, size))| {
                            let Cell::Text(text) = range.get(row_index, *col) else {
                                unreachable!("every projected cell is text");
                            };
                            (prefix.as_str(), *size, text)
                        });
                    crate::spill::encode_xlsx_text(&row, date_system, row_index + 1, cells)
                });
                Ok(DecodedRow { row, spill })
            }
            Err(error) => Err(Box::new((error, row.reference))),
        })
    };
    let first = header_row.saturating_add(1);
    let count = (end_row as usize + 1).saturating_sub(header_row as usize + 1);
    decode_records(
        split,
        runs(count),
        |mut run, emit| {
            let shared = shared.copy();
            run.try_for_each(|n| build(&shared, first + n as u32, emit))
        },
        cancel,
        rows,
    )
}

/// The cells and formulas of `sheet`. With `beside` the formulas are taken from
/// a reader of their own at the same time; the cells' error still reports first.
fn xlsx_cells(
    book: &mut Xlsx<Cursor<&[u8]>>,
    bytes: &[u8],
    sheet: &str,
    cancel: &AtomicBool,
    beside: bool,
) -> Result<(calamine::Range<Data>, calamine::Range<String>)> {
    std::thread::scope(|scope| {
        let ahead = beside
            .then(|| {
                crate::parallel::spawn(scope, move || {
                    let mut book: Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(bytes))
                        .map_err(xlsx_reader_error)?;
                    book.worksheet_formula(sheet).map_err(xlsx_reader_error)
                })
            })
            .flatten();
        let range = book.worksheet_range(sheet).map_err(xlsx_reader_error);
        let formulas = ahead.map(|thread| match thread.join() {
            Ok(formulas) => formulas,
            Err(panic) => std::panic::resume_unwind(panic),
        });
        let range = range?;
        check_cancel(cancel)?;
        let formulas = match formulas {
            Some(formulas) => formulas?,
            None => book.worksheet_formula(sheet).map_err(xlsx_reader_error)?,
        };
        Ok((range, formulas))
    })
}

/// One owned typed batch and its source observations. Exact decimals and dates use
/// Arrow Decimal128 and Date32; evidence remains separate from calculation arrays.
pub struct AdapterBatch {
    pub batch: datafusion::arrow::record_batch::RecordBatch,
    pub observations: Vec<Row>,
}

/// Pull delivery over an admitted source materialization. Only the requested batch
/// is converted to Arrow. Input parsing currently materializes the bounded source.
pub struct SourceBatches<'a> {
    cancel: &'a AtomicBool,
    rows: std::vec::IntoIter<Row>,
    fields: Vec<(String, Field)>,
    batch_rows: usize,
}
impl Iterator for SourceBatches<'_> {
    type Item = Result<AdapterBatch>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Err(error) = check_cancel(self.cancel) {
            if self.rows.len() == 0 {
                return None;
            }
            self.rows = Vec::new().into_iter();
            return Some(Err(error));
        }
        let observations: Vec<_> = self.rows.by_ref().take(self.batch_rows).collect();
        if observations.is_empty() {
            return None;
        }
        Some(typed_batch(&self.fields, observations))
    }
}

fn typed_batch(fields: &[(String, Field)], observations: Vec<Row>) -> Result<AdapterBatch> {
    let batch = typed_columns(fields, observations.iter())?;
    Ok(AdapterBatch {
        batch,
        observations,
    })
}

/// The typed columns of `observations`; also the typed conversion check of
/// records that stay where they are.
fn typed_columns<'r>(
    fields: &[(String, Field)],
    observations: impl Iterator<Item = &'r Row> + Clone,
) -> Result<datafusion::arrow::record_batch::RecordBatch> {
    use datafusion::arrow::{
        array::{ArrayRef, BooleanArray, Date32Array, Decimal128Array, Int64Array, StringArray},
        datatypes::{DataType, Field as ArrowField, Schema},
        record_batch::RecordBatch,
    };
    use std::sync::Arc;
    let mut arrays: Vec<ArrayRef> = Vec::new();
    let mut schema = Vec::new();
    for (name, field) in fields {
        let values: Vec<_> = observations
            .clone()
            .map(|r| r.fields.get(name).unwrap_or(&Value::Null))
            .collect();
        let (data_type, array): (DataType, ArrayRef) = match field.data_type {
            Type::Boolean => (
                DataType::Boolean,
                Arc::new(BooleanArray::from(
                    values
                        .iter()
                        .map(|v| match v {
                            Value::Boolean { value } => Some(*value),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )),
            ),
            Type::Int64 => {
                let values = values
                    .iter()
                    .map(|v| match v {
                        Value::Int64 { value } => value
                            .parse::<i64>()
                            .map(Some)
                            .map_err(|_| err("INVALID_VALUE", "integer transport")),
                        _ => Ok(None),
                    })
                    .collect::<Result<Vec<_>>>()?;
                (DataType::Int64, Arc::new(Int64Array::from(values)))
            }
            Type::String => (
                DataType::Utf8,
                Arc::new(StringArray::from(
                    values
                        .iter()
                        .map(|v| match v {
                            Value::String { value } => Some(value.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )),
            ),
            Type::Decimal => {
                let parsed: Vec<Option<Decimal>> = values
                    .iter()
                    .map(|v| match v {
                        Value::Decimal { value } => Decimal::parse(value)
                            .map(Some)
                            .map_err(|e| err("INVALID_DECIMAL", e.to_string())),
                        _ => Ok(None),
                    })
                    .collect::<Result<Vec<_>>>()?;
                let max_scale = parsed.iter().flatten().map(|d| d.scale).max().unwrap_or(0);
                let max_int_digits = parsed
                    .iter()
                    .flatten()
                    .map(|d| d.int_digits())
                    .max()
                    .unwrap_or(0);
                if max_int_digits.saturating_add(max_scale) <= crate::scalar::MAX_PRECISION {
                    let precision = crate::scalar::MAX_PRECISION;
                    let scaled: Vec<Option<i128>> = parsed
                        .iter()
                        .map(|opt| {
                            opt.map(|d| {
                                let factor = 10i128.pow(u32::from(max_scale - d.scale));
                                d.coefficient * factor
                            })
                        })
                        .collect();
                    let array = Decimal128Array::from(scaled)
                        .with_precision_and_scale(precision, max_scale as i8)
                        .map_err(|e| err("INVALID_SCHEMA", e.to_string()))?;
                    (
                        DataType::Decimal128(precision, max_scale as i8),
                        Arc::new(array),
                    )
                } else {
                    use datafusion::arrow::{array::Decimal256Array, datatypes::i256};
                    use num_traits::Signed;
                    let precision = 76u8;
                    let scaled: Vec<Option<i256>> = parsed
                        .iter()
                        .map(|opt| {
                            opt.map(|d| {
                                let v = num_bigint::BigInt::from(d.coefficient)
                                    * num_bigint::BigInt::from(10)
                                        .pow(u32::from(max_scale - d.scale));
                                let bytes = v.to_signed_bytes_le();
                                let sign_ext = if v.is_negative() { 0xffu8 } else { 0x00u8 };
                                let mut buf = [sign_ext; 32];
                                buf[..bytes.len()].copy_from_slice(&bytes);
                                i256::from_le_bytes(buf)
                            })
                        })
                        .collect();
                    let array = Decimal256Array::from(scaled)
                        .with_precision_and_scale(precision, max_scale as i8)
                        .map_err(|e| err("INVALID_SCHEMA", e.to_string()))?;
                    (
                        DataType::Decimal256(precision, max_scale as i8),
                        Arc::new(array),
                    )
                }
            }
            Type::Date => {
                let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
                let values = values
                    .iter()
                    .map(|v| match v {
                        Value::Date { value } => {
                            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                                .map(|d| Some(d.signed_duration_since(epoch).num_days() as i32))
                                .map_err(|_| err("INVALID_DATE", "date transport"))
                        }
                        _ => Ok(None),
                    })
                    .collect::<Result<Vec<_>>>()?;
                (DataType::Date32, Arc::new(Date32Array::from(values)))
            }
        };
        schema.push(ArrowField::new(name, data_type, field.nullable));
        arrays.push(array);
    }
    RecordBatch::try_new(Arc::new(Schema::new(schema)), arrays)
        .map_err(|e| err("INVALID_SCHEMA", e.to_string()))
}

/// Open all requested local sources as owned, typed pull-delivery iterators.
/// Admission/parsing is eager; this is not a streaming parser or whole-process RSS bound.
pub fn read_batches<'a>(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &'a AtomicBool,
) -> Result<BTreeMap<String, SourceBatches<'a>>> {
    let (rows, _) = materialize_sources(
        recipe,
        bindings,
        policy,
        cancel,
        None,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )?;
    into_batches(recipe, policy, cancel, rows)
}

fn into_batches<'a>(
    recipe: &Recipe,
    policy: &Policy,
    cancel: &'a AtomicBool,
    rows: BTreeMap<String, Vec<Row>>,
) -> Result<BTreeMap<String, SourceBatches<'a>>> {
    rows.into_iter()
        .map(|(id, rows)| {
            let source = recipe
                .sources
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| err("INVALID_SOURCE", "missing source declaration"))?;
            Ok((
                id,
                SourceBatches {
                    cancel,
                    rows: rows.into_iter(),
                    fields: source
                        .projection
                        .fields
                        .iter()
                        .map(|(n, f)| (n.clone(), f.clone()))
                        .collect(),
                    batch_rows: policy.limits.batch_rows.max(1),
                },
            ))
        })
        .collect()
}

/// Compatibility materializer for the local executor; each source crosses the
/// same typed-batch boundary before its observations are retained for evidence.
pub fn read_sources(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<BTreeMap<String, Vec<Row>>> {
    read_sources_observed(recipe, bindings, policy, cancel).map(|(rows, _)| rows)
}

/// [`read_sources`] plus what was read for each source, for the run manifest.
pub fn read_sources_observed(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<(BTreeMap<String, Vec<Row>>, BTreeMap<String, SourceRead>)> {
    read_for_run(
        recipe,
        bindings,
        policy,
        cancel,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .map(|(rows, reads, _)| (rows, reads))
}

/// The executor's read. Sources in `streamed` are checked in full but only
/// their key records are returned; [`Streams`] reads their records again
/// (docs/spec/slice-7.md, phase 3). A source in `spillable` that exceeds
/// `limits.target_bytes` is returned the same way, and [`Streams::fetch`]
/// reads the records a batch needs (phases 4 and 5).
pub(crate) fn read_for_run(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
    streamed: &BTreeSet<String>,
    spillable: &BTreeSet<String>,
    periods_only: &BTreeSet<String>,
) -> Result<(
    BTreeMap<String, Vec<Row>>,
    BTreeMap<String, SourceRead>,
    Streams,
)> {
    let mut reads = BTreeMap::new();
    let (mut rows, streams) = materialize_sources(
        recipe,
        bindings,
        policy,
        cancel,
        Some(&mut reads),
        streamed,
        spillable,
        periods_only,
    )?;
    // Key records already crossed the typed-batch boundary as whole records.
    let keyed: Vec<String> = streamed
        .iter()
        .chain(periods_only)
        .chain(streams.targets.keys())
        .cloned()
        .collect();
    let mut result: BTreeMap<String, Vec<Row>> = keyed
        .iter()
        .filter_map(|id| rows.remove_entry(id))
        .collect();
    // Each batch crosses the typed-batch boundary where it is, on workers; the
    // records are returned as they were read.
    let held: usize = rows.values().map(Vec::len).sum();
    let threads = if held > CHUNK_ROWS {
        crate::parallel::workers()
    } else {
        1
    };
    for (id, rows) in rows {
        let converted = std::time::Instant::now();
        let source = recipe
            .sources
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| err("INVALID_SOURCE", "missing source declaration"))?;
        let fields: Vec<(String, Field)> = source
            .projection
            .fields
            .iter()
            .map(|(n, f)| (n.clone(), f.clone()))
            .collect();
        crate::parallel::ordered(
            threads,
            |rows: &[Row]| {
                check_cancel(cancel)?;
                typed_columns(&fields, rows.iter()).map(drop)
            },
            |submit| {
                rows.chunks(policy.limits.batch_rows.max(1))
                    .try_for_each(submit)
            },
            |converted| converted,
        )?;
        check_cancel(cancel)?;
        if let Some(read) = reads.get_mut(&id) {
            read.conversion_us = micros(converted);
        }
        result.insert(id, rows);
    }
    Ok((result, reads, streams))
}

/// Bound validation's schema inspection (`data_checks = "none"`): open every bound
/// source under the read policy and check its structure against the declared
/// projection without decoding records. CSV: the header record. XLSX: package
/// safety preflight, the named sheet and its declared header row, read cell by cell
/// up to that row. JSON: the declared array pointer and required header pointers.
/// Record values, identities, relationships and intervals are data checks and are
/// left to `data_checks = "full"` and to every actual run.
pub fn inspect_schemas(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Result<usize> {
    inspect_schemas_with_cancel(recipe, bindings, policy, &AtomicBool::new(false))
}
/// [`inspect_schemas`] that stops with `CANCELLED` once `cancel` is set, checked
/// between source reads and while reading and preflighting source bytes.
pub fn inspect_schemas_with_cancel(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<usize> {
    let mut total = 0;
    let mut expanded = 0;
    let plan = crate::placement::plan(recipe, bindings, policy)?;
    let snapshots = sqlite_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    let json = nested_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    // Schema checks for different grains can borrow the same validated
    // root span. Keep errors in source order and check each projection.
    let mut roots = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter == "sqlite" {
            // A transfer target compares text at the source, like any pushed scan.
            let transfer_stage = plan
                .transfers
                .get(&source.id)
                .map(|t| t.pushed(Default::default()));
            sqlite::inspect_connection(
                source,
                binding,
                &snapshots[binding.path.as_os_str().as_encoded_bytes()].conn(),
                if policy.placement == Placement::RequireSource {
                    plan.reductions
                        .keys()
                        .filter(|id| {
                            bindings
                                .get(*id)
                                .is_some_and(|b| crate::placement::colocated(binding, b))
                        })
                        .find_map(|id| plan.pushed.get(id))
                        .or_else(|| plan.pushed.get(&source.id))
                        .or(transfer_stage.as_ref())
                } else {
                    None
                },
            )
            .map_err(|e| tag_source(e, &source.id).with_check("source_schema"))?;
            continue;
        }
        inspect_schema(
            source,
            binding,
            policy,
            &mut total,
            &mut expanded,
            json.get(binding.path.as_os_str().as_encoded_bytes())
                .map(|doc| {
                    &*roots
                        .entry(binding.path.as_os_str().as_encoded_bytes())
                        .or_insert_with(|| json_root(&doc.bytes))
                }),
            cancel,
            plan.pushed.get(&source.id),
        )
        .map_err(|e| tag_source(e, &source.id).with_check("source_schema"))?;
    }
    Ok(recipe.sources.len())
}

fn json_root(bytes: &[u8]) -> Result<&serde_json::value::RawValue> {
    serde_json::from_slice(bytes).map_err(|e| err("INVALID_JSON", e.to_string()))
}

fn inspect_schema(
    source: &Source,
    binding: &Binding,
    policy: &Policy,
    total: &mut usize,
    expanded: &mut usize,
    shared: Option<&Result<&serde_json::value::RawValue>>,
    cancel: &AtomicBool,
    pushed: Option<&crate::placement::Pushed>,
) -> Result<()> {
    check_text_settings(binding)?;
    let missing = |what: &str, name: &str| {
        err(
            "INVALID_PROJECTION",
            format!("declared {what} {name} is not present in the source"),
        )
    };
    match binding.adapter.as_str() {
        "sqlite" => {
            let bytes = read_bytes(binding, policy, total, None, cancel)?;
            sqlite::inspect(
                source,
                binding,
                &bytes,
                if policy.placement == Placement::RequireSource {
                    pushed
                } else {
                    None
                },
            )?;
        }
        "csv" => {
            let dialect = CsvDialect::from_binding(binding)?;
            let bytes = read_bytes(binding, policy, total, None, cancel)?;
            let mut reader = CsvRecords::new(&bytes, &dialect, policy.limits.field_bytes, cancel);
            let headers = reader
                .next_record()?
                .ok_or_else(|| err("INVALID_CSV", "CSV header record is required"))?;
            let mut seen = BTreeSet::new();
            if headers.iter().any(|h| !seen.insert(h)) {
                return Err(err("INVALID_CSV", "duplicate header"));
            }
            for field in source.projection.fields.values() {
                let path = field.path.strip_prefix('/').unwrap_or(&field.path);
                if !headers.iter().any(|h| h == path) {
                    return Err(missing("CSV column", path));
                }
            }
        }
        "xlsx" => {
            let settings = xlsx_settings(source, binding)?;
            let bytes = read_bytes(binding, policy, total, None, cancel)?;
            xlsx_preflight(&bytes, &policy.limits, expanded, cancel, None)?;
            let mut book: Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(&bytes[..]))
                .map_err(xlsx_reader_error)?;
            if !book.sheet_names().iter().any(|n| *n == settings.sheet) {
                return Err(err(
                    "INVALID_BINDING",
                    format!("declared XLSX sheet {} does not exist", settings.sheet),
                ));
            }
            let mut cells = book
                .worksheet_cells_reader(&settings.sheet)
                .map_err(xlsx_reader_error)?;
            let mut headers = BTreeSet::new();
            let mut decoded = 0usize;
            while let Some(cell) = cells.next_cell().map_err(xlsx_reader_error)? {
                decoded += 1;
                limit(
                    decoded <= policy.limits.worksheet_cells,
                    "decoded worksheet cells",
                )?;
                let (row, _) = cell.get_position();
                if row > settings.header_row {
                    break;
                }
                if row == settings.header_row {
                    match cell.get_value() {
                        calamine::DataRef::String(name) => {
                            if !headers.insert(name.clone()) {
                                return Err(err("INVALID_XLSX", "duplicate worksheet header"));
                            }
                        }
                        calamine::DataRef::SharedString(name) => {
                            if !headers.insert((*name).to_owned()) {
                                return Err(err("INVALID_XLSX", "duplicate worksheet header"));
                            }
                        }
                        _ => {}
                    }
                }
            }
            for field in source.projection.fields.values() {
                let header = field.path.strip_prefix('/').unwrap_or(&field.path);
                if !headers.contains(header) {
                    return Err(missing("XLSX column", header));
                }
            }
        }
        "json" => {
            source.projection.check_json_projection()?;
            let owned;
            let root = if let Some(result) = shared {
                result.clone()?
            } else {
                owned = read_bytes(binding, policy, total, None, cancel)?;
                json_preflight(&owned, &policy.limits, cancel)?;
                json_root(&owned)?
            };
            if let Some(array) = &source.projection.array {
                if !raw_json_lookup(root, array)?
                    .is_some_and(|v| v.get().trim_start().starts_with('['))
                {
                    return Err(missing("JSON array", array));
                }
            }
            // Header fields (and every field of a whole-document projection) live at
            // document level; per-record fields are data and are not scanned here.
            for field in source.projection.fields.values() {
                if (field.header || source.projection.array.is_none())
                    && !field.nullable
                    && raw_json_lookup(root, &field.path)?.is_none_or(|v| v.get().trim() == "null")
                {
                    return Err(missing("JSON field", &field.path));
                }
            }
        }
        other => {
            return Err(err(
                "UNSUPPORTED_ADAPTER",
                format!("unsupported source adapter {other}"),
            ));
        }
    }
    Ok(())
}

/// A spilled record read again must be the record the first read stored
/// (docs/spec/slice-7.md, phase 4 clause 5). A source changed on disk is never
/// seen, so these tests damage the run's own store to reach the guard.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    /// A full disk or exhausted quota while spilling names the directory
    /// under its own code; any other failure keeps the generic one.
    #[test]
    fn spill_space_failures_name_the_directory() {
        let directory = std::path::Path::new("/data/spill");
        for errno in [libc::ENOSPC, libc::EDQUOT] {
            let e = spill_write_error(&std::io::Error::from_raw_os_error(errno), directory);
            assert_eq!(e.code, "SPILL_NO_SPACE");
            assert!(e.message.contains("/data/spill"), "{}", e.message);
            let completed = e.completed();
            assert_eq!(completed.check.as_deref(), Some("budget"));
            assert!(completed.remediation.unwrap().contains("spill_directory"));
        }
        let e = spill_write_error(&std::io::Error::from_raw_os_error(libc::EIO), directory);
        assert_eq!(e.code, "RESOURCE_LIMIT");
        assert!(
            e.message
                .starts_with("temporary file for a source over limits.target_bytes: ")
        );
    }

    #[test]
    fn csv_parts_read_the_records_of_one_pass() {
        let dialect = CsvDialect {
            delimiter: b',',
            quote: b'"',
            nulls: Vec::new(),
        };
        let cancel = AtomicBool::new(false);
        let records = |bytes: &[u8]| {
            let mut reader = CsvRecords {
                bytes,
                pos: 0,
                dialect: &dialect,
                field_bytes: 100,
                cancel: &cancel,
                next_check: 0,
            };
            std::iter::from_fn(move || reader.next_record().unwrap())
                .map(|record| record.into_iter().map(Cow::into_owned).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        };
        // Quoted line endings and quotes fall on either side of a part's end,
        // and the last record has no line ending of its own.
        let mut data = String::new();
        for i in 0..3 * CHUNK_ROWS + 7 {
            match i % 3 {
                0 => data.push_str(&format!("{i},\"a\nb\r\n\"\"c\"\r\n")),
                1 => data.push_str(&format!("{i},\u{feff}plain\n")),
                _ => data.push_str(&format!("\"{i}\n\",\n")),
            }
        }
        data.push_str("last,\"x\"");
        let parts = csv_parts(data.as_bytes(), b'"', &cancel).unwrap();
        assert_eq!(parts.len(), 4);
        let mut read = Vec::new();
        for part in parts {
            assert_eq!(part.first, read.len());
            let found = records(&data.as_bytes()[part.bytes]);
            assert_eq!(found.len(), part.records);
            read.extend(found);
        }
        assert_eq!(read, records(data.as_bytes()));
    }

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

    fn decimal_field() -> Field {
        Field {
            path: "amt".into(),
            data_type: Type::Decimal,
            nullable: false,
            header: false,
        }
    }

    fn decimal_cell(text: &str) -> Result<Value> {
        value_from_text(Some(text), "amt", &decimal_field())
    }

    fn decimal_text(text: &str) -> String {
        match decimal_cell(text).unwrap() {
            Value::Decimal { value } => value,
            other => panic!("expected decimal, got {other:?}"),
        }
    }

    #[test]
    fn exponent_decimal_rejects_doubled_or_mixed_signs() {
        let plain = decimal_cell("+-5").unwrap_err();
        for text in ["+-5e0", "+-1.5E2", "--5e0", "-+5e0", "++5e0", "-+1.5e-2"] {
            let error = decimal_cell(text).unwrap_err();
            assert_eq!(error.code, plain.code, "{text}: {error:?}");
            assert!(error.message.contains("amt"), "{text}: {error:?}");
            assert!(!error.message.contains(text), "{text}: {error:?}");
            assert!(expand_decimal(text, "amt").is_err(), "{text}");
        }
    }

    #[test]
    fn exponent_decimal_keeps_single_sign_values() {
        assert_eq!(expand_decimal("-1.5e2", "amt").unwrap(), "-150");
        assert_eq!(expand_decimal("+1.5e2", "amt").unwrap(), "150");
        assert_eq!(expand_decimal("1e-3", "amt").unwrap(), "0.001");
        assert_eq!(expand_decimal("12.5", "amt").unwrap(), "12.5");
        assert_eq!(decimal_text("-1.5e2"), "-150");
        assert_eq!(decimal_text("+1.5e2"), "150");
        assert_eq!(decimal_text("1e-3"), "0.001");
        assert_eq!(decimal_text("-2.50E-1"), "-0.250");
        assert_eq!(
            decimal_cell("1e-60").unwrap_err().code,
            "PRECISION_OVERFLOW"
        );
    }

    #[test]
    fn exponent_decimal_zero_is_zero_at_any_exponent() {
        for text in [
            "0e-60",
            "0E-60",
            "0.000e-100",
            "-0e-60",
            "+0e-60",
            "0e60",
            "00.0e-1024",
        ] {
            assert_eq!(decimal_text(text), decimal_text("0"), "{text}");
        }
    }

    #[test]
    fn exponent_decimal_preserves_precision_and_scale_boundaries() {
        for (text, expected) in [
            ("-000.00", "0.00"),
            ("-0012.30e-1", "-1.230"),
            ("000.00120e+2", "0.120"),
            ("0.00000120e7", "12.0"),
        ] {
            assert_eq!(decimal_text(text), expected, "{text}");
        }
        assert_eq!(decimal_text("1e37"), format!("1{}", "0".repeat(37)));
        assert_eq!(decimal_text("1e-38"), format!("0.{}1", "0".repeat(37)));
        for text in ["1e38", "1e-39", "0e1025", "0e-1025"] {
            assert_eq!(decimal_cell(text).unwrap_err().code, "PRECISION_OVERFLOW");
        }
        for text in ["0.e-60", "0.0.0e-60", "0e--60", "+-0e1025"] {
            assert_eq!(decimal_cell(text).unwrap_err().code, "INVALID_DECIMAL");
        }
    }

    /// Exact round-1 (`3670217`) reference used by the differential parity test.
    fn reference_normalize_decimal<'a>(
        text: &'a str,
        field_name: &str,
        max_precision: Option<usize>,
    ) -> Result<Cow<'a, str>> {
        let (negative, unsigned) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let (integer, tail) = split_decimal_digits(unsigned);
        let (fraction, tail) = match tail.strip_prefix('.') {
            Some(tail) => {
                let (fraction, tail) = split_decimal_digits(tail);
                (Some(fraction), tail)
            }
            None => (None, tail),
        };
        let exponent_at = tail.bytes().position(|b| matches!(b, b'e' | b'E'));
        let invalid_mantissa = || {
            let cause = if exponent_at.is_some() {
                "invalid exponent mantissa"
            } else {
                "malformed decimal"
            };
            err("INVALID_DECIMAL", format!("field {field_name}: {cause}"))
        };
        if integer.is_empty() && matches!(unsigned.as_bytes().first(), Some(b'+' | b'-')) {
            return Err(invalid_mantissa());
        }
        let shift = if let Some(at) = exponent_at {
            let shift = tail[at + 1..].parse::<i32>().map_err(|_| {
                err(
                    "INVALID_DECIMAL",
                    format!("field {field_name}: invalid exponent"),
                )
            })?;
            if shift.unsigned_abs() > 1024 {
                return Err(err(
                    "PRECISION_OVERFLOW",
                    format!("field {field_name}: decimal exponent exceeds representable range"),
                ));
            }
            shift as isize
        } else {
            0
        };
        if integer.is_empty()
            || fraction == Some("")
            || (!tail.is_empty() && exponent_at != Some(0))
        {
            return Err(invalid_mantissa());
        }
        let fraction = fraction.unwrap_or("");
        let significant_integer = integer.trim_start_matches('0');
        let significant_fraction = if significant_integer.is_empty() {
            fraction.trim_start_matches('0')
        } else {
            fraction
        };
        let digits = significant_integer.len() + significant_fraction.len();
        if digits == 0 && exponent_at.is_some() {
            return Ok(Cow::Borrowed("0"));
        }
        let scale = fraction.len().saturating_add_signed(-shift);
        let trailing_zeros = (shift.max(0) as usize).saturating_sub(fraction.len());
        let digits = digits + trailing_zeros;
        if let Some(max) = max_precision {
            let cause = if scale > max {
                Some("decimal scale exceeds maximum of 38")
            } else if digits > max {
                Some("decimal exceeds maximum precision of 38 digits")
            } else {
                None
            };
            if let Some(cause) = cause {
                return Err(err(
                    "PRECISION_OVERFLOW",
                    format!("field {field_name}: {cause}"),
                ));
            }
        }
        if shift == 0 {
            let leading_zeros = integer.len() - significant_integer.len().max(1);
            if !negative || digits == 0 {
                return Ok(Cow::Borrowed(
                    &unsigned[leading_zeros..unsigned.len() - tail.len()],
                ));
            }
            if leading_zeros == 0 {
                return Ok(Cow::Borrowed(&text[..text.len() - tail.len()]));
            }
        }
        let mut fixed = String::with_capacity(
            digits.max(scale + 1) + usize::from(negative) + usize::from(scale > 0),
        );
        if negative {
            fixed.push('-');
        }
        if scale == 0 {
            fixed.push_str(significant_integer);
            fixed.push_str(significant_fraction);
            fixed.extend(std::iter::repeat_n('0', trailing_zeros));
        } else if digits <= scale {
            fixed.push_str("0.");
            fixed.extend(std::iter::repeat_n('0', scale - digits));
            fixed.push_str(significant_integer);
            fixed.push_str(significant_fraction);
        } else {
            let point = digits - scale;
            if point < significant_integer.len() {
                let (whole, rest) = significant_integer.split_at(point);
                fixed.push_str(whole);
                fixed.push('.');
                fixed.push_str(rest);
                fixed.push_str(significant_fraction);
            } else {
                let (rest, fractional) =
                    significant_fraction.split_at(point - significant_integer.len());
                fixed.push_str(significant_integer);
                fixed.push_str(rest);
                fixed.push('.');
                fixed.push_str(fractional);
            }
        }
        Ok(Cow::Owned(fixed))
    }

    #[test]
    fn exponent_decimal_matches_round1_reference() {
        let field = decimal_field();
        let int38 = "12345678901234567890123456789012345678";
        let int39 = "123456789012345678901234567890123456789";
        let zeros40_1 = format!("{}1", "0".repeat(40));
        let frac38 = format!(".{}", "0".repeat(38));
        let frac39 = format!(".{}", "0".repeat(39));
        let frac38_1 = format!(".{}1", "0".repeat(37));

        let check = |text: &str| {
            let actual_bounded = value_from_text(Some(text), "amt", &field).map(|v| match v {
                Value::Decimal { value } => value,
                other => panic!("unexpected value {other:?}"),
            });
            let expected_bounded =
                reference_normalize_decimal(text, "amt", Some(usize::from(MAX_PRECISION)))
                    .map(Cow::into_owned);
            match (actual_bounded, expected_bounded) {
                (Ok(a), Ok(e)) => assert_eq!(a, e, "bounded Ok mismatch for {text:?}"),
                (Err(a), Err(e)) => {
                    assert_eq!(a.code, e.code, "bounded Err code mismatch for {text:?}");
                    // A run names the format it expects, and not which part is malformed.
                    if e.code != "INVALID_DECIMAL" {
                        assert_eq!(
                            a.message, e.message,
                            "bounded Err message mismatch for {text:?}"
                        );
                    }
                }
                (a, e) => panic!("bounded outcome mismatch for {text:?}: {a:?} vs {e:?}"),
            }

            let actual_open = expand_decimal(text, "amt");
            let expected_open = reference_normalize_decimal(text, "amt", None);
            match (actual_open, expected_open) {
                (Ok(a), Ok(e)) => {
                    assert_eq!(a.as_ref(), e.as_ref(), "open Ok mismatch for {text:?}")
                }
                (Err(a), Err(e)) => {
                    assert_eq!(a.code, e.code, "open Err code mismatch for {text:?}");
                    assert_eq!(
                        a.message, e.message,
                        "open Err message mismatch for {text:?}"
                    );
                }
                (a, e) => panic!("open outcome mismatch for {text:?}: {a:?} vs {e:?}"),
            }
        };

        let signs = ["", "+", "-", "++", "--", "+-", "-+", " ", "x", "€"];
        let ints = [
            "",
            "0",
            "00",
            "000",
            "1",
            "01",
            "0012",
            "12345",
            "0000000123456789",
            int38,
            int39,
            zeros40_1.as_str(),
            "1x",
        ];
        let fracs = [
            "",
            ".",
            ".0",
            ".00",
            ".05",
            ".00120",
            ".34",
            frac38.as_str(),
            frac39.as_str(),
            frac38_1.as_str(),
            ".1.2",
            ".x",
        ];
        let exps = [
            "",
            "e",
            "E",
            "e+",
            "e-",
            "e0",
            "E-0",
            "e+0",
            "e1",
            "e-1",
            "e2",
            "e-2",
            "e-4",
            "e+4",
            "e-10",
            "e+10",
            "e-27",
            "e+30",
            "e37",
            "e38",
            "e-38",
            "e-39",
            "e-60",
            "e60",
            "e000000001024",
            "e-1024",
            "e1024",
            "e1025",
            "e-1025",
            "e2000",
            "e-2147483648",
            "e-2147483649",
            "e2147483647",
            "e2147483648",
            "e99999999999",
            "e--5",
            "e+-5",
            "e1x",
            "e2000x",
            "e1e2",
            "x",
            "xe5",
            "xe2000",
            "€",
            "€e2000",
        ];

        // Full cross-product on representative subsets plus targeted boundary shapes.
        let mut buf = String::new();
        for &s in &signs {
            for &i in &ints[..8] {
                for &f in &fracs[..7] {
                    for &e in &exps[..14] {
                        buf.clear();
                        buf.push_str(s);
                        buf.push_str(i);
                        buf.push_str(f);
                        buf.push_str(e);
                        check(&buf);
                    }
                }
            }
        }
        for &s in &["", "+", "-", "+-", "--", "x", "€"] {
            for &i in &ints {
                for &f in &[
                    "",
                    ".",
                    ".0",
                    ".00120",
                    frac38.as_str(),
                    frac39.as_str(),
                    frac38_1.as_str(),
                    ".1.2",
                ] {
                    for &e in &exps {
                        buf.clear();
                        buf.push_str(s);
                        buf.push_str(i);
                        buf.push_str(f);
                        buf.push_str(e);
                        check(&buf);
                    }
                }
            }
        }
        for f in [
            0.0f64,
            -0.0,
            1.0,
            -12.34,
            1e-308,
            5e-324,
            f64::MIN_POSITIVE,
            f64::MAX,
            1e20,
            -1e-20,
        ] {
            check(&f.to_string());
        }
        // Lengths 1..=65 plus long exponents to exercise SWAR, inline copy, and fallback thresholds.
        let long_digits = "1234567890".repeat(7);
        for n in 1..=65usize {
            check(&long_digits[..n]);
            check(&format!("-{}", &long_digits[..n]));
            check(&format!("-00{}", &long_digits[..n]));
            check(&format!("0.{}", &long_digits[..n]));
            check(&format!("-0.{}", &long_digits[..n]));
            check(&format!("1.{}e+{}", &long_digits[..n.min(12)], n));
            check(&format!("-1.{}e-{}", &long_digits[..n.min(12)], n));
            check(&format!(
                "{}.{}e-{}",
                &long_digits[..n.min(12)],
                &long_digits[..n.min(12)],
                n
            ));
        }
        // Representative shapes from the council benchmarks.
        for i in 0..200u64 {
            check(&format!("{}.{:02}", i * 37 % 100_000, i % 100));
            check(&format!("-{}.{}e{}", i % 1000, i % 97, (i % 9) as i64 - 4));
            check(&format!("-{:06}.{:04}", i % 100_000, i % 10_000));
            check(&format!("{}{:018}", 12345678901234567890u128, i));
            check(&format!("{}.{}e-{}", i % 1000, i % 97, 10 + i % 25));
            check(&format!("-12.34e-{}", 10 + i % 17));
            check(&format!("1.2300e+{}", 10 + i % 20));
        }
        // Also verify no error message leaks the offending input value.
        for bad in [
            "+-5e2000",
            "1.e1025",
            "x5e2000",
            "12.34e99999999999",
            "0.0.0e-60",
            "1e-60",
        ] {
            let err = decimal_cell(bad).unwrap_err();
            assert!(err.message.contains("amt"), "{bad}: {err:?}");
            assert!(!err.message.contains(bad), "{bad}: {err:?}");
        }
    }

    #[test]
    #[ignore]
    fn council_bench_decimal_extra() {
        let field = decimal_field();
        let mut mixed = Vec::new();
        let mut exps = Vec::new();
        for i in 0..100_000u64 {
            mixed.push(format!("-{:06}.{:04}", i % 100_000, i % 10_000));
            mixed.push(format!("{}{:018}", 12345678901234567890u128, i));
            mixed.push(format!("{}.{}e-{}", i % 1000, i % 97, 10 + i % 25));
            mixed.push(["0.00", "-0", "0e-5"][(i % 3) as usize].to_string());
            exps.push("-12.34e-27".to_string());
            exps.push("1.2300e+30".to_string());
            exps.push(format!("-12.34e-{}", 10 + i % 17));
            exps.push(format!("1.2300e+{}", 10 + i % 20));
        }
        for (name, inputs) in [("mixed_shapes", &mixed), ("long_exponents", &exps)] {
            for _ in 0..2 {
                let start = std::time::Instant::now();
                let mut checksum = 0usize;
                for text in inputs.iter() {
                    if let Ok(Value::Decimal { value }) = value_from_text(Some(text), "amt", &field)
                    {
                        checksum += value.len();
                    }
                }
                println!(
                    "COUNCIL_BENCH {name} {} cells {:.3} ms (checksum {checksum})",
                    inputs.len(),
                    start.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }

    /// Timing harness for the decimal text path: `cargo test --release --lib
    /// council_bench_decimal_text -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn council_bench_decimal_text() {
        let field = decimal_field();
        let mut inputs = Vec::new();
        for i in 0..200_000u64 {
            inputs.push(format!("{}.{:02}", i * 37 % 100_000, i % 100));
            inputs.push(format!("-{}.{}e{}", i % 1000, i % 97, (i % 9) as i64 - 4));
        }
        for _ in 0..2 {
            let start = std::time::Instant::now();
            let mut checksum = 0usize;
            for text in &inputs {
                if let Ok(Value::Decimal { value }) = value_from_text(Some(text), "amt", &field) {
                    checksum += value.len();
                }
            }
            println!(
                "COUNCIL_BENCH decimal_text {} cells {:.3} ms (checksum {checksum})",
                inputs.len(),
                start.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    const ORDERS: &str = "order_no,cust\nO1,C1\nO2,C2\nO3,C3\n";
    const CUSTOMERS: &str = "CustNo,SalesArea\nC1,North\nC2,South\nC3,East\n";

    /// Orders reach customers through a to-one relationship; customers spill.
    fn spilled_customers(
        adapter: &str,
        placement: Placement,
    ) -> (tempfile::TempDir, Vec<Row>, Streams) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("orders.csv"), ORDERS).unwrap();
        let customers = if adapter == "sqlite" {
            let path = root.join("crm.db");
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT);
                     INSERT INTO customers VALUES ('C1','North'),('C2','South'),('C3','East');",
                )
                .unwrap();
            path
        } else {
            let path = root.join("customers.csv");
            std::fs::write(&path, CUSTOMERS).unwrap();
            path
        };
        let column = |p: &str| serde_json::json!({"path":p,"data_type":{"kind":"string"}});
        let recipe: Recipe = serde_json::from_value(serde_json::json!({
            "format_version":"0.1", "name":"orders",
            "sources":[
                {"id":"orders","identity":["order_no"],"grain":["order_no"],"projection":{"fields":{
                    "order_no":column("order_no"),"cust":column("cust")}}},
                {"id":"customers","identity":["CustNo"],"grain":["CustNo"],"projection":{"fields":{
                    "CustNo":column("CustNo"),"SalesArea":column("SalesArea")}}}],
            "relationships":[{"id":"customer","from":"orders","to":"customers",
                "from_keys":["cust"],"to_keys":["CustNo"],"cardinality":"many_to_one"}],
            "outputs":[{"id":"orders_out","anchor":"orders","columns":[
                {"name":"area","expr":{"op":"field","source":"customers","field":"SalesArea","path":["customer"]}}
            ]}]
        }))
        .unwrap();
        let mut bindings = Bindings::new();
        bindings.insert(
            "orders".into(),
            Binding {
                path: root.join("orders.csv"),
                adapter: "csv".into(),
                settings: BTreeMap::new(),
            },
        );
        bindings.insert(
            "customers".into(),
            Binding {
                path: customers,
                adapter: adapter.into(),
                settings: if adapter == "sqlite" {
                    BTreeMap::from([("table".into(), serde_json::json!("customers"))])
                } else {
                    BTreeMap::new()
                },
            },
        );
        let mut policy = Policy {
            allowed_read_roots: vec![root.clone()],
            allowed_output_roots: vec![root],
            limits: Limits::default(),
            diagnostic_values: false,
            placement,
            transfers: Transfers::None,
            evidence: Evidence::Full,
            spill_directory: None,
        };
        policy.limits.target_bytes = 0;
        let (mut rows, _, streams) = read_for_run(
            &recipe,
            &bindings,
            &policy,
            &AtomicBool::new(false),
            &BTreeSet::new(),
            &BTreeSet::from(["customers".to_string()]),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(streams.spilled("customers"));
        let keys = rows.remove("customers").unwrap();
        assert_eq!(keys.len(), 3);
        (dir, keys, streams)
    }

    fn file_store(streams: &mut Streams) -> (&File, &mut Vec<u64>) {
        match &mut streams.targets.get_mut("customers").unwrap().store {
            Store::File { file, offsets } => (file, offsets),
            Store::Snapshot => panic!("customers was not spilled to a file"),
        }
    }

    fn assert_changed(result: Result<Vec<Row>>) {
        match result {
            Err(error) => {
                assert_eq!(error.code, "SOURCE_CHANGED", "{}", error.message);
                assert_eq!(error.subject.as_deref(), Some("source:customers"));
            }
            Ok(rows) => panic!("a changed record was read again: {rows:?}"),
        }
    }

    #[test]
    fn an_undamaged_spilled_record_reads_again() {
        let (_dir, keys, streams) = spilled_customers("csv", Placement::Local);
        let rows = streams
            .fetch("customers", &keys, &[0, 2], None, &AtomicBool::new(false))
            .unwrap();
        let locations: Vec<_> = rows.iter().map(|r| r.reference.location.clone()).collect();
        assert_eq!(
            locations,
            [&keys[0], &keys[2]].map(|k| k.reference.location.clone())
        );
    }

    #[test]
    fn a_spilled_record_that_no_longer_decodes_is_a_changed_source() {
        let (_dir, keys, mut streams) = spilled_customers("csv", Placement::Local);
        let (file, offsets) = file_store(&mut streams);
        let start = offsets[1];
        file.write_all_at(b"\xff\xff\xff", start).unwrap();
        assert_changed(streams.fetch("customers", &keys, &[1], None, &AtomicBool::new(false)));
    }

    #[test]
    fn a_spilled_record_decode_error_does_not_echo_the_value() {
        let (_dir, keys, mut streams) = spilled_customers("csv", Placement::Local);
        let (file, offsets) = file_store(&mut streams);
        file.write_all_at(br#""SECRET-SPILL""#, offsets[1]).unwrap();
        let error = streams
            .fetch("customers", &keys, &[1], None, &AtomicBool::new(false))
            .unwrap_err();
        assert_eq!(error.code, "SOURCE_CHANGED");
        assert!(error.message.contains("invalid record format"));
        assert!(!error.message.contains("SECRET-SPILL"));
    }

    #[test]
    fn a_spilled_record_at_another_position_is_a_changed_source() {
        let (_dir, keys, mut streams) = spilled_customers("csv", Placement::Local);
        let (_, offsets) = file_store(&mut streams);
        // Record 0's span now holds record 1, which decodes but is elsewhere.
        offsets.remove(0);
        let projection = streams.spill_projection("customers", |_| false).unwrap();
        for projection in [None, Some(&projection)] {
            assert_changed(streams.fetch(
                "customers",
                &keys,
                &[0],
                projection,
                &AtomicBool::new(false),
            ));
        }
    }

    #[test]
    fn a_snapshot_record_no_longer_found_is_a_changed_source() {
        let (dir, keys, mut streams) = spilled_customers("sqlite", Placement::PreferSource);
        assert!(matches!(
            streams.targets["customers"].store,
            Store::Snapshot
        ));
        let smaller = dir.path().join("smaller.db");
        rusqlite::Connection::open(&smaller)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT);
                 INSERT INTO customers VALUES ('C1','North');",
            )
            .unwrap();
        let bytes = std::fs::read(&smaller).unwrap();
        for snapshot in streams.snapshots.values_mut() {
            snapshot.conn = sqlite::open(&bytes).unwrap().into();
        }
        assert_changed(streams.fetch("customers", &keys, &[1, 2], None, &AtomicBool::new(false)));
    }
}
