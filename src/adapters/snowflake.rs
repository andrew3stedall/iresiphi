//! Read an ordered projection of a Snowflake table using an authorized CLI profile.
use super::{
    budgets::{Used, limit},
    check_cancel, err,
    files::open_permitted,
    formats::Formats,
    rows::{RowCollector, RowSink},
    values::{ValueFailures, blank_row, projected_names, value_from_text},
};
use crate::model::*;
use firn::{SnowflakeApi, SnowflakeType, config::ConnectionConfig};
use futures::TryStreamExt;
use sha2::{Digest, Sha256};
use snowflake_arrow::{Array, BooleanArray};
use snowflake_arrow_cast::display::{ArrayFormatter, FormatOptions};
use std::{io::Read, sync::atomic::AtomicBool, time::Duration};
use tokio_util::sync::CancellationToken;

fn unavailable(_: impl std::fmt::Display) -> Error {
    err(
        "SOURCE_ACCESS",
        "Snowflake could not connect or read the declared table",
    )
}

fn setting<'a>(binding: &'a Binding, name: &str) -> Result<&'a str> {
    binding
        .settings
        .get(name)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 255 && !value.contains('\0'))
        .ok_or_else(|| err("INVALID_BINDING", format!("Snowflake requires {name}")))
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn qualified_table(binding: &Binding) -> Result<String> {
    Ok(["database", "schema", "table"]
        .map(|name| setting(binding, name).map(quote))
        .into_iter()
        .collect::<Result<Vec<_>>>()?
        .join("."))
}

pub(super) fn inspect_contents(
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<firn::FieldSchema>> {
    let sql = format!("SELECT * FROM {} LIMIT 0", qualified_table(binding)?);
    run(cancel, |token| async move {
        let api = connect(binding, policy)?;
        let (metadata, _) = api
            .query(&sql)
            .with_cancel(&token)
            .execute_stream()
            .await
            .map_err(unavailable)?;
        Ok(metadata.column_schema)
    })
}

fn connect(binding: &Binding, policy: &Policy) -> Result<SnowflakeApi> {
    let path = binding.path.first();
    let file = open_permitted(path, &policy.allowed_read_roots)?;
    let mut text = String::new();
    file.take(65537)
        .read_to_string(&mut text)
        .map_err(unavailable)?;
    limit(text.len() <= 65536, "Snowflake profile bytes")?;
    let profiles: toml::Table = text.parse().map_err(unavailable)?;
    let profile = setting(binding, "profile")?;
    let profile = profiles
        .get("connections")
        .and_then(|table| table.get(profile))
        .or_else(|| profiles.get(profile))
        .and_then(toml::Value::as_table)
        .ok_or_else(|| {
            err(
                "INVALID_BINDING",
                "Snowflake connection profile was not found",
            )
        })?;
    let mut config = ConnectionConfig::default();
    for name in ["account", "user", "warehouse", "role", "authenticator"] {
        if let Some(value) = profile.get(name).and_then(toml::Value::as_str) {
            config.apply(name, value).map_err(unavailable)?;
        }
    }
    let account = config.account.as_deref().unwrap_or_default();
    if !account.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }) {
        return Err(err(
            "INVALID_BINDING",
            "invalid Snowflake account identifier",
        ));
    }
    let profile_value = |name: &str| profile.get(name).and_then(toml::Value::as_str);
    let directory = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    if let Some(variable) = profile_value("token_env") {
        let token = super::cloud_auth::read_secret_env(variable)?;
        config.apply("token", &token).map_err(unavailable)?;
        config
            .apply("authenticator", "oauth")
            .map_err(unavailable)?;
    } else if let Some(file) = profile_value("token_file") {
        let token = super::cloud_auth::read_secret_file(
            &directory.join(file),
            &policy.allowed_read_roots,
            "Snowflake OAuth token",
        )?;
        config.apply("token", &token).map_err(unavailable)?;
        config
            .apply("authenticator", "oauth")
            .map_err(unavailable)?;
    } else {
        let key = profile_value("private_key_file").ok_or_else(|| {
            err(
                "INVALID_BINDING",
                "Snowflake profile requires a private key or OAuth token",
            )
        })?;
        let mut pem = String::new();
        open_permitted(&directory.join(key), &policy.allowed_read_roots)?
            .take(65537)
            .read_to_string(&mut pem)
            .map_err(unavailable)?;
        limit(pem.len() <= 65536, "Snowflake private key bytes")?;
        config.apply("private_key_raw", &pem).map_err(unavailable)?;
        if let Some(variable) = profile_value("private_key_passphrase_env") {
            let passphrase = super::cloud_auth::read_secret_env(variable)?;
            config
                .apply("private_key_file_pwd", &passphrase)
                .map_err(unavailable)?;
        }
    }
    firn::SnowflakeApiBuilder::from_connection_config(config)
        .map_err(unavailable)?
        .build()
        .map_err(unavailable)
}

