//! What is wrong with a JSON document that cannot be read to its end. The reader finds where
//! it has to stop, and this goes through the document again from the start to say why, in the
//! words and with the line and column of the library that others read JSON with.
use super::super::Unfit;
use super::Halt;
use super::wanted::Wanted;
use crate::adapters::{
    err,
    json::{DUPLICATE, Key, Seen, invalid_json, json_preflight},
    ndjson::array_of_lines,
};
use crate::model::*;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use smallvec::SmallVec;
use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

/// serde_json's name for the one-entry map that carries the exact text of a number. It passes
/// it as a static string, so a key of a document with the same letters stays a key.
const NUMBER: &str = "$serde_json::private::Number";
const CANCELLED: &str = "source read cancelled";

/// How a document is checked.
#[derive(Clone, Copy)]
pub(in super::super) struct Rules<'a> {
    pub(in super::super) limits: &'a Limits,
    pub(in super::super) cancel: &'a AtomicBool,
    /// Whether it is the lines of an NDJSON file.
    pub(in super::super) by_line: bool,
}

impl Rules<'_> {
    /// The document as an array of its lines, when it has lines.
    fn framed<'t>(&self, bytes: &'t [u8]) -> Result<Cow<'t, [u8]>> {
        Ok(match self.by_line {
            true => array_of_lines(bytes, self.cancel)?.into(),
            false => bytes.into(),
        })
    }

    /// [`Rules::framed`], once its brackets and the length of its values are known to be
    /// within the limits.
    pub(super) fn admit<'t>(&self, bytes: &'t [u8]) -> Result<Cow<'t, [u8]>> {
        let whole = self.framed(bytes)?;
        json_preflight(&whole, self.limits, self.cancel)?;
        Ok(whole)
    }

    /// Why a source does not read the document, whose binding or projection is `unfit`.
    pub(in super::super) fn refuse(&self, bytes: &[u8], unfit: &Unfit) -> Error {
        let limits_are_kept = |whole: &[u8]| json_preflight(whole, self.limits, self.cancel);
        let whole = match self.framed(bytes) {
            Ok(whole) => whole,
            Err(error) => return error,
        };
        match unfit {
            Unfit::Projection(error) => error.clone(),
            Unfit::Formats(error) => limits_are_kept(&whole).err().unwrap_or(error.clone()),
        }
    }

    /// Why reading the document ended with `halt`. What `skips` does not read is only checked
    /// to be where a value can be, because another source checks it. `other` says it of what
    /// is no matter of JSON.
    pub(super) fn why(
        &self,
        bytes: &[u8],
        skips: Option<&Wanted<'_>>,
        halt: Halt,
        other: impl FnOnce() -> Error,
    ) -> Error {
        if halt == Halt::Cancelled {
            return err("CANCELLED", CANCELLED);
        }
        // Whatever is found this way in the document comes before the rest.
        let whole = match self.admit(bytes) {
            Ok(whole) => whole,
            Err(error) => return error,
        };
        if halt != Halt::Invalid {
            return other();
        }
        let mut check = Check {
            cancel: self.cancel,
            input: whole.as_ptr_range(),
            skips,
        };
        let start = skips.map_or(SmallVec::new(), |wanted| {
            [wanted.root].into_iter().collect()
        });
        // Without checking every string for UTF-8 again when it is known.
        let checked = match std::str::from_utf8(&whole) {
            Ok(text) => {
                let mut json = serde_json::Deserializer::from_str(text);
                let read = Value(&mut check, start).deserialize(&mut json);
                read.and_then(|()| json.end())
            }
            Err(_) => {
                let mut json = serde_json::Deserializer::from_slice(&whole);
                let read = Value(&mut check, start).deserialize(&mut json);
                read.and_then(|()| json.end())
            }
        };
        let Err(error) = checked else {
            let what = "a JSON document was refused in which nothing is wrong";
            return err("INTERNAL_ERROR", what);
        };
        let message = error.to_string();
        if self.cancel.load(Ordering::Relaxed) {
            err("CANCELLED", CANCELLED)
        } else if message.contains(DUPLICATE) {
            err("DUPLICATE_JSON_KEY", message)
        } else {
            invalid_json(&error)
        }
    }
}

struct Check<'c, 'w> {
    cancel: &'c AtomicBool,
    /// Where the document is, to tell its keys from those of the library.
    input: std::ops::Range<*const u8>,
    skips: Option<&'c Wanted<'w>>,
}

/// A value, and the nodes it is at.
struct Value<'v, 'c, 'w>(&'v mut Check<'c, 'w>, SmallVec<[usize; 2]>);

impl<'de> DeserializeSeed<'de> for Value<'_, '_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, json: D) -> std::result::Result<(), D::Error> {
        if self.0.skips.is_some() && self.1.is_empty() {
            return json.deserialize_ignored_any(de::IgnoredAny).map(drop);
        }
        json.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Value<'_, '_, '_> {
    type Value = ();
    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("JSON with unique object keys")
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let Self(check, at) = self;
        let mut seen = Seen::default();
        while let Some(Key(key)) = map.next_key::<Key<'de>>()? {
            if matches!(key, Cow::Borrowed(key) if key == NUMBER && !check.input.contains(&key.as_ptr()))
            {
                return map.next_value::<String>().map(drop);
            }
            check.go_on()?;
            let next = check.skips.map_or(SmallVec::new(), |wanted| {
                let next = at.iter().filter_map(|at| wanted.next(*at, key.as_bytes()));
                next.collect()
            });
            if !seen.insert(key) {
                return Err(de::Error::custom(DUPLICATE));
            }
            map.next_value_seed(Value(&mut *check, next))?;
        }
        Ok(())
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        let Self(check, at) = self;
        for index in 0.. {
            check.go_on()?;
            let next = check
                .skips
                .map_or(SmallVec::new(), |wanted| wanted.elements_at(&at, index));
            if seq.next_element_seed(Value(&mut *check, next))?.is_none() {
                break;
            }
        }
        Ok(())
    }
}

impl Check<'_, '_> {
    fn go_on<E: de::Error>(&self) -> std::result::Result<(), E> {
        match self.cancel.load(Ordering::Relaxed) {
            true => Err(E::custom(CANCELLED)),
            false => Ok(()),
        }
    }
}

impl Wanted<'_> {
    /// The nodes that element `index` is at, of an array that is at the nodes `at`.
    pub(super) fn elements_at(&self, at: &[usize], index: usize) -> SmallVec<[usize; 2]> {
        let mut nodes = SmallVec::new();
        for node in at.iter().map(|at| &self.nodes[*at]) {
            let steps = node.next.iter();
            nodes.extend(steps.filter(|s| s.index == Some(index)).map(|s| s.to));
            nodes.extend(node.array.map(|depth| self.elements[depth]));
        }
        nodes
    }
}
