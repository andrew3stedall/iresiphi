//! Single-pass JSON source decoding.
//!
//! One `serde_json` pass over the byte slice validates the whole document
//! (syntax, and unique keys after escape decoding, even in unprojected
//! subtrees) and, guided by a trie of the projection's pointers, keeps only the
//! projected values. No document tree is built: unprojected values are checked
//! and dropped, and object keys are compared borrowed where the input allows.
//!
//! Records are handed over in batches while the document is still being read, so
//! that a large file's values are never all held at once. An error in the rest of
//! the document still outranks any error about a record: a read in order goes on
//! checking after a record was refused.
//!
//! Speculative reads can parse disjoint ranges of a root array in parallel.
//! A failed speculation is retried in order on the original document, which
//! preserves diagnostic order.
use super::{
    check_cancel,
    decode::{CHUNK_ROWS, Decoded, Shared, Split, decode_records, runs},
    err,
    formats::{Format, Formats},
    json::{invalid_json, json_pointer_tokens},
    rows::RowSink,
    values::{misfit, value_from_text},
};
use crate::model::Value;
use crate::model::{Error, Field, Result, Source, SourceReference, Type};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::{
    borrow::Cow,
    collections::HashSet,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// serde_json's name for the one-entry map that carries a number's exact text
/// under `arbitrary_precision`. serde_json passes it as a static string, so a
/// document key with the same spelling, which is borrowed from the input or
/// unescaped into a new string, stays an ordinary key.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";
/// Values visited between cancellation checks.
const CANCEL_EVERY: u32 = 4096;
/// Objects with more keys than this check duplicates through a hash set.
const LINEAR_KEYS: usize = 16;
const CANCELLED: &str = "source read cancelled";
pub(super) const DUPLICATE: &str = "duplicate JSON key";
/// What to do when a declared JSON pointer names nothing.
pub(super) const JSON_PATH_HINT: &str = "If the file now holds the value under another key or at another depth, give the field that JSON pointer as its path in the recipe, such as path=\"/details/quantity\" in Python or {path: '/details/quantity'} in TypeScript, and save it. The recipe then has a new hash: a moved field changes what the recipe reads, so a new binding alone cannot repair it. Where some records leave the value out, declare the field nullable.";

/// What one pointer resolved to.
#[derive(Default)]
enum Found {
    /// The pointer names nothing: a missing key or index, or a null ancestor.
    #[default]
    Absent,
    /// A scalar or null.
    Value(serde_json::Value),
    /// An object or array.
    Composite,
    /// The pointer descends into a scalar or indexes an array with a non-index.
    Fault(String),
}

/// A pointer the decoder resolves.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    /// The projected field at this position in name order.
    Field(usize),
    /// The declared record array.
    Array,
}

/// One position in the trie of projected pointers.
#[derive(Default)]
struct Node {
    /// Pointers that end here.
    ends: Vec<Target>,
    /// Pointers that continue: the unescaped token, its array index when the
    /// token is one, and the subtree.
    children: Vec<(String, Option<usize>, Node)>,
    /// Every pointer that continues below this node, for faults raised here.
    below: Vec<Target>,
}
impl Node {
    fn insert(&mut self, tokens: &[String], target: Target) {
        let Some((first, rest)) = tokens.split_first() else {
            self.ends.push(target);
            return;
        };
        self.below.push(target);
        let at = match self.children.iter().position(|(t, _, _)| t == first) {
            Some(at) => at,
            None => {
                self.children
                    .push((first.clone(), array_index(first), Node::default()));
                self.children.len() - 1
            }
        };
        self.children[at].2.insert(rest, target);
    }
    fn child(&self, key: &str) -> Option<&Node> {
        self.children
            .iter()
            .find(|(t, _, _)| t == key)
            .map(|(_, _, n)| n)
    }
}
/// The array index a pointer token names, following json_lookup's rule.
fn array_index(token: &str) -> Option<usize> {
    (!token.is_empty()
        && token.bytes().all(|b| b.is_ascii_digit())
        && (token == "0" || !token.starts_with('0')))
    .then(|| token.parse::<usize>().ok())
    .flatten()
}

