//! Open and read a bound file: only below an allowed root, never through a symlink,
//! and never more bytes than the limits allow.
use super::{budgets::limit, check_cancel, err, io_error};
use crate::model::*;
use std::fs::File;
use std::io::Read;
use std::panic::resume_unwind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

/// How much of a file is read at a time, between looks at whether the run was cancelled.
const READ_BYTES: usize = 1 << 20;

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

/// The root that names `file` itself, as written. A run without a policy allows each of its
/// files this way, so finding it first keeps opening many files from resolving the path of
/// every other one on disk.
pub(crate) fn own_root<'r>(
    roots: &'r [std::path::PathBuf],
    file: &Path,
) -> Option<&'r std::path::PathBuf> {
    roots
        .iter()
        .find(|root| root.as_os_str() == file.as_os_str())
}

/// The allowed roots in the order they are tried for `file`: its own, then all as listed.
fn roots_for<'r>(
    roots: &'r [std::path::PathBuf],
    file: &Path,
) -> impl Iterator<Item = &'r std::path::PathBuf> {
    own_root(roots, file).into_iter().chain(roots)
}

/// Open below an approved root without following any path-component symlink.
#[cfg(unix)]
pub(super) fn open_permitted(path: &Path, roots: &[std::path::PathBuf]) -> Result<File> {
    let file = open_handle(path, roots, libc::O_RDONLY | libc::O_NONBLOCK)?;
    if !file.metadata().map_err(io_error)?.is_file() {
        return Err(err("SOURCE_ACCESS", "source must be a regular file"));
    }
    Ok(file)
}

/// Pin the authorized socket so replacing the path cannot redirect a connection.
#[cfg(target_os = "linux")]
pub(super) fn open_socket(path: &Path, roots: &[std::path::PathBuf]) -> Result<File> {
    use std::os::unix::fs::FileTypeExt;
    let socket = open_handle(path, roots, libc::O_PATH)?;
    let kind = socket.metadata().map_err(io_error)?.file_type();
    if kind.is_symlink() {
        return Err(err("POLICY_DENIED", "source path contains symlink"));
    }
    if !kind.is_socket() {
        return Err(err(
            "SOURCE_ACCESS",
            "PostgreSQL source must be a Unix socket",
        ));
    }
    Ok(socket)
}

