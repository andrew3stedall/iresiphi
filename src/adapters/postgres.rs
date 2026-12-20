//! Read a PostgreSQL table through an authorized Unix socket and one read-only snapshot.
use super::{
    budgets::{Used, limit},
    check_cancel, err,
    files::open_socket,
    formats::Formats,
    rows::{RowCollector, RowSink},
    values::{ValueFailures, blank_row, projected_names, value_from_text},
};
use crate::model::*;
use futures::{TryStreamExt, pin_mut};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap, future::Future, os::fd::AsRawFd, sync::atomic::AtomicBool,
    time::Duration,
};
use tokio_postgres::{Client, Config, IsolationLevel, NoTls, Transaction, types::Type as PgType};

fn unavailable(_: tokio_postgres::Error) -> Error {
    err(
        "SOURCE_ACCESS",
        "PostgreSQL could not connect or read the declared table",
    )
    .with_remediation("Check the local socket, database, role and SELECT permission.")
}

fn setting<'a>(binding: &'a Binding, name: &str) -> Result<&'a str> {
    binding
        .settings
        .get(name)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 63 && !value.contains('\0'))
        .ok_or_else(|| {
            err(
                "INVALID_BINDING",
                format!("PostgreSQL requires a valid {name} name"),
            )
        })
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Drive socket I/O on a separate runtime, including when a caller has its own.
fn run<T: Send>(cancel: &AtomicBool, read: impl Future<Output = Result<T>> + Send) -> Result<T> {
    check_cancel(cancel)?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| err("SOURCE_ACCESS", "could not initialize PostgreSQL I/O"))?;
                runtime.block_on(async {
                    let stop = async {
                        loop {
                            check_cancel(cancel)?;
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    tokio::select! {
                        result = read => result,
                        result = stop => result,
                    }
                })
            })
            .join()
            .unwrap_or_else(|_| Err(err("SOURCE_ACCESS", "PostgreSQL read stopped unexpectedly")))
    })
}

async fn connect(binding: &Binding, policy: &Policy) -> Result<Client> {
    let user = setting(binding, "user")?;
    let database = setting(binding, "database")?;
    let socket = open_socket(binding.path.first(), &policy.allowed_read_roots)?;
    let path = format!("/proc/self/fd/{}", socket.as_raw_fd());
    let (client, connection) = tokio::time::timeout(Duration::from_secs(5), async {
        let stream = tokio::net::UnixStream::connect(path).await.map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "could not connect to the authorized PostgreSQL socket",
            )
        })?;
        Config::new()
            .user(user)
            .dbname(database)
            .options("-c statement_timeout=30000 -c search_path=pg_catalog -c DateStyle=ISO,YMD -c TimeZone=UTC")
            .connect_raw(stream, NoTls)
            .await
            .map_err(unavailable)
    })
    .await
    .map_err(|_| err("SOURCE_ACCESS", "PostgreSQL connection timed out"))??;
    tokio::spawn(connection);
    Ok(client)
}

struct Column<'a> {
    field: &'a str,
    declared: &'a Field,
    sql: String,
    text: bool,
}

struct Table<'a> {
    sql: String,
    columns: Vec<Column<'a>>,
    order: String,
}

