//! What a binding says about its file: the adapter, its settings and its identity.
use super::{
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT},
    io_error,
};
use crate::model::*;
use sha2::{Digest, Sha256};

/// A stable, path-free identity for one binding: a digest of its adapter, supplied
/// location and declared settings. Rebinding the same bytes elsewhere yields a new identity.
pub(super) fn binding_identity(binding: &Binding) -> Result<String> {
    let declared = serde_json::to_vec(&(
        &binding.adapter,
        binding.path.as_os_str().as_encoded_bytes(),
        &binding.settings,
    ))
    .map_err(io_error)?;
    Ok(format!(
        "binding:{}",
        &crate::validation::hex(&Sha256::digest(&declared))[..32]
    ))
}

/// JSON and CSV dialects are explicit: an unknown (for example misspelt) setting fails
/// rather than silently falling back to a default.
pub(super) fn check_text_settings(binding: &Binding) -> Result<()> {
    let allowed: &[&str] = match binding.adapter {
        Adapter::Json | Adapter::Ndjson => &[DATE_FORMAT, NUMBER_FORMAT],
        Adapter::Csv => &[
            "delimiter",
            "quote",
            "null_tokens",
            DATE_FORMAT,
            NUMBER_FORMAT,
        ],
        Adapter::Sqlite => &["table"],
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

/// Concrete capabilities of the built-in source readers. Describing a reader
/// never opens its binding or implies that it supports executor pushdown.
pub(crate) fn adapter_capabilities(adapter: Adapter, shared: bool) -> serde_json::Value {
    match adapter {
        Adapter::Json | Adapter::Ndjson | Adapter::Csv | Adapter::Xlsx => serde_json::json!({
            "location": "local", "typed_read": true,
            "pushdown": false, "streaming": false,
            "materialization": "bounded", "snapshot": if shared && adapter.reads_json() {"bytes_read"} else {"none"},
            "source_identity": "fingerprint_bytes_read",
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
