//! What a reader of JSON notes of the objects it reads, to know the next ones by their text.
use super::super::scan;
use super::wanted::{Cursor, Node, Wanted};
use smallvec::SmallVec;
use std::collections::HashMap;

/// The most keys to take notes on, in one document and in all those before the last.
/// Documents with more use ids as keys, which do not repeat.
const MOST_EDGES: usize = 1 << 18;
pub(super) const MANY_EDGES: usize = 1 << 15;
/// Marks a place without a note.
pub(super) const NONE: u32 = u32::MAX;

/// What to do with the value of a key.
#[derive(Clone, Copy)]
pub(super) enum Use {
    /// Check it.
    Skip,
    /// Add it to a column of a source: it belongs to the record being read.
    Column { source: u16, column: u32 },
    /// Keep it until the records around which it stands are read.
    Later(u32),
    /// Read the records of the array it is. The number says what it is to each source.
    Records(u32),
    /// Go on to the fields inside the object it is.
    Enter(u32),
    /// Several of these.
    Several(u32),
}

/// A key as one object wrote it, with what follows it. What nearly every key needs comes
/// first, in one line of the processor's cache.
#[derive(Clone)]
#[repr(C, align(64))]
pub(super) struct Edge {
    /// The text after the brace or comma before the key, up to its value: its first bytes,
    /// and the bits of those that are past its end.
    pub(super) start: [u8; 32],
    pub(super) past_start: u32,
    pub(super) len: u32,
    /// Tells the keys of all objects apart. A key that came later has a higher number.
    pub(super) key: u32,
    /// The edge that last followed it, with [`SLOW`] when it needs a closer look.
    pub(super) next: u32,
    /// The last object that had it.
    pub(super) seen: u64,
    pub(super) to: Use,
    /// The next bytes of a text longer than that, and then the rest.
    pub(super) more: [u8; 32],
    pub(super) past_more: u32,
    /// Another edge that followed it.
    pub(super) other_next: u32,
    /// Another edge of the same key, when it is written in several ways. They go round.
    pub(super) twin: u32,
    /// What is known of the objects its value can be, and of the elements of the arrays.
    pub(super) object: u32,
    pub(super) array: u32,
    /// How deep the value is.
    pub(super) depth: u32,
    pub(super) rest: Option<Box<Box<[u8]>>>,
}

/// Where a reader is in an object. Its parts are read and written one by one, which a
/// processor does faster than copying all of them.
pub(super) struct Walk {
    /// Where the next key starts, and the edge that is expected there, with [`SLOW`] when
    /// it needs a closer look.
    pub(super) at: usize,
    pub(super) expected: u32,
    /// The edge before it.
    pub(super) last: u32,
    /// Higher than the number of every key so far. A key with this number or a higher one
    /// is new to the object.
    pub(super) fresh: u32,
}

/// Added to the number of an expected edge that [`pass`] has no case for.
pub(super) const SLOW: u32 = 1 << 31;

/// The longest text of an edge that [`pass`] has a case for. In 64 bytes, a short value can
/// follow it.
const PASSED: u32 = 48;

/// Go past the keys of object `this` that come as expected and have a short value that no
/// field reads. This is what most of a large document is. Gives where the object ends, when
/// it does.
///
/// None of these keys and values has a comma inside, so the next comma ends each. Going from
/// comma to comma, and only checking that the value ends there too, lets a processor look at
/// several keys at once: where a key starts does not depend on the value before it.
#[inline(never)]
pub(super) fn pass(edges: &mut [Edge], text: &[u8], this: u64, walk: &mut Walk) -> Option<usize> {
    let (mut at, mut last, mut expected) = (walk.at, walk.last, walk.expected);
    if edges.get(expected as usize)?.key < walk.fresh {
        return None;
    }
    let end = text.len().checked_sub(scan::PADDING)?;
    let mut commas = scan::Marks::new(text, at.min(end), end, [b',']);
    let mut ended = false;
    // An edge that is not marked as slow is one that no field reads, its text has no comma,
    // and its key is newer than that of the edge before it.
    while let Some(window) = text.get(at..).and_then(<[u8]>::first_chunk::<64>)
        && let Some(edge) = edges.get_mut(expected as usize)
        && let Some((value, len)) = edge.value_in(window)
    {
        let comma = commas.next();
        let digits = scan::digits(value);
        let mut after = at + len + digits;
        if after != comma || !scan::is_whole(value, digits) {
            let Some(size) = scan::other_short_value(value, digits) else {
                break;
            };
            after = at + len + size;
            // Then it ends at a closing brace.
            ended = after != comma;
        }
        edge.seen = this;
        last = expected;
        expected = edge.next;
        at = after + 1;
        if ended {
            break;
        }
    }
    if last != walk.last {
        walk.fresh = edges[last as usize].key + 1;
    }
    walk.at = at;
    walk.last = last;
    walk.expected = expected;
    ended.then_some(at)
}

