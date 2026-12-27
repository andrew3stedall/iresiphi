//! What the reader of JSON documents and `inspect` both need: the limits on brackets and values,
//! pointers, repeated keys, and the words for what is wrong.
use super::{budgets::limit, check_cancel, err};
use crate::model::*;
use serde::de::{self, Deserializer, Visitor};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::atomic::AtomicBool;

/// Index of the first `"` or `\\` at or after `from`, or `bytes.len()`. Scans
/// eight bytes at a time; on little-endian words the lowest flagged byte of the
/// zero-byte test is exact.
pub(super) fn string_stop(bytes: &[u8], mut from: usize) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let zero = |v: u64| v.wrapping_sub(ONES) & !v & HIGHS;
    while let Some(word) = bytes.get(from..from + 8) {
        let word = u64::from_le_bytes(word.try_into().expect("eight bytes"));
        let found = zero(word ^ (ONES * u64::from(b'"'))) | zero(word ^ (ONES * u64::from(b'\\')));
        if found != 0 {
            return from + (found.trailing_zeros() / 8) as usize;
        }
        from += 8;
    }
    bytes
        .get(from..)
        .unwrap_or_default()
        .iter()
        .position(|&b| b == b'"' || b == b'\\')
        .map_or(bytes.len(), |at| from + at)
}

/// How many bytes the UTF-8 byte order mark takes at the start of a file: none in one without
/// it. Some programs write the mark, and JSON has no place for it, so it is left out before
/// the text is read. A second one is part of the text, and an error there.
pub(super) fn mark_length(file: &[u8]) -> usize {
    const MARK: &[u8] = b"\xEF\xBB\xBF";
    if file.starts_with(MARK) {
        MARK.len()
    } else {
        0
    }
}

/// Bound nesting depth and token bytes before any parser allocates. A string's
/// token is its raw content between the quotes, escapes included; any other
/// token is a run of bytes between structural characters and whitespace.
pub(super) fn json_preflight(bytes: &[u8], limits: &Limits, cancel: &AtomicBool) -> Result<()> {
    const CHECK_EVERY: usize = 65536;
    let (mut depth, mut token) = (0usize, 0usize);
    let mut next_check = 0;
    let mut i = 0;
    while i < bytes.len() {
        if i >= next_check {
            check_cancel(cancel)?;
            next_check = i + CHECK_EVERY;
        }
        match bytes[i] {
            b'"' => {
                // Find the closing quote, stepping over each escaped byte.
                let start = i + 1;
                let mut at = start;
                let close = loop {
                    at = string_stop(bytes, at);
                    match bytes.get(at) {
                        Some(b'\\') => at += 2,
                        Some(_) => break Some(at),
                        None => break None,
                    }
                };
                let end = close.unwrap_or(bytes.len());
                limit(end - start <= limits.field_bytes, "JSON token bytes")?;
                token = 0;
                i = end + 1;
                continue;
            }
            b'{' | b'[' => {
                depth += 1;
                token = 0;
                limit(depth <= limits.json_depth, "JSON nesting depth")?
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                token = 0
            }
            b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' => token = 0,
            _ => {
                token += 1;
                limit(token <= limits.field_bytes, "JSON token bytes")?;
            }
        }
        i += 1;
    }
    Ok(())
}

/// Split an RFC 6901 pointer into unescaped reference tokens. A path that is not a
/// pointer is a projection error, never a silently missing (null) field.
pub(super) fn json_pointer_tokens(pointer: &str) -> Result<Vec<String>> {
    if pointer.is_empty() {
        return Ok(vec![]);
    }
    let invalid = || {
        err(
            "INVALID_PROJECTION",
            format!("{pointer:?} is not a JSON pointer"),
        )
    };
    let rest = pointer.strip_prefix('/').ok_or_else(|| {
        err(
            "INVALID_PROJECTION",
            format!(
                "the recipe reads a column named {pointer:?}, and JSON has no columns; give the \
                 source an array, such as array=\"\" when the file is an array of records"
            ),
        )
    })?;
    rest.split('/')
        .map(|token| {
            let mut out = String::with_capacity(token.len());
            let mut chars = token.chars();
            while let Some(c) = chars.next() {
                out.push(match c {
                    '~' => match chars.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => return Err(invalid()),
                    },
                    c => c,
                });
            }
            Ok(out)
        })
        .collect()
}

