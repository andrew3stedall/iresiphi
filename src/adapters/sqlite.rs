//! Reads tables and views of a SQLite database file. The contract is in
//! docs/spec/slice-3.md.
//!
//! The database file is read once under the read policy and byte limits, like
//! every other source, into one image. Every connection of the run queries that image
//! read-only and in place. The fingerprint therefore identifies exactly the data the
//! queries saw.
//!
//! Values are converted by their own storage class and never through a float.
//! A pushed eligibility predicate (`crate::placement`) is evaluated by SQLite
//! during the scan, after source-side checks over every record of the table.
use super::{
    budgets::limit,
    check_cancel, err,
    formats::{Format, Formats},
    readings::Stored,
    rows::RowSink,
    values::{ValueFailures, misfit, value_from_text},
};
use crate::model::*;
use crate::placement::{Pushed, ScanAt, SqlValue, column, quoted};
use bytes::Bytes;
use rusqlite::{Connection, OptionalExtension, config::DbConfig, types::ValueRef};
use std::collections::BTreeSet;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};

/// What one scan of a SQLite table produced.
pub(super) struct Scan {
    /// Records in the table, whether or not they were scanned.
    pub total_rows: usize,
    /// Placement record for the manifest, when a predicate was planned for this source.
    pub placement: Option<serde_json::Value>,
    /// What the source-side checks found, for a later read of the same image. None
    /// when nothing asked for them.
    pub checked: Option<Checked>,
}

fn sql_error(e: rusqlite::Error) -> Error {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        return err("CANCELLED", "SQLite query cancelled");
    }
    if let rusqlite::Error::SqliteFailure(_, Some(message)) = &e {
        // SQLite includes the evaluated path in these errors. A generated
        // column can take the path from another cell in the record.
        if let Some((reason @ ("bad JSON path" | "not an array element"), _)) =
            message.split_once(": ")
        {
            return err("INVALID_SQLITE", reason);
        }
    }
    err("INVALID_SQLITE", e.to_string())
}

/// Keep the borrowed cancellation flag alive until SQLite's callback is removed.
/// The connection executes synchronously; the guard's holder has it to itself.
struct QueryCancellation<'a> {
    conn: &'a Connection,
    _cancel: &'a AtomicBool,
}
impl<'a> QueryCancellation<'a> {
    fn install(conn: &'a Connection, cancel: &'a AtomicBool) -> Self {
        unsafe extern "C" fn cancelled(data: *mut std::ffi::c_void) -> std::ffi::c_int {
            // SAFETY: install borrows the flag for the guard's lifetime; Drop
            // removes the callback before either borrow can end.
            unsafe { (&*data.cast::<AtomicBool>()).load(Ordering::Relaxed) as _ }
        }
        // SAFETY: the callback does not unwind, and the flag remains borrowed
        // until the callback is removed in Drop. These guards are not nested.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(
                conn.handle(),
                1000,
                Some(cancelled),
                std::ptr::from_ref(cancel).cast_mut().cast(),
            );
        }
        Self {
            conn,
            _cancel: cancel,
        }
    }
}
impl Drop for QueryCancellation<'_> {
    fn drop(&mut self) {
        // SAFETY: the connection is still borrowed and no query outlives this guard.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(
                self.conn.handle(),
                0,
                None,
                std::ptr::null_mut(),
            );
        }
    }
}

/// A connection to a read-only database image that it shares with others.
pub(super) struct ImageConnection {
    // Declared first, so it is dropped, and closed, before `image` lets the bytes go.
    conn: Connection,
    _image: Bytes,
}

// There is no DerefMut: with `&mut Connection` a caller could put another database in
// place of the image.
impl Deref for ImageConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

