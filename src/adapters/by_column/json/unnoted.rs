//! Read any value of a JSON document, whatever the sources expect there. This is for what
//! the notes on objects have no case for: a value of another kind, a pointer that goes into an
//! array, two pointers to one value, and keys that there is no more room to note.
use super::super::scan;
use super::scalars::{Found, Kind, unescape};
use super::wanted::Cursor;
use super::{Halt, JsonReader, Walked};
use crate::adapters::json::Seen;
use serde::de::IgnoredAny;
use smallvec::SmallVec;
use std::sync::atomic::Ordering;

type Cursors = SmallVec<[Cursor; 2]>;

impl JsonReader<'_> {
    /// Read the value at `at`, which is so `deep` and at these nodes of the sources, and give
    /// where it ends.
    #[cold]
    #[inline(never)]
    pub(super) fn any(
        &mut self,
        text: &[u8],
        at: usize,
        cursors: &[Cursor],
        deep: u32,
    ) -> Walked<usize> {
        if self.skips && cursors.is_empty() {
            return self.unread(text, at);
        }
        if !matches!(text[at], b'{' | b'[') {
            let found = self.scalar(text, at)?;
            for &(source, node) in cursors {
                self.found(text, source, node, found);
                if found.kind == Kind::Null {
                    // A null ancestor supplies the nullable descendants, even for
                    // inherited fields which wait until there are child records.
                    let wanted = &self.wanted[source];
                    for step in &wanted.nodes[node].next {
                        for field in wanted.from(step.to).0 {
                            if wanted.fields[field].1.nullable {
                                self.field(text, source, field, found);
                            }
                        }
                    }
                } else {
                    self.lead_nowhere(text, source, node, Kind::IntoScalar);
                }
            }
            return Ok(found.after());
        }
        if deep >= self.deepest {
            return Err(Halt::Invalid);
        }
        for &(source, node) in cursors {
            self.found(text, source, node, Found::of(Kind::Composite));
        }
        match text[at] {
            b'{' => self.any_object(text, at + 1, cursors, deep + 1),
            _ => self.any_array(text, at + 1, cursors, deep + 1),
        }
    }

    pub(super) fn any_object(
        &mut self,
        text: &[u8],
        mut at: usize,
        cursors: &[Cursor],
        deep: u32,
    ) -> Walked<usize> {
        let first = self.space(text, at)?;
        if text[first] == b'}' {
            return Ok(first + 1);
        }
        let mut seen: Seen<Box<[u8]>> = Seen::default();
        loop {
            let (place, escaped, value) = self.key(text, at)?.ok_or(Halt::Invalid)?;
            let mut key = Vec::with_capacity(place.len());
            match escaped {
                true => unescape(text, place.start, place.end, &mut key)?,
                false => key.extend_from_slice(&text[place]),
            }
            let next = cursors.iter().filter_map(|&(source, node)| {
                let next = self.wanted[source].next(node, &key)?;
                Some((source, next))
            });
            let next: Cursors = next.collect();
            for &(source, node) in cursors {
                if self.wanted[source].unread_key(node, &key)
                    && let Ok(name) = std::str::from_utf8(&key)
                {
                    self.unread_columns[source].insert(name);
                }
            }
            if !seen.insert(key.into()) {
                return Err(Halt::Invalid);
            }
            let after = self.any(text, value, &next, deep)?;
            let (next, goes_on) = self.after_value(text, after)?;
            if !goes_on {
                return Ok(next);
            }
            at = next;
        }
    }

    fn any_array(
        &mut self,
        text: &[u8],
        at: usize,
        cursors: &[Cursor],
        deep: u32,
    ) -> Walked<usize> {
        let wanted = self.wanted;
        let mut arrays: SmallVec<[(usize, usize); 2]> = SmallVec::new();
        for &(source, node) in cursors {
            let node = &wanted[source].nodes[node];
            arrays.extend(node.array.map(|depth| (source, depth)));
            for step in node.next.iter().filter(|step| step.index.is_none()) {
                let kind = Kind::IntoArray(node.steps as u32);
                let found = Found::of(kind);
                self.found(text, source, step.to, found);
                self.lead_nowhere(text, source, step.to, kind);
            }
        }
        if self.stops && arrays.iter().any(|(_, depth)| *depth == 0) {
            return Err(Halt::Whole);
        }
        for array in &arrays {
            self.begin_array(*array);
        }
        let mut at = self.space(text, at)?;
        if text[at] == b']' {
            return Ok(at + 1);
        }
        for index in 0u32.. {
            if index % super::CANCEL_EVERY == 0 && self.task.rules.cancel.load(Ordering::Relaxed) {
                return Err(Halt::Cancelled);
            }
            let mut next = Cursors::new();
            for &(source, node) in cursors {
                let elements = wanted[source].elements_at(&[node], index as usize);
                next.extend(elements.into_iter().map(|node| (source, node)));
            }
            for array in &arrays {
                self.begin_element(*array, index);
            }
            at = self.any(text, at, &next, deep)?;
            for array in &arrays {
                self.end_element(text, *array)?;
            }
            at = self.space(text, at)?;
            match text[at] {
                b',' => at = self.space(text, at + 1)?,
                b']' => {
                    for array in &arrays {
                        self.end_array(*array, index + 1);
                    }
                    return Ok(at + 1);
                }
                _ => return Err(Halt::Invalid),
            }
        }
        unreachable!("an array has fewer elements than its file has bytes")
    }

    /// Give the fields at a node the value that stands there.
    fn found(&mut self, text: &[u8], source: usize, node: usize, found: Found) {
        let wanted = &self.wanted[source];
        for &field in &wanted.nodes[node].fields {
            self.field(text, source, field, found);
        }
        if wanted.nodes[node].array == Some(0) && matches!(found.kind, Kind::IntoArray(_)) {
            self.records[source].astray = Some(found.kind);
        }
    }

    /// Note for everything beyond a node that its pointer ends there, as `kind` says.
    fn lead_nowhere(&mut self, text: &[u8], source: usize, node: usize, kind: Kind) {
        let wanted = &self.wanted[source];
        for step in &wanted.nodes[node].next {
            let (fields, has_array) = wanted.from(step.to);
            for field in fields {
                self.field(text, source, field, Found::of(kind));
            }
            if has_array {
                self.records[source].astray = Some(kind);
            }
        }
    }

    fn field(&mut self, text: &[u8], source: usize, field: usize, found: Found) {
        let column = self.records[source].first_column + field;
        if self.wanted[source].is_own(field) {
            self.records[source].filled += 1;
            self.give(text, source, column, found);
        } else {
            self.later[column] = found;
        }
    }

    /// Go past a value that no field reads and that another source checks: it only has to be
    /// where a value can be.
    #[cold]
    pub(super) fn unread(&self, text: &[u8], at: usize) -> Walked<usize> {
        let rest = &text[at..text.len() - scan::PADDING];
        let mut values = serde_json::Deserializer::from_slice(rest).into_iter::<IgnoredAny>();
        let Some(Ok(_)) = values.next() else {
            return Err(Halt::Invalid);
        };
        let end = at + values.byte_offset();
        match self.by_line && text[at..end].contains(&b'\n') {
            true => Err(Halt::Invalid),
            false => Ok(end),
        }
    }
}
