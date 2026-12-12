//! Linux local bundles: descriptor-relative, owner-only staging and no-replace publication.
//!
//! A bundle is staged in a run-owned sibling directory (`.iresiphi-<128-bit hex>`, mode
//! 0700, files 0600) of the destination, so staging and destination share a filesystem.
//! The active run holds an exclusive `flock` on its staging directory. Publication is a
//! single `renameat2(RENAME_NOREPLACE)`; filesystems without that primitive are refused.
//! This is atomic visibility, not an fsync-backed durability guarantee.
use crate::{
    cancel::{Cancellation, RunPhase},
    model::{Error, Policy, Result, Type, Value},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{CStr, CString},
    fs::File,
    io::{BufWriter, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

const STAGE_PREFIX: &str = ".iresiphi-";
const SCHEMA_FILE: &str = "schema.json";
const MANIFEST_FILE: &str = "manifest.json";

fn fail(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, "delivery", message)
}
fn io_error(error: std::io::Error) -> Error {
    fail("OUTPUT_IO", error.to_string())
}
fn name(bytes: &[u8]) -> Result<CString> {
    CString::new(bytes).map_err(|_| fail("POLICY_DENIED", "path contains NUL"))
}
/// Whether opening `name` under `parent` with O_NOFOLLOW failed because it is a
/// symlink: ELOOP or, alongside O_DIRECTORY, ENOTDIR.
pub(crate) fn refused_symlink(cause: &std::io::Error, parent: i32, name: &CStr) -> bool {
    if !matches!(cause.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
        return false;
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let found = unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    found == 0 && unsafe { stat.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFLNK
}
fn directory_at(parent: i32, name: &CStr) -> Result<File> {
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        // The policy forbids a symlink rather than the disk.
        if refused_symlink(&error, parent, name) {
            return Err(fail("POLICY_DENIED", "path contains symlink"));
        }
        return Err(io_error(error));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
/// Open `directory` below an approved output root without following any symlink.
fn lexical(directory: &Path) -> bool {
    directory.is_absolute()
        && !directory
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}
fn under_output_root(directory: &Path, policy: &Policy) -> bool {
    policy.allowed_output_roots.iter().any(|root| {
        root.is_absolute()
            && directory.starts_with(root)
            && !root.components().any(|c| matches!(c, Component::ParentDir))
    })
}
fn approved_directory(directory: &Path, policy: &Policy) -> Result<File> {
    if !lexical(directory) {
        return Err(fail(
            "POLICY_DENIED",
            "output must be an absolute path without parent traversal",
        ));
    }
    if !under_output_root(directory, policy) {
        return Err(fail("POLICY_DENIED", "output is outside approved roots"));
    }
    let mut handle = directory_at(libc::AT_FDCWD, &name(b"/")?)?;
    for component in directory.components() {
        if let Component::Normal(part) = component {
            handle = directory_at(handle.as_raw_fd(), &name(part.as_bytes())?)?;
        }
    }
    Ok(handle)
}
/// Check that `policy.spill_directory`, when stated, is an absolute path
/// under an allowed output root. Nothing on disk is read.
pub(crate) fn check_spill_directory(policy: &Policy, phase: &str) -> Result<()> {
    match &policy.spill_directory {
        Some(directory) if !lexical(directory) || !under_output_root(directory, policy) => {
            Err(Error::new(
                "POLICY_DENIED",
                phase,
                format!(
                    "spill_directory {} must be an absolute path without parent traversal under an allowed output root",
                    directory.display()
                ),
            ))
        }
        _ => Ok(()),
    }
}
/// Open the stated spill directory without following any symlink.
pub(crate) fn open_spill_directory(directory: &Path, policy: &Policy) -> Result<File> {
    approved_directory(directory, policy).map_err(|mut e| {
        e.phase = "source".into();
        e.message = format!("spill_directory {}: {}", directory.display(), e.message);
        e
    })
}
fn approved_parent(destination: &Path, policy: &Policy) -> Result<(File, CString)> {
    let parent = destination
        .parent()
        .ok_or_else(|| fail("POLICY_DENIED", "output needs a parent"))?;
    if destination
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(fail(
            "POLICY_DENIED",
            "output must be an absolute path without parent traversal",
        ));
    }
    let directory = approved_directory(parent, policy)?;
    Ok((
        directory,
        name(
            destination
                .file_name()
                .ok_or_else(|| fail("POLICY_DENIED", "output needs a name"))?
                .as_bytes(),
        )?,
    ))
}
fn entries(directory: &File) -> Result<Vec<CString>> {
    let fd = unsafe { libc::dup(directory.as_raw_fd()) };
    if fd < 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let error = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(io_error(error));
    }
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        let entry_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if entry_name.to_bytes() != b"." && entry_name.to_bytes() != b".." {
            names.push(entry_name.to_owned());
        }
    }
    unsafe { libc::closedir(stream) };
    Ok(names)
}
fn stage_name(bytes: &[u8]) -> bool {
    bytes
        .strip_prefix(STAGE_PREFIX.as_bytes())
        .is_some_and(|s| s.len() == 32 && s.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}
/// Only files a stage itself creates; anything else marks a directory as not ours.
/// A table is written as `part-<n>.csv` and named `table-<n>.csv` at commit.
fn staged_file_name(bytes: &[u8]) -> bool {
    bytes == SCHEMA_FILE.as_bytes()
        || bytes == MANIFEST_FILE.as_bytes()
        || [&b"table-"[..], &b"part-"[..]].iter().any(|prefix| {
            bytes
                .strip_prefix(*prefix)
                .and_then(|s| s.strip_suffix(b".csv"))
                .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
        })
}

/// A path that could not be removed, with the operating-system error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Leftover {
    pub path: PathBuf,
    pub error: String,
}
/// Cleanup evidence for one delivery attempt, recorded in the run manifest.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DeliveryCleanup {
    /// The run-owned staging directory, if one was created.
    pub staging: Option<PathBuf>,
    /// The staging directory became the committed bundle.
    pub committed: bool,
    /// Owned paths that could not be removed after failure or cancellation.
    pub leftovers: Vec<Leftover>,
}
#[derive(Debug, Clone)]
pub struct Published {
    pub bytes: usize,
    pub cleanup: DeliveryCleanup,
}
#[derive(Debug, Clone)]
pub struct DeliveryFailure {
    pub error: Error,
    pub cleanup: DeliveryCleanup,
}

