//! What a run may read and write when its policy does not say.
//!
//! Naming a file in the call that uses it is permission for that file. A policy that
//! lists roots is checked as it stands; one that lists none gets the roots here.
use crate::model::{Adapter, Binding, Bindings, Error, Phase, Policy};
use serde_json::Value;
use std::path::{Path, PathBuf};

const NAME_FILES: &str = "Name each source's file by its type: json(path), ndjson(path), csv(path), parquet(path), arrow(path), xlsx(path, sheet), sqlite(path, table) or postgres(socket, ...).";
const ROOTS: [&str; 2] = ["allowed_read_roots", "allowed_output_roots"];

/// A run's files and the policy they are used under.
pub struct Access {
    pub bindings: Bindings,
    pub policy: Policy,
    pub destination: Option<PathBuf>,
}

/// The access a call has. `bindings` gives each source's file by the source's name. `policy` is the policy document, if the caller gave one.
///
/// When it names neither read nor output roots, the run may read exactly the bound files.
/// It may write in the directory that holds `destination`, where a bundle is staged before
/// it takes that name. Relative paths and symlinks are resolved here, once, because the
/// caller chose them. Everything after this point still refuses a symlink.
pub fn resolve(
    bindings: Value,
    policy: Option<Value>,
    destination: Option<&Path>,
) -> Result<Access, Error> {
    let mut bindings = files(bindings)?;
    let mut document = policy.unwrap_or_else(|| serde_json::json!({}));
    let mut destination = destination.map(Path::to_owned);
    if let Some(fields) = document.as_object_mut()
        && ROOTS.iter().all(|key| !fields.contains_key(*key))
    {
        for named in bindings.values_mut().flat_map(|b| b.path.iter_mut()) {
            *named = real(named);
        }
        let read: Vec<_> = bindings.values().flat_map(|b| b.path.iter()).collect();
        if let Some(named) = &mut destination {
            *named = real(named);
        }
        let write = destination.iter().filter_map(|named| named.parent());
        let roots = [
            serde_json::to_value(read),
            write.map(serde_json::to_value).collect(),
        ];
        for (key, roots) in ROOTS.into_iter().zip(roots) {
            let roots = roots.map_err(invalid)?;
            fields.insert(key.into(), roots);
        }
    }
    Ok(Access {
        bindings,
        policy: serde_json::from_value(document).map_err(invalid)?,
        destination,
    })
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
