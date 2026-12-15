//! Read a recipe document and write it out again.
use super::{error, static_checks};
use crate::model::*;
use serde::{Deserialize, de};
use serde_json::Value as Json;
use std::collections::BTreeSet;

const DUPLICATE_KEY: &str = "iresiphi duplicate object key";

/// Accepts any JSON while rejecting repeated object keys, which serde would
/// otherwise resolve silently (last value wins for maps).
struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(UniqueKeys)
    }
}

impl<'de> de::Visitor<'de> for UniqueKeys {
    type Value = UniqueKeys;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        while a.next_element::<UniqueKeys>()?.is_some() {}
        Ok(self)
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = a.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("{DUPLICATE_KEY} {key:?}")));
            }
            a.next_value::<UniqueKeys>()?;
        }
        Ok(self)
    }
}

/// Operation names deliberately deferred by the preview. They fail with an
/// explicit diagnostic instead of a generic unknown-variant parse error.
const DEFERRED_OPERATIONS: [&str; 18] = [
    "window",
    "rank",
    "row_number",
    "lag",
    "lead",
    "udf",
    "python",
    "callback",
    "regex",
    "sql",
    "average",
    "avg",
    "mean",
    "allocate",
    "allocation",
    "fx",
    "tax",
    "tier",
];

const DEFERRED_TYPES: [&str; 7] = [
    "timestamp",
    "timestamp_tz",
    "time",
    "float",
    "float32",
    "float64",
    "double",
];

/// The aggregate function of an aggregate expression, or of a measure in an output's
/// list of `aggregates`.
fn aggregate_function<'a>(
    map: &'a serde_json::Map<String, Json>,
    pointer: &str,
) -> Option<&'a str> {
    let measure = || pointer.rsplit('/').nth(1) == Some("aggregates");
    if map.get("op").is_some_and(|op| op == "aggregate") || measure() {
        map.get("function").and_then(Json::as_str)
    } else {
        None
    }
}

/// Names an agent may write for an average, which a recipe states as a division
/// so that it says how many decimal places it keeps.
const AVERAGES: [&str; 3] = ["average", "avg", "mean"];

/// How to write an average, for a refusal of one.
fn average_hint(name: &str) -> &'static str {
    if AVERAGES.contains(&name) {
        "; write an average as a sum divided by count_non_null, with the scale it keeps"
    } else {
        ""
    }
}

/// Name the first operation, aggregate function or type in the document that format
/// 0.1 does not have, and where it is.
fn refuse_unsupported(value: &Json, pointer: &str) -> Result<()> {
    match value {
        Json::Object(map) => {
            if let Some(op) = map.get("op").and_then(Json::as_str) {
                if DEFERRED_OPERATIONS.contains(&op) {
                    return Err(error(
                        "UNSUPPORTED_OPERATION",
                        format!(
                            "operation {op} at {pointer} is deferred in format 0.1{}",
                            average_hint(op)
                        ),
                    ));
                }
            }
            if let Some(function) = aggregate_function(map, pointer)
                && AggregateFunction::named(function).is_none()
            {
                let known: Vec<_> = AggregateFunction::ALL.iter().map(|f| f.as_str()).collect();
                return Err(error(
                    "UNSUPPORTED_OPERATION",
                    format!(
                        "aggregate function {function} at {pointer} is not supported in format 0.1; use one of {}{}",
                        known.join(", "),
                        average_hint(function)
                    ),
                ));
            }
            if let Some(kind) = map.get("kind").and_then(Json::as_str) {
                if DEFERRED_TYPES.contains(&kind) {
                    return Err(error(
                        "UNSUPPORTED_TYPE",
                        format!("type {kind} at {pointer} is deferred in format 0.1"),
                    ));
                }
            }
            for (key, child) in map {
                if pointer.is_empty() && key == "annotations" {
                    continue;
                }
                refuse_unsupported(child, &format!("{pointer}/{key}"))?;
            }
        }
        Json::Array(values) => {
            for (i, child) in values.iter().enumerate() {
                refuse_unsupported(child, &format!("{pointer}/{i}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Saved documents must not carry machine-specific absolute paths.
fn machine_path(text: &str) -> bool {
    let b = text.as_bytes();
    text.starts_with('/')
        || text.starts_with('\\')
        || text.starts_with('~')
        || text.to_ascii_lowercase().starts_with("file:")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

pub(super) fn no_machine_paths(value: &Json, place: &str) -> Result<()> {
    match value {
        Json::String(text) if machine_path(text) => Err(error(
            "ABSOLUTE_PATH",
            format!("{place} contains an absolute machine path; bind paths at run time"),
        )),
        Json::Object(map) => map
            .iter()
            .try_for_each(|(k, v)| no_machine_paths(v, &format!("{place}/{k}"))),
        Json::Array(values) => values.iter().try_for_each(|v| no_machine_paths(v, place)),
        _ => Ok(()),
    }
}

impl Recipe {
    /// Load a `.iresiphi` document: exact UTF-8 JSON, no duplicate object keys,
    /// no unknown properties, and complete static validation before any binding.
    pub fn from_json(text: &str) -> Result<Self> {
        serde_json::from_str::<UniqueKeys>(text).map_err(|e| {
            let message = e.to_string();
            if message.contains(DUPLICATE_KEY) {
                error("DUPLICATE_KEY", message)
            } else {
                crate::recipe_fault::not_json(&e)
            }
        })?;
        let value: Json =
            serde_json::from_str(text).map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        refuse_unsupported(&value, "")?;
        let r: Self = serde_json::from_str(text)
            .map_err(|e| crate::recipe_fault::not_a_recipe(&value, &e))?;
        static_checks(&r)?;
        Ok(r)
    }

    pub fn to_json(&self) -> Result<String> {
        static_checks(self)?;
        serde_json::to_string(self).map_err(|e| error("INVALID_RECIPE", e.to_string()))
    }
}