struct Stage {
    parent: File,
    parent_path: PathBuf,
    directory: File,
    name: CString,
    files: Vec<CString>,
    done: bool,
}
impl Stage {
    fn path(&self) -> PathBuf {
        self.parent_path
            .join(std::ffi::OsStr::from_bytes(self.name.to_bytes()))
    }
    fn create(parent: File, parent_path: &Path) -> Result<Self> {
        let mut random = [0u8; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(io_error)?;
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let stage_name = name(format!("{STAGE_PREFIX}{suffix}").as_bytes())?;
        // Exclusive: mkdirat fails rather than adopting an existing directory.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), stage_name.as_ptr(), 0o700) } != 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let opened = directory_at(parent.as_raw_fd(), &stage_name).and_then(|directory| {
            // The lock marks the stage active for explicit cleanup until this run ends.
            if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
                || unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } != 0
            {
                return Err(io_error(std::io::Error::last_os_error()));
            }
            Ok(directory)
        });
        match opened {
            Ok(directory) => Ok(Self {
                parent,
                parent_path: parent_path.to_owned(),
                directory,
                name: stage_name,
                files: Vec::new(),
                done: false,
            }),
            Err(mut error) => {
                if unsafe {
                    libc::unlinkat(parent.as_raw_fd(), stage_name.as_ptr(), libc::AT_REMOVEDIR)
                } != 0
                {
                    error.context = Some(format!(
                        "leftover {}: {}",
                        parent_path
                            .join(std::ffi::OsStr::from_bytes(stage_name.to_bytes()))
                            .display(),
                        std::io::Error::last_os_error()
                    ));
                }
                Err(error)
            }
        }
    }
    fn file(&mut self, filename: &str) -> Result<File> {
        let filename = name(filename.as_bytes())?;
        let fd = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                filename.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        self.files.push(filename);
        let file = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        Ok(file)
    }
    /// Rename a file this stage created; cleanup then removes it by its new name.
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (name(from.as_bytes())?, name(to.as_bytes())?);
        let fd = self.directory.as_raw_fd();
        if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } != 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        for file in &mut self.files {
            if *file == from {
                *file = to.clone();
            }
        }
        Ok(())
    }
    /// Remove exactly the files this stage created, then the stage itself. Never recursive.
    fn cleanup(&mut self) -> Vec<Leftover> {
        if self.done {
            return Vec::new();
        }
        // Explicit callers receive the evidence; Drop must not retry and obscure it.
        self.done = true;
        let mut leftovers = Vec::new();
        for file in self.files.drain(..) {
            if unsafe { libc::unlinkat(self.directory.as_raw_fd(), file.as_ptr(), 0) } != 0 {
                leftovers.push(Leftover {
                    path: self
                        .parent_path
                        .join(std::ffi::OsStr::from_bytes(self.name.to_bytes()))
                        .join(std::ffi::OsStr::from_bytes(file.to_bytes())),
                    error: std::io::Error::last_os_error().to_string(),
                });
            }
        }
        if unsafe {
            libc::unlinkat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        } != 0
        {
            leftovers.push(Leftover {
                path: self.path(),
                error: std::io::Error::last_os_error().to_string(),
            });
        }
        leftovers
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// Every file of one bundle shares `limits.output_bytes`. Evidence rows move
/// from pending to written as their chunk reaches the file.
struct BudgetWriter<'a> {
    file: File,
    total: Rc<Cell<usize>>,
    pending_evidence: Rc<Cell<usize>>,
    limit: usize,
    cancel: &'a AtomicBool,
    evidence: bool,
}
impl Write for BudgetWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(std::io::Error::other("CANCELLED"));
        }
        let total = self.total.get();
        let pending = self.pending_evidence.get();
        let remaining = if self.evidence {
            pending.min(self.limit.saturating_sub(total))
        } else {
            self.limit.saturating_sub(total).saturating_sub(pending)
        };
        if bytes.len() > remaining {
            return Err(std::io::Error::other("RESOURCE_LIMIT"));
        }
        let count = self.file.write(bytes)?;
        self.total.set(total + count);
        if self.evidence {
            self.pending_evidence.set(pending - count);
        }
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
/// The diagnostic code for a failed no-replace rename, by `errno`.
fn publication_code(errno: Option<i32>) -> &'static str {
    match errno {
        Some(libc::EEXIST | libc::ENOTEMPTY) => "DESTINATION_EXISTS",
        Some(libc::EXDEV) => "CROSS_DEVICE",
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP) => "PUBLICATION_UNSUPPORTED",
        _ => "PUBLICATION_FAILED",
    }
}

