//! Single-pass JSON source decoding (issue #84).
//!
//! One `serde_json` pass over the byte slice validates the whole document
//! (syntax, and unique keys after escape decoding, even in unprojected
//! subtrees) and, guided by a trie of the projection's pointers, keeps only the
//! projected values. No document tree is built: unprojected values are checked
//! and dropped, and object keys are compared borrowed where the input allows.
//!
//! Rows are built only after the whole document has parsed, so a structural
//! error anywhere in the bytes is reported before any record reaches the sink,
//! exactly as when the document was validated and parsed in separate passes.
use super::{
    Decoded, Error, Field, Result, RowSink, Shared, Source, SourceReference, Split, Type,
    check_cancel, decode_records, err, runs, value_from_text,
};
use crate::model::Value;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::{
    borrow::Cow,
    collections::HashSet,
    fmt,
    sync::atomic::{AtomicBool, Ordering},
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
const DUPLICATE: &str = "duplicate JSON key";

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

/// The nodes that apply to one value: at most a document-level pointer and the
/// record trie, which meet only at elements of the record array.
#[derive(Clone, Copy, Default)]
struct Cursors<'t>([Option<&'t Node>; 2]);
impl<'t> Cursors<'t> {
    fn one(node: &'t Node) -> Self {
        Self([Some(node), None])
    }
    fn push(&mut self, node: &'t Node) {
        let slot = self.0.iter_mut().find(|s| s.is_none());
        *slot.expect("at most two pointer tries meet at one value") = Some(node);
    }
    fn is_empty(&self) -> bool {
        self.0[0].is_none()
    }
    fn nodes(&self) -> impl Iterator<Item = &'t Node> + '_ {
        self.0.iter().flatten().copied()
    }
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

struct Decoder<'t, 'de> {
    cancel: &'t AtomicBool,
    /// The document bytes, to tell keys read from them from serde_json's own.
    input: std::ops::Range<*const u8>,
    /// The bytes already passed a full read, so values off the projected paths
    /// are skipped without checking their keys again.
    revisit: bool,
    ticks: u32,
    paths: &'t [&'t str],
    record: &'t Node,
    /// Resolved values, by field position. Document-level fields keep theirs;
    /// record fields are moved into `records` as each record ends.
    found: Vec<Found>,
    /// Positions of the fields resolved per record.
    record_fields: &'t [usize],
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
    fn composite(&mut self, cursors: Cursors<'t>) {
        for node in cursors.nodes() {
            for &target in &node.ends {
                self.set(target, || Found::Composite);
            }
        }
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
    large: Option<HashSet<Cow<'de, str>>>,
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
            let mut large: HashSet<_> = self.small.drain(..).collect();
            large.insert(key);
            self.large = Some(large);
        }
        true
    }
}

/// An object key, borrowed from the input unless it held escapes.
struct Key<'de>(Cow<'de, str>);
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
        if self.decoder.revisit && self.cursors.is_empty() {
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
            decoder.composite(cursors);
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
        decoder.composite(cursors);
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
        decoder.composite(cursors);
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
                next.push(decoder.record);
                decoder.begin_record();
            }
            let more = seq
                .next_element_seed(Walk {
                    decoder: &mut *decoder,
                    cursors: next,
                })?
                .is_some();
            if !more {
                break;
            }
            if records {
                decoder.end_record();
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
fn convert(found: Found, name: &str, field: &Field) -> Result<(serde_json::Value, Value)> {
    let differs = || {
        err(
            "INVALID_VALUE",
            "JSON value type differs from declared scalar type",
        )
    };
    let raw = match found {
        Found::Absent => serde_json::Value::Null,
        Found::Value(value) => value,
        Found::Composite => return Err(differs()),
        Found::Fault(message) => return Err(err("INVALID_VALUE", message)),
    };
    let text = match &raw {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.as_str()),
        serde_json::Value::Number(n) if matches!(field.data_type, Type::Int64 | Type::Decimal) => {
            Some(n.as_str())
        }
        serde_json::Value::Bool(b) if field.data_type == Type::Boolean => {
            Some(if *b { "true" } else { "false" })
        }
        _ => return Err(differs()),
    };
    if matches!(field.data_type, Type::String) && !raw.is_string() && !raw.is_null() {
        return Err(err("INVALID_VALUE", "JSON string required"));
    }
    let value = value_from_text(text, name, field)?;
    Ok((raw, value))
}