/// Indexed pointers from ancestors can meet the local trie at an element.
#[derive(Default)]
struct Cursors<'t>(smallvec::SmallVec<[&'t Node; 2]>);
impl<'t> Cursors<'t> {
    fn one(node: &'t Node) -> Self {
        Self(smallvec::smallvec![node])
    }
    fn push(&mut self, node: &'t Node) {
        self.0.push(node);
    }
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn nodes(&self) -> impl Iterator<Item = &'t Node> + '_ {
        self.0.iter().copied()
    }
}

// Keep the uncommon diagnostic out of every successful parent range.
type Converted = std::result::Result<(serde_json::Value, Value), Box<Error>>;

/// A parent closes after its children. Store one value per nonempty
/// parent with the exclusive end of its contiguous range of leaf rows.
struct Level {
    trie: Node,
    fields: Vec<usize>,
}

/// How the record array resolved.
#[derive(Default)]
enum ArrayFound {
    #[default]
    Absent,
    NotArray,
    Fault(String),
    Records,
}

/// Consecutive records whose values are all known, ready to become rows. Ends of
/// ranges count from the first record of the batch.
struct Batch {
    /// Records of the document before these.
    first: usize,
    count: usize,
    locations: Vec<(usize, String)>,
    parents: Vec<Vec<(usize, Converted)>>,
    shared: Arc<Vec<Option<Converted>>>,
}