fn writer_error(message: String) -> Error {
    let code = if message.contains("CANCELLED") {
        "CANCELLED"
    } else if message.contains("RESOURCE_LIMIT") {
        "RESOURCE_LIMIT"
    } else {
        "OUTPUT_IO"
    };
    fail(code, message)
}

/// CSV text for one value: `\N` is null and a leading backslash on any non-null
/// representation is doubled, so empty text and literal `\N` stay distinct.
fn csv_text(value: &Value) -> String {
    let mut text = Vec::new();
    push_csv_text(&mut text, value);
    String::from_utf8(text).expect("CSV text of a value is UTF-8")
}

/// Append [`csv_text`] of `value` to `into`.
pub(crate) fn push_csv_text(into: &mut Vec<u8>, value: &Value) {
    let text = match value {
        Value::Null => return into.extend_from_slice(b"\\N"),
        Value::Boolean { value: true } => "true",
        Value::Boolean { value: false } => "false",
        Value::Int64 { value }
        | Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Date { value } => value,
    };
    if text.starts_with('\\') {
        into.push(b'\\');
    }
    into.extend_from_slice(text.as_bytes());
}

pub(crate) fn schema_columns(schema: &serde_json::Value, table: &str) -> Result<Vec<String>> {
    schema
        .get(table)
        .and_then(|table| table.get("columns"))
        .and_then(|columns| columns.as_array())
        .ok_or_else(|| {
            fail(
                "INVALID_SCHEMA",
                format!("missing columns for output {table}"),
            )
        })?
        .iter()
        .map(|column| {
            column
                .get("name")
                .and_then(|name| name.as_str())
                .map(str::to_owned)
                .ok_or_else(|| fail("INVALID_SCHEMA", "column lacks a name"))
        })
        .collect()
}

/// Output tables take CSV fields. Evidence tables take complete CSV rows.
enum TableWriter<'a> {
    Csv(csv::Writer<BudgetWriter<'a>>),
    Evidence(BufWriter<BudgetWriter<'a>>),
}

/// One staged table, with its column order and temporary filename.
struct TableFile<'a> {
    writer: TableWriter<'a>,
    columns: Vec<String>,
    filename: String,
}

