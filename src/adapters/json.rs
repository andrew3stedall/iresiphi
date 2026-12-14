//! Read JSON files: check the document, find the records array and decode it.
use super::{
    budgets::limit, check_cancel, decode::Split, err, formats::Formats, json_records, rows::RowSink,
};
use crate::model::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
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

/// Bound nesting depth and token bytes before any parser allocates. A string's
/// token is its raw content between the quotes, escapes included; any other
/// token is a run of bytes between structural characters and whitespace.
/// Return (byte offset of separator, next outer element index) pairs.
pub(super) fn json_preflight(
    bytes: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, usize)>> {
    let mut cuts = Vec::new();
    let mut first = 0;
    let mut index = 0;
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
            b',' if depth == 1 => {
                index += 1;
                token = 0;
                // Replace only separators between complete objects. This
                // cannot hide a leading, doubled or trailing comma.
                if i - first >= 64 << 10
                    && bytes[..i].trim_ascii_end().ends_with(b"}")
                    && bytes[i + 1..].trim_ascii_start().starts_with(b"{")
                {
                    cuts.push((i, index));
                    first = i;
                }
            }
            b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' => token = 0,
            _ => {
                token += 1;
                limit(token <= limits.field_bytes, "JSON token bytes")?;
            }
        }
        i += 1;
    }
    Ok(cuts)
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
            Some(b'n') => return Ok(None),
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

pub(super) enum JsonRead<'a> {
    Independent(&'a Limits),
    Shared {
        max_rows: usize,
        validate_all: bool,
        cuts: &'a [(usize, usize)],
    },
    Replay,
}

/// Read the records of a JSON document. With `by_line` it is an array of the lines of an
/// NDJSON file, and a record is located by its line.
pub(super) fn read_json(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    read: JsonRead<'_>,
    cancel: &AtomicBool,
    split: Split<'_>,
    by_line: bool,
    rows: &mut dyn RowSink,
) -> Result<()> {
    source.projection.check_json_projection()?;
    let scan = match read {
        JsonRead::Independent(limits) => {
            let cuts = json_preflight(bytes, limits, cancel)?;
            Some(json_records::Scan {
                cuts: Cow::Owned(cuts),
                max_rows: limits.lookup_rows,
                skip_unselected: false,
            })
        }
        JsonRead::Shared {
            max_rows,
            validate_all,
            cuts,
        } => Some(json_records::Scan {
            cuts: Cow::Borrowed(cuts),
            max_rows,
            skip_unselected: !validate_all,
        }),
        JsonRead::Replay => None,
    };
    let formats = Formats::from_binding(source, binding)?;
    json_records::decode(
        source, &formats, bytes, reference, cancel, scan, split, by_line, rows,
    )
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