struct Decoder<'t, 'de> {
    cancel: &'t AtomicBool,
    /// The document bytes, to tell keys read from them from serde_json's own.
    input: std::ops::Range<*const u8>,
    /// The bytes already passed a full read, so values off the projected paths
    /// are skipped without checking their keys again.
    revisit: bool,
    skip_unselected: bool,
    ticks: u32,
    paths: &'t [&'t str],
    levels: &'t [Level],
    steps: &'t [crate::model::ChildArray],
    depth: usize,
    outer_start: usize,
    prefix: String,
    /// Whether the outermost array holds the lines of an NDJSON file.
    by_line: bool,
    locations: Vec<(usize, String)>,
    inherited: Vec<Vec<(usize, Converted)>>,
    fields: &'t [(&'t String, &'t Field, Format<'t>)],
    max_rows: usize,
    failure: Option<Error>,
    /// Resolved values, by field position. Document-level fields keep theirs until
    /// the first batch; record fields are moved into `records` as each record ends.
    found: Vec<Found>,
    /// Positions of the fields read once from around the records.
    document_fields: &'t [usize],
    /// The document-level fields, once a batch needed them.
    shared: Option<Arc<Vec<Option<Converted>>>>,
    /// Takes each batch with the values of its own records.
    deliver: &'t mut dyn FnMut(Batch, Vec<Found>) -> Result<()>,
    /// Whether the rest of the document is still checked once a record is refused.
    check_rest: bool,
    refused: Option<Error>,
    /// Records in the batches before this one.
    delivered: usize,
    /// Positions of the fields resolved per record.
    record_fields: &'t [usize],
    /// The values of the records since the last batch, and how many records those are.
    records: Vec<Found>,
    record_count: usize,
    array: ArrayFound,
    /// Reusable key lists for duplicate detection.
    pool: Vec<Vec<Cow<'de, str>>>,
}
impl<'t, 'de> Decoder<'t, 'de> {
    fn tick<E: de::Error>(&mut self) -> std::result::Result<(), E> {
        self.ticks += 1;
        if self.ticks >= CANCEL_EVERY {
            self.ticks = 0;
            if self.cancel.load(Ordering::Relaxed) {
                return Err(E::custom(CANCELLED));
            }
        }
        Ok(())
    }
    fn set(&mut self, target: Target, found: impl FnOnce() -> Found) {
        match target {
            Target::Field(i) => self.found[i] = found(),
            Target::Array => {
                self.array = match found() {
                    Found::Fault(message) => ArrayFound::Fault(message),
                    _ => ArrayFound::NotArray,
                }
            }
        }
    }
    fn path(&self, target: Target) -> &'t str {
        match target {
            Target::Field(i) => self.paths[i],
            Target::Array => self.paths[self.paths.len() - 1],
        }
    }
    /// A scalar (or null) arrived at `cursors`.
    fn scalar(&mut self, cursors: Cursors<'t>, value: serde_json::Value) {
        let null = value.is_null();
        // Several pointers name one value only where a projection repeats a path.
        let mut left: usize = cursors.nodes().map(|n| n.ends.len()).sum();
        let mut pending = Some(value);
        for node in cursors.nodes() {
            for &target in &node.ends {
                left -= 1;
                let value = if left == 0 {
                    pending.take()
                } else {
                    pending.clone()
                };
                self.set(target, || Found::Value(value.unwrap_or_default()));
            }
            if !null {
                for &target in &node.below {
                    let message = format!("{} descends into a JSON scalar", self.path(target));
                    self.set(target, || Found::Fault(message));
                }
            }
        }
    }
    /// An object or array arrived at `cursors`.
    fn composite(&mut self, cursors: &Cursors<'t>) {
        for node in cursors.nodes() {
            for &target in &node.ends {
                self.set(target, || Found::Composite);
            }
        }
    }
    /// Resolve inherited fields only once the whole parent has been read.
    /// Empty parents occupy no range, but still advance the raw array index.
    fn finish_parent<E: de::Error>(
        &mut self,
        depth: usize,
        start: usize,
        prefix_len: usize,
        more: bool,
    ) -> std::result::Result<(), E> {
        if more && !matches!(self.array, ArrayFound::Records) {
            self.failure = Some(err(
                "INVALID_PROJECTION",
                format!("missing or invalid JSON array at {}", self.prefix),
            ));
            return Err(E::custom("invalid child array"));
        }
        self.array = ArrayFound::Records;
        for &field in &self.levels[depth].fields {
            let found = std::mem::take(&mut self.found[field]);
            if start < self.record_count {
                self.inherited[field].push((
                    self.record_count,
                    convert(found, self.fields[field]).map_err(Box::new),
                ));
            }
        }
        if depth + 1 == self.steps.len() && start < self.record_count {
            self.locations
                .push((self.record_count, self.prefix.clone()));
        }
        self.prefix.truncate(prefix_len);
        Ok(())
    }
    fn begin_record(&mut self) {
        for &i in self.record_fields {
            self.found[i] = Found::Absent;
        }
    }
    fn end_record(&mut self) {
        for &i in self.record_fields {
            self.records.push(std::mem::take(&mut self.found[i]));
        }
        self.record_count += 1;
    }
    /// An element of the outermost record array is complete: hand its records over
    /// once there are enough. A document-level field not found yet may follow the
    /// records, which then wait for it.
    fn end_element<E: de::Error>(&mut self) -> std::result::Result<(), E> {
        let waits = |decoder: &Self| {
            let mut fields = decoder.document_fields.iter();
            decoder.shared.is_none() && fields.any(|&i| matches!(decoder.found[i], Found::Absent))
        };
        if self.record_count < CHUNK_ROWS || waits(self) {
            return Ok(());
        }
        self.hand_over().map_err(|error| {
            self.failure = Some(error);
            E::custom("a record was refused")
        })
    }
    /// Deliver the records read since the last batch.
    fn hand_over(&mut self) -> Result<()> {
        let count = std::mem::take(&mut self.record_count);
        if count == 0 {
            return Ok(());
        }
        let shared = self.shared.get_or_insert_with(|| {
            let mut shared: Vec<_> = self.fields.iter().map(|_| None).collect();
            for &i in self.document_fields {
                let found = std::mem::take(&mut self.found[i]);
                shared[i] = Some(convert(found, self.fields[i]).map_err(Box::new));
            }
            Arc::new(shared)
        });
        let batch = Batch {
            first: self.delivered,
            count,
            locations: std::mem::take(&mut self.locations),
            parents: self.inherited.iter_mut().map(std::mem::take).collect(),
            shared: Arc::clone(shared),
        };
        self.delivered += count;
        let next = Vec::with_capacity(CHUNK_ROWS * self.record_fields.len());
        let records = std::mem::replace(&mut self.records, next);
        if self.refused.is_some() {
            return Ok(());
        }
        match (self.deliver)(batch, records) {
            Err(error) if self.check_rest => {
                self.refused = Some(error);
                Ok(())
            }
            delivered => delivered,
        }
    }
    /// True for the key serde_json synthesizes for a number, never for a key
    /// read from the document.
    fn number_marker(&self, key: &Cow<'de, str>) -> bool {
        matches!(key, Cow::Borrowed(k) if *k == NUMBER_TOKEN && !self.input.contains(&k.as_ptr()))
    }
    fn keys(&mut self) -> Vec<Cow<'de, str>> {
        self.pool.pop().unwrap_or_default()
    }
    fn release(&mut self, mut keys: Vec<Cow<'de, str>>) {
        keys.clear();
        self.pool.push(keys);
    }
}

