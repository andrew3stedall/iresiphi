//! Windows local bundle delivery.
//!
//! Staging is created as a unique sibling of the destination with a current-user
//! ACL inherited by its files. The final MoveFile operation is same-volume and
//! refuses to replace an existing bundle.
use crate::{
    cancel::{Cancellation, RunPhase},
    model::{Error, Policy, Result, Type, Value},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

const STAGE_PREFIX: &str = ".iresiphi-";
const STAGE_LOCK: &str = ".iresiphi-active.lock";
const SCHEMA_FILE: &str = "schema.json";
const MANIFEST_FILE: &str = "manifest.json";

fn fail(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, "delivery", message)
}
fn io_error(error: std::io::Error) -> Error {
    fail("OUTPUT_IO", error.to_string())
}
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
pub(crate) fn check_spill_directory(policy: &Policy, phase: &str) -> Result<()> {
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
        error.phase = "source".into();
        error.message = format!("spill_directory {}: {}", directory.display(), error.message);
        error
    })?;
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| {
            let mut error = io_error(error);
            error.phase = "source".into();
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
fn staged_file_name(name: &[u8]) -> bool {
    name == SCHEMA_FILE.as_bytes()
        || name == MANIFEST_FILE.as_bytes()
        || name == STAGE_LOCK.as_bytes()
        || [b"table-".as_slice(), b"part-".as_slice()]
            .iter()
            .any(|&prefix| {
                name.strip_prefix(prefix)
                    .and_then(|name| name.strip_suffix(b".csv"))
                    .is_some_and(|digits| {
                        !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
                    })
            })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Leftover {
    pub path: PathBuf,
    pub error: String,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct DeliveryCleanup {
    pub staging: Option<PathBuf>,
    pub committed: bool,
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

struct BudgetWriter<'a> {
    file: File,
    total: Rc<Cell<usize>>,
    pending: Rc<Cell<usize>>,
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
        let pending = self.pending.get();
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
            self.pending.set(pending - count);
        }
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
enum TableWriter<'a> {
    Csv(csv::Writer<BudgetWriter<'a>>),
    Evidence(BufWriter<BudgetWriter<'a>>),
}
struct TableFile<'a> {
    writer: TableWriter<'a>,
    columns: Vec<String>,
    filename: String,
}
pub(crate) struct Staged<'a> {
    parent: PathBuf,
    destination: PathBuf,
    stage: Option<Stage>,
    tables: BTreeMap<String, TableFile<'a>>,
    total: Rc<Cell<usize>>,
    pending: Rc<Cell<usize>>,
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
            total: Rc::new(Cell::new(0)),
            pending: Rc::new(Cell::new(0)),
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
            table.into(),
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
        let budget = BudgetWriter {
            file: self.stage.as_mut().unwrap().file(&filename)?,
            total: self.total.clone(),
            pending: self.pending.clone(),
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
        let (filename, budget) = self.table_file(true)?;
        self.charge_evidence_bytes(12)?;
        let mut writer = BufWriter::with_capacity(128 * 1024, budget);
        writer
            .write_all(b"record_json\n")
            .map_err(|e| writer_error(e.to_string()))?;
        self.tables.insert(
            table.into(),
            TableFile {
                writer: TableWriter::Evidence(writer),
                columns: vec!["record_json".into()],
                filename,
            },
        );
        Ok(())
    }
    pub(crate) fn charge_evidence_bytes(&self, bytes: usize) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        if bytes
            > self
                .limit
                .saturating_sub(self.total.get())
                .saturating_sub(self.pending.get())
        {
            return Err(writer_error("RESOURCE_LIMIT".into()));
        }
        self.pending.set(self.pending.get() + bytes);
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
        self.tables.get(table).map(|f| f.columns.as_slice())
    }
    pub(crate) fn row_text<'t>(
        &mut self,
        table: &str,
        fields: &mut dyn Iterator<Item = &'t str>,
    ) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Csv(writer)) = self.tables.get_mut(table).map(|f| &mut f.writer)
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
        let writer = BudgetWriter {
            file: self.stage.as_mut().unwrap().file(filename)?,
            total: self.total.clone(),
            pending: self.pending.clone(),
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
                TableWriter::Csv(mut writer) => writer.flush(),
                TableWriter::Evidence(mut writer) => writer.flush(),
            }
            .map_err(|e| writer_error(e.to_string()))?;
            let published = format!("table-{index}.csv");
            self.stage
                .as_mut()
                .unwrap()
                .rename(&file.filename, &published)?;
            locations.insert(table, published);
        }
        let companion = serde_json::json!({"tables":schema,"csv":{"encoding":"UTF-8","delimiter":",","quoting":"RFC4180","record_ending":"LF","header_rows":1,"null":"\\N","non_null_backslash_prefix":"double first backslash","files":locations}});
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
        Ok(self.total.get())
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
fn csv_text(value: &Value) -> String {
    let mut bytes = Vec::new();
    push_csv_text(&mut bytes, value);
    String::from_utf8(bytes).expect("value text is UTF-8")
}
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

include!("sink_windows_reader.rs");