struct Projection<'a> {
    table: String,
    columns: Vec<(&'a str, &'a Field, String)>,
    order: String,
    formats: Formats,
}

impl<'a> Projection<'a> {
    fn new(source: &'a Source, binding: &Binding) -> Result<Self> {
        if source.projection.array.is_some() || source.projection.fields.values().any(|f| f.header)
        {
            return Err(err(
                "INVALID_PROJECTION",
                "Snowflake requires a flat table projection",
            ));
        }
        let table = qualified_table(binding)?;
        let columns = source
            .projection
            .fields
            .iter()
            .map(|(name, field)| {
                let path = field.path.strip_prefix('/').unwrap_or(&field.path);
                (name.as_str(), field, quote(path))
            })
            .collect::<Vec<_>>();
        let order = source
            .identity
            .iter()
            .map(|name| {
                columns
                    .iter()
                    .find(|(id, _, _)| id == name)
                    .map(|(_, _, sql)| format!("{sql} NULLS FIRST"))
                    .ok_or_else(|| {
                        err(
                            "INVALID_PROJECTION",
                            "Snowflake requires projected identity columns",
                        )
                    })
            })
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        if order.is_empty() {
            return Err(err(
                "INVALID_PROJECTION",
                "Snowflake requires a source identity",
            ));
        }
        let formats = Formats::from_binding(source, binding)?;
        Ok(Self {
            table,
            columns,
            order,
            formats,
        })
    }

    async fn inspect(&self, api: &SnowflakeApi, token: &CancellationToken) -> Result<()> {
        let columns = self
            .columns
            .iter()
            .map(|(_, _, sql)| sql.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT {columns} FROM {} LIMIT 0", self.table);
        let (metadata, _) = api
            .query(&sql)
            .with_cancel(token)
            .execute_stream()
            .await
            .map_err(unavailable)?;
        self.check_columns(&metadata.column_schema)
    }

    fn check_columns(&self, schema: &[firn::FieldSchema]) -> Result<()> {
        if schema.len() != self.columns.len() {
            return Err(err(
                "INVALID_PROJECTION",
                "Snowflake returned an unexpected column schema",
            ));
        }
        for ((name, field, _), column) in self.columns.iter().zip(schema) {
            let compatible = match field.data_type {
                Type::Boolean => column.type_ == SnowflakeType::Boolean,
                Type::String => column.type_ == SnowflakeType::Text,
                Type::Date => column.type_ == SnowflakeType::Date,
                Type::Timestamp => {
                    matches!(
                        column.type_,
                        SnowflakeType::TimestampTz | SnowflakeType::TimestampLtz
                    ) || (column.type_ == SnowflakeType::TimestampNtz
                        && self.formats.timezone(name).is_some())
                }
                Type::Decimal => column.type_ == SnowflakeType::Fixed,
                Type::Int64 => column.type_ == SnowflakeType::Fixed && column.scale == Some(0),
            };
            if !compatible {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!("incompatible Snowflake type for field {name}"),
                ));
            }
        }
        Ok(())
    }

    fn select(&self, policy: &Policy) -> String {
        let values = self
            .columns
            .iter()
            .map(|(name, field, sql)| match field.data_type {
                Type::Date => format!("TO_CHAR({sql}, 'YYYY-MM-DD')"),
                Type::Timestamp if self.formats.timezone(name).is_some() => {
                    format!("TO_CHAR({sql}, 'YYYY-MM-DD\"T\"HH24:MI:SS.FF9')")
                }
                Type::Timestamp => {
                    format!("TO_CHAR(CONVERT_TIMEZONE('UTC', {sql}), 'YYYY-MM-DD\"T\"HH24:MI:SS.FF9\"Z\"')")
                }
                _ => format!("TO_VARCHAR({sql})"),
            })
            .collect::<Vec<_>>();
        let lengths = values
            .iter()
            .map(|value| format!("COALESCE(OCTET_LENGTH({value}), 0)"))
            .collect::<Vec<_>>();
        let oversized = format!(
            "GREATEST({}) > {} OR ({}) > {}",
            lengths.join(", "),
            policy.limits.field_bytes,
            lengths.join(" + "),
            policy.limits.batch_bytes
        );
        let selected = self
            .columns
            .iter()
            .map(|(_, _, value)| format!("IFF({oversized}, NULL, {value})"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "SELECT ({oversized}), {selected} FROM {} ORDER BY {} LIMIT {}",
            self.table,
            self.order,
            policy.limits.lookup_rows.saturating_add(1)
        )
    }
}

