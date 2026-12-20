//! What a run may read and write when its policy does not say.
//!
//! Naming a local file grants access to that file when no access lists are supplied.
//! Cloud storage and network databases require explicit allowlists.
use crate::adapters::cloud_auth::{canonical_database_target, is_database_uri, is_remote_uri};
use crate::model::{Adapter, Binding, Bindings, Error, Phase, Policy};
use serde_json::Value;
use std::path::{Path, PathBuf};

const NAME_FILES: &str = "Name each source's file by its type: json(path), ndjson(path), csv(path), parquet(path), arrow(path), xlsx(path, sheet), sqlite(path, table), postgres(...), azure_sql(...), mssql(...), onelake(...), or snowflake(...).";
const ROOTS: [&str; 2] = ["allowed_read_roots", "allowed_output_roots"];
const REMOTE_ALLOWLISTS: [&str; 3] = [
    "allowed_read_uris",
    "allowed_output_uris",
    "allowed_database_targets",
];
/// Binding settings that name a local credential/certificate/service file when no
/// explicit policy allowlist is supplied.
const LOCAL_FILE_SETTINGS: [&str; 8] = [
    "sslrootcert",
    "sslcert",
    "sslkey",
    "pgpass_file",
    "service_file",
    "password_file",
    "token_file",
    "private_key_passphrase_file",
];

/// A run's files and the policy they are used under.
pub struct Access {
    pub bindings: Bindings,
    pub policy: Policy,
    pub destination: Option<PathBuf>,
}

/// The access a call has. `bindings` gives each source's file by the source's name. `policy` is the policy document, if the caller gave one.
///
/// With no access lists, local bindings and the parent directory of a local destination
/// are resolved once against the filesystem. Remote URIs stay untouched and require
/// explicit allowlists.
pub fn resolve(
    bindings: Value,
    policy: Option<Value>,
    destination: Option<&Path>,
) -> Result<Access, Error> {
    let mut bindings = files(bindings)?;
    let mut document = policy.unwrap_or_else(|| serde_json::json!({}));
    let mut destination = destination.map(Path::to_owned);
    if let Some(fields) = document.as_object_mut() {
        let has_local_roots = ROOTS.iter().any(|key| fields.contains_key(*key));
        let has_remote_allowlists = REMOTE_ALLOWLISTS
            .iter()
            .any(|key| fields.contains_key(*key));
        if !has_local_roots && !has_remote_allowlists {
            let mut read_roots = Vec::<PathBuf>::new();

            for binding in bindings.values_mut() {
                for named in binding.path.iter_mut() {
                    if !is_remote_uri(named) && !named.as_os_str().is_empty() {
                        *named = real(named);
                        read_roots.push(named.clone());
                    }
                }
                for key in LOCAL_FILE_SETTINGS {
                    if let Some(path_str) = binding.settings.get(key).and_then(Value::as_str)
                        && !path_str.is_empty()
                    {
                        let resolved = real(Path::new(path_str));
                        binding.settings.insert(
                            key.to_owned(),
                            Value::String(resolved.to_string_lossy().into_owned()),
                        );
                        read_roots.push(resolved);
                    }
                }
            }

            let mut output_roots = Vec::<PathBuf>::new();
            if let Some(named) = &mut destination {
                if !is_remote_uri(named) {
                    *named = real(named);
                    if let Some(parent) = named.parent() {
                        output_roots.push(parent.to_owned());
                    }
                }
            }

            fields.insert(
                "allowed_read_roots".into(),
                serde_json::to_value(read_roots).map_err(invalid)?,
            );
            fields.insert(
                "allowed_output_roots".into(),
                serde_json::to_value(output_roots).map_err(invalid)?,
            );
        } else if !has_local_roots && has_remote_allowlists {
            // Explicit cloud/database allowlist policy without local roots denies local filesystem access.
            fields.insert("allowed_read_roots".into(), serde_json::json!([]));
            fields.insert("allowed_output_roots".into(), serde_json::json!([]));
        }
    }
    Ok(Access {
        bindings,
        policy: serde_json::from_value(document).map_err(invalid)?,
        destination,
    })
}