impl Edge {
    pub(super) fn new(text: &[u8], key: u32, to: Use, depth: u32) -> Option<Self> {
        let block = |from: usize| {
            let text = text.get(from..).unwrap_or_default();
            let len = text.len().min(32);
            let mut block = [0; 32];
            block[..len].copy_from_slice(&text[..len]);
            (block, scan::from_byte(len))
        };
        let ((start, past_start), (more, past_more)) = (block(0), block(32));
        Some(Self {
            start,
            past_start,
            len: u32::try_from(text.len()).ok()?,
            key,
            next: NONE,
            seen: 0,
            to,
            more,
            past_more,
            other_next: NONE,
            twin: NONE,
            object: NONE,
            array: NONE,
            depth,
            rest: text.get(64..).map(|rest| Box::new(rest.into())),
        })
    }

    /// Whether its text stands at `at`.
    #[inline(always)]
    pub(super) fn stands(&self, text: &[u8], at: usize) -> bool {
        let Some((start, after)) = text.get(at..).and_then(<[u8]>::split_first_chunk) else {
            return false;
        };
        self.starts(start) && (self.len <= 32 || self.goes_on(after))
    }

    /// Whether `text` has the first bytes of its text.
    #[inline(always)]
    pub(super) fn starts(&self, text: &[u8; 32]) -> bool {
        scan::same(&self.start, text) | self.past_start == u32::MAX
    }

    /// The 16 bytes after its text and where they start, when `window` starts with its text
    /// and that is not longer than [`PASSED`].
    #[inline(always)]
    pub(super) fn value_in<'t>(&self, window: &'t [u8; 64]) -> Option<(&'t [u8; 16], usize)> {
        let len = self.len as usize;
        if len > PASSED as usize || !self.starts(window.first_chunk()?) {
            return None;
        }
        let more = window.last_chunk()?;
        if len > 32 && scan::same(&self.more, more) | self.past_more != u32::MAX {
            return None;
        }
        Some((window[len..len + 16].try_into().ok()?, len))
    }

    /// Whether [`pass`] has no case for it after the edge with key `before`.
    pub(super) fn is_slow(&self, before: Option<u32>) -> bool {
        !matches!(self.to, Use::Skip)
            || self.len > PASSED
            || self.start.contains(&b',')
            || self.more.contains(&b',')
            || before.is_some_and(|before| before >= self.key)
    }

    /// Whether `text` starts with what follows the first bytes of its text.
    #[inline(always)]
    pub(super) fn goes_on(&self, text: &[u8]) -> bool {
        let Some((more, after)) = text.split_first_chunk() else {
            return false;
        };
        scan::same(&self.more, more) | self.past_more == u32::MAX
            && (self.len <= 64 || after.starts_with(self.rest()))
    }

    /// Whether its text is `text`.
    pub(super) fn is(&self, text: &[u8]) -> bool {
        let len = |from: usize| text.len().saturating_sub(from).min(32);
        self.len as usize == text.len()
            && self.start[..len(0)] == text[..len(0)]
            && self.more[..len(32)] == text[len(0)..][..len(32)]
            && *self.rest() == text[len(0) + len(32)..]
    }

    /// The text after its first 64 bytes.
    pub(super) fn rest(&self) -> &[u8] {
        self.rest.as_deref().map_or(&[], |rest| rest)
    }
}

