//! Reads tables and views of a SQLite database file. The contract is in
//! docs/spec/slice-3.md.
//!
//! The database file is read once under the read policy and byte limits, like
//! every other source, into one image. Every connection of the run queries that image
//! read-only and in place. The fingerprint therefore identifies exactly the data the
//! queries saw.
//!
//! Values are converted by their own storage class and never through a float.
use super::{
    budgets::limit,
    check_cancel,
    column_rows::RowSink,
    err,
    formats::{Format, Formats},
    readings::Stored,
    values::{ValueFailures, misfit, value_from_text},
};
use crate::model::*;
use crate::placement::{column, quoted};
use bytes::Bytes;
use rusqlite::{Connection, OptionalExtension, config::DbConfig, types::ValueRef};
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Compare the table with the declared columns. No record is read.
pub(super) fn inspect(source: &Source, binding: &Binding, conn: &Connection) -> Result<()> {
    table(conn, source, binding)?;
    Ok(())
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

/// Read the bound table as typed, referenced records in ascending rowid order.
pub(super) fn read(
    source: &Source,
    binding: &Binding,
    conn: &Connection,
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    rows: &mut dyn RowSink,
) -> Result<usize> {
    let _cancellation = QueryCancellation::install(conn, cancel);
    let table = table(conn, source, binding)?;
    let formats = Formats::from_binding(source, binding)?;
    let name = quoted(&table.name);
    check_cancel(cancel)?;
    let total_rows = count_of(conn, &table)?;
    let selected = table
        .columns
        .iter()
        .map(|(_, _, column)| quoted(column))
        .collect::<Vec<_>>()
        .join(", ");
    let rowid = table.rowid;
    let mut statement = conn
        .prepare(&format!(
            "SELECT {rowid}, {selected} FROM {name} ORDER BY {rowid}"
        ))
        .map_err(sql_error)?;
    let mut records = statement.query([]).map_err(sql_error)?;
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
    Ok(total_rows)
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
}