/// A bundle written while its run produces rows (docs/spec/slice-7.md, phase 2).
///
/// [`Staged::open`] approves the destination before the run reads anything.
/// [`Staged::start`] creates the run-owned staging directory; each table is a CSV
/// file written row by row. [`Staged::commit`] names the files, writes the schema
/// and the complete-marker manifest, and publishes with one no-replace rename.
/// Dropping an uncommitted stage removes what it wrote.
pub(crate) struct Staged<'a> {
    parent: Option<File>,
    parent_path: PathBuf,
    destination_name: CString,
    stage: Option<Stage>,
    tables: BTreeMap<String, TableFile<'a>>,
    total: Rc<Cell<usize>>,
    pending_evidence: Rc<Cell<usize>>,
    limit: usize,
    cancel: &'a dyn Cancellation,
}
impl<'a> Staged<'a> {
    /// Approve `destination` under the output policy and refuse one that exists.
    pub(crate) fn open(
        destination: &Path,
        policy: &Policy,
        cancel: &'a dyn Cancellation,
    ) -> Result<Self> {
        let (parent, destination_name) = approved_parent(destination, policy)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let exists = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                destination_name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if exists == 0 {
            return Err(fail(
                "DESTINATION_EXISTS",
                "destination already exists; inspect its manifest instead of retrying",
            ));
        }
        let access_error = std::io::Error::last_os_error();
        if access_error.raw_os_error() != Some(libc::ENOENT) {
            return Err(io_error(access_error));
        }
        Ok(Self {
            parent: Some(parent),
            parent_path: destination.parent().unwrap_or(Path::new("/")).to_owned(),
            destination_name,
            stage: None,
            tables: BTreeMap::new(),
            total: Rc::new(Cell::new(0)),
            pending_evidence: Rc::new(Cell::new(0)),
            limit: policy.limits.output_bytes,
            cancel,
        })
    }
    /// Create the staging directory, once. The run enters [`RunPhase::Write`].
    pub(crate) fn start(&mut self) -> Result<()> {
        if self.stage.is_some() {
            return Ok(());
        }
        let flag = self.cancel.flag();
        if flag.load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled before staging"));
        }
        let parent = self
            .parent
            .take()
            .ok_or_else(|| fail("OUTPUT_IO", "staging could not be created"))?;
        self.stage = Some(Stage::create(parent, &self.parent_path)?);
        self.cancel.entered(RunPhase::Write);
        if flag.load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing the bundle"));
        }
        Ok(())
    }
    /// Whether `table` has begun.
    pub(crate) fn has(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }
    /// Begin `table` with its header row; it is part of the bundle even if no row
    /// follows. Beginning a table again does nothing.
    pub(crate) fn begin(&mut self, table: &str, columns: Vec<String>) -> Result<()> {
        if self.has(table) {
            return Ok(());
        }
        let (filename, budget) = self.table_file(false)?;
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::Any(b'\n'))
            .from_writer(budget);
        writer
            .write_record(&columns)
            .map_err(|e| writer_error(e.to_string()))?;
        self.tables.insert(
            table.to_owned(),
            TableFile {
                writer: TableWriter::Csv(writer),
                columns,
                filename,
            },
        );
        Ok(())
    }

    fn table_file(&mut self, evidence: bool) -> Result<(String, BudgetWriter<'a>)> {
        self.start()?;
        let filename = format!("part-{}.csv", self.tables.len());
        let stage = self.stage.as_mut().expect("started");
        let budget = BudgetWriter {
            file: stage.file(&filename)?,
            total: self.total.clone(),
            pending_evidence: self.pending_evidence.clone(),
            limit: self.limit,
            cancel: self.cancel.flag(),
            evidence,
        };
        Ok((filename, budget))
    }

    pub(crate) fn begin_evidence(&mut self, table: &str) -> Result<()> {
        if self.has(table) {
            return Ok(());
        }
        const HEADER: &[u8] = b"record_json\n";
        let (filename, budget) = self.table_file(true)?;
        self.charge_evidence_bytes(HEADER.len())?;
        let mut writer = BufWriter::with_capacity(128 * 1024, budget);
        writer
            .write_all(HEADER)
            .map_err(|e| writer_error(e.to_string()))?;
        self.tables.insert(
            table.to_owned(),
            TableFile {
                writer: TableWriter::Evidence(writer),
                columns: vec!["record_json".into()],
                filename,
            },
        );
        Ok(())
    }

    /// Charge each evidence row in line order, even when several rows will
    /// share a write. Chunk size cannot change when the byte limit is checked.
    pub(crate) fn charge_evidence_bytes(&self, bytes: usize) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let pending = self.pending_evidence.get();
        if bytes
            > self
                .limit
                .saturating_sub(self.total.get())
                .saturating_sub(pending)
        {
            return Err(writer_error("RESOURCE_LIMIT".into()));
        }
        self.pending_evidence.set(pending + bytes);
        Ok(())
    }

    /// Append complete, already quoted single-cell CSV rows that were charged
    /// to the output budget when the caller accepted them.
    pub(crate) fn evidence_rows(&mut self, table: &str, rows: &[u8]) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Evidence(writer)) =
            self.tables.get_mut(table).map(|file| &mut file.writer)
        else {
            return Err(fail(
                "INVALID_SCHEMA",
                format!("evidence table {table} has not begun"),
            ));
        };
        writer
            .write_all(rows)
            .map_err(|e| writer_error(e.to_string()))
    }

    /// The columns of a table that has begun.
    pub(crate) fn columns(&self, table: &str) -> Option<&[String]> {
        self.tables.get(table).map(|file| file.columns.as_slice())
    }
    /// Append one row, already the CSV text of each column, to a begun table.
    pub(crate) fn row_text<'t>(
        &mut self,
        table: &str,
        fields: &mut dyn Iterator<Item = &'t str>,
    ) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Csv(writer)) =
            self.tables.get_mut(table).map(|file| &mut file.writer)
        else {
            return Err(fail(
                "INVALID_SCHEMA",
                format!("CSV table {table} has not begun"),
            ));
        };
        writer
            .write_record(fields)
            .map_err(|e| writer_error(e.to_string()))
    }
    /// Append one row to a table that has begun.
    pub(crate) fn row(&mut self, table: &str, row: &BTreeMap<String, Value>) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let file = self
            .tables
            .get_mut(table)
            .ok_or_else(|| fail("INVALID_SCHEMA", format!("table {table} has not begun")))?;
        if row.len() != file.columns.len()
            || file.columns.iter().any(|column| !row.contains_key(column))
        {
            return Err(fail(
                "INVALID_SCHEMA",
                "output row does not match declared columns",
            ));
        }
        let TableWriter::Csv(writer) = &mut file.writer else {
            return Err(fail("INVALID_SCHEMA", "expected a CSV output table"));
        };
        writer
            .write_record(file.columns.iter().map(|column| csv_text(&row[column])))
            .map_err(|e| writer_error(e.to_string()))
    }
    fn write_json(&mut self, filename: &str, value: &impl serde::Serialize) -> Result<()> {
        let stage = self.stage.as_mut().expect("started");
        let writer = BudgetWriter {
            file: stage.file(filename)?,
            total: self.total.clone(),
            pending_evidence: self.pending_evidence.clone(),
            limit: self.limit,
            cancel: self.cancel.flag(),
            evidence: false,
        };
        serde_json::to_writer(writer, value).map_err(|e| writer_error(e.to_string()))
    }
    fn publish(
        &mut self,
        schema: &serde_json::Value,
        manifest: &serde_json::Value,
    ) -> Result<usize> {
        self.start()?;
        let flag = self.cancel.flag();
        // Files are named by table order, as a bundle written all at once names them.
        let mut csv_locations = BTreeMap::new();
        for (index, (table, file)) in std::mem::take(&mut self.tables).into_iter().enumerate() {
            let TableFile {
                writer, filename, ..
            } = file;
            match writer {
                TableWriter::Csv(mut writer) => writer.flush(),
                TableWriter::Evidence(mut writer) => writer.flush(),
            }
            .map_err(|e| writer_error(e.to_string()))?;
            let published = format!("table-{index}.csv");
            self.stage
                .as_mut()
                .expect("started")
                .rename(&filename, &published)?;
            csv_locations.insert(table, published);
        }
        let companion = serde_json::json!({"tables":schema,"csv":{"encoding":"UTF-8","delimiter":",","quoting":"RFC4180","record_ending":"LF","header_rows":1,"null":"\\N","non_null_backslash_prefix":"double first backslash","files":csv_locations}});
        self.write_json(SCHEMA_FILE, &companion)?;
        let mut complete = manifest
            .as_object()
            .cloned()
            .ok_or_else(|| fail("INVALID_MANIFEST", "manifest must be an object"))?;
        complete.insert("complete".into(), serde_json::Value::Bool(true));
        self.write_json(MANIFEST_FILE, &complete)?;
        if flag.load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled before commit"));
        }
        let stage = self.stage.as_ref().expect("started");
        let rc = unsafe {
            libc::renameat2(
                stage.parent.as_raw_fd(),
                stage.name.as_ptr(),
                stage.parent.as_raw_fd(),
                self.destination_name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            let code = publication_code(error.raw_os_error());
            return Err(fail(code, format!("no-replace rename: {error}")));
        }
        Ok(self.total.get())
    }
    /// Publish the staged tables with the complete type `schema` and a
    /// complete-marker `manifest` at the destination.
    ///
    /// Cancellation is honoured until the no-replace rename. After a successful
    /// rename the run is committed: no cancellation check follows, and a failure
    /// while reporting (including a panic in [`Cancellation::entered`]) leaves the
    /// complete bundle, whose manifest carries the run ID.
    pub(crate) fn commit(
        mut self,
        schema: &serde_json::Value,
        manifest: &serde_json::Value,
    ) -> std::result::Result<Published, DeliveryFailure> {
        match self.publish(schema, manifest) {
            Ok(bytes) => {
                let mut stage = self.stage.take().expect("published");
                stage.done = true;
                let cleanup = DeliveryCleanup {
                    staging: Some(stage.path()),
                    committed: true,
                    leftovers: vec![],
                };
                drop(stage);
                // Committed: this hook cannot revoke the bundle, whatever it does.
                self.cancel.entered(RunPhase::Committed);
                Ok(Published { bytes, cleanup })
            }
            Err(error) => Err(self.fail(error)),
        }
    }
    /// Abandon the bundle: remove exactly what this stage wrote and report it.
    pub(crate) fn abort(&mut self) -> DeliveryCleanup {
        self.tables.clear();
        let Some(mut stage) = self.stage.take() else {
            return DeliveryCleanup::default();
        };
        DeliveryCleanup {
            staging: Some(stage.path()),
            committed: false,
            leftovers: stage.cleanup(),
        }
    }
    /// Whether staging was created, so abandoning the bundle has cleanup evidence.
    pub(crate) fn started(&self) -> bool {
        self.stage.is_some()
    }
    /// Abandon the bundle because of `error`, naming any leftovers in its context.
    pub(crate) fn fail(&mut self, mut error: Error) -> DeliveryFailure {
        let cleanup = self.abort();
        if !cleanup.leftovers.is_empty() {
            error.context = Some(leftover_context(&cleanup));
        }
        DeliveryFailure { error, cleanup }
    }
}

