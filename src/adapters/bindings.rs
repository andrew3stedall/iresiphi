//! What a binding says about its file: the adapter, its settings and its identity.
use super::{
    csv_settings::{CSV_SETTINGS, HEADER_ROW},
    encodings::{ENCODING, TextEncoding},
    err,
    formats::{DATE_FORMAT, Formats, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    io_error,
    leave_out::{LEAVE_OUT, LeaveOut},
};
use crate::model::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// A stable, path-free identity for one binding: a digest of its adapter, supplied
/// locations and declared settings. Rebinding the same bytes elsewhere yields a new identity.
pub(super) fn binding_identity(binding: &Binding) -> Result<String> {
    let bytes = |file: &SourceFile| file.name().as_os_str().as_encoded_bytes().to_vec();
    let paths: Vec<_> = binding.path.iter().map(bytes).collect();
    let (adapter, settings) = (&binding.adapter, &binding.settings);
    let declared = match paths.as_slice() {
        [path] => serde_json::to_vec(&(adapter, path, settings)),
        paths => serde_json::to_vec(&(adapter, paths, settings)),
    }
    .map_err(io_error)?;
    Ok(format!(
        "binding:{}",
        &crate::validation::hex(&Sha256::digest(&declared))[..32]
    ))
}

/// A source can have several files, each of them once.
fn check_files(binding: &Binding) -> Result<()> {
    if binding.path.count() > 1
        && matches!(
            binding.adapter,
            Adapter::Sqlite
                | Adapter::Postgres
                | Adapter::Snowflake
                | Adapter::AzureSql
                | Adapter::Mssql
                | Adapter::Onelake
        )
    {
        return Err(err(
            "INVALID_BINDING",
            if binding.adapter == Adapter::Sqlite {
                "a SQLite source is read from one database, not from a list of files"
            } else {
                "a database or Delta table source requires a single binding location"
            },
        ));
    }
    if binding.adapter != Adapter::Json && binding.path.iter().any(|f| f.document().is_some()) {
        return Err(err(
            "INVALID_BINDING",
            format!(
                "only json reads contents held in memory, not {}",
                binding.adapter
            ),
        )
        .with_remediation("Write the contents to a file, and give its path."));
    }
    // Two responses can hold the same, such as two empty pages, so only paths are compared.
    let mut seen = BTreeMap::new();
    let paths = (1..).zip(binding.path.iter());
    for (number, path) in paths.filter_map(|(number, file)| Some((number, file.path()?))) {
        if let Some(first) = seen.insert(path.as_os_str(), number) {
            return Err(err(
                "INVALID_BINDING",
                format!("file {number} is file {first} again; name each file once"),
            ));
        }
    }
    Ok(())
}

const WRAP_A_LIST: &str = "A list is read as several documents, one for each item. If the list is itself one parsed response, wrap it in a list: json([response]).";

/// What `e` says, of file `number` of a source that has several.
pub(super) fn in_file(mut e: Error, files: &SourceFiles, number: usize) -> Error {
    // An error about records has said where they are.
    if files.count() > 1 && e.samples.is_empty() && e.code != "CANCELLED" {
        let count = files.count();
        e.message
            .insert_str(0, &format!("file {number} of {count}: "));
    }
    let document = files.iter().nth(number - 1).and_then(SourceFile::document);
    if document.is_some_and(Document::is_listed)
        && e.code == "INVALID_PROJECTION"
        && e.message.contains("JSON array")
    {
        return e.with_remediation(WRAP_A_LIST);
    }
    e
}

/// JSON and CSV dialects are explicit: an unknown (for example misspelt) setting fails
/// rather than silently falling back to a default.
pub(super) fn check_settings(binding: &Binding) -> Result<()> {
    check_files(binding)?;
    let allowed: &[&str] = match binding.adapter {
        Adapter::Json | Adapter::Ndjson | Adapter::Parquet | Adapter::Arrow => &[
            DATE_FORMAT,
            TIMESTAMP_FORMAT,
            TIMEZONE,
            NUMBER_FORMAT,
            "storage",
            "prefix",
            "endpoint",
            "region",
            "account",
            "anonymous",
            "auth_mode",
            "sas_token_env",
            "account_key_env",
            "tenant_id",
            "client_id",
            "client_secret_env",
            "token_env",
            "token_file",
            "authority_host",
            "imds_endpoint",
        ],
        Adapter::Csv => return check_csv_settings(binding),
        Adapter::Sqlite => &[
            "table",
            TIMEZONE,
            "storage",
            "endpoint",
            "region",
            "account",
            "anonymous",
        ],
        Adapter::Postgres => super::postgres::SETTINGS,
        Adapter::Snowflake => &[
            "profile",
            "database",
            "schema",
            "table",
            TIMEZONE,
            "as_of",
            "authenticator",
            "private_key_passphrase_env",
            "private_key_passphrase_file",
            "token_env",
            "token_file",
            "workload_provider",
            "tenant_id",
            "client_id",
            "client_secret_env",
            "authority_host",
            "imds_endpoint",
        ],
        Adapter::AzureSql | Adapter::Mssql => &[
            "server",
            "host",
            "port",
            "database",
            "schema",
            "table",
            TIMEZONE,
            "user",
            "auth_mode",
            "password_env",
            "password_file",
            "encrypt",
            "trust_server_certificate",
            "ca_cert",
            "tenant_id",
            "client_id",
            "client_secret_env",
            "token_env",
            "token_file",
            "authority_host",
            "imds_endpoint",
        ],
        Adapter::Onelake => &[
            "version",
            DATE_FORMAT,
            NUMBER_FORMAT,
            "storage",
            "endpoint",
            "account",
            "anonymous",
            "auth_mode",
            "sas_token_env",
            "account_key_env",
            "tenant_id",
            "client_id",
            "client_secret_env",
            "token_env",
            "token_file",
            "authority_host",
            "imds_endpoint",
        ],
        Adapter::Xlsx => return Ok(()),
    };
    match binding
        .settings
        .keys()
        .find(|k| !allowed.contains(&k.as_str()))
    {
        Some(key) => Err(err(
            "INVALID_BINDING",
            format!("unsupported {} setting {key}", binding.adapter),
        )),
        None => Ok(()),
    }
}

fn check_csv_settings(binding: &Binding) -> Result<()> {
    const CLOUD_EXTRA: &[&str] = &[
        "storage",
        "prefix",
        "endpoint",
        "region",
        "account",
        "anonymous",
        "auth_mode",
        "sas_token_env",
        "account_key_env",
        "tenant_id",
        "client_id",
        "client_secret_env",
        "token_env",
        "token_file",
        "authority_host",
        "imds_endpoint",
    ];
    match binding
        .settings
        .keys()
        .find(|k| !CSV_SETTINGS.contains(&k.as_str()) && !CLOUD_EXTRA.contains(&k.as_str()))
    {
        Some(key) => Err(err(
            "INVALID_BINDING",
            format!("unsupported {} setting {key}", binding.adapter),
        )),
        None => Ok(()),
    }
}

/// Everything `binding` says about how its file is written, for the manifest. None when it
/// says nothing. The rules for the number and date cells of a workbook are not here: each
/// cell's evidence has the one that was used.
pub(crate) fn declared_format(
    source: &Source,
    binding: &Binding,
) -> Result<Option<serde_json::Value>> {
    let mut declared = Formats::from_binding(source, binding)?.describe();
    for (key, value) in &binding.settings {
        let value = match key.as_str() {
            DATE_FORMAT | TIMESTAMP_FORMAT | TIMEZONE | NUMBER_FORMAT => continue,
            ENCODING => TextEncoding::from_binding(binding)?.name().into(),
            key if key == LEAVE_OUT || binding.adapter == Adapter::Csv => value.clone(),
            _ => continue,
        };
        declared.insert(key.clone(), value);
    }
    Ok((!declared.is_empty()).then(|| declared.into()))
}

/// [`declared_format`] for a person to read, each part with its name.
pub(crate) fn declared_format_in_words(
    source: &Source,
    binding: &Binding,
) -> Result<Vec<(&'static str, String)>> {
    let mut words = Vec::new();
    if binding.path.count() > 1 {
        words.push(("Files", files_in_words(&binding.path)));
    }
    words.extend(Formats::from_binding(source, binding)?.in_words());
    if binding.adapter == Adapter::Csv {
        if let Some(row) = binding.settings.get(HEADER_ROW) {
            words.push(("Column names", format!("On line {row}")));
        }
        if binding.settings.contains_key(ENCODING) {
            let encoding = TextEncoding::from_binding(binding)?;
            words.push(("Encoding", encoding.name().to_owned()));
        }
    }
    let left_out = LeaveOut::from_binding(binding)?.in_words();
    words.extend(left_out.map(|rows| ("Left out", rows)));
    Ok(words)
}

/// The names of `files` in the order they are read, without their folders.
fn files_in_words(files: &SourceFiles) -> String {
    /// A year of months.
    const SHOWN: usize = 12;
    let shown = files.iter().take(SHOWN);
    let names: Vec<_> = shown.map(SourceFile::short_name).collect();
    match files.count().saturating_sub(SHOWN) {
        0 => names.join(", "),
        more => format!("{} and {more} more", names.join(", ")),
    }
}

/// Concrete capabilities of the built-in source readers. Describing a reader
/// never opens its binding or implies that it supports executor pushdown.
pub(crate) fn adapter_capabilities(adapter: Adapter, shared: bool) -> serde_json::Value {
    match adapter {
        Adapter::Json
        | Adapter::Ndjson
        | Adapter::Csv
        | Adapter::Xlsx
        | Adapter::Parquet
        | Adapter::Arrow => serde_json::json!({
            "location": "local", "typed_read": true,
            "pushdown": false, "streaming": false,
            "materialization": "bounded", "snapshot": if shared && adapter.reads_json() {"bytes_read"} else {"none"},
            "source_identity": "fingerprint_bytes_read",
        }),
        Adapter::Snowflake => serde_json::json!({
            "location": "snowflake", "typed_read": true,
            "pushdown": true,
            "pushdown_operations": ["anchor_eligibility_filter"],
            "pushdown_types": ["int64", "string", "date", "boolean"],
            "streaming": false, "materialization": "bounded",
            "snapshot": "statement", "source_identity": "fingerprint_projected_records",
        }),
        Adapter::Postgres => serde_json::json!({
            "location": "postgres", "typed_read": true,
            "pushdown": true,
            "pushdown_operations": ["anchor_eligibility_filter", "relationship_target_key_transfer"],
            "transfers_accepted": ["keys"],
            "pushdown_types": ["int64", "string", "date", "boolean"],
            "streaming": false, "materialization": "bounded",
            "snapshot": "repeatable_read", "source_identity": "fingerprint_projected_records",
        }),
        Adapter::AzureSql | Adapter::Mssql => serde_json::json!({
            "location": binding_location(adapter), "typed_read": true,
            "pushdown": true,
            "pushdown_operations": ["anchor_eligibility_filter"],
            "pushdown_types": ["int64", "string", "date", "boolean"],
            "streaming": false, "materialization": "bounded",
            "snapshot": "statement", "source_identity": "fingerprint_projected_records",
        }),
        Adapter::Onelake => serde_json::json!({
            "location": "onelake", "typed_read": true,
            "pushdown": false, "streaming": false, "materialization": "bounded",
            "snapshot": "delta_version", "source_identity": "fingerprint_bytes_read",
        }),
        Adapter::Sqlite => serde_json::json!({
            "location": "local", "typed_read": true,
            "pushdown": true,
            "pushdown_operations": ["anchor_eligibility_filter", "relationship_target_reduction", "relationship_target_key_transfer"],
            "transfers_accepted": ["keys"],
            "co_location": "equal declared path spelling, byte-for-byte",
            "pushdown_types": ["int64", "string", "date", "boolean"],
            "streaming": false,
            "materialization": "bounded", "snapshot": "bytes_read",
            "source_identity": "fingerprint_bytes_read",
        }),
    }
}

fn binding_location(adapter: Adapter) -> &'static str {
    match adapter {
        Adapter::AzureSql => "azure_sql",
        Adapter::Mssql => "mssql",
        _ => "local",
    }
}

pub(super) fn setting_byte(binding: &Binding, key: &str, default: u8) -> Result<u8> {
    match binding.settings.get(key) {
        None => Ok(default),
        Some(serde_json::Value::String(s)) if s.len() == 1 && s.is_ascii() => Ok(s.as_bytes()[0]),
        _ => Err(err(
            "INVALID_BINDING",
            format!("{key} must be one ASCII byte"),
        )),
    }
}