/// Open the image as a read-only database, which SQLite reads in place.
pub(super) fn open(image: &Bytes) -> Result<ImageConnection> {
    if image.is_empty() {
        return Err(err("INVALID_SQLITE", "the database file is empty"));
    }
    let conn = Connection::open_in_memory().map_err(sql_error)?;
    let len = image.len() as rusqlite::ffi::sqlite3_int64;
    // SAFETY: the pointer outlives every use, because an ImageConnection closes `conn`
    // before it drops its share of the image, and on a failure here `conn` drops while
    // the caller still holds the image. No other database can take its place: only
    // `&Connection` is given out and no ATTACH runs. SQLite never writes, grows or frees
    // the image, because it is attached read-only, not resizeable and not owned. Each
    // connection has its own in-memory store over the bytes, which nobody writes, so
    // several threads may read them.
    let code = unsafe {
        rusqlite::ffi::sqlite3_deserialize(
            conn.handle(),
            c"main".as_ptr(),
            image.as_ptr().cast_mut(),
            len,
            len,
            rusqlite::ffi::SQLITE_DESERIALIZE_READONLY,
        )
    };
    if code != rusqlite::ffi::SQLITE_OK {
        let failure = rusqlite::ffi::Error::new(code);
        return Err(sql_error(rusqlite::Error::SqliteFailure(failure, None)));
    }
    // The file is untrusted input: its schema may not run functions or virtual
    // tables with side effects.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(sql_error)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
        .map_err(sql_error)?;
    Ok(ImageConnection {
        conn,
        _image: image.clone(),
    })
}

/// The bound table, its rowid alias and the column of each declared field.
struct Table<'a> {
    name: String,
    rowid: &'static str,
    columns: Vec<(&'a String, &'a Field, &'a str)>,
}

fn table<'a>(conn: &Connection, source: &'a Source, binding: &Binding) -> Result<Table<'a>> {
    let name = match binding.settings.get("table") {
        Some(serde_json::Value::String(name)) if !name.is_empty() => name.clone(),
        _ => {
            return Err(err(
                "INVALID_BINDING",
                "a sqlite binding names one table in settings.table",
            )
            .with_remediation(
                "Name the table in the binding. To see which tables a database has, inspect it without one.",
            ));
        }
    };
    if source.projection.array.is_some() || source.projection.fields.values().any(|f| f.header) {
        return Err(err(
            "INVALID_PROJECTION",
            "a sqlite projection reads table columns; it declares no array and no header fields",
        ));
    }
    let present = column_names(conn, &name)?;
    let columns = source
        .projection
        .fields
        .iter()
        .map(|(field, declared)| {
            let column = column(Adapter::Sqlite, declared);
            if present.iter().any(|name| name == column) {
                Ok((field, declared, column))
            } else {
                Err(err(
                    "INVALID_PROJECTION",
                    format!("declared SQLite column {column} is not present in the source"),
                ))
            }
        })
        .collect::<Result<_>>()?;
    let rowid = rowid_alias(&name, &present)?;
    Ok(Table {
        name,
        rowid,
        columns,
    })
}

/// Where the records of a table are in its database file, and what each of them holds.
pub(super) struct StoredTable {
    /// The number of the page from which all others of the table are found.
    pub(super) root: u32,
    /// The columns of a record, in its order.
    pub(super) columns: Vec<StoredColumn>,
    /// Whether SQLite may count the records of the table elsewhere, in an index.
    pub(super) is_indexed: bool,
}

pub(super) struct StoredColumn {
    pub(super) name: String,
    /// Whether the value is the rowid, so that a record does not hold it.
    pub(super) is_rowid: bool,
    /// Whether SQLite may make a float of a whole number that a record holds.
    pub(super) reads_real: bool,
    /// Whether the value is missing in a record from before the column was added.
    pub(super) null_before: bool,
}

/// How the table that `source` reads is stored. None when a record holds something else than
/// the values that SQLite gives for its columns, one after another.
pub(super) fn stored(
    conn: &Connection,
    source: &Source,
    binding: &Binding,
) -> Result<Option<StoredTable>> {
    let table = table(conn, source, binding)?;
    let name = &table.name;
    let encoding: String = conn
        .query_row("PRAGMA encoding", [], |r| r.get(0))
        .map_err(sql_error)?;
    let root: Option<u32> = conn
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    // Every primary key has an index, except one that is the rowid.
    let (is_indexed, key_is_indexed): (bool, bool) = conn
        .query_row(
            "SELECT count(*) > 0, total(origin = 'pk') > 0 FROM pragma_index_list(?1)",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql_error)?;
    let mut info = conn
        .prepare(
            "SELECT name, type, pk > 0, dflt_value IS NULL, hidden FROM pragma_table_xinfo(?1) ORDER BY cid",
        )
        .map_err(sql_error)?;
    let mut generated = false;
    let columns = info
        .query_map([name], |r| {
            let kind = r.get::<_, String>(1)?.to_ascii_uppercase();
            let is_key: bool = r.get(2)?;
            generated |= r.get::<_, i64>(4)? != 0;
            Ok(StoredColumn {
                name: r.get(0)?,
                is_rowid: is_key && !key_is_indexed,
                reads_real: ["REAL", "FLOA", "DOUB"]
                    .iter()
                    .any(|part| kind.contains(part)),
                null_before: r.get(3)?,
            })
        })
        .map_err(sql_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql_error)?;
    let plain = encoding == "UTF-8" && !generated;
    Ok(root.filter(|_| plain).map(|root| StoredTable {
        root,
        columns,
        is_indexed,
    }))
}