/// Diagnostic context naming the staging paths cleanup could not remove.
pub(crate) fn leftover_context(cleanup: &DeliveryCleanup) -> String {
    format!(
        "cleanup left: {}",
        cleanup
            .leftovers
            .iter()
            .map(|l| format!("{} ({})", l.path.display(), l.error))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

/// Publishes escaped CSV tables, the caller-provided complete type schema and a
/// complete-marker manifest as one bundle at a NEW `destination`.
///
/// Cancellation is honoured until the no-replace rename. After a successful rename
/// the run is committed: no cancellation check follows, and a failure while
/// reporting (including a panic in [`Cancellation::entered`]) leaves the complete
/// bundle, whose manifest carries the run ID.
pub fn publish_bundle(
    destination: &Path,
    policy: &Policy,
    tables: &BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    schema: &serde_json::Value,
    manifest: &serde_json::Value,
    cancel: &dyn Cancellation,
) -> std::result::Result<Published, DeliveryFailure> {
    let mut staged =
        Staged::open(destination, policy, cancel).map_err(|error| DeliveryFailure {
            error,
            cleanup: DeliveryCleanup::default(),
        })?;
    let written = (|| -> Result<()> {
        staged.start()?;
        for (table, rows) in tables {
            staged.begin(table, schema_columns(schema, table)?)?;
            for row in rows {
                staged.row(table, row)?;
            }
        }
        Ok(())
    })();
    match written {
        Ok(()) => staged.commit(schema, manifest),
        Err(error) => Err(staged.fail(error)),
    }
}

/// A staging-shaped entry that explicit cleanup left in place, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct StagingCleanup {
    pub removed: Vec<PathBuf>,
    pub skipped: Vec<Skipped>,
    pub leftovers: Vec<Leftover>,
}

/// Explicitly remove abandoned run-owned staging (for example after process death)
/// directly inside `directory`, which must lie under an approved output root.
///
/// An entry is removed only when it is a real directory named `.iresiphi-<32 hex>`,
/// owned by this user with no group/other permissions, not locked by an active run,
/// and containing only regular files a stage writes. Nothing is followed or removed
/// recursively; every other entry is reported as skipped.
pub fn cleanup_staging(directory: &Path, policy: &Policy) -> Result<StagingCleanup> {
    let parent = approved_directory(directory, policy)?;
    let uid = unsafe { libc::geteuid() };
    let mut report = StagingCleanup::default();
    for entry in entries(&parent)? {
        if !stage_name(entry.to_bytes()) {
            continue;
        }
        let path = directory.join(std::ffi::OsStr::from_bytes(entry.to_bytes()));
        let mut skip = |reason: &str| {
            report.skipped.push(Skipped {
                path: path.clone(),
                reason: reason.into(),
            })
        };
        let Ok(stage) = directory_at(parent.as_raw_fd(), &entry) else {
            skip("not a directory");
            continue;
        };
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(stage.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            skip("unreadable");
            continue;
        }
        let stat = unsafe { stat.assume_init() };
        if stat.st_uid != uid || stat.st_mode & 0o077 != 0 {
            skip("not owner-only run staging");
            continue;
        }
        if unsafe { libc::flock(stage.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            skip("active");
            continue;
        }
        let files = entries(&stage)?;
        let recognized = files.iter().all(|file| {
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            staged_file_name(file.to_bytes())
                && unsafe {
                    libc::fstatat(
                        stage.as_raw_fd(),
                        file.as_ptr(),
                        stat.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } == 0
                && {
                    let stat = unsafe { stat.assume_init() };
                    stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_uid == uid
                }
        });
        if !recognized {
            skip("unrecognized contents");
            continue;
        }
        let mut clean = true;
        for file in &files {
            if unsafe { libc::unlinkat(stage.as_raw_fd(), file.as_ptr(), 0) } != 0 {
                clean = false;
                report.leftovers.push(Leftover {
                    path: path.join(std::ffi::OsStr::from_bytes(file.to_bytes())),
                    error: std::io::Error::last_os_error().to_string(),
                });
            }
        }
        if clean {
            if unsafe { libc::unlinkat(parent.as_raw_fd(), entry.as_ptr(), libc::AT_REMOVEDIR) }
                == 0
            {
                report.removed.push(path);
            } else {
                report.leftovers.push(Leftover {
                    path,
                    error: std::io::Error::last_os_error().to_string(),
                });
            }
        }
    }
    Ok(report)
}

fn valid_bundle_date(text: &str) -> bool {
    if let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = *text.as_bytes() {
        let digits = [y0, y1, y2, y3, m0, m1, d0, d1].map(|b| b.wrapping_sub(b'0'));
        if digits.iter().all(|&d| d <= 9) {
            let [y0, y1, y2, y3, m0, m1, d0, d1] = digits.map(u32::from);
            let year = y0 * 1000 + y1 * 100 + y2 * 10 + y3;
            return chrono::NaiveDate::from_ymd_opt(year as i32, m0 * 10 + m1, d0 * 10 + d1)
                .is_some();
        }
    }
    // Chrono also accepts dates with variable-width or signed components.
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

type CellResult<T> = std::result::Result<T, &'static str>;

fn bundle_boolean(text: &str) -> CellResult<bool> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("boolean"),
    }
}

fn check_bundle_int(text: &str) -> CellResult<()> {
    text.parse::<i64>().map(|_| ()).map_err(|_| "int64")
}

fn check_bundle_date(text: &str) -> CellResult<()> {
    valid_bundle_date(text).then_some(()).ok_or("date")
}

fn check_bundle_decimal(text: &str) -> CellResult<()> {
    crate::scalar::Decimal::validate_fixed_text(text).map_err(|_| "decimal")
}

fn update_bundle_text(
    value: &mut String,
    text: &str,
    validate: impl FnOnce(&str) -> CellResult<()>,
) -> CellResult<()> {
    // Equal short text already passed validation in this column. For long
    // fields, skip the comparison so a common prefix does not cost a second scan.
    if text.len() <= 16 && value == text {
        return Ok(());
    }
    validate(text)?;
    text.clone_into(value);
    Ok(())
}

/// Each slot belongs to one physical column of a fixed type. Its value can
/// drive decoding until a null cell or the eager reader takes it out.
fn decode_into(text: &str, data_type: Option<&Type>, slot: &mut Value) -> CellResult<()> {
    let text = match text.as_bytes() {
        [b'\\', b'N'] => {
            *slot = Value::Null;
            return Ok(());
        }
        [b'\\', b'\\', ..] => &text[1..],
        [b'\\', ..] => return Err("undoubled leading backslash"),
        _ => text,
    };
    match slot {
        Value::String { value } => update_bundle_text(value, text, |_| Ok(())),
        Value::Int64 { value } => update_bundle_text(value, text, check_bundle_int),
        Value::Date { value } => update_bundle_text(value, text, check_bundle_date),
        Value::Decimal { value } => update_bundle_text(value, text, check_bundle_decimal),
        Value::Boolean { value } => {
            *value = bundle_boolean(text)?;
            Ok(())
        }
        Value::Null => {
            *slot = match data_type {
                Some(Type::Boolean) => Value::Boolean {
                    value: bundle_boolean(text)?,
                },
                Some(Type::String) => Value::String { value: text.into() },
                Some(Type::Int64) => {
                    check_bundle_int(text)?;
                    Value::Int64 { value: text.into() }
                }
                Some(Type::Date) => {
                    check_bundle_date(text)?;
                    Value::Date { value: text.into() }
                }
                Some(Type::Decimal) => {
                    check_bundle_decimal(text)?;
                    Value::Decimal { value: text.into() }
                }
                None => return Err("non-null value in a column without a declared type"),
            };
            Ok(())
        }
    }
}

#[cold]
fn bundle_cell_error(table: &str, name: &str, row: usize, why: &str) -> Error {
    fail(
        "INVALID_BUNDLE",
        format!("table {table:?}, column {name:?}, row {row}: {why}"),
    )
}

/// The decoded rows of one bundle table, read one CSV record at a time.
struct TableRows<'a> {
    table: &'a str,
    names: &'a [&'a str],
    types: Vec<Option<Type>>,
    reader: csv::Reader<File>,
    record: csv::StringRecord,
    values: Vec<Value>,
    row: usize,
}