/// Keys seen in one object.
struct Seen<'de> {
    small: Vec<Cow<'de, str>>,
    large: Option<HashSet<Cow<'de, str>, ahash::RandomState>>,
}
impl<'de> Seen<'de> {
    /// False when `key` was already present.
    fn insert(&mut self, key: Cow<'de, str>) -> bool {
        if let Some(large) = &mut self.large {
            return large.insert(key);
        }
        if self.small.iter().any(|k| *k == key) {
            return false;
        }
        if self.small.len() < LINEAR_KEYS {
            self.small.push(key);
        } else {
            let mut large = HashSet::with_capacity_and_hasher(4 * LINEAR_KEYS, Default::default());
            large.extend(self.small.drain(..));
            large.insert(key);
            self.large = Some(large);
        }
        true
    }
}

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

/// Decode one value at `cursors`; with no cursors, only validate it.
struct Walk<'d, 't, 'de> {
    decoder: &'d mut Decoder<'t, 'de>,
    cursors: Cursors<'t>,
}
impl<'de> DeserializeSeed<'de> for Walk<'_, '_, 'de> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        if self.decoder.skip_unselected && self.cursors.is_empty() {
            return d.deserialize_ignored_any(de::IgnoredAny).map(drop);
        }
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Walk<'_, '_, 'de> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<(), E> {
        self.leaf(|| serde_json::Value::Bool(v))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<(), E> {
        self.leaf(|| v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<(), E> {
        self.leaf(|| v.into())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<(), E> {
        self.leaf(|| v.into())
    }
    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<(), E> {
        self.leaf(|| serde_json::Value::String(v.to_owned()))
    }
    fn visit_unit<E: de::Error>(self) -> std::result::Result<(), E> {
        self.leaf(|| serde_json::Value::Null)
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let Walk { decoder, cursors } = self;
        let Some(Key(first)) = map.next_key::<Key<'de>>()? else {
            decoder.composite(&cursors);
            return Ok(());
        };
        if decoder.number_marker(&first) {
            // A number's exact text: a scalar, not an object.
            let text: String = map.next_value()?;
            if !cursors.is_empty() {
                let number: serde_json::Number = text.parse().map_err(de::Error::custom)?;
                decoder.scalar(cursors, serde_json::Value::Number(number));
            }
            return Ok(());
        }
        decoder.composite(&cursors);
        let mut seen = Seen {
            small: decoder.keys(),
            large: None,
        };
        let mut key = Some(first);
        while let Some(k) = match key.take() {
            Some(k) => Some(k),
            None => map.next_key::<Key<'de>>()?.map(|Key(k)| k),
        } {
            decoder.tick()?;
            let mut next = Cursors::default();
            for node in cursors.nodes() {
                if let Some(child) = node.child(&k) {
                    next.push(child);
                }
            }
            if !decoder.revisit && !seen.insert(k) {
                return Err(de::Error::custom(DUPLICATE));
            }
            map.next_value_seed(Walk {
                decoder: &mut *decoder,
                cursors: next,
            })?;
        }
        decoder.release(seen.small);
        Ok(())
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        let Walk { decoder, cursors } = self;
        decoder.composite(&cursors);
        let mut records = false;
        for node in cursors.nodes() {
            if node.ends.contains(&Target::Array) {
                records = true;
                decoder.array = ArrayFound::Records;
            }
            for (token, index, child) in &node.children {
                if index.is_none() {
                    for &target in child.ends.iter().chain(&child.below) {
                        let message =
                            format!("{} indexes an array with {token:?}", decoder.path(target));
                        decoder.set(target, || Found::Fault(message));
                    }
                }
            }
        }
        let depth = decoder.depth;
        let parent = records && depth < decoder.steps.len();
        let prefix_len = decoder.prefix.len();
        let mut i = 0usize;
        loop {
            decoder.tick()?;
            let mut next = Cursors::default();
            for node in cursors.nodes() {
                for (_, index, child) in &node.children {
                    if *index == Some(i) {
                        next.push(child);
                    }
                }
            }
            if records {
                next.push(&decoder.levels[depth].trie);
                decoder.depth += 1;
                if parent {
                    if depth == 0 {
                        let index = decoder.outer_start + i;
                        push_place(&mut decoder.prefix, index, decoder.by_line);
                    } else {
                        push_place(&mut decoder.prefix, i, false);
                    }
                    decoder.prefix.push_str(&decoder.steps[depth].path);
                    decoder.array = ArrayFound::Absent;
                } else {
                    decoder.begin_record();
                }
            }
            let start = decoder.record_count;
            let more = seq
                .next_element_seed(Walk {
                    decoder: &mut *decoder,
                    cursors: next,
                })?
                .is_some();
            if records {
                decoder.depth = depth;
                if parent {
                    decoder.finish_parent(depth, start, prefix_len, more)?;
                } else if more {
                    if depth > 0 && decoder.delivered + decoder.record_count >= decoder.max_rows {
                        decoder.failure = Some(err("RESOURCE_LIMIT", "source row count"));
                        return Err(de::Error::custom("too many records"));
                    }
                    decoder.end_record();
                }
                if depth == 0 && more {
                    decoder.end_element()?;
                }
            }
            if !more {
                break;
            }
            i += 1;
        }
        Ok(())
    }
}
impl Walk<'_, '_, '_> {
    fn leaf<E>(self, value: impl FnOnce() -> serde_json::Value) -> std::result::Result<(), E> {
        if !self.cursors.is_empty() {
            self.decoder.scalar(self.cursors, value());
        }
        Ok(())
    }
}