/// How many records the table that `source` reads has.
pub(super) fn count(
    conn: &Connection,
    source: &Source,
    binding: &Binding,
    cancel: &AtomicBool,
) -> Result<usize> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    count_of(conn, &table(conn, source, binding)?)
}

fn count_of(conn: &Connection, table: &Table<'_>) -> Result<usize> {
    let count = format!("SELECT count(*) FROM {}", quoted(&table.name));
    let count: i64 = conn
        .query_row(&count, [], |r| r.get(0))
        .map_err(sql_error)?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// The columns of an ordinary table, which are the only ones that are read.
pub(super) fn column_names(conn: &Connection, name: &str) -> Result<Vec<String>> {
    let mut found = conn
        .prepare("SELECT type, wr FROM pragma_table_list WHERE schema = 'main' AND name = ?1")
        .map_err(sql_error)?;
    let kind: Option<(String, i64)> = found
        .query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql_error)?
        .next()
        .transpose()
        .map_err(sql_error)?;
    match kind {
        None => {
            return Err(err(
                "INVALID_BINDING",
                format!("declared SQLite table {name} does not exist"),
            ));
        }
        Some((kind, without_rowid)) if kind != "table" || without_rowid != 0 => {
            return Err(err(
                "INVALID_BINDING",
                format!(
                    "{name} is not an ordinary rowid table; views, virtual tables and WITHOUT ROWID tables are not supported"
                ),
            ));
        }
        Some(_) => {}
    }
    let mut info = conn
        .prepare("SELECT name FROM pragma_table_xinfo(?1)")
        .map_err(sql_error)?;
    info.query_map([name], |r| r.get(0))
        .map_err(sql_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql_error)
}

/// The ordinary tables of a database, by name.
pub(super) fn table_names(conn: &Connection) -> Result<Vec<String>> {
    let mut names = conn
        .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND wr = 0 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name")
        .map_err(sql_error)?;
    names
        .query_map([], |r| r.get(0))
        .map_err(sql_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql_error)
}

/// The name that a table with these columns gives its rowid.
fn rowid_alias(name: &str, columns: &[String]) -> Result<&'static str> {
    ["rowid", "_rowid_", "oid"]
        .into_iter()
        .find(|alias| !columns.iter().any(|c| c.eq_ignore_ascii_case(alias)))
        .ok_or_else(|| {
            err(
                "INVALID_BINDING",
                format!("{name} hides every rowid alias behind a column"),
            )
        })
}

/// A stored value before any type is asked of it.
pub(super) type Untyped<'a> = Option<(Stored, std::borrow::Cow<'a, str>)>;

