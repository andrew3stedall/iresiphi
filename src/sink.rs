//! Linux local bundles: descriptor-relative, owner-only staging and no-replace publication.
//!
//! A bundle is staged in a run-owned sibling directory (`.iresiphi-<128-bit hex>`, mode
//! 0700, files 0600) of the destination, so staging and destination share a filesystem.
//! The active run holds an exclusive `flock` on its staging directory. Publication is a
//! single exclusive rename. Filesystems without that primitive are refused.
//! This is atomic visibility, not an fsync-backed durability guarantee.
pub use crate::bundle::{
    DeliveryCleanup, DeliveryFailure, Leftover, Published, Skipped, StagingCleanup, publish_bundle,
};
pub(crate) use crate::bundle::{leftover_context, push_csv_text};
pub use crate::bundle_columnar::BundleFormat;
pub use crate::bundle_reader::{read_bundle, visit_bundle_rows};
use crate::{
    bundle::{
        BudgetWriter, MANIFEST_FILE, SCHEMA_FILE, bundle_file_name, csv_text, fail, io_error,
        lexical, schema_columns, under_output_root, writer_error,
    },
    bundle_columnar::{ColumnarWriter, TableSchema},
    cancel::{Cancellation, RunPhase},
    model::{Error, Phase, Policy, Result, Value},
};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString},
    fs::File,
    io::{BufWriter, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const STAGE_PREFIX: &str = ".iresiphi-";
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
    let mut reached = PathBuf::from("/");
    for component in directory.components() {
        if let Component::Normal(part) = component {
            reached.push(part);
            handle = directory_at(handle.as_raw_fd(), &name(part.as_bytes())?)
                .map_err(|error| missing_directory(error, &reached))?;
        }
    }
    Ok(handle)
}
/// Name the directory that is not there: a run creates only its own bundle directory.
fn missing_directory(error: Error, path: &Path) -> Error {
    let absent = std::io::Error::from_raw_os_error(libc::ENOENT).to_string();
    let not_directory = std::io::Error::from_raw_os_error(libc::ENOTDIR).to_string();
    if error.code != "OUTPUT_IO" || (error.message != absent && error.message != not_directory) {
        return error;
    }
    let what = if error.message == absent {
        "does not exist"
    } else {
        "is not a directory"
    };
    fail("OUTPUT_IO", format!("{} {what}; a run creates only the bundle directory itself", path.display()))
        .with_remediation(format!(
            "Create the directory {} before the run, or give a destination inside a directory that exists.",
            path.display()
        ))
}
/// Check that `policy.spill_directory`, when stated, is an absolute path
/// under an allowed output root. Nothing on disk is read.
pub(crate) fn check_spill_directory(policy: &Policy, phase: Phase) -> Result<()> {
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
        e.phase = Phase::Source;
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
/// The diagnostic code for a failed no-replace rename, by `errno`.
fn publication_code(errno: Option<i32>) -> &'static str {
    match errno {
        Some(libc::EEXIST | libc::ENOTEMPTY) => "DESTINATION_EXISTS",
        Some(libc::EXDEV) => "CROSS_DEVICE",
        #[cfg(target_os = "macos")]
        Some(libc::ENOTSUP) => "PUBLICATION_UNSUPPORTED",
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP) => "PUBLICATION_UNSUPPORTED",
        _ => "PUBLICATION_FAILED",
    }
}

