//! The canonical JSON of a recipe and its hash. Two documents that mean the same have
//! the same hash.
use super::{error, static_checks, values::canonical_value};
use crate::model::*;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Rewrite tagged Int64/decimal literals to canonical text so equal values
/// have one serialization. Invalid literals are left for validation to reject.
fn normalize_literals(value: &mut Json) {
    match value {
        Json::Object(map) => {
            let literal = match (
                map.get("kind").and_then(Json::as_str),
                map.get("value").and_then(Json::as_str),
            ) {
                (Some("int64"), Some(text)) if map.len() == 2 => {
                    Some(Value::Int64 { value: text.into() })
                }
                (Some("decimal"), Some(text)) if map.len() == 2 => {
                    Some(Value::Decimal { value: text.into() })
                }
                (Some("timestamp"), Some(text)) if map.len() == 2 => {
                    Some(Value::Timestamp { value: text.into() })
                }
                _ => None,
            };
            if let Some(Ok(canonical)) = literal.as_ref().map(canonical_value) {
                *value = serde_json::to_value(canonical).expect("values serialize");
                return;
            }
            for child in map.values_mut() {
                normalize_literals(child);
            }
        }
        Json::Array(values) => values.iter_mut().for_each(normalize_literals),
        _ => {}
    }
}

/// Recursively key-sorted, compact UTF-8 JSON with preserved array order.
pub fn canonical_json(value: &Json) -> String {
    fn sort(value: &Json) -> Json {
        match value {
            Json::Object(map) => {
                let ordered: BTreeMap<_, _> =
                    map.iter().map(|(k, v)| (k.clone(), sort(v))).collect();
                serde_json::to_value(ordered).expect("JSON values serialize")
            }
            Json::Array(values) => Json::Array(values.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort(value)).expect("JSON values serialize")
}

/// The items of a list, or none when the document leaves it out.
fn items_mut(list: Option<&mut Json>) -> impl Iterator<Item = &mut Json> {
    list.and_then(Json::as_array_mut).into_iter().flatten()
}

/// Sort a list of texts that stands for a set, and remove its repeats.
fn sort_texts(list: Option<&mut Json>) {
    if let Some(Json::Array(items)) = list {
        items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        items.dedup();
    }
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

pub(super) fn content_hash(value: &Json) -> String {
    let mut value = value.clone();
    normalize_literals(&mut value);
    sha256_hex(&canonical_json(&value))
}

impl Recipe {
    /// Canonical semantic content: annotations removed, literals in canonical tagged
    /// text, and each list whose order is not significant sorted:
    ///
    /// - `sources`, `populations`, `relationships`, `features` and `outputs`, by ID;
    /// - `required_capabilities` and each output's `complete`, by text and without
    ///   repeats;
    /// - `inherit` of each step of a source's `projection.each`, by text.
    ///
    /// Every other array keeps its order, because its order is part of the result.
    pub fn canonical_json(&self) -> Result<String> {
        static_checks(self)?;
        let mut value =
            serde_json::to_value(self).map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        let root = value.as_object_mut().expect("recipe is an object");
        root.remove("annotations");
        for key in [
            "sources",
            "populations",
            "relationships",
            "features",
            "outputs",
        ] {
            if let Some(Json::Array(items)) = root.get_mut(key) {
                items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            }
        }
        sort_texts(root.get_mut("required_capabilities"));
        for output in items_mut(root.get_mut("outputs")) {
            sort_texts(output.get_mut("complete"));
        }
        for source in items_mut(root.get_mut("sources")) {
            for step in items_mut(source.pointer_mut("/projection/each")) {
                sort_texts(step.get_mut("inherit"));
            }
        }
        normalize_literals(&mut value);
        Ok(canonical_json(&value))
    }

    /// SHA-256 (lowercase hex) of [`Recipe::canonical_json`].
    pub fn hash(&self) -> Result<String> {
        Ok(sha256_hex(&self.canonical_json()?))
    }
}

/// Lowercase hexadecimal encoding of a digest.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
