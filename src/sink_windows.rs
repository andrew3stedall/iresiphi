//! Windows local bundle delivery.
//!
//! Staging is created as a unique sibling of the destination with a current-user
//! ACL inherited by its files. The final MoveFile operation is same-volume and
//! refuses to replace an existing bundle.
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
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const STAGE_PREFIX: &str = ".iresiphi-";
const STAGE_LOCK: &str = ".iresiphi-active.lock";
fn is_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

struct UserSecurity {
    _token: windows_sys::Win32::Foundation::HANDLE,
    _token_user: Vec<usize>,
    _acl: Vec<u64>,
    descriptor: windows_sys::Win32::Security::SECURITY_DESCRIPTOR,
    attributes: windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
}
impl UserSecurity {
    fn new() -> Result<Self> {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            Security::{
                ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE, GetLengthSid,
                GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
                OBJECT_INHERIT_ACE, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
                SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
            },
            System::{
                SystemServices::SECURITY_DESCRIPTOR_REVISION,
                Threading::{GetCurrentProcess, OpenProcessToken},
            },
        };
        let mut token = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let mut bytes = 0u32;
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut bytes);
        }
        if bytes == 0 {
            unsafe { CloseHandle(token) };
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let mut token_user = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                token_user.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        } == 0
        {
            unsafe { CloseHandle(token) };
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let user = unsafe { &*token_user.as_ptr().cast::<TOKEN_USER>() };
        let sid_bytes = unsafe { GetLengthSid(user.User.Sid) } as usize;
        let acl_bytes = std::mem::size_of::<ACL>() + 8 + sid_bytes;
        let mut acl = vec![0u64; acl_bytes.div_ceil(8)];
        let acl_ptr = acl.as_mut_ptr().cast::<ACL>();
        if unsafe { InitializeAcl(acl_ptr, acl_bytes as u32, ACL_REVISION) } == 0
            || unsafe {
                AddAccessAllowedAceEx(
                    acl_ptr,
                    ACL_REVISION,
                    OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                    windows_sys::Win32::Foundation::GENERIC_ALL,
                    user.User.Sid,
                )
            } == 0
        {
            unsafe { CloseHandle(token) };
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let mut descriptor =
            unsafe { std::mem::MaybeUninit::<SECURITY_DESCRIPTOR>::zeroed().assume_init() };
        if unsafe {
            InitializeSecurityDescriptor(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            )
        } == 0
            || unsafe {
                SetSecurityDescriptorDacl(
                    (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                    1,
                    acl_ptr,
                    0,
                )
            } == 0
        {
            unsafe { CloseHandle(token) };
            return Err(io_error(std::io::Error::last_os_error()));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        };
        Ok(Self {
            _token: token,
            _token_user: token_user,
            _acl: acl,
            descriptor,
            attributes,
        })
    }
    fn attributes(&mut self) -> *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        self.attributes.lpSecurityDescriptor =
            (&mut self.descriptor as *mut windows_sys::Win32::Security::SECURITY_DESCRIPTOR).cast();
        &self.attributes
    }
}
impl Drop for UserSecurity {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self._token) };
    }
}

fn create_private_directory(path: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let mut security = UserSecurity::new()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { CreateDirectoryW(wide.as_ptr(), security.attributes()) } == 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(())
}

pub(crate) fn create_private_temporary_file(path: &Path) -> std::io::Result<File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE},
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, DELETE, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE,
            FILE_FLAG_OPEN_REPARSE_POINT,
        },
    };
    let mut security = UserSecurity::new().map_err(|error| std::io::Error::other(error.message))?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE | DELETE,
            0,
            security.attributes(),
            CREATE_NEW,
            FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}
fn checked_directory(directory: &Path, policy: &Policy) -> Result<PathBuf> {
    if !lexical(directory) || !under_output_root(directory, policy) {
        return Err(fail(
            "POLICY_DENIED",
            "directory is outside approved output roots",
        ));
    }
    let canonical = std::fs::canonicalize(directory).map_err(io_error)?;
    if !under_output_root(&canonical, policy) {
        return Err(fail(
            "POLICY_DENIED",
            "directory resolves outside approved output roots",
        ));
    }
    let mut current = PathBuf::new();
    for part in directory.components() {
        current.push(part.as_os_str());
        let metadata = std::fs::symlink_metadata(&current).map_err(io_error)?;
        if metadata.file_type().is_symlink() || is_reparse(&metadata) {
            return Err(fail("POLICY_DENIED", "path contains a reparse point"));
        }
    }
    if !canonical.is_dir() {
        return Err(fail("OUTPUT_IO", "approved path is not a directory"));
    }
    Ok(canonical)
}
fn approved_parent(destination: &Path, policy: &Policy) -> Result<(PathBuf, OsString)> {
    if !lexical(destination) {
        return Err(fail(
            "POLICY_DENIED",
            "output must be absolute and contain no parent traversal",
        ));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| fail("POLICY_DENIED", "output needs a parent"))?;
    let parent = checked_directory(parent, policy)?;
    let name = destination
        .file_name()
        .ok_or_else(|| fail("POLICY_DENIED", "output needs a name"))?
        .to_owned();
    Ok((parent, name))
}
pub(crate) fn check_spill_directory(policy: &Policy, phase: Phase) -> Result<()> {
    if let Some(directory) = &policy.spill_directory
        && (!lexical(directory) || !under_output_root(directory, policy))
    {
        return Err(Error::new(
            "POLICY_DENIED",
            phase,
            format!(
                "spill_directory {} must be absolute and under an allowed output root",
                directory.display()
            ),
        ));
    }
    Ok(())
}
pub(crate) fn open_spill_directory(directory: &Path, policy: &Policy) -> Result<File> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let path = checked_directory(directory, policy).map_err(|mut error| {
        error.phase = Phase::Source;
        error.message = format!("spill_directory {}: {}", directory.display(), error.message);
        error
    })?;
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| {
            let mut error = io_error(error);
            error.phase = Phase::Source;
            error
        })
}
fn stage_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.strip_prefix(STAGE_PREFIX).is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
/// Files of the bundle, and the lock that keeps another run from removing the stage.
fn staged_file_name(name: &[u8]) -> bool {
    name == STAGE_LOCK.as_bytes() || bundle_file_name(name)
}