/// Pass every record of a table to `each`, with its rowid and the values of `columns`.
pub(super) fn each_record(
    conn: &Connection,
    name: &str,
    columns: &[String],
    limits: &Limits,
    cancel: &AtomicBool,
    mut each: impl FnMut(i64, &[Untyped<'_>]),
) -> Result<()> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    let rowid = rowid_alias(name, columns)?;
    let selected: Vec<_> = columns.iter().map(|column| quoted(column)).collect();
    let mut statement = conn
        .prepare(&format!(
            "SELECT {rowid}, {} FROM {} AS iresiphi_target ORDER BY {rowid}",
            selected.join(", "),
            quoted(name)
        ))
        .map_err(sql_error)?;
    let mut records = statement.query([]).map_err(sql_error)?;
    while let Some(record) = records.next().map_err(sql_error)? {
        check_cancel(cancel)?;
        let id = record.get(0).map_err(sql_error)?;
        let values = (1..=columns.len()).map(|at| {
            Ok(match record.get_ref(at).map_err(sql_error)? {
                ValueRef::Null => None,
                ValueRef::Integer(n) => Some((Stored::Number, n.to_string().into())),
                ValueRef::Real(n) => Some((Stored::Real, n.to_string().into())),
                ValueRef::Blob(_) => Some((Stored::Blob, "".into())),
                ValueRef::Text(text) => {
                    let what = "single SQLite text value bytes";
                    limit(text.len() <= limits.field_bytes, what)?;
                    Some(match std::str::from_utf8(text) {
                        Ok(text) => (Stored::Text, text.into()),
                        Err(_) => (Stored::Other, "".into()),
                    })
                }
            })
        });
        each(id, &values.collect::<Result<Vec<_>>>()?);
    }
    Ok(())
}

/// Compare the table with the declared columns. With `required`, also check that the
/// database allows a condition the policy needs at the source. No record is read.
pub(super) fn inspect(
    source: &Source,
    binding: &Binding,
    conn: &Connection,
    required: Option<&Pushed>,
) -> Result<()> {
    table(conn, source, binding)?;
    if let Some(pushed) = required {
        let encoding: String = conn
            .query_row("PRAGMA encoding", [], |r| r.get(0))
            .map_err(sql_error)?;
        if encoding != "UTF-8" {
            return Err(Error::new("PLACEMENT_INFEASIBLE", Phase::Source, format!("policy placement require_source cannot be met for {}: the database stores text as {encoding}", pushed.stage)).with_subject(pushed.stage.clone()).with_remediation("Use placement prefer_source or local; the policy is not overridden."));
        }
    }
    Ok(())
}

/// The SQL storage classes a declared type accepts, as `typeof` names them.
fn storage_classes(field: &Field) -> Vec<&'static str> {
    let mut classes = match field.data_type {
        Type::Int64 | Type::Boolean => vec!["integer"],
        Type::String | Type::Date | Type::Timestamp => vec!["text"],
        Type::Decimal => vec!["text", "integer"],
    };
    if field.nullable {
        classes.push("null");
    }
    classes
}

/// Why a scan must stay local.
#[derive(Clone)]
pub(super) enum Fallback {
    Encoding(String),
    Data(String),
}
impl Fallback {
    pub(super) fn is_encoding(&self) -> bool {
        matches!(self, Self::Encoding(_))
    }
    pub(super) fn reason(&self) -> &str {
        match self {
            Self::Encoding(reason) | Self::Data(reason) => reason,
        }
    }
}
impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

/// What the source-side checks of one source found. The image they ran on never
/// changes, so one outcome holds for every read of the run.
#[derive(Clone)]
pub(super) enum Checked {
    Passed,
    Fallback(Fallback),
}
impl Checked {
    fn fallback(&self) -> Option<&Fallback> {
        match self {
            Self::Passed => None,
            Self::Fallback(reason) => Some(reason),
        }
    }
}
impl From<Option<Fallback>> for Checked {
    fn from(found: Option<Fallback>) -> Self {
        found.map_or(Self::Passed, Self::Fallback)
    }
}