/// Output tables take CSV fields. Evidence tables take complete CSV rows.
enum TableWriter<'a> {
    Columnar(Box<ColumnarWriter<'a>>),
    Csv(csv::Writer<BudgetWriter<'a>>),
    Evidence(BufWriter<BudgetWriter<'a>>),
}

/// One staged table, with its column order and temporary filename.
struct TableFile<'a> {
    writer: TableWriter<'a>,
    columns: Vec<String>,
    filename: String,
}

/// A bundle written while its run produces rows.
///
/// [`Staged::open`] approves the destination before the run reads anything.
/// [`Staged::start`] creates the run-owned staging directory; each table is a CSV
/// file written row by row. [`Staged::commit`] names the files, writes the schema
/// and the complete-marker manifest, and publishes with one no-replace rename.
/// Dropping an uncommitted stage removes what it wrote.
pub(crate) struct Staged<'a> {
    pub(crate) format: BundleFormat,
    parent: Option<File>,
    parent_path: PathBuf,
    destination_name: CString,
    stage: Option<Stage>,
    tables: BTreeMap<String, TableFile<'a>>,
    total: Arc<AtomicUsize>,
    pending_evidence: Arc<AtomicUsize>,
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
            format: BundleFormat::Csv,
            total: Arc::new(AtomicUsize::new(0)),
            pending_evidence: Arc::new(AtomicUsize::new(0)),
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
    pub(crate) fn begin(&mut self, table: &str, schema: &serde_json::Value) -> Result<()> {
        if self.has(table) {
            return Ok(());
        }
        let columns = schema_columns(schema, table)?;
        if self.format != BundleFormat::Csv {
            let schema = TableSchema::new(&schema[table]["columns"])?;
            let (filename, budget) = self.table_file(false)?;
            let writer = ColumnarWriter::new(self.format, budget, schema)?;
            self.tables.insert(
                table.into(),
                TableFile {
                    writer: TableWriter::Columnar(Box::new(writer)),
                    columns,
                    filename,
                },
            );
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
        let filename = format!("part-{}.{}", self.tables.len(), self.format.extension());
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
        if self.format != BundleFormat::Csv {
            return self.begin(
                table,
                &serde_json::json!({(table): crate::results::record_schema()}),
            );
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
        let pending = self.pending_evidence.load(Ordering::Relaxed);
        if bytes
            > self
                .limit
                .saturating_sub(self.total.load(Ordering::Relaxed))
                .saturating_sub(pending)
        {
            return Err(writer_error("RESOURCE_LIMIT".into()));
        }
        self.pending_evidence
            .store(pending + bytes, Ordering::Relaxed);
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
        self.tables.get(table).and_then(|file| match file.writer {
            TableWriter::Csv(_) => Some(file.columns.as_slice()),
            _ => None,
        })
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
        if let TableWriter::Columnar(writer) = &mut file.writer {
            return writer.row(&file.columns, row);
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
                TableWriter::Columnar(writer) => writer.finish(),
                TableWriter::Csv(mut writer) => {
                    writer.flush().map_err(|e| writer_error(e.to_string()))
                }
                TableWriter::Evidence(mut writer) => {
                    writer.flush().map_err(|e| writer_error(e.to_string()))
                }
            }?;
            let published = format!("table-{index}.{}", self.format.extension());
            self.stage
                .as_mut()
                .expect("started")
                .rename(&filename, &published)?;
            csv_locations.insert(table, published);
        }
        let companion = if self.format == BundleFormat::Csv {
            serde_json::json!({"tables":schema,"csv":{"encoding":"UTF-8","delimiter":",","quoting":"RFC4180","record_ending":"LF","header_rows":1,"null":"\\N","non_null_backslash_prefix":"double first backslash","files":csv_locations}})
        } else {
            serde_json::json!({"tables":schema,"columnar":{"format":self.format,"files":csv_locations}})
        };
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
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::renameat2(
                stage.parent.as_raw_fd(),
                stage.name.as_ptr(),
                stage.parent.as_raw_fd(),
                self.destination_name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            libc::renameatx_np(
                stage.parent.as_raw_fd(),
                stage.name.as_ptr(),
                stage.parent.as_raw_fd(),
                self.destination_name.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            let code = publication_code(error.raw_os_error());
            return Err(fail(code, format!("no-replace rename: {error}")));
        }
        Ok(self.total.load(Ordering::Relaxed))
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
            bundle_file_name(file.to_bytes())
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