/// The typed value and original projected value of one field.
fn convert(
    found: Found,
    (name, field, format): (&String, &Field, Format<'_>),
) -> Result<(serde_json::Value, Value)> {
    let differs = |stored: &str, value: String| misfit(name, field, stored, value);
    let raw = match found {
        // A pointer that names nothing is told apart from an explicit null: the first
        // is usually a renamed or moved key, which only the recipe can repair.
        Found::Absent if !field.nullable && field.header => {
            return Err(err(
                "INVALID_PROJECTION",
                format!(
                    "declared JSON field {} is not present in the source",
                    field.path
                ),
            )
            .with_remediation(JSON_PATH_HINT));
        }
        Found::Absent if !field.nullable => {
            return Err(err(
                "NULL_REQUIRED",
                format!(
                    "field {name}: the record has nothing at {}, and the field is not nullable",
                    field.path
                ),
            )
            .with_remediation(JSON_PATH_HINT)
            .with_loosening("Declare the field nullable."));
        }
        Found::Absent => serde_json::Value::Null,
        Found::Value(serde_json::Value::Null) if !field.nullable => {
            return Err(err(
                "NULL_REQUIRED",
                format!(
                    "field {name}: the value at {} is null, and the field is not nullable",
                    field.path
                ),
            )
            .with_remediation("Supply the value in the file.")
            .with_loosening("Declare the field nullable."));
        }
        Found::Value(value) => value,
        Found::Composite => {
            return Err(differs("an object or array", "<object or array>".into()));
        }
        Found::Fault(message) => {
            return Err(err("INVALID_VALUE", format!("field {name}: {message}")));
        }
    };
    // JSON has its own way to write a number, which a declared one does not change.
    let mut format = format;
    let text = match &raw {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.as_str()),
        serde_json::Value::Number(n) if matches!(field.data_type, Type::Int64 | Type::Decimal) => {
            format = Format::Plain;
            Some(n.as_str())
        }
        // Digits alone can be a date, such as 20261231.
        serde_json::Value::Number(n) if matches!(format, Format::Date(_)) => Some(n.as_str()),
        serde_json::Value::Bool(b) if field.data_type == Type::Boolean => {
            Some(if *b { "true" } else { "false" })
        }
        serde_json::Value::Number(n) => return Err(differs("a JSON number", n.to_string())),
        serde_json::Value::Bool(b) => return Err(differs("a JSON true or false", b.to_string())),
        _ => unreachable!("objects and arrays are composite"),
    };
    let value = value_from_text(text, name, field, format)?;
    Ok((raw, value))
}