fn run<T: Send, F: Future<Output = Result<T>>>(
    cancel: &AtomicBool,
    task: impl FnOnce(CancellationToken) -> F + Send,
) -> Result<T> {
    check_cancel(cancel)?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(unavailable)?;
                runtime.block_on(async {
                    let token = CancellationToken::new();
                    let read = task(token.clone());
                    tokio::pin!(read);
                    let stop = async {
                        loop {
                            check_cancel(cancel)?;
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    let result = tokio::select! {
                        result = &mut read => return result,
                        result = stop => result,
                        _ = tokio::time::sleep(Duration::from_secs(60)) => {
                            Err(err("SOURCE_ACCESS", "Snowflake read timed out"))
                        }
                    };
                    // Keep driving the request briefly so the driver can send a server abort.
                    token.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(5), &mut read).await;
                    result
                })
            })
            .join()
            .unwrap_or_else(|_| Err(err("SOURCE_ACCESS", "Snowflake read stopped unexpectedly")))
    })
}

pub(super) fn inspect(
    source: &Source,
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    run(cancel, |token| async move {
        Projection::new(source, binding)?
            .inspect(&connect(binding, policy)?, &token)
            .await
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
    run(cancel, |token| async move {
        let projection = Projection::new(source, binding)?;
        let api = connect(binding, policy)?;
        let sql = projection.select(policy);
        let (metadata, mut batches) = api
            .query(&sql)
            .with_cancel(&token)
            .with_session_param("STATEMENT_TIMEOUT_IN_SECONDS", 60)
            .with_session_param("CLIENT_RESULT_CHUNK_SIZE", 16)
            .execute_stream()
            .await
            .map_err(unavailable)?;
        let (_, schema) = metadata
            .column_schema
            .split_first()
            .ok_or_else(|| err("SOURCE_ACCESS", "Snowflake returned no schema"))?;
        projection.check_columns(schema)?;
        let mut rows = RowCollector::new(policy);
        let names = projected_names(source);
        let mut failures = ValueFailures::default();
        let mut digest = Sha256::new();
        let mut bytes = 0usize;
        let mut number = 0usize;
        while let Some(batch) = batches.try_next().await.map_err(unavailable)? {
            let (size, columns) = batch
                .columns()
                .split_first()
                .ok_or_else(|| err("SOURCE_ACCESS", "Snowflake returned no columns"))?;
            let oversized = size
                .as_any()
                .downcast_ref::<BooleanArray>()
                .ok_or_else(|| {
                    err(
                        "SOURCE_ACCESS",
                        "Snowflake returned an unexpected size marker",
                    )
                })?;
            if columns.len() != projection.columns.len() {
                return Err(err(
                    "SOURCE_ACCESS",
                    "Snowflake returned an unexpected projection",
                ));
            }
            let options = FormatOptions::default();
            let formatters = columns
                .iter()
                .map(|column| {
                    ArrayFormatter::try_new(column.as_ref(), &options).map_err(unavailable)
                })
                .collect::<Result<Vec<_>>>()?;
            for index in 0..batch.num_rows() {
                check_cancel(cancel)?;
                number += 1;
                limit(number <= policy.limits.lookup_rows, "source row count")?;
                limit(
                    !oversized.is_null(index) && !oversized.value(index),
                    "Snowflake projected field or row bytes",
                )?;
                let mut row = blank_row(&names, reference);
                row.reference.location = format!("record:{number}");
                let mut failure = None;
                for (((name, field, _), column), formatter) in
                    projection.columns.iter().zip(columns).zip(&formatters)
                {
                    let text = (!column.is_null(index)).then(|| formatter.value(index).to_string());
                    let text = text.as_deref();
                    bytes = bytes
                        .saturating_add(text.map_or(0, str::len))
                        .saturating_add(1);
                    limit(bytes <= policy.limits.file_bytes, "Snowflake source bytes")?;
                    limit(
                        used.input.saturating_add(bytes) <= policy.limits.input_bytes,
                        "aggregate input bytes",
                    )?;
                    match value_from_text(text, name, field, projection.formats.of(name)) {
                        Ok(value) => {
                            row.fields.insert_borrowed(name, value);
                        }
                        Err(error) => {
                            failure.get_or_insert(error);
                        }
                    }
                    row.raw.insert_borrowed(name, text.into());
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
        let fingerprint = crate::validation::hex(&digest.finalize());
        let shared = fingerprint.as_str().into();
        for row in &mut rows.rows {
            row.reference.fingerprint = std::sync::Arc::clone(&shared);
        }
        used.input += bytes;
        Ok((rows.rows, fingerprint, bytes))
    })
}