/// Extract a canonical database allowlist target from a networked database binding.
pub(crate) fn database_target_of(binding: &Binding) -> Option<String> {
    let default_port: u16 = match binding.adapter {
        Adapter::Postgres => 5432,
        Adapter::AzureSql | Adapter::Mssql => 1433,
        _ => return None,
    };
    let scheme = binding.adapter.as_str();
    let setting_host = binding
        .settings
        .get("host")
        .or_else(|| binding.settings.get("server"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let setting_port = binding
        .settings
        .get("port")
        .and_then(|v| v.as_u64().and_then(|p| u16::try_from(p).ok()));
    let setting_db = binding
        .settings
        .get("database")
        .and_then(Value::as_str)
        .unwrap_or("");

    if let Some(host) = setting_host {
        return Some(canonical_database_target(
            scheme,
            host,
            setting_port.unwrap_or(default_port),
            setting_db,
        ));
    }
    let path_str = binding.path.first().to_str()?;
    if is_database_uri(binding.path.first())
        && let Ok(parsed) = url::Url::parse(path_str)
        && let Some(host) = parsed.host_str()
    {
        let port = setting_port
            .or_else(|| parsed.port())
            .unwrap_or(default_port);
        let db = if !setting_db.is_empty() {
            setting_db
        } else {
            parsed.path().trim_start_matches('/')
        };
        return Some(canonical_database_target(scheme, host, port, db));
    }
    None
}

/// The file that a call names by itself, and the policy to read it under, as [`resolve`]
/// gives them for a run.
pub fn resolve_file(file: Value, policy: Option<Value>) -> Result<(Binding, Policy), Error> {
    let access = resolve(serde_json::json!({ "file": file }), policy, None).map_err(|mut e| {
        // The call has no source to name.
        e.subject = None;
        e
    })?;
    let binding = access.bindings.into_values().next();
    Ok((binding.expect("one file was named"), access.policy))
}

fn files(bindings: Value) -> Result<Bindings, Error> {
    let Value::Object(bindings) = bindings else {
        return Err(not_a_binding(
            "bindings map each source's name to its file".into(),
        ));
    };
    bindings
        .into_iter()
        .map(|(source, named)| match file(named) {
            Ok(binding) => Ok((source, binding)),
            Err(e) => Err(e.with_subject(format!("source:{source}"))),
        })
        .collect()
}
fn file(named: Value) -> Result<Binding, Error> {
    if !named.is_object() {
        return Err(not_a_binding("expected a file, such as csv(path)".into()));
    }
    if let Some(adapter) = named["adapter"].as_str()
        && Adapter::named(adapter).is_none()
    {
        return Err(Error::new(
            "UNSUPPORTED_ADAPTER",
            Phase::Binding,
            format!("there is no adapter {adapter:?}"),
        )
        .with_remediation(NAME_FILES));
    }
    serde_json::from_value(named).map_err(|e| not_a_binding(e.to_string()))
}
fn not_a_binding(message: String) -> Error {
    Error::new("INVALID_BINDING", Phase::Binding, message).with_remediation(NAME_FILES)
}
fn invalid(cause: serde_json::Error) -> Error {
    Error::new("INVALID_POLICY", Phase::Policy, cause.to_string())
}

/// The real path of `named`. The part that does not exist is kept as it was written, so
/// that the run itself reports what is missing.
fn real(named: &Path) -> PathBuf {
    let absolute = std::path::absolute(named).unwrap_or_else(|_| named.to_owned());
    for ancestor in absolute.ancestors() {
        if let (Ok(found), Ok(missing)) = (
            std::fs::canonicalize(ancestor),
            absolute.strip_prefix(ancestor),
        ) {
            // Joining an empty path would add a trailing separator.
            return match missing.as_os_str().is_empty() {
                true => found,
                false => found.join(missing),
            };
        }
    }
    absolute
}