struct Stage {
    path: PathBuf,
    files: Vec<String>,
    lock: Option<File>,
    done: bool,
}
impl Stage {
    fn create(parent: &Path) -> Result<Self> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|error| io_error(std::io::Error::other(error)))?;
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = parent.join(format!("{STAGE_PREFIX}{suffix}"));
        create_private_directory(&path)?;
        let lock_path = path.join(STAGE_LOCK);
        let lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|error| {
                let _ = std::fs::remove_dir(&path);
                io_error(error)
            })?;
        lock.try_lock().map_err(|error| {
            let _ = std::fs::remove_file(&lock_path);
            let _ = std::fs::remove_dir(&path);
            io_error(error.into())
        })?;
        Ok(Self {
            path,
            files: vec![STAGE_LOCK.into()],
            lock: Some(lock),
            done: false,
        })
    }
    fn file(&mut self, filename: &str) -> Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(filename))
            .map_err(io_error)?;
        self.files.push(filename.to_owned());
        Ok(file)
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        std::fs::rename(self.path.join(from), self.path.join(to)).map_err(io_error)?;
        if let Some(file) = self.files.iter_mut().find(|file| file.as_str() == from) {
            *file = to.into();
        }
        Ok(())
    }
    fn cleanup(&mut self) -> Vec<Leftover> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        drop(self.lock.take());
        let mut leftovers = Vec::new();
        for file in self.files.drain(..) {
            if let Err(error) = std::fs::remove_file(self.path.join(&file)) {
                leftovers.push(Leftover {
                    path: self.path.join(file),
                    error: error.to_string(),
                });
            }
        }
        if let Err(error) = std::fs::remove_dir(&self.path) {
            leftovers.push(Leftover {
                path: self.path.clone(),
                error: error.to_string(),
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
enum TableWriter<'a> {
    Columnar(Box<ColumnarWriter<'a>>),
    Csv(csv::Writer<BudgetWriter<'a>>),
    Evidence(BufWriter<BudgetWriter<'a>>),
}
struct TableFile<'a> {
    writer: TableWriter<'a>,
    columns: Vec<String>,
    filename: String,
}
pub(crate) struct Staged<'a> {
    pub(crate) format: BundleFormat,
    parent: PathBuf,
    destination: PathBuf,
    stage: Option<Stage>,
    tables: BTreeMap<String, TableFile<'a>>,
    total: Arc<AtomicUsize>,
    pending_evidence: Arc<AtomicUsize>,
    limit: usize,
    cancel: &'a dyn Cancellation,
}
impl<'a> Staged<'a> {
    pub(crate) fn open(
        destination: &Path,
        policy: &Policy,
        cancel: &'a dyn Cancellation,
    ) -> Result<Self> {
        let (parent, name) = approved_parent(destination, policy)?;
        let destination = parent.join(name);
        match std::fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(fail(
                    "DESTINATION_EXISTS",
                    "destination already exists; inspect its manifest instead of retrying",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(io_error(error)),
        }
        Ok(Self {
            parent,
            destination,
            stage: None,
            tables: BTreeMap::new(),
            format: BundleFormat::Csv,
            total: Arc::new(AtomicUsize::new(0)),
            pending_evidence: Arc::new(AtomicUsize::new(0)),
            limit: policy.limits.output_bytes,
            cancel,
        })
    }
    pub(crate) fn start(&mut self) -> Result<()> {
        if self.stage.is_some() {
            return Ok(());
        }
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled before staging"));
        }
        self.stage = Some(Stage::create(&self.parent)?);
        self.cancel.entered(RunPhase::Write);
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing the bundle"));
        }
        Ok(())
    }
    pub(crate) fn has(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }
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
        if bytes
            > self
                .limit
                .saturating_sub(self.total.load(Ordering::Relaxed))
                .saturating_sub(self.pending_evidence.load(Ordering::Relaxed))
        {
            return Err(writer_error("RESOURCE_LIMIT".into()));
        }
        self.pending_evidence.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }
    pub(crate) fn evidence_rows(&mut self, table: &str, rows: &[u8]) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Evidence(writer)) = self.tables.get_mut(table).map(|f| &mut f.writer)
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
        let writer = BudgetWriter {
            file: self.stage.as_mut().unwrap().file(filename)?,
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
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        self.start()?;
        let flag = self.cancel.flag();
        let mut locations = BTreeMap::new();
        for (index, (table, file)) in std::mem::take(&mut self.tables).into_iter().enumerate() {
            match file.writer {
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
                .unwrap()
                .rename(&file.filename, &published)?;
            locations.insert(table, published);
        }
        let companion = if self.format == BundleFormat::Csv {
            serde_json::json!({"tables":schema,"csv":{"encoding":"UTF-8","delimiter":",","quoting":"RFC4180","record_ending":"LF","header_rows":1,"null":"\\N","non_null_backslash_prefix":"double first backslash","files":locations}})
        } else {
            serde_json::json!({"tables":schema,"columnar":{"format":self.format,"files":locations}})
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
        let from: Vec<u16> = self
            .stage
            .as_ref()
            .unwrap()
            .path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let to: Vec<u16> = self
            .destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            let error = std::io::Error::last_os_error();
            let code = if matches!(error.raw_os_error(), Some(80 | 183)) {
                "DESTINATION_EXISTS"
            } else {
                "OUTPUT_IO"
            };
            return Err(fail(code, format!("no-replace move: {error}")));
        }
        Ok(self.total.load(Ordering::Relaxed))
    }
    pub(crate) fn commit(
        mut self,
        schema: &serde_json::Value,
        manifest: &serde_json::Value,
    ) -> std::result::Result<Published, DeliveryFailure> {
        match self.publish(schema, manifest) {
            Ok(bytes) => {
                let mut stage = self.stage.take().unwrap();
                let staging_path = stage.path.clone();
                stage.done = true;
                drop(stage);
                self.cancel.entered(RunPhase::Committed);
                Ok(Published {
                    bytes,
                    cleanup: DeliveryCleanup {
                        staging: Some(staging_path),
                        committed: true,
                        leftovers: vec![],
                    },
                })
            }
            Err(error) => Err(self.fail(error)),
        }
    }
    pub(crate) fn abort(&mut self) -> DeliveryCleanup {
        self.tables.clear();
        let Some(mut stage) = self.stage.take() else {
            return DeliveryCleanup::default();
        };
        let path = stage.path.clone();
        DeliveryCleanup {
            staging: Some(path),
            committed: false,
            leftovers: stage.cleanup(),
        }
    }
    pub(crate) fn started(&self) -> bool {
        self.stage.is_some()
    }
    pub(crate) fn fail(&mut self, mut error: Error) -> DeliveryFailure {
        let cleanup = self.abort();
        if !cleanup.leftovers.is_empty() {
            error.context = Some(leftover_context(&cleanup));
        }
        DeliveryFailure { error, cleanup }
    }
}
pub fn cleanup_staging(directory: &Path, policy: &Policy) -> Result<StagingCleanup> {
    let parent = checked_directory(directory, policy)?;
    let mut report = StagingCleanup::default();
    for entry in std::fs::read_dir(&parent).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let path = entry.path();
        let name = entry.file_name();
        if !stage_name(&name) {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(io_error)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse(&metadata) {
            report.skipped.push(Skipped {
                path,
                reason: "not a real staging directory".into(),
            });
            continue;
        }
        let lock_path = path.join(STAGE_LOCK);
        let lock = match OpenOptions::new().write(true).open(&lock_path) {
            Ok(lock) => lock,
            Err(_) => {
                report.skipped.push(Skipped {
                    path,
                    reason: "unreadable staging lock".into(),
                });
                continue;
            }
        };
        if lock.try_lock().is_err() {
            report.skipped.push(Skipped {
                path,
                reason: "active".into(),
            });
            continue;
        }
        let files: Vec<_> = std::fs::read_dir(&path)
            .map_err(io_error)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_error)?;
        if files.iter().any(|file| {
            !staged_file_name(&file.file_name().to_string_lossy().as_bytes())
                || file.file_type().map(|kind| !kind.is_file()).unwrap_or(true)
        }) {
            report.skipped.push(Skipped {
                path,
                reason: "unrecognized contents".into(),
            });
            continue;
        }
        drop(lock);
        let mut clean = true;
        for file in files {
            if let Err(error) = std::fs::remove_file(file.path()) {
                clean = false;
                report.leftovers.push(Leftover {
                    path: file.path(),
                    error: error.to_string(),
                });
            }
        }
        if clean {
            match std::fs::remove_dir(&path) {
                Ok(()) => report.removed.push(path),
                Err(error) => report.leftovers.push(Leftover {
                    path,
                    error: error.to_string(),
                }),
            }
        }
    }
    Ok(report)
}
