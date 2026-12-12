//! The temporary file that holds the records of a spilled source.
use super::{err, targets::target_key_fields};
use crate::model::*;
use std::fmt;
use std::fs::File;
use std::sync::atomic::Ordering;

/// Bytes of spilled records gathered before each write to the spill file.
pub(super) const SPILL_BUFFER_BYTES: usize = 256 << 10;

pub(super) fn spill_error(e: impl fmt::Display) -> Error {
    err(
        "RESOURCE_LIMIT",
        format!("temporary file for a source over limits.target_bytes: {e}"),
    )
}

/// The directory spill files are created in: the policy's
/// `spill_directory`, or the system temporary directory.
pub(super) fn spill_directory(policy: &Policy) -> std::path::PathBuf {
    policy
        .spill_directory
        .clone()
        .unwrap_or_else(std::env::temp_dir)
}

/// A failure creating or writing a spill file in `directory`. A full disk or
/// an exhausted quota is `SPILL_NO_SPACE` naming the directory; anything else
/// is the generic temporary file failure.
pub(super) fn spill_write_error(e: &std::io::Error, directory: &std::path::Path) -> Error {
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
pub(super) fn spill_file(policy: &Policy) -> Result<File> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    };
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
pub(super) fn spill_file(policy: &Policy) -> Result<File> {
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
    pub(super) fn describe(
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

#[cfg(unix)]
pub(super) fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buffer, offset)
}

#[cfg(windows)]
pub(super) fn read_exact_at(
    file: &File,
    mut buffer: &mut [u8],
    mut offset: u64,
) -> std::io::Result<()> {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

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
}