fn json_error(error: serde_json::Error, cancel: &AtomicBool) -> Error {
    if cancel.load(Ordering::Relaxed) {
        err("CANCELLED", CANCELLED)
    } else if error.to_string().contains(DUPLICATE) {
        err("DUPLICATE_JSON_KEY", error.to_string())
    } else {
        invalid_json(&error)
    }
}

pub(super) struct Scan<'a> {
    pub cuts: Cow<'a, [(usize, usize)]>,
    pub max_rows: usize,
    pub skip_unselected: bool,
}

/// Add the place of element `index` of an array: the next step of a JSON pointer, or the
/// number of a line.
fn push_place(location: &mut String, index: usize, by_line: bool) {
    use std::fmt::Write;
    let _ = if by_line {
        write!(location, "line:{}", index + 1)
    } else {
        write!(location, "/{index}")
    };
}

/// Decode the projected records of a JSON document. The caller has checked
/// every pointer and run the byte preflight.
///
/// A missing scan denotes a later read of bytes an earlier read of the same run
/// decoded in full: the same bytes cannot fail validation they passed, so
/// unprojected values are skipped by serde_json without visiting them.
pub(super) fn decode(
    source: &Source,
    formats: &Formats,
    bytes: &[u8],
    reference: &SourceReference,
    cancel: &AtomicBool,
    scan: Option<Scan<'_>>,
    split: Split<'_>,
    by_line: bool,
    rows: &mut dyn RowSink,
) -> Result<()> {
    let fields: Vec<(&String, &Field, Format<'_>)> = source
        .projection
        .fields
        .iter()
        .map(|(name, field)| (name, field, formats.of(name)))
        .collect();
    let array = source.projection.array.as_deref();
    let mut paths: Vec<&str> = fields.iter().map(|(_, f, _)| f.path.as_str()).collect();
    paths.push(array.unwrap_or(""));
    // Without a record array the document is the one record.
    let per_record = |f: &Field| array.is_none() || !f.header;
    let steps = &source.projection.each;
    let mut root = Node::default();
    let mut levels: Vec<_> = (0..=steps.len())
        .map(|_| Level {
            trie: Node::default(),
            fields: Vec::new(),
        })
        .collect();
    for (depth, step) in steps.iter().enumerate() {
        levels[depth]
            .trie
            .insert(&json_pointer_tokens(&step.path)?, Target::Array);
    }
    let mut inherited = vec![false; fields.len()];
    for (i, (name, field, _)) in fields.iter().enumerate() {
        let tokens = json_pointer_tokens(&field.path)?;
        if per_record(field) {
            let depth = steps
                .iter()
                .position(|step| step.inherit.contains(name))
                .unwrap_or(steps.len());
            inherited[i] = depth < steps.len();
            levels[depth].fields.push(i);
            levels[depth].trie.insert(&tokens, Target::Field(i));
        } else {
            root.insert(&tokens, Target::Field(i));
        }
    }
    if let Some(array) = array {
        root.insert(&json_pointer_tokens(array)?, Target::Array);
    }
    let record_fields = &levels[steps.len()].fields;
    let document_fields: Vec<usize> = (0..fields.len())
        .filter(|&i| !per_record(fields[i].1))
        .collect();
    // Bytes read before hold no error, and a speculative read that fails is repeated.
    let check_rest = scan.is_some() && split.prepare.is_none();
    check_cancel(cancel)?;
    let parse = |bytes: &[u8],
                 outer_start: usize,
                 max_rows: usize,
                 deliver: &mut dyn FnMut(Batch, Vec<Found>) -> Result<()>|
     -> Result<()> {
        let mut decoder = Decoder {
            cancel,
            input: bytes.as_ptr_range(),
            revisit: scan.is_none(),
            skip_unselected: scan.as_ref().is_none_or(|s| s.skip_unselected),
            ticks: 0,
            paths: &paths,
            steps,
            levels: &levels,
            depth: 0,
            prefix: array.unwrap_or("").to_owned(),
            by_line,
            locations: Vec::new(),
            inherited: (0..fields.len()).map(|_| Vec::new()).collect(),
            fields: &fields,
            max_rows,
            outer_start,
            failure: None,
            found: (0..fields.len()).map(|_| Found::Absent).collect(),
            document_fields: &document_fields,
            shared: None,
            deliver,
            check_rest,
            refused: None,
            delivered: 0,
            record_fields,
            records: Vec::new(),
            record_count: 0,
            array: ArrayFound::Absent,
            pool: Vec::new(),
        };
        let top = if array.is_some() {
            Cursors::one(&root)
        } else {
            decoder.begin_record();
            Cursors::one(&levels[0].trie)
        };
        let walk = Walk {
            decoder: &mut decoder,
            cursors: top,
        };
        // Valid UTF-8 checked once lets serde_json skip checking each string. Other
        // bytes take the slice reader, which reports the first bad sequence where
        // it occurs.
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                let mut de = serde_json::Deserializer::from_str(text);
                walk.deserialize(&mut de).and_then(|()| de.end())
            }
            Err(_) => {
                let mut de = serde_json::Deserializer::from_slice(bytes);
                walk.deserialize(&mut de).and_then(|()| de.end())
            }
        }
        .map_err(|e| {
            decoder
                .failure
                .take()
                .unwrap_or_else(|| json_error(e, cancel))
        })?;
        if array.is_none() {
            decoder.end_record();
        }
        match std::mem::take(&mut decoder.array) {
            _ if array.is_none() => {}
            ArrayFound::Records => {}
            ArrayFound::Fault(message) => return Err(err("INVALID_VALUE", message)),
            ArrayFound::Absent | ArrayFound::NotArray => {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!(
                        "declared JSON array is missing or not an array at {:?}",
                        array.unwrap_or_default()
                    ),
                ));
            }
        }
        decoder.hand_over()?;
        decoder.refused.map_or(Ok(()), Err)
    };
    let template = Shared::new(source, reference);
    let build = |batch: &Batch,
                 run: std::ops::Range<usize>,
                 own: Vec<Found>,
                 emit: &mut dyn FnMut(Decoded) -> Result<()>| {
        let Batch {
            first,
            locations,
            parents,
            shared,
            ..
        } = batch;
        let template = template.copy();
        let mut own = own.into_iter();
        let mut group = locations.partition_point(|(end, _)| *end <= run.start);
        let mut positions: Vec<_> = parents
            .iter()
            .map(|values| values.partition_point(|(end, _)| *end <= run.start))
            .collect();
        for index in run {
            if index % 256 == 0 {
                check_cancel(cancel)?;
            }
            let mut row = template.blank();
            if let Some(array) = array {
                let location = &mut row.reference.location;
                let (array, index) = if steps.is_empty() {
                    (array, first + index)
                } else {
                    if index >= locations[group].0 {
                        group += 1;
                    }
                    let start = if group == 0 {
                        0
                    } else {
                        locations[group - 1].0
                    };
                    (locations[group].1.as_str(), index - start)
                };
                location.reserve(array.len() + 21);
                location.push_str(array);
                push_place(location, index, by_line && steps.is_empty());
            } else {
                // The document is the record, so the file is all there is to name.
                let file = row.reference.location.trim_end().len();
                row.reference.location.truncate(file);
            }
            // This record's values, consumed in field order even past a failure.
            let mut filled = Ok(());
            for (i, &field) in fields.iter().enumerate() {
                let common = if inherited[i] {
                    let pos = &mut positions[i];
                    if index >= parents[i][*pos].0 {
                        *pos += 1;
                    }
                    Some(&parents[i][*pos].1)
                } else {
                    shared[i].as_ref()
                };
                let found = match common {
                    Some(_) => None,
                    None => Some(own.next().unwrap_or_default()),
                };
                if filled.is_err() {
                    continue;
                }
                let result = match (common, found) {
                    (Some(result), _) => result.clone().map_err(|e| *e),
                    (None, found) => convert(found.unwrap_or_default(), field),
                };
                match result {
                    Ok((raw, value)) => {
                        row.raw.push_next(raw);
                        row.fields.push_next(value);
                    }
                    Err(error) => filled = Err(error),
                }
            }
            emit(match filled {
                Ok(()) => Ok(row.into()),
                Err(error) => Err(Box::new((error, row.reference))),
            })?;
        }
        Ok(())
    };
    // Only speculative first reads may deliver a partial document to
    // their private collector. Absolute header pointers need the whole root.
    if split.prepare.is_some()
        && array == Some("")
        && !steps.is_empty()
        && fields.iter().all(|(_, f, _)| !f.header)
        && let Some(scan) = &scan
        && !scan.cuts.is_empty()
        && scan.cuts.windows(2).all(|w| w[1].0 - w[0].0 <= 256 << 10)
        && scan.cuts[0].0 <= 256 << 10
        && bytes.len() - scan.cuts.last().unwrap().0 <= 256 << 10
    {
        return decode_records(
            split,
            |submit| (0..=scan.cuts.len()).try_for_each(submit),
            |part, emit| {
                let (start, index) = if part == 0 {
                    (0, 0)
                } else {
                    scan.cuts[part - 1]
                };
                let end = scan.cuts.get(part).map_or(bytes.len(), |(at, _)| at + 1);
                let mut slice = bytes[start..end].to_vec();
                if part != 0 {
                    slice[0] = b'[';
                }
                if part < scan.cuts.len() {
                    *slice.last_mut().unwrap() = b']';
                }
                // Very dense fragments fall back to ordinary row-sized jobs.
                let max_rows = scan.max_rows.min(4 * CHUNK_ROWS);
                parse(&slice, index, max_rows, &mut |batch, own| {
                    build(&batch, 0..batch.count, own, emit)
                })
            },
            cancel,
            rows,
        );
    }
    let max_rows = scan.as_ref().map_or(usize::MAX, |s| s.max_rows);
    let width = record_fields.len();
    decode_records(
        split,
        |submit| {
            parse(bytes, 0, max_rows, &mut |batch, own| {
                let batch = Arc::new(batch);
                let mut own = own.into_iter();
                runs(batch.count).try_for_each(|run| {
                    let own = own.by_ref().take(run.len() * width).collect();
                    submit((Arc::clone(&batch), run, own))
                })
            })
        },
        |(batch, run, own), emit| build(&batch, run, own, emit),
        cancel,
        rows,
    )
}