/// What is known of the objects that stand at one place in the documents.
#[derive(Clone, Default)]
pub(super) struct Object {
    /// The edges its first key had.
    pub(super) first: [u32; 2],
    /// The number and the edges of each key.
    pub(super) keys: HashMap<Box<[u8]>, (u32, SmallVec<[u32; 2]>), ahash::RandomState>,
    pub(super) cursors: SmallVec<[Cursor; 2]>,
    /// The sources that read a record here, or something around their records, and the
    /// array each is an element of.
    pub(super) records: SmallVec<[(usize, usize); 2]>,
    /// Whether notes do not help: a field takes the whole object, which no field can, or it
    /// is too deep.
    pub(super) is_wrong: bool,
    pub(super) depth: u32,
}

/// What the documents read so far taught. Another thread can go on from a copy.
#[derive(Clone, Default)]
pub(super) struct Shapes {
    pub(super) edges: Vec<Edge>,
    pub(super) objects: Vec<Object>,
    /// The nodes that the values of some edges are at.
    pub(super) cursors: Vec<SmallVec<[Cursor; 2]>>,
    pub(super) keys: u32,
}

impl Shapes {
    /// Note a new edge whose value is at `cursors`. None when there is no room for more.
    pub(super) fn edge(
        &mut self,
        wanted: &[Wanted<'_>],
        text: &[u8],
        key: u32,
        cursors: &[Cursor],
        depth: u32,
    ) -> Option<u32> {
        if self.edges.len() >= MOST_EDGES {
            return None;
        }
        let to = self.use_of(wanted, cursors);
        self.edges.push(Edge::new(text, key, to, depth)?);
        Some(self.edges.len() as u32 - 1)
    }

    /// Whether object `this` had the key of `edge` before.
    #[cold]
    pub(super) fn has_seen(&self, edge: u32, this: u64) -> bool {
        let mut at = edge;
        loop {
            let noted = &self.edges[at as usize];
            if noted.seen == this {
                return true;
            }
            at = noted.twin;
            if at == NONE || at == edge {
                return false;
            }
        }
    }

    /// What to do with a value at `cursors`.
    pub(super) fn use_of(&mut self, wanted: &[Wanted<'_>], cursors: &[Cursor]) -> Use {
        let node = |&(source, node): &Cursor| &wanted[source].nodes[node];
        if cursors.is_empty() {
            return Use::Skip;
        }
        if let [cursor @ (source, _)] = cursors
            && let ([field], None, []) = {
                let node = node(cursor);
                (&node.fields[..], node.array, &node.next[..])
            }
        {
            let before = wanted[..*source].iter().map(|w| w.fields.len());
            let column = (before.sum::<usize>() + field) as u32;
            return match wanted[*source].is_own(*field) {
                true => Use::Column {
                    source: *source as u16,
                    column,
                },
                false => Use::Later(column),
            };
        }
        self.cursors.push(cursors.into());
        let uses = self.cursors.len() as u32 - 1;
        let all = |is: fn(&Node) -> bool| cursors.iter().all(|cursor| is(node(cursor)));
        if all(|node| node.fields.is_empty() && node.array.is_none()) {
            Use::Enter(uses)
        } else if all(|node| node.fields.is_empty() && node.next.is_empty()) {
            Use::Records(uses)
        } else {
            Use::Several(uses)
        }
    }

    /// Note the objects that are the value of `edge`.
    pub(super) fn object(
        &mut self,
        edge: u32,
        cursors: SmallVec<[Cursor; 2]>,
        records: SmallVec<[(usize, usize); 2]>,
        depth: u32,
    ) -> &mut Object {
        self.edges[edge as usize].object = self.objects.len() as u32;
        self.objects.push(Object {
            first: [NONE; 2],
            cursors,
            records,
            depth,
            ..Object::default()
        });
        self.objects.last_mut().expect("it was just added")
    }
}