/// Checks a pushed scan would otherwise skip for the records it does not read:
/// identity presence and uniqueness, nullability and storage classes, over
/// every record of the table. Returns why the scan must stay local, if it must.
fn source_checks(
    conn: &Connection,
    source: &Source,
    table: &Table<'_>,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Option<Fallback>> {
    let encoding: String = conn
        .query_row("PRAGMA encoding", [], |r| r.get(0))
        .map_err(sql_error)?;
    if encoding != "UTF-8" {
        return Ok(Some(Fallback::Encoding(format!(
            "the database stores text as {encoding}; bytewise text comparison at the source would not match the local executor's"
        ))));
    }
    let name = quoted(&table.name);
    let mut violations = vec![];
    let mut identity = vec![];
    for (field, declared, column) in &table.columns {
        let column = quoted(column);
        let classes = storage_classes(declared)
            .iter()
            .map(|c| format!("'{c}'"))
            .collect::<Vec<_>>()
            .join(", ");
        violations.push(format!("typeof({column}) NOT IN ({classes})"));
        violations.push(format!(
            "(typeof({column}) = 'text' AND length(CAST({column} AS BLOB)) > {})",
            limits.field_bytes
        ));
        if declared.data_type == Type::Boolean {
            violations.push(format!(
                "({column} IS NOT NULL AND +{column} COLLATE BINARY NOT IN (0, 1))"
            ));
        }
        if source.identity.contains(*field) {
            violations.push(format!("{column} IS NULL"));
            identity.push(format!("+{column} COLLATE BINARY"));
        }
    }
    let violating: i64 = conn
        .query_row(
            &format!(
                "SELECT count(*) FROM {name} WHERE {}",
                violations.join(" OR ")
            ),
            [],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if violating > 0 {
        return Ok(Some(Fallback::Data(format!(
            "{violating} records fail a source-side identity, nullability, field_bytes or storage-class check; the whole table is read locally to diagnose them"
        ))));
    }
    // A from table may have a decimal identity even though reduction keys and
    // target identities cannot. Check that identity with the executor's exact
    // conversion rather than grouping decimal spellings in SQLite.
    if source
        .identity
        .iter()
        .any(|id| source.projection.fields[id].data_type == Type::Decimal)
    {
        let selected = source
            .identity
            .iter()
            .map(|id| quoted(column(Adapter::Sqlite, &source.projection.fields[id])))
            .collect::<Vec<_>>()
            .join(", ");
        let mut statement = conn
            .prepare(&format!("SELECT {selected} FROM {name}"))
            .map_err(sql_error)?;
        let mut records = statement.query([]).map_err(sql_error)?;
        let mut seen = BTreeSet::new();
        while let Some(record) = records.next().map_err(sql_error)? {
            check_cancel(cancel)?;
            let mut key = Vec::new();
            for (i, id) in source.identity.iter().enumerate() {
                let (value, _) = convert(
                    record.get_ref(i).map_err(sql_error)?,
                    id,
                    &source.projection.fields[id],
                    Format::Plain,
                    limits,
                )?;
                match value {
                    Ok(value) => key.push(value),
                    Err(_) => {
                        return Ok(Some(Fallback::Data(
                            "identity requires local value diagnostics".into(),
                        )));
                    }
                }
            }
            // `convert` validated every value, so a key failure is a broken
            // invariant that local diagnostics cannot explain: report it.
            let Some(canonical) = crate::scalar::canonical_key(key.iter())? else {
                return Ok(Some(Fallback::Data(
                    "identity requires local value diagnostics".into(),
                )));
            };
            if !seen.insert(canonical) {
                return Ok(Some(Fallback::Data(
                    "records share an identity; the whole table is read locally to diagnose them"
                        .into(),
                )));
            }
        }
        return Ok(None);
    }
    if !identity.is_empty() {
        let mut duplicated = conn
            .prepare(&format!(
                "SELECT 1 FROM {name} GROUP BY {} HAVING count(*) > 1 LIMIT 1",
                identity.join(", ")
            ))
            .map_err(sql_error)?;
        if duplicated.exists([]).map_err(sql_error)? {
            return Ok(Some(Fallback::Data(
                "records share an identity; the whole table is read locally to diagnose them"
                    .into(),
            )));
        }
    }
    Ok(None)
}

/// Convert one stored value by its own storage class. The outer error is
/// structural (a budget); the inner one is a value failure of this record.
fn convert(
    value: ValueRef<'_>,
    field_name: &str,
    field: &Field,
    format: Format<'_>,
    limits: &Limits,
) -> Result<(Result<Value>, serde_json::Value)> {
    let bad = |stored: &str, value: String| misfit(field_name, field, stored, value);
    Ok(match value {
        ValueRef::Null => (
            value_from_text(None, field_name, field, Format::Plain),
            serde_json::Value::Null,
        ),
        ValueRef::Integer(n) => {
            let converted = match field.data_type {
                Type::Int64 | Type::Decimal => {
                    value_from_text(Some(&n.to_string()), field_name, field, Format::Plain)
                }
                Type::Boolean if n == 0 || n == 1 => Ok(Value::Boolean { value: n == 1 }),
                _ => Err(bad("an INTEGER", n.to_string())),
            };
            (converted, serde_json::Value::Number(n.into()))
        }
        ValueRef::Text(bytes) => {
            limit(
                bytes.len() <= limits.field_bytes,
                "single SQLite text value bytes",
            )?;
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    let converted = match field.data_type {
                        Type::String | Type::Date | Type::Decimal | Type::Timestamp => {
                            value_from_text(Some(text), field_name, field, format)
                        }
                        _ => Err(bad("TEXT", text.into())),
                    };
                    (converted, serde_json::Value::String(text.into()))
                }
                Err(_) => (
                    Err(bad("text that is not UTF-8", "<invalid text>".into())),
                    serde_json::Value::String("<invalid text>".into()),
                ),
            }
        }
        // REAL has no exact decimal value, so it is never converted.
        ValueRef::Real(n) => (
            Err(bad("a REAL, which is not exact", n.to_string())),
            serde_json::Value::String("<real>".into()),
        ),
        ValueRef::Blob(_) => (
            Err(bad("a BLOB", "<blob>".into())),
            serde_json::Value::String("<blob>".into()),
        ),
    })
}