#[cfg(unix)]
fn open_handle(
    path: &Path,
    roots: &[std::path::PathBuf],
    final_flags: libc::c_int,
) -> Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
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
    for root in roots_for(roots, &absolute) {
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
            let flags = libc::O_CLOEXEC
                | libc::O_NOFOLLOW
                | if index + 1 < parts.len() {
                    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_DIRECTORY
                } else {
                    final_flags
                };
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
pub(super) fn open_permitted(path: &Path, roots: &[std::path::PathBuf]) -> Result<File> {
    use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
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
    for root in roots_for(roots, &absolute) {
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

/// The bytes of one input, with what identifies them.
#[derive(Clone)]
pub(super) struct Input {
    pub(super) bytes: Arc<Vec<u8>>,
    /// SHA-256 of `bytes`.
    pub(super) fingerprint: String,
    /// The version identifiers supplied by an object store.
    pub(super) object_version: Option<serde_json::Value>,
}

/// The cloud inputs already opened by the fast readers, retained for a diagnostic retry.
#[derive(Default)]
pub(super) struct CloudInputs(Mutex<CloudReads>);

#[derive(Default)]
struct CloudReads {
    files: std::collections::BTreeMap<PathBuf, CloudRead>,
    total: usize,
}

pub(super) fn cloud_uri(file: &SourceFile) -> Option<&str> {
    file.path()?
        .to_str()
        .filter(|uri| super::cloud_auth::is_cloud_uri_str(uri))
}

/// What reading a cloud input gave.
#[derive(Clone)]
pub(super) struct CloudRead {
    pub(super) input: Result<Input>,
    /// How many bytes count toward the limit on all input, also of one that failed.
    pub(super) counts: usize,
    /// Whether whoever asks for the input next gets the same bytes.
    pub(super) is_kept: bool,
}

impl CloudInputs {
    /// Read an input that may be read by several sources, as though it were the only one.
    pub(super) fn open(
        &self,
        file: &SourceFile,
        policy: &Policy,
        cancel: &AtomicBool,
    ) -> CloudRead {
        let held = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = held().files.get(file.name()).cloned();
        if let Some(kept) = kept {
            return kept;
        }
        let mut counts = 0;
        let input = read_bytes_observed(file, policy, &mut counts, cancel);
        let mut cache = held();
        if let Some(kept) = cache.files.get(file.name()) {
            return kept.clone();
        }
        let size = input.as_ref().map_or(0, |input| input.bytes.len());
        let is_kept = match &input {
            Ok(_) => cache.total.saturating_add(size) <= policy.limits.input_bytes,
            Err(error) => !matches!(error.code.as_str(), "RESOURCE_LIMIT" | "CANCELLED"),
        };
        let read = CloudRead {
            input,
            counts,
            is_kept,
        };
        if is_kept {
            cache.total += size;
            cache.files.insert(file.name().clone(), read.clone());
        }
        read
    }

    pub(super) fn read(
        &self,
        file: &SourceFile,
        policy: &Policy,
        total: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<Input> {
        check_cancel(cancel)?;
        if cloud_uri(file).is_some() {
            let cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(kept) = cache.files.get(file.name()) {
                let input = kept.input.clone()?;
                *total = total.saturating_add(input.bytes.len());
                limit(
                    *total <= policy.limits.input_bytes,
                    "aggregate encoded input bytes",
                )?;
                return Ok(input);
            }
        }
        read_bytes_observed(file, policy, total, cancel)
    }

    /// Keep only the objects that may still be needed by the ordered readers.
    pub(super) fn keep(&self, needed: &std::collections::BTreeSet<&PathBuf>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .files
            .retain(|file, _| needed.contains(file));
    }
}

/// The bytes of one input, for a caller that needs no fingerprint.
pub(super) fn read_bytes(
    file: &SourceFile,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<Arc<Vec<u8>>> {
    read_input(file, policy, total, cancel).map(|(bytes, _)| bytes)
}

/// Read an input, and take its fingerprint. That of a document in memory was taken when it
/// was bound.
pub(super) fn read_bytes_observed(
    file: &SourceFile,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<Input> {
    let (bytes, object_version) = read_input(file, policy, total, cancel)?;
    let fingerprint = match file {
        SourceFile::Document(document) => document.fingerprint().to_owned(),
        SourceFile::Path(_) => crate::digest::sha256_hex(&bytes),
    };
    Ok(Input {
        bytes,
        fingerprint,
        object_version,
    })
}

/// The bytes of an input and its object version. Contents held in memory are shared, not
/// copied, and count toward the same limits as a file's.
fn read_input(
    file: &SourceFile,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<(Arc<Vec<u8>>, Option<serde_json::Value>)> {
    let document = match file {
        SourceFile::Path(path) => {
            return read_path(path, policy, total, cancel)
                .map(|(bytes, version)| (Arc::new(bytes), version));
        }
        SourceFile::Document(document) => document,
    };
    check_cancel(cancel)?;
    let size = document.bytes().len();
    limit(size <= policy.limits.file_bytes, "encoded file bytes")?;
    *total = total.saturating_add(size);
    let aggregate = "aggregate encoded input bytes";
    limit(*total <= policy.limits.input_bytes, aggregate)?;
    Ok((Arc::clone(document.bytes()), None))
}

fn read_path(
    path: &Path,
    policy: &Policy,
    total: &mut usize,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, Option<serde_json::Value>)> {
    if let Some(uri) = path
        .to_str()
        .filter(|uri| super::cloud_auth::is_cloud_uri_str(uri))
    {
        return super::cloud_store::read_cloud_bytes(uri, policy, total, cancel).map(|object| {
            let version = serde_json::json!({"etag": object.etag, "version": object.version});
            (object.bytes, Some(version))
        });
    }
    let mut file = open_permitted(path, &policy.allowed_read_roots)?;
    let before = file.metadata().map_err(io_error)?;
    limit(
        before.len() <= policy.limits.file_bytes as u64,
        "encoded file bytes",
    )?;
    // Grown as it is read, the buffer would end up to twice the size of the file.
    let mut bytes = Vec::with_capacity(before.len() as usize);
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
        bytes.extend_from_slice(&chunk[..n]);
    }
    unchanged(&file, &before)?;
    Ok((bytes, None))
}

/// Fail when a file that was read is not as it was `before`.
fn unchanged(file: &File, before: &std::fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    let signature = |file: &std::fs::Metadata| {
        use std::os::unix::fs::MetadataExt;
        (
            file.len(),
            file.mtime(),
            file.mtime_nsec(),
            file.ctime(),
            file.ctime_nsec(),
        )
    };
    #[cfg(windows)]
    let signature = |file: &std::fs::Metadata| {
        use std::os::windows::fs::MetadataExt;
        (file.file_size(), file.last_write_time())
    };
    if signature(before) == signature(&file.metadata().map_err(io_error)?) {
        return Ok(());
    }
    Err(err(
        "SOURCE_CHANGED",
        "source changed while reading; materialization is not certified",
    ))
}

/// Read a large local file on up to `threads` threads, under the checks of every other read.
/// Gives its bytes, with `padding` zeros after them, and its size.
pub(super) fn read_large(
    path: &Path,
    policy: &Policy,
    padding: usize,
    cancel: &AtomicBool,
    threads: usize,
) -> Result<(Vec<u8>, usize)> {
    let file = open_permitted(path, &policy.allowed_read_roots)?;
    let before = file.metadata().map_err(io_error)?;
    limit(
        before.len() <= policy.limits.file_bytes as u64,
        "encoded file bytes",
    )?;
    let size = before.len() as usize;
    let ended = |cause: &std::io::Error| cause.kind() == std::io::ErrorKind::UnexpectedEof;
    // The system gives such memory as zeros, and a thread that writes to it first takes the
    // time that this takes.
    let mut buffer = vec![0; size + padding];
    let pieces = buffer[..size].chunks_mut(READ_BYTES);
    let pieces = Mutex::new((0..).step_by(READ_BYTES).zip(pieces));
    let next = || {
        let mut pieces = pieces.lock().unwrap_or_else(PoisonError::into_inner);
        pieces.next()
    };
    // Whether the file has as many bytes as the system says.
    let read = || -> Result<bool> {
        while let Some((at, piece)) = next() {
            check_cancel(cancel)?;
            match read_exact_at(&file, piece, at) {
                Err(cause) if ended(&cause) => return Ok(false),
                read => read.map_err(io_error)?,
            }
        }
        Ok(true)
    };
    let is_whole = std::thread::scope(|scope| {
        let others = (1..threads).map_while(|_| crate::parallel::spawn(scope, read));
        let others: Vec<_> = others.collect();
        let own = read();
        others.into_iter().fold(own, |all, thread| {
            let read = thread.join().unwrap_or_else(|panic| resume_unwind(panic));
            Ok(all? & read?)
        })
    })?;
    let ends = match read_exact_at(&file, &mut [0], before.len()) {
        Err(cause) if ended(&cause) => true,
        read => read.map(|()| false).map_err(io_error)?,
    };
    unchanged(&file, &before)?;
    if is_whole && ends {
        return Ok((buffer, size));
    }
    // The system does not know its size.
    let size = read_into(path, policy, padding, cancel, (&mut buffer, 0))?;
    buffer.truncate(size + padding);
    Ok((buffer, size))
}

/// Read a local file into `buffer` from `start` on, under the checks of every other read,
/// and give its size. `padding` zeros follow its bytes, and then whatever the buffer had. A
/// buffer used for one file after another costs no new memory for each.
pub(super) fn read_into(
    path: &Path,
    policy: &Policy,
    padding: usize,
    cancel: &AtomicBool,
    (buffer, start): (&mut Vec<u8>, usize),
) -> Result<usize> {
    let mut file = open_permitted(path, &policy.allowed_read_roots)?;
    let before = file.metadata().map_err(io_error)?;
    limit(
        before.len() <= policy.limits.file_bytes as u64,
        "encoded file bytes",
    )?;
    let mut end = start;
    // One byte more than the file has shows that it ends there. The system does not know the
    // size of every file, so there can be more.
    let mut room = start + before.len() as usize + padding.max(1);
    loop {
        check_cancel(cancel)?;
        if end == room {
            room += READ_BYTES;
        }
        if buffer.len() < room {
            buffer.resize(room, 0);
        }
        let to = room.min(end + READ_BYTES);
        match file.read(&mut buffer[end..to]).map_err(io_error)? {
            0 => break,
            read => end += read,
        }
        limit(
            end - start <= policy.limits.file_bytes,
            "encoded file bytes",
        )?;
    }
    unchanged(&file, &before)?;
    room = room.max(end + padding);
    if buffer.len() < room {
        buffer.resize(room, 0);
    }
    buffer[end..room].fill(0);
    Ok(end - start)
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