impl TableRows<'_> {
    /// Decode the next record into the reused value buffer, in physical column order.
    fn next(&mut self) -> Result<Option<&mut [Value]>> {
        if !self
            .reader
            .read_record(&mut self.record)
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?
        {
            return Ok(None);
        }
        self.row += 1;
        for (index, ((data_type, text), value)) in self
            .types
            .iter()
            .zip(self.record.iter())
            .zip(&mut self.values)
            .enumerate()
        {
            if let Err(why) = decode_into(text, data_type.as_ref(), value) {
                return Err(bundle_cell_error(
                    self.table,
                    self.names[index],
                    self.row,
                    why,
                ));
            }
        }
        Ok(Some(&mut self.values))
    }
}

/// Open each table of a complete bundle in schema order, after checking its CSV
/// header against the schema, and hand its row reader to `table`.
fn for_each_table(
    bundle: &Path,
    mut table: impl FnMut(&str, &[&str], &mut TableRows<'_>) -> Result<()>,
) -> Result<()> {
    let read = |file: &str| -> Result<serde_json::Value> {
        let bytes = std::fs::read(bundle.join(file)).map_err(io_error)?;
        serde_json::from_slice(&bytes).map_err(|e| fail("INVALID_BUNDLE", e.to_string()))
    };
    if read(MANIFEST_FILE)?.get("complete") != Some(&serde_json::Value::Bool(true)) {
        return Err(fail("INVALID_BUNDLE", "bundle manifest is not complete"));
    }
    let schema = read(SCHEMA_FILE)?;
    let files = schema["csv"]["files"]
        .as_object()
        .ok_or_else(|| fail("INVALID_BUNDLE", "schema lists no files"))?;
    for (name, file) in files {
        let file = file
            .as_str()
            .filter(|f| staged_file_name(f.as_bytes()))
            .ok_or_else(|| fail("INVALID_BUNDLE", "invalid table file name"))?;
        let columns = schema["tables"][name]["columns"]
            .as_array()
            .ok_or_else(|| fail("INVALID_BUNDLE", format!("no columns for {name}")))?;
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_path(bundle.join(file))
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?;
        let headers = reader
            .headers()
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?;
        if !headers
            .iter()
            .map(Some)
            .eq(columns.iter().map(|c| c["name"].as_str()))
        {
            return Err(fail("INVALID_BUNDLE", format!("header mismatch in {name}")));
        }
        let names: Vec<&str> = columns
            .iter()
            .map(|column| column["name"].as_str().unwrap_or_default())
            .collect();
        let mut rows = TableRows {
            table: name,
            names: &names,
            types: columns
                .iter()
                .map(|column| Type::deserialize(&column["type"]).ok())
                .collect(),
            reader,
            record: csv::StringRecord::new(),
            values: vec![Value::Null; names.len()],
            row: 0,
        };
        table(name, &names, &mut rows)?;
    }
    Ok(())
}

/// Read a committed bundle back into typed tables using its companion schema.
/// A bundle without a complete-marker manifest is refused.
///
/// The result holds every row of every table, one map per row, so memory grows
/// with the whole bundle. Rust callers that consume rows in order can use
/// [`visit_bundle_rows`] instead, which applies the same validation and holds
/// one row at a time.
pub fn read_bundle(bundle: &Path) -> Result<BTreeMap<String, Vec<BTreeMap<String, Value>>>> {
    let mut tables = BTreeMap::new();
    for_each_table(bundle, |table, names, rows| {
        // Fill each map in key order from the physical row. Repeated names
        // still have every cell validated, and the last value is retained.
        let mut positions = BTreeMap::new();
        for (index, &name) in names.iter().enumerate() {
            positions.insert(name, index);
        }
        let sorted_indexes: Vec<_> = positions.values().copied().collect();
        let empty_row: BTreeMap<_, _> = positions
            .into_keys()
            .map(|name| (name.to_owned(), Value::Null))
            .collect();
        let mut decoded = Vec::new();
        while let Some(values) = rows.next()? {
            let mut row = empty_row.clone();
            for (value, &index) in row.values_mut().zip(&sorted_indexes) {
                *value = std::mem::replace(&mut values[index], Value::Null);
            }
            decoded.push(row);
        }
        tables.insert(table.to_owned(), decoded);
        Ok(())
    })?;
    Ok(tables)
}

/// Stream a committed bundle's rows to `visit` without collecting them.
///
/// Tables are visited in the order [`read_bundle`] returns them, and rows in
/// physical CSV order. Each call receives the table name, the schema's column
/// names and the row's typed values, both in physical column order, so a
/// repeated column name appears once per column. A table without rows gets no
/// calls. The value slice is reused between calls; clone what you keep.
///
/// Validation is the same as [`read_bundle`]'s, and its errors are the same
/// errors. Rows are delivered as they are read, so rows before a malformed
/// row, header or table have already been visited when the error is returned.
/// An error returned by `visit` stops reading and is returned unchanged.
///
/// Memory holds the schema, one CSV record and one decoded row, independent of
/// the number of rows.
pub fn visit_bundle_rows(
    bundle: &Path,
    mut visit: impl FnMut(&str, &[&str], &[Value]) -> Result<()>,
) -> Result<()> {
    for_each_table(bundle, |table, names, rows| {
        while let Some(values) = rows.next()? {
            visit(table, names, values)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::publication_code;

    #[test]
    fn a_failed_rename_is_classified_by_errno() {
        for (errno, code) in [
            (libc::EEXIST, "DESTINATION_EXISTS"),
            (libc::ENOTEMPTY, "DESTINATION_EXISTS"),
            (libc::EXDEV, "CROSS_DEVICE"),
            (libc::ENOSYS, "PUBLICATION_UNSUPPORTED"),
            (libc::EINVAL, "PUBLICATION_UNSUPPORTED"),
            (libc::EOPNOTSUPP, "PUBLICATION_UNSUPPORTED"),
            (libc::EACCES, "PUBLICATION_FAILED"),
            (libc::EIO, "PUBLICATION_FAILED"),
        ] {
            assert_eq!(publication_code(Some(errno)), code, "errno {errno}");
        }
        assert_eq!(publication_code(None), "PUBLICATION_FAILED");
    }
}
