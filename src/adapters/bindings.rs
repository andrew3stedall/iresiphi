//! What a binding says about its file: the adapter, its settings and its identity.
use super::{
    csv_settings::{CSV_SETTINGS, HEADER_ROW},
    encodings::{ENCODING, TextEncoding},
    err,
    formats::{DATE_FORMAT, Formats, NUMBER_FORMAT},
    io_error,
    leave_out::{LEAVE_OUT, LeaveOut},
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
        Adapter::Csv => CSV_SETTINGS,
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
            DATE_FORMAT | NUMBER_FORMAT => continue,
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
    let mut words = Formats::from_binding(source, binding)?.in_words();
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