fn json_error(error: serde_json::Error, cancel: &AtomicBool) -> Error {
    if cancel.load(Ordering::Relaxed) {
        err("CANCELLED", CANCELLED)
    } else if error.to_string().contains(DUPLICATE) {
        err("DUPLICATE_JSON_KEY", error.to_string())
    } else {
        err("INVALID_JSON", error.to_string())
    }
}

/// Decode the projected records of a JSON document. The caller has checked
/// every pointer and run the byte preflight.
///
/// `revisit` is for a later read of bytes an earlier read of the same run
/// decoded in full: the same bytes cannot fail validation they passed, so
/// unprojected values are skipped by serde_json without visiting them.
pub(super) fn decode(
    source: &Source,
    bytes: &[u8],
    reference: &SourceReference,
    cancel: &AtomicBool,
    revisit: bool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<()> {
    let fields: Vec<(&String, &Field)> = source.projection.fields.iter().collect();
    let array = source.projection.array.as_deref();
    let mut paths: Vec<&str> = fields.iter().map(|(_, f)| f.path.as_str()).collect();
    paths.push(array.unwrap_or(""));
    // Without a record array the document is the one record.
    let per_record = |f: &Field| array.is_none() || !f.header;
    let (mut root, mut record) = (Node::default(), Node::default());
    for (i, (_, field)) in fields.iter().enumerate() {
        let tokens = super::json_pointer_tokens(&field.path)?;
        let trie = if per_record(field) {
            &mut record
        } else {
            &mut root
        };
        trie.insert(&tokens, Target::Field(i));
    }
    if let Some(array) = array {
        root.insert(&super::json_pointer_tokens(array)?, Target::Array);
    }
    let record_fields: Vec<usize> = (0..fields.len())
        .filter(|&i| per_record(fields[i].1))
        .collect();
    check_cancel(cancel)?;
    let mut decoder = Decoder {
        cancel,
        input: bytes.as_ptr_range(),
        revisit,
        ticks: 0,
        paths: &paths,
        record: &record,
        found: (0..fields.len()).map(|_| Found::Absent).collect(),
        record_fields: &record_fields,
        records: Vec::new(),
        record_count: 0,
        array: ArrayFound::Absent,
        pool: Vec::new(),
    };
    let top = if array.is_some() {
        Cursors::one(&root)
    } else {
        decoder.begin_record();
        Cursors::one(&record)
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
    .map_err(|e| json_error(e, cancel))?;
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
                "declared JSON array is missing or not an array",
            ));
        }
    }
    let Decoder {
        found,
        records,
        record_count,
        ..
    } = decoder;
    // Document-level fields resolve once and are shared by every record.
    let mut shared: Vec<Option<Result<(serde_json::Value, Value)>>> =
        (0..fields.len()).map(|_| None).collect();
    for (i, found) in found.into_iter().enumerate() {
        if !per_record(fields[i].1) {
            shared[i] = Some(convert(found, fields[i].0, fields[i].1));
        }
    }
    let template = Shared::new(source, reference);
    let width = record_fields.len();
    // Each run of records takes its own decoded values, moved rather than
    // cloned, so the runs can be built into rows on several threads.
    let mut values = records.into_iter();
    let jobs = runs(record_count).map(|run| {
        let own: Vec<Found> = values.by_ref().take(run.len() * width).collect();
        (run, own)
    });
    let build = |(run, own): (std::ops::Range<usize>, Vec<Found>),
                 emit: &mut dyn FnMut(Decoded) -> Result<()>| {
        let template = template.copy();
        let mut own = own.into_iter();
        for index in run {
            if index % 256 == 0 {
                check_cancel(cancel)?;
            }
            let mut row = template.blank();
            if let Some(array) = array {
                use std::fmt::Write;
                let location = &mut row.reference.location;
                location.reserve(array.len() + 21);
                location.push_str(array);
                let _ = write!(location, "/{index}");
            }
            // This record's values, consumed in field order even past a failure.
            let mut filled = Ok(());
            for (i, (name, field)) in fields.iter().enumerate() {
                let found = match shared[i] {
                    Some(_) => None,
                    None => Some(own.next().unwrap_or_default()),
                };
                if filled.is_err() {
                    continue;
                }
                let result = match (&shared[i], found) {
                    (Some(result), _) => result.clone(),
                    (None, found) => convert(found.unwrap_or_default(), name, field),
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
    decode_records(split, jobs, build, cancel, rows)
}