/// One stored record as the executor sees it, and the first value that failed
/// to convert. The first column of `record` is the rowid.
fn record_row(
    record: &rusqlite::Row<'_>,
    table: &Table<'_>,
    formats: &Formats,
    names: &crate::record::FieldNames,
    reference: &SourceReference,
    policy: &Policy,
) -> Result<(Row, Option<Error>)> {
    let id: i64 = record.get(0).map_err(sql_error)?;
    let mut row = crate::adapters::blank_row(names, reference);
    row.reference.location = format!("rowid:{id}");
    let mut failure = None;
    for (i, (field, declared, _)) in table.columns.iter().enumerate() {
        let stored = record.get_ref(i + 1).map_err(sql_error)?;
        let (converted, raw) = convert(stored, field, declared, formats.of(field), &policy.limits)?;
        row.raw.insert((*field).clone(), raw);
        match converted {
            Ok(value) => {
                row.fields.insert((*field).clone(), value);
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    Ok((row, failure))
}

/// Rowids bound in one fetch query; far below SQLite's parameter limit.
const FETCH_ROWIDS: usize = 512;

/// The records at `rowids` (ascending, distinct) of the bound table, read again
/// from the open snapshot exactly as [`read`] built them. Every rowid was read
/// before, so a missing record or a value that no longer converts means the
/// snapshot changed.
pub(super) fn fetch(
    source: &Source,
    binding: &Binding,
    conn: &Connection,
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    rowids: &[i64],
) -> Result<Vec<Row>> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    let table = table(conn, source, binding)?;
    let formats = Formats::from_binding(source, binding)?;
    let name = quoted(&table.name);
    let selected = table
        .columns
        .iter()
        .map(|(_, _, column)| quoted(column))
        .collect::<Vec<_>>()
        .join(", ");
    let rowid = table.rowid;
    let names = crate::adapters::projected_names(source);
    let mut rows = Vec::with_capacity(rowids.len());
    for chunk in rowids.chunks(FETCH_ROWIDS) {
        check_cancel(cancel)?;
        let marks = vec!["?"; chunk.len()].join(", ");
        let mut statement = conn
            .prepare(&format!(
                "SELECT {rowid}, {selected} FROM {name} AS iresiphi_target WHERE {rowid} IN ({marks}) ORDER BY {rowid}"
            ))
            .map_err(sql_error)?;
        let mut records = statement
            .query(rusqlite::params_from_iter(chunk.iter()))
            .map_err(sql_error)?;
        while let Some(record) = records.next().map_err(sql_error)? {
            let (row, failure) = record_row(record, &table, &formats, &names, reference, policy)?;
            if let Some(error) = failure {
                return Err(err(
                    "SOURCE_CHANGED",
                    format!("a record read again no longer converts: {}", error.message),
                ));
            }
            rows.push(row);
        }
    }
    if rows.len() != rowids.len() {
        return Err(err(
            "SOURCE_CHANGED",
            format!(
                "{} of {} records read again were found",
                rows.len(),
                rowids.len()
            ),
        ));
    }
    Ok(rows)
}

/// Read the bound table as typed, referenced records in ascending rowid order.
/// With `pushed`, SQLite evaluates the predicate and only passing records cross
/// into the executor, provided the source-side checks pass over every record.
/// `checked` is what they found before, and they run here only without it.
pub(super) fn read(
    source: &Source,
    binding: &Binding,
    conn: &Connection,
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    pushed: Option<&Pushed>,
    checked: Option<&Checked>,
    rows: &mut dyn RowSink,
) -> Result<Scan> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    let table = table(&conn, source, binding)?;
    let formats = Formats::from_binding(source, binding)?;
    let name = quoted(&table.name);
    let checked = match (checked, pushed) {
        (Some(checked), _) => Some(checked.clone()),
        (None, Some(_)) => {
            Some(source_checks(conn, source, &table, &policy.limits, cancel)?.into())
        }
        (None, None) => None,
    };
    let fallback = checked.as_ref().and_then(Checked::fallback);
    if let (Some(reason), Placement::RequireSource, Some(pushed)) =
        (fallback, policy.placement, pushed)
    {
        // Check failures are diagnosed by the local read below; an encoding the
        // source cannot compare in is a placement the policy forbids.
        if reason.is_encoding() {
            return Err(Error::new(
                "PLACEMENT_INFEASIBLE",
                Phase::Source,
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
    }
    let filter = pushed.filter(|_| fallback.is_none());
    check_cancel(cancel)?;
    let total_rows = count_of(conn, &table)?;
    let selected = table
        .columns
        .iter()
        .map(|(_, _, column)| quoted(column))
        .collect::<Vec<_>>()
        .join(", ");
    let condition = filter
        .map(|p| format!(" WHERE {}", p.sql))
        .unwrap_or_default();
    let rowid = table.rowid;
    let mut statement = conn
        .prepare(&format!(
            "SELECT {rowid}, {selected} FROM {name} AS iresiphi_target{condition} ORDER BY {rowid}"
        ))
        .map_err(sql_error)?;
    let parameters = filter
        .map(|p| p.parameters.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|p| match p {
            SqlValue::Integer(n) => rusqlite::types::Value::Integer(*n),
            SqlValue::Text(text) | SqlValue::Date(text) => {
                rusqlite::types::Value::Text(text.clone())
            }
            SqlValue::Boolean(b) => rusqlite::types::Value::Integer(i64::from(*b)),
        });
    let mut records = statement
        .query(rusqlite::params_from_iter(parameters))
        .map_err(sql_error)?;
    let names = crate::adapters::projected_names(source);
    let mut failures = ValueFailures::default();
    while let Some(record) = records.next().map_err(sql_error)? {
        check_cancel(cancel)?;
        let (row, failure) = record_row(record, &table, &formats, &names, reference, policy)?;
        match failure {
            None => rows.push(row)?,
            Some(error) => failures.record(error, &row.reference)?,
        }
    }
    failures.finish(policy)?;
    let placement = pushed.map(|p| match fallback {
        None => serde_json::json!({
            "scan": ScanAt::Source,
            "operation": p.stage,
            "checks": {
                "identity": "full: every record, at the source",
                "nullability": "full: every record, at the source",
                "storage_classes": "full: every record, at the source",
                "field_bytes": "full: every record, at the source",
                "boolean_values": "full: every record, at the source",
                "text_formats": "date text, decimal text, and valid UTF-8: scanned records only",
                "lookups": if p.stage.starts_with("relationship:") { "full: every delivered from record; target reduction preserves all candidates" } else { "scanned records only" },
            },
        }),
        Some(reason) => serde_json::json!({
            "scan": ScanAt::Local,
            "operation": p.stage,
            "reason": reason.reason(),
        }),
    });
    Ok(Scan {
        total_rows,
        placement,
        checked,
    })
}

/// Preflight without delivering or charging decoded records.
pub(super) fn preflight(
    conn: &Connection,
    source: &Source,
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Option<Fallback>> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    let table = table(conn, source, binding)?;
    let _ = Formats::from_binding(source, binding)?;
    source_checks(conn, source, &table, &policy.limits, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The bytes of a database with one table of `megabytes` rows, each 1 MiB.
    fn image(megabytes: usize) -> Bytes {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE items (body BLOB)")
            .unwrap();
        for _ in 0..megabytes {
            conn.execute("INSERT INTO items VALUES (zeroblob(1048576))", [])
                .unwrap();
        }
        conn.close().unwrap();
        std::fs::read(path).unwrap().into()
    }

    #[test]
    fn two_connections_share_one_image() {
        // SAFETY: the function only reads a counter that SQLite guards itself.
        let used = || unsafe { rusqlite::ffi::sqlite3_memory_used() };
        let count = |conn: &Connection| {
            conn.query_row("SELECT sum(length(body)) FROM items", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        let image = image(8);
        let before = used();
        let first = open(&image).unwrap();
        let one = used();
        let second = open(&image).unwrap();
        let two = used();
        // The counter covers the whole process. Tests beside this one use little.
        assert!(one - before < 2 << 20, "first grew by {}", one - before);
        assert!(two - one < 2 << 20, "second grew by {}", two - one);
        assert_eq!(count(&first), 8 << 20);
        drop(first);
        drop(image);
        assert_eq!(count(&second), 8 << 20);
    }

    #[test]
    fn opening_an_image_never_writes_it() {
        let image = image(1);
        let hash = || crate::validation::hex(&Sha256::digest(&image[..]));
        let before = hash();
        let conn = open(&image).unwrap();
        let error = conn.execute_batch("PRAGMA user_version = 7").unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ReadOnly)
        );
        assert_eq!(sql_error(error).code, "INVALID_SQLITE");
        drop(conn);
        assert_eq!(hash(), before);
    }

    #[test]
    fn cancellation_interrupts_a_query_before_it_delivers_a_record() {
        let conn = Connection::open_in_memory().unwrap();
        let cancel = AtomicBool::new(true);
        let query = "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) SELECT sum(x) FROM n";
        {
            let _guard = QueryCancellation::install(&conn, &cancel);
            let error = conn
                .query_row(query, [], |row| row.get::<_, i64>(0))
                .unwrap_err();
            assert_eq!(sql_error(error).code, "CANCELLED");
        }
        // The callback must not retain its borrowed flag after the guard ends.
        assert_eq!(
            conn.query_row(query, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            50_005_000
        );
    }

    #[test]
    fn decimal_identity_preflight_observes_cancellation() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id TEXT); INSERT INTO items VALUES ('1.00'), ('2.00')",
        )
        .unwrap();
        let source: Source = serde_json::from_value(serde_json::json!({
            "id":"items", "identity":["id"], "grain":["id"],
            "projection":{"fields":{"id":{"path":"id","data_type":{"kind":"decimal"}}}}
        }))
        .unwrap();
        let binding: Binding = serde_json::from_value(serde_json::json!({
            "adapter":"sqlite", "path":"unused.sqlite", "settings":{"table":"items"}
        }))
        .unwrap();
        let table = table(&conn, &source, &binding).unwrap();
        match source_checks(
            &conn,
            &source,
            &table,
            &Limits::default(),
            &AtomicBool::new(true),
        ) {
            Err(error) => assert_eq!(error.code, "CANCELLED"),
            Ok(_) => panic!("decimal identity scan ignored cancellation"),
        }
    }

    #[test]
    fn a_passed_preflight_is_not_checked_again() {
        let conn = Connection::open_in_memory().unwrap();
        // A REAL is not a storage class an int64 field may hold.
        conn.execute_batch("CREATE TABLE items (id TEXT, n); INSERT INTO items VALUES ('a', 1.5)")
            .unwrap();
        let source: Source = serde_json::from_value(serde_json::json!({
            "id":"items", "identity":["id"], "grain":["id"],
            "projection":{"fields":{
                "id":{"path":"id","data_type":{"kind":"string"}},
                "n":{"path":"n","data_type":{"kind":"int64"}}}}
        }))
        .unwrap();
        let binding: Binding = serde_json::from_value(serde_json::json!({
            "adapter":"sqlite", "path":"unused.sqlite", "settings":{"table":"items"}
        }))
        .unwrap();
        // The condition drops the record, so only the checks can notice its value.
        let pushed = Pushed {
            stage: "output:items/eligibility".into(),
            sql: "\"id\" = 'b'".into(),
            parameters: vec![],
        };
        let reference = SourceReference {
            source: "items".into(),
            binding: "unused".into(),
            fingerprint: "0".repeat(64).into(),
            location: String::new(),
        };
        let read = |checked: Option<&Checked>| {
            let mut each = |_: usize, _: Vec<Row>| Ok(());
            let mut rows = crate::adapters::rows::Batches {
                rows: Vec::new(),
                size: 1,
                first: 0,
                each: &mut each,
            };
            read(
                &source,
                &binding,
                &conn,
                &reference,
                &Policy::default(),
                &AtomicBool::new(false),
                Some(&pushed),
                checked,
                &mut rows,
            )
        };
        let scan = read(Some(&Checked::Passed)).unwrap();
        assert_eq!(scan.placement.unwrap()["scan"], "source");
        assert!(matches!(scan.checked, Some(Checked::Passed)));
        // Without an outcome the checks run, and the local read reports the value.
        let error = read(None).err().unwrap();
        assert_eq!(error.code, "INVALID_VALUE", "{error:?}");
    }
}