/// Inspect pointers using borrowed JSON spans. Array records remain raw spans;
/// schema-only validation never allocates their objects or decodes their values.
pub(super) fn raw_json_lookup<'a>(
    root: &'a serde_json::value::RawValue,
    pointer: &str,
    null_supplies_children: bool,
) -> Result<Option<&'a serde_json::value::RawValue>> {
    let mut current = root;
    for token in json_pointer_tokens(pointer)? {
        current = match current.get().trim_start().as_bytes().first() {
            Some(b'{') => {
                let fields: BTreeMap<String, &serde_json::value::RawValue> =
                    serde_json::from_str(current.get())
                        .map_err(|e| err("INVALID_JSON", e.to_string()))?;
                match fields.get(&token).copied() {
                    Some(value) => value,
                    None => return Ok(None),
                }
            }
            Some(b'[') => {
                let index = (!token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_digit())
                    && (token == "0" || !token.starts_with('0')))
                .then(|| token.parse::<usize>().ok())
                .flatten()
                .ok_or_else(|| {
                    err(
                        "INVALID_VALUE",
                        format!("{pointer} indexes an array with {token:?}"),
                    )
                })?;
                let values: Vec<&serde_json::value::RawValue> = serde_json::from_str(current.get())
                    .map_err(|e| err("INVALID_JSON", e.to_string()))?;
                match values.get(index).copied() {
                    Some(value) => value,
                    None => return Ok(None),
                }
            }
            Some(b'n') => return Ok(null_supplies_children.then_some(current)),
            _ => {
                return Err(err(
                    "INVALID_VALUE",
                    format!("{pointer} descends into a JSON scalar"),
                ));
            }
        };
    }
    Ok(Some(current))
}

impl crate::model::Projection {
    pub(crate) fn check_json_projection(&self) -> Result<()> {
        for path in self
            .array
            .iter()
            .chain(self.fields.values().map(|f| &f.path))
        {
            json_pointer_tokens(path)?;
        }
        let mut inherited = HashSet::new();
        for step in &self.each {
            if self.array.is_none() {
                return Err(err("INVALID_PROJECTION", "each requires a JSON array"));
            }
            json_pointer_tokens(&step.path)?;
            for key in &step.inherit {
                if !inherited.insert(key) || self.fields.get(key).is_none_or(|f| f.header) {
                    return Err(err(
                        "INVALID_PROJECTION",
                        format!("invalid inherited field {key}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn json_root(bytes: &[u8]) -> Result<&serde_json::value::RawValue> {
    serde_json::from_slice(bytes).map_err(|e| invalid_json(&e))
}

pub(super) fn invalid_json(error: &serde_json::Error) -> Error {
    let message = error.to_string();
    let values_follow = message.starts_with("trailing characters");
    let error = err("INVALID_JSON", message);
    if values_follow {
        error.with_remediation("If the file holds one JSON value on each line, read it as ndjson.")
    } else {
        error
    }
}

/// Says that an object has a key twice, which no error of the library does.
pub(super) const DUPLICATE: &str = "duplicate JSON key";
/// What to do when a declared JSON pointer names nothing.
pub(super) const JSON_PATH_HINT: &str = "If the file now holds the value under another key or at another depth, give the field that JSON pointer as its path in the recipe, such as path=\"/details/quantity\" in Python or {path: '/details/quantity'} in TypeScript, and save it. The recipe then has a new hash: a moved field changes what the recipe reads, so a new binding alone cannot repair it. Where some records leave the value out, declare the field nullable.";

/// An object key, borrowed from the input unless it held escapes.
pub(super) struct Key<'de>(pub(super) Cow<'de, str>);
impl<'de> de::Deserialize<'de> for Key<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object key")
            }
            fn visit_borrowed_str<E: de::Error>(
                self,
                v: &'de str,
            ) -> std::result::Result<Key<'de>, E> {
                Ok(Key(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(v)))
            }
        }
        d.deserialize_str(V)
    }
}

/// The keys of one object so far.
pub(super) struct Seen<K> {
    few: Vec<K>,
    many: Option<HashSet<K, ahash::RandomState>>,
}

impl<K> Default for Seen<K> {
    fn default() -> Self {
        Self {
            few: Vec::new(),
            many: None,
        }
    }
}

impl<K: std::hash::Hash + Eq> Seen<K> {
    /// False when `key` was there already.
    pub(super) fn insert(&mut self, key: K) -> bool {
        /// So many are compared one by one.
        const FEW: usize = 16;
        if let Some(many) = &mut self.many {
            return many.insert(key);
        }
        if self.few.contains(&key) {
            return false;
        }
        self.few.push(key);
        if self.few.len() > FEW {
            self.many = Some(self.few.drain(..).collect());
        }
        true
    }
}