async fn table<'a>(
    tx: &Transaction<'_>,
    source: &'a Source,
    binding: &Binding,
    formats: &Formats,
) -> Result<Table<'a>> {
    let schema = setting(binding, "schema")?;
    let table = setting(binding, "table")?;
    if source.projection.array.is_some() || source.projection.fields.values().any(|f| f.header) {
        return Err(err(
            "INVALID_PROJECTION",
            "a PostgreSQL projection declares no array or header fields",
        ));
    }
    let metadata = tx
        .query(
            "SELECT a.attname::text, a.atttypid
         FROM pg_catalog.pg_namespace n
         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
         WHERE n.nspname::text = $1 AND c.relname::text = $2 AND c.relkind = 'r'
           AND a.attnum > 0 AND NOT a.attisdropped",
            &[&schema, &table],
        )
        .await
        .map_err(unavailable)?;
    let metadata = metadata
        .into_iter()
        .map(|row| {
            Ok((
                row.try_get::<_, String>(0).map_err(unavailable)?,
                row.try_get::<_, u32>(1).map_err(unavailable)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    if metadata.is_empty() {
        return Err(err(
            "INVALID_BINDING",
            "PostgreSQL binding must name an ordinary table with columns",
        ));
    }
    let columns = source
        .projection
        .fields
        .iter()
        .map(|(field, declared)| {
            let name = declared.path.strip_prefix('/').unwrap_or(&declared.path);
            let pg_type = metadata.get(name).and_then(|oid| PgType::from_oid(*oid));
            let text = matches!(pg_type, Some(PgType::TEXT | PgType::VARCHAR));
            let compatible = match declared.data_type {
                Type::String => text,
                Type::Int64 => matches!(pg_type, Some(PgType::INT2 | PgType::INT4 | PgType::INT8)),
                Type::Decimal => matches!(
                    pg_type,
                    Some(PgType::NUMERIC | PgType::INT2 | PgType::INT4 | PgType::INT8)
                ),
                Type::Boolean => pg_type == Some(PgType::BOOL),
                Type::Date => pg_type == Some(PgType::DATE),
                Type::Timestamp => {
                    pg_type == Some(PgType::TIMESTAMPTZ)
                        || (pg_type == Some(PgType::TIMESTAMP) && formats.timezone(field).is_some())
                }
            };
            if !compatible {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!(
                        "column for field {field} is missing or has an incompatible PostgreSQL type"
                    ),
                ));
            }
            Ok(Column {
                field,
                declared,
                sql: format!("src.{}", quote(name)),
                text,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let order = source
        .identity
        .iter()
        .map(|name| {
            let col = columns
                .iter()
                .find(|column| column.field == name)
                .ok_or_else(|| {
                    err(
                        "INVALID_PROJECTION",
                        "PostgreSQL requires projected identity columns",
                    )
                })?;
            let collation = if col.text {
                " COLLATE pg_catalog.\"C\""
            } else {
                ""
            };
            Ok(format!("{}{collation} NULLS FIRST", col.sql))
        })
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    if order.is_empty() {
        return Err(err(
            "INVALID_PROJECTION",
            "PostgreSQL requires a source identity for stable ordering",
        ));
    }
    Ok(Table {
        sql: format!("{}.{}", quote(schema), quote(table)),
        columns,
        order,
    })
}

pub(super) fn inspect(
    source: &Source,
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    run(cancel, async {
        let mut client = connect(binding, policy).await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .start()
            .await
            .map_err(unavailable)?;
        let formats = Formats::from_binding(source, binding)?;
        let table = table(&tx, source, binding, &formats).await?;
        // A zero-row query checks SELECT privileges without fetching records.
        let columns = table
            .columns
            .iter()
            .map(|column| column.sql.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        tx.query(
            &format!("SELECT {columns} FROM ONLY {} AS src LIMIT 0", table.sql),
            &[],
        )
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)
    })
}

pub(super) fn read(
    source: &Source,
    binding: &Binding,
    reference: &SourceReference,
    policy: &Policy,
    used: &mut Used,
    cancel: &AtomicBool,
) -> Result<(Vec<Row>, String, usize)> {
    run(cancel, async {
        let mut client = connect(binding, policy).await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await
            .map_err(unavailable)?;
        let formats = Formats::from_binding(source, binding)?;
        let table = table(&tx, source, binding, &formats).await?;
        let mut rows = RowCollector::new(policy);
        let names = projected_names(source);
        let mut failures = ValueFailures::default();
        let mut digest = Sha256::new();
        let mut bytes = 0usize;
        {
            // Check the projected size on the server before returning any field of a row.
            let values = table
                .columns
                .iter()
                .map(|column| format!("{}::pg_catalog.text", column.sql))
                .collect::<Vec<_>>();
            let lengths = values
                .iter()
                .map(|value| format!("COALESCE(pg_catalog.octet_length(pg_catalog.convert_to({value}, 'UTF8')), 0)::bigint"))
                .collect::<Vec<_>>();
            let selected = values
                .iter()
                .map(|value| format!("CASE WHEN bounds.oversized THEN NULL ELSE {value} END"))
                .collect::<Vec<_>>()
                .join(", ");
            let total = lengths.join(" + ");
            let fields = lengths.join(", ");
            let query = format!(
                "SELECT bounds.oversized, {selected} FROM ONLY {} AS src
                 CROSS JOIN LATERAL (SELECT GREATEST({fields}) > $1 OR ({total}) > $3 AS oversized) bounds
                 ORDER BY {} LIMIT $2",
                table.sql, table.order
            );
            let max_field = policy.limits.field_bytes.min(i64::MAX as usize) as i64;
            let max_row = policy
                .limits
                .file_bytes
                .min(policy.limits.input_bytes.saturating_sub(used.input))
                .min(policy.limits.batch_bytes)
                .min(i64::MAX as usize) as i64;
            let cap = policy
                .limits
                .lookup_rows
                .saturating_add(1)
                .min(i64::MAX as usize) as i64;
            let params: [&(dyn tokio_postgres::types::ToSql + Sync); 3] =
                [&max_field, &cap, &max_row];
            let records = tx
                .query_raw(query.as_str(), params)
                .await
                .map_err(unavailable)?;
            pin_mut!(records);
            let mut number = 0usize;
            while let Some(record) = records.try_next().await.map_err(unavailable)? {
                check_cancel(cancel)?;
                number += 1;
                limit(number <= policy.limits.lookup_rows, "source row count")?;
                let mut row = blank_row(&names, reference);
                row.reference.location = format!("record:{number}");
                let mut failure = None;
                let oversized: bool = record.try_get(0).map_err(unavailable)?;
                limit(!oversized, "PostgreSQL projected field or row bytes")?;
                for (index, column) in table.columns.iter().enumerate() {
                    let text: Option<&str> = record.try_get(index + 1).map_err(unavailable)?;
                    bytes = bytes
                        .saturating_add(text.map_or(0, str::len))
                        .saturating_add(1);
                    limit(bytes <= policy.limits.file_bytes, "PostgreSQL source bytes")?;
                    limit(
                        used.input.saturating_add(bytes) <= policy.limits.input_bytes,
                        "aggregate input bytes",
                    )?;
                    match value_from_text(
                        text,
                        column.field,
                        column.declared,
                        formats.of(column.field),
                    ) {
                        Ok(value) => {
                            row.fields.insert_borrowed(column.field, value);
                        }
                        Err(error) => {
                            failure.get_or_insert(error);
                        }
                    }
                    row.raw.insert_borrowed(column.field, text.into());
                }
                if let Some(error) = failure {
                    failures.record(error, &row.reference)?;
                } else {
                    let raw = serde_json::to_vec(&row.raw).map_err(super::io_error)?;
                    digest.update((raw.len() as u64).to_be_bytes());
                    digest.update(raw);
                    rows.push(row)?;
                }
            }
        }
        failures.finish(policy)?;
        tx.commit().await.map_err(unavailable)?;
        let fingerprint = crate::validation::hex(&digest.finalize());
        let shared = fingerprint.as_str().into();
        for row in &mut rows.rows {
            row.reference.fingerprint = std::sync::Arc::clone(&shared);
        }
        used.input += bytes;
        Ok((rows.rows, fingerprint, bytes))
    })
}
