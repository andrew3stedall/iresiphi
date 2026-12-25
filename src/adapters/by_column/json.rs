//! Read the records of JSON documents into columns.
//!
//! The objects of a document mostly repeat the same keys in the same order. The reader
//! notes for every key which one followed it, and how the text between their two values
//! was written. At the next object it compares that whole text at once, and knows from the
//! note what to do with the value: the key is never read again. An object that differs is
//! read key by key, and what it teaches is noted too.
//!
//! Every byte is still checked, also of values no field reads: the whole document must be
//! valid, without a repeated key and within the limits. A document that is not, or that
//! this reader has no case for, is given up, and another reader reads it or says what is
//! wrong with it.
use super::super::{formats::Formats, json::json_pointer_tokens};
use super::{GiveUp, Read, scan, takes::Take};
use crate::columns::{FilePlaces, Form, Nest, Part};
use crate::model::*;
use smallvec::SmallVec;
use std::collections::HashMap;

/// The most keys to take notes on, in one document and in all those before the last.
/// Documents with more use ids as keys, which do not repeat.
const MOST_EDGES: usize = 1 << 18;
const MANY_EDGES: usize = 1 << 15;
/// Marks a place without a note.
const NONE: u32 = u32::MAX;

/// What one source reads of its documents.
pub(super) struct Wanted<'a> {
    fields: Vec<(&'a String, &'a Field)>,
    /// The pointers of the source, as steps from one value to the next.
    nodes: Vec<Node>,
    /// The node that the document is at, and the one that an element of each array is at.
    /// The last array has the records.
    root: usize,
    elements: Vec<usize>,
    /// The fields read around the records: once in a document, and once in an element of
    /// each array before the last.
    document: Vec<usize>,
    around: Vec<Vec<usize>>,
    /// How many fields are read in the record itself.
    own: usize,
}

#[derive(Default)]
struct Node {
    /// The fields whose value stands here.
    fields: Vec<usize>,
    /// The array whose elements stand here, counted from the outermost.
    array: Option<usize>,
    next: Vec<(String, usize)>,
}

impl<'a> Wanted<'a> {
    /// None when the source reads something this reader has no case for.
    pub(super) fn new(source: &'a Source) -> Option<Self> {
        let projection = &source.projection;
        projection.check_json_projection().ok()?;
        let mut wanted = Self {
            fields: projection.fields.iter().collect(),
            nodes: vec![Node::default()],
            root: 0,
            elements: Vec::new(),
            document: Vec::new(),
            around: projection.each.iter().map(|_| Vec::new()).collect(),
            own: 0,
        };
        let arrays = projection.array.iter().map(String::as_str);
        let arrays: Vec<&str> = arrays
            .chain(projection.each.iter().map(|step| step.path.as_str()))
            .collect();
        let mut from = 0;
        for (depth, path) in arrays.iter().enumerate() {
            let at = wanted.node(from, path)?;
            wanted.nodes[at].array = Some(depth);
            wanted.nodes.push(Node::default());
            from = wanted.nodes.len() - 1;
            wanted.elements.push(from);
        }
        for (at, (name, field)) in projection.fields.iter().enumerate() {
            let mut steps = projection.each.iter();
            let from = if arrays.is_empty() {
                wanted.own += 1;
                0
            } else if field.header {
                wanted.document.push(at);
                0
            } else if let Some(depth) = steps.position(|step| step.inherit.contains(name)) {
                wanted.around[depth].push(at);
                wanted.elements[depth]
            } else {
                wanted.own += 1;
                *wanted.elements.last()?
            };
            let node = wanted.node(from, &field.path)?;
            wanted.nodes[node].fields.push(at);
        }
        Some(wanted)
    }

    /// The node that `pointer` leads to from node `at`.
    fn node(&mut self, mut at: usize, pointer: &str) -> Option<usize> {
        for token in json_pointer_tokens(pointer).ok()? {
            let next = self.nodes[at].next.iter().find(|(key, _)| *key == token);
            at = match next {
                Some((_, next)) => *next,
                None => {
                    self.nodes.push(Node::default());
                    let next = self.nodes.len() - 1;
                    self.nodes[at].next.push((token, next));
                    next
                }
            };
        }
        Some(at)
    }

    /// Whether the records are the elements of an array, and not whole documents.
    pub(super) fn has_array(&self) -> bool {
        !self.elements.is_empty()
    }

    /// Whether field `at` is read in the record itself.
    fn is_own(&self, at: usize) -> bool {
        !self.document.contains(&at) && !self.around.iter().any(|fields| fields.contains(&at))
    }
}

/// A node of one of the sources.
type Cursor = (usize, usize);

/// What to do with the value of a key.
#[derive(Clone, Copy)]
enum Use {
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
struct Edge {
    /// The text after the brace or comma before the key, up to its value: its first bytes,
    /// and the bits of those that are past its end.
    start: [u8; 32],
    past_start: u32,
    len: u32,
    /// Tells the keys of all objects apart. A key that came later has a higher number.
    key: u32,
    /// The edge that last followed it, with [`SLOW`] when it needs a closer look.
    next: u32,
    /// The last object that had it.
    seen: u64,
    to: Use,
    /// The next bytes of a text longer than that, and then the rest.
    more: [u8; 32],
    past_more: u32,
    /// Another edge that followed it.
    other_next: u32,
    /// Another edge of the same key, when it is written in several ways. They go round.
    twin: u32,
    /// What is known of the objects its value can be, and of the elements of the arrays.
    object: u32,
    array: u32,
    /// How deep the value is.
    depth: u32,
    rest: Option<Box<Box<[u8]>>>,
}

/// Where a reader is in an object. Its parts are read and written one by one, which a
/// processor does faster than copying all of them.
struct Walk {
    /// Where the next key starts, and the edge that is expected there, with [`SLOW`] when
    /// it needs a closer look.
    at: usize,
    expected: u32,
    /// The edge before it.
    last: u32,
    /// Higher than the number of every key so far. A key with this number or a higher one
    /// is new to the object.
    fresh: u32,
}

/// Added to the number of an expected edge that [`pass`] has no case for.
const SLOW: u32 = 1 << 31;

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
fn pass(edges: &mut [Edge], text: &[u8], this: u64, walk: &mut Walk) -> Option<usize> {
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
    fn new(text: &[u8], key: u32, to: Use, depth: u32) -> Read<Self> {
        let block = |from: usize| {
            let text = text.get(from..).unwrap_or_default();
            let len = text.len().min(32);
            let mut block = [0; 32];
            block[..len].copy_from_slice(&text[..len]);
            (block, scan::from_byte(len))
        };
        let ((start, past_start), (more, past_more)) = (block(0), block(32));
        Ok(Self {
            start,
            past_start,
            len: u32::try_from(text.len()).map_err(|_| GiveUp)?,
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
    fn stands(&self, text: &[u8], at: usize) -> bool {
        let Some((start, after)) = text.get(at..).and_then(<[u8]>::split_first_chunk) else {
            return false;
        };
        self.starts(start) && (self.len <= 32 || self.goes_on(after))
    }

    /// Whether `text` has the first bytes of its text.
    #[inline(always)]
    fn starts(&self, text: &[u8; 32]) -> bool {
        scan::same(&self.start, text) | self.past_start == u32::MAX
    }

    /// The 16 bytes after its text and where they start, when `window` starts with its text
    /// and that is not longer than [`PASSED`].
    #[inline(always)]
    fn value_in<'t>(&self, window: &'t [u8; 64]) -> Option<(&'t [u8; 16], usize)> {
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
    fn is_slow(&self, before: Option<u32>) -> bool {
        !matches!(self.to, Use::Skip)
            || self.len > PASSED
            || self.start.contains(&b',')
            || self.more.contains(&b',')
            || before.is_some_and(|before| before >= self.key)
    }

    /// Whether `text` starts with what follows the first bytes of its text.
    #[inline(always)]
    fn goes_on(&self, text: &[u8]) -> bool {
        let Some((more, after)) = text.split_first_chunk() else {
            return false;
        };
        scan::same(&self.more, more) | self.past_more == u32::MAX
            && (self.len <= 64 || after.starts_with(self.rest()))
    }

    /// Whether its text is `text`.
    fn is(&self, text: &[u8]) -> bool {
        let len = |from: usize| text.len().saturating_sub(from).min(32);
        self.len as usize == text.len()
            && self.start[..len(0)] == text[..len(0)]
            && self.more[..len(32)] == text[len(0)..][..len(32)]
            && *self.rest() == text[len(0) + len(32)..]
    }

    /// The text after its first 64 bytes.
    fn rest(&self) -> &[u8] {
        self.rest.as_deref().map_or(&[], |rest| rest)
    }
}

/// What is known of the objects that stand at one place in the documents.
#[derive(Clone, Default)]
struct Object {
    /// The edges its first key had.
    first: [u32; 2],
    /// The number and the edges of each key.
    keys: HashMap<Box<[u8]>, (u32, SmallVec<[u32; 2]>), ahash::RandomState>,
    cursors: SmallVec<[Cursor; 2]>,
    /// The sources that read a record here, or something around their records, and the
    /// array each is an element of.
    records: SmallVec<[(usize, usize); 2]>,
    depth: u32,
}

/// What the documents read so far taught. Another thread can go on from a copy.
#[derive(Clone, Default)]
pub(super) struct Shapes {
    edges: Vec<Edge>,
    objects: Vec<Object>,
    /// The nodes that the values of some edges are at.
    cursors: Vec<SmallVec<[Cursor; 2]>>,
    keys: u32,
}

impl Shapes {
    /// Note a new edge whose value is at `cursors`.
    fn edge(
        &mut self,
        wanted: &[Wanted<'_>],
        text: &[u8],
        key: u32,
        cursors: &[Cursor],
        depth: u32,
    ) -> Read<u32> {
        if self.edges.len() >= MOST_EDGES {
            return Err(GiveUp);
        }
        let to = self.use_of(wanted, cursors);
        self.edges.push(Edge::new(text, key, to, depth)?);
        Ok(self.edges.len() as u32 - 1)
    }

    /// Whether object `this` had the key of `edge` before.
    #[cold]
    fn has_seen(&self, edge: u32, this: u64) -> bool {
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
    fn use_of(&mut self, wanted: &[Wanted<'_>], cursors: &[Cursor]) -> Use {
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
    fn object(
        &mut self,
        edge: u32,
        cursors: SmallVec<[Cursor; 2]>,
        records: SmallVec<[(usize, usize); 2]>,
        deepest: u32,
    ) -> Read<u32> {
        let depth = self.edges[edge as usize].depth + 1;
        if depth > deepest {
            return Err(GiveUp);
        }
        self.objects.push(Object {
            first: [NONE; 2],
            cursors,
            records,
            depth,
            ..Object::default()
        });
        let object = self.objects.len() as u32 - 1;
        self.edges[edge as usize].object = object;
        Ok(object)
    }
}

/// Where a value stands in the document being read.
#[derive(Clone, Copy, Default)]
struct Found {
    kind: Kind,
    start: usize,
    end: usize,
}

impl Found {
    /// Where the value ends, its closing quote included.
    fn after(self) -> usize {
        self.end + usize::from(matches!(self.kind, Kind::Text | Kind::Escaped))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Nothing,
    Text,
    /// A string with escapes.
    Escaped,
    Number,
    True,
    False,
}

/// The records of one source that are being read.
#[derive(Default)]
struct Records {
    /// Those of this file so far.
    rows: usize,
    /// How many fields of the record being read have their value.
    filled: usize,
    /// Its columns among those of all sources.
    first_column: usize,
    own: usize,
    /// The elements of the outermost array.
    elements: u32,
    /// Whether the document has its array.
    found: bool,
    /// For each array around the innermost, what is known of the element being read.
    around: Vec<Around>,
    /// The records before the innermost array.
    before: usize,
    nest: Nest,
}

#[derive(Default, Clone)]
struct Around {
    /// The records before this element.
    rows: usize,
    index: u32,
    /// Whether it has its own array.
    found: bool,
}

/// Where to stop reading elements of the outermost array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    /// Before the first element there or after it.
    From(usize),
    /// At the end of the array.
    Never,
}

/// Where reading elements of the outermost array ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// At the element that another thread starts with.
    Before(usize),
    /// After the bracket that closes the array.
    After(usize),
}

/// The outermost array that a reader went past: where its first element is, and what
/// follows its last bracket.
pub(super) type Passed = (usize, usize);

/// Reads documents, one after another, on one thread.
pub(super) struct JsonReader<'a> {
    wanted: &'a [Wanted<'a>],
    shapes: Shapes,
    /// How many objects were read. Their keys note the number of the last one.
    objects: u64,
    longest: usize,
    deepest: u32,
    /// Whether each record is on a line of its own.
    by_line: bool,
    records: Vec<Records>,
    /// The fields of every source, one after another.
    takes: Vec<Take<'a>>,
    /// The values that wait for the records they stand around.
    later: Vec<Found>,
    files: Vec<Vec<FilePlaces>>,
    scratch: Vec<u8>,
    /// Set to stop at an outermost array, unless it is one of `passed`.
    stops: bool,
    passed: Vec<Passed>,
    stopped: Option<(u32, usize)>,
}

impl<'a> JsonReader<'a> {
    pub(super) fn new(
        wanted: &'a [Wanted<'a>],
        formats: &'a [Formats],
        limits: &Limits,
        by_line: bool,
    ) -> Self {
        let takes = wanted.iter().zip(formats).flat_map(|(wanted, formats)| {
            let fields = wanted.fields.iter();
            fields.map(|(name, field)| Take::new(name, field, formats))
        });
        let takes: Vec<_> = takes.collect();
        let mut first_column = 0;
        let records = wanted.iter().map(|wanted| {
            let records = Records {
                first_column,
                own: wanted.own,
                around: vec![Around::default(); wanted.around.len()],
                ..Records::default()
            };
            first_column += wanted.fields.len();
            records
        });
        Self {
            records: records.collect(),
            shapes: Shapes::default(),
            objects: 0,
            longest: limits.field_bytes,
            // Deeper documents would overflow the stack of another reader.
            deepest: limits.json_depth.min(100) as u32,
            by_line,
            later: vec![Found::default(); takes.len()],
            takes,
            files: wanted.iter().map(|_| Vec::new()).collect(),
            wanted,
            scratch: Vec::new(),
            stops: false,
            passed: Vec::new(),
            stopped: None,
        }
    }

    /// Another reader that knows what this one knows, for another thread.
    pub(super) fn copy(&self) -> Self {
        let records = self.records.iter().map(|records| Records {
            first_column: records.first_column,
            own: records.own,
            around: vec![Around::default(); records.around.len()],
            ..Records::default()
        });
        Self {
            wanted: self.wanted,
            shapes: self.shapes.clone(),
            objects: self.objects,
            longest: self.longest,
            deepest: self.deepest,
            by_line: self.by_line,
            records: records.collect(),
            takes: self.takes.iter().map(Take::again).collect(),
            later: vec![Found::default(); self.later.len()],
            files: self.files.iter().map(|_| Vec::new()).collect(),
            scratch: Vec::new(),
            stops: false,
            passed: Vec::new(),
            stopped: None,
        }
    }

    /// Read a whole document. `text` has [`scan::PADDING`] zeros after its `len` bytes.
    pub(super) fn document(&mut self, text: &[u8], len: usize, file: usize) -> Read<()> {
        self.begin();
        if self.shapes.edges.len() > MANY_EDGES {
            self.shapes = Shapes::default();
        }
        if self.by_line {
            // Blank lines may end a file, and stand nowhere else.
            self.lines(text, 0, text[..len].trim_ascii_end().len())?;
        } else {
            self.whole(text, len)?;
        }
        self.end(text, file)
    }

    fn begin(&mut self) {
        for records in &mut self.records {
            records.rows = 0;
            records.elements = 0;
            records.found = false;
        }
        // Their positions go too, because those of a longer text are not in this one.
        self.later.fill(Found::default());
    }

    /// The edge whose value is the document. For lines it is the array of them all.
    fn root(&mut self) -> Read<u32> {
        if self.shapes.edges.is_empty() {
            let wanted = self.wanted.iter().enumerate();
            let cursors: Vec<Cursor> = wanted.map(|(at, wanted)| (at, wanted.root)).collect();
            self.shapes.edge(self.wanted, &[], 0, &cursors, 0)?;
        }
        Ok(0)
    }

    /// Read the value that the document is, up to its end.
    fn whole(&mut self, text: &[u8], len: usize) -> Read<()> {
        let root = self.root()?;
        let at = self.space(text, 0)?;
        // A source without an array reads each document as one record.
        let alone = self.wanted.iter().any(|wanted| wanted.elements.is_empty());
        if alone && text[at] != b'{' {
            return Err(GiveUp);
        }
        for records in &mut self.records {
            records.filled = 0;
        }
        let at = self.value(text, root, at)?;
        if self.stopped.is_some() {
            return Ok(());
        }
        if self.space(text, at)? != len {
            return Err(GiveUp);
        }
        for source in 0..self.wanted.len() {
            if self.wanted[source].elements.is_empty() {
                self.records[source].found = true;
                self.records[source].elements = 1;
                self.end_record(source)?;
            }
        }
        Ok(())
    }

    /// Finish the records of a document: those of each source, with the fields read once
    /// for all.
    fn end(&mut self, text: &[u8], file: usize) -> Read<()> {
        for source in 0..self.wanted.len() {
            if !self.records[source].found {
                return Err(GiveUp);
            }
            let rows = self.records[source].rows;
            self.fill_document(text, source, rows)?;
            self.note_file(source, file);
        }
        Ok(())
    }

    fn note_file(&mut self, source: usize, file: usize) {
        let records = &mut self.records[source];
        self.files[source].push(FilePlaces {
            file,
            rows: records.rows,
            elements: records.elements,
            nest: std::mem::take(&mut records.nest),
            ..FilePlaces::default()
        });
    }

    /// Give `rows` records the fields that the document has once.
    fn fill_document(&mut self, text: &[u8], source: usize, rows: usize) -> Read<()> {
        let wanted = &self.wanted[source];
        for &field in &wanted.document {
            let column = self.records[source].first_column + field;
            let found = self.later[column];
            // Nothing reads it when there are no records.
            if rows == 0 {
                continue;
            }
            self.give(text, column, found)?;
            self.takes[column].filling.repeat(rows - 1);
        }
        Ok(())
    }

    /// Everything read since the last call, for each source.
    pub(super) fn parts(&mut self) -> Vec<Part> {
        let mut takes = self.takes.iter_mut();
        let wanted = self.wanted.iter().zip(&mut self.files);
        let parts = wanted.map(|(wanted, files)| Part {
            columns: takes
                .by_ref()
                .take(wanted.fields.len())
                .map(Take::filled)
                .collect(),
            files: std::mem::take(files),
        });
        parts.collect()
    }

    /// Skip white space. Within a line it has no line ending.
    #[inline]
    fn space(&self, text: &[u8], mut at: usize) -> Read<usize> {
        while matches!(text[at], b' ' | b'\n' | b'\r' | b'\t') {
            if self.by_line && text[at] == b'\n' {
                return Err(GiveUp);
            }
            at += 1;
        }
        Ok(at)
    }

    /// Whether the text of `edge` stands at `at`, with a value right after it.
    #[inline]
    fn stands(&self, text: &[u8], edge: u32, at: usize) -> bool {
        let noted = self.shapes.edges.get(edge as usize);
        // Another edge of the same key can have more white space.
        noted.is_some_and(|noted| noted.stands(text, at) && text[at + noted.len as usize] > b' ')
    }

    /// Read the object whose first key is at `at`, and give where it ends.
    fn object(&mut self, text: &[u8], object: u32, at: usize) -> Read<usize> {
        self.objects += 1;
        let this = self.objects;
        let mut walk = Walk {
            at,
            expected: self.shapes.objects[object as usize].first[0],
            last: NONE,
            fresh: 0,
        };
        loop {
            if walk.expected & SLOW == 0
                && let Some(end) = pass(&mut self.shapes.edges, text, this, &mut walk)
            {
                return Ok(end);
            }
            let expected = walk.expected & !SLOW;
            let edge = if self.stands(text, expected, walk.at) {
                expected
            } else {
                match self.unexpected(text, object, walk.last, walk.at)? {
                    Some(edge) => edge,
                    None => return Ok(self.space(text, walk.at)? + 1),
                }
            };
            let key = self.shapes.edges[edge as usize].key;
            if key < walk.fresh && self.shapes.has_seen(edge, this) {
                return Err(GiveUp);
            }
            let noted = &mut self.shapes.edges[edge as usize];
            noted.seen = this;
            let mut at = walk.at + noted.len as usize;
            walk.last = edge;
            walk.fresh = walk.fresh.max(key + 1);
            at = self.value(text, edge, at)?;
            if self.stopped.is_some() {
                return Ok(at);
            }
            // The value may have taught something about the edge.
            walk.expected = self.shapes.edges[edge as usize].next;
            if text[at] != b',' {
                at = self.space(text, at)?;
                match text[at] {
                    b',' => {}
                    b'}' => return Ok(at + 1),
                    _ => return Err(GiveUp),
                }
            }
            walk.at = at + 1;
        }
    }

    /// The edge at `at` when it is not the expected one. None when an empty object ends
    /// there.
    fn unexpected(&mut self, text: &[u8], object: u32, last: u32, at: usize) -> Read<Option<u32>> {
        let other = match self.shapes.edges.get(last as usize) {
            Some(edge) => edge.other_next,
            None => self.shapes.objects[object as usize].first[1],
        };
        let other = other & !SLOW;
        if self.stands(text, other, at) {
            return Ok(Some(other));
        }
        let quote = self.space(text, at)?;
        if text[quote] != b'"' {
            return match text[quote] {
                b'}' if last == NONE => Ok(None),
                _ => Err(GiveUp),
            };
        }
        let (end, escaped) = self.string(text, quote + 1)?;
        let colon = self.space(text, end + 1)?;
        if text[colon] != b':' {
            return Err(GiveUp);
        }
        let value = self.space(text, colon + 1)?;
        let mut key = std::mem::take(&mut self.scratch);
        key.clear();
        match escaped {
            true => unescape(text, quote + 1, end, &mut key)?,
            false => key.extend_from_slice(&text[quote + 1..end]),
        }
        let edge = self.edge(object, &key, &text[at..value]);
        self.scratch = key;
        let edge = edge?;
        let before = self.shapes.edges.get(last as usize).map(|edge| edge.key);
        let slow = self.shapes.edges[edge as usize].is_slow(before);
        let expected = if slow { edge | SLOW } else { edge };
        match self.shapes.edges.get_mut(last as usize) {
            Some(before) => {
                before.other_next = before.next;
                before.next = expected;
            }
            None => {
                let first = &mut self.shapes.objects[object as usize].first;
                *first = [expected, first[0]];
            }
        }
        Ok(Some(edge))
    }

    /// The edge of `key` written as `text` in an object, noted now if it is new.
    fn edge(&mut self, object: u32, key: &[u8], text: &[u8]) -> Read<u32> {
        let noted = &mut self.shapes.objects[object as usize];
        let depth = noted.depth;
        if let Some((_, edges)) = noted.keys.get(key) {
            let mut edges = edges.iter().copied();
            if let Some(edge) = edges.find(|&edge| self.shapes.edges[edge as usize].is(text)) {
                return Ok(edge);
            }
        }
        let number = match noted.keys.get(key) {
            Some((number, _)) => *number,
            None => {
                self.shapes.keys += 1;
                let number = self.shapes.keys - 1;
                noted.keys.insert(key.into(), (number, SmallVec::new()));
                number
            }
        };
        let cursors = noted.cursors.iter().filter_map(|&(source, node)| {
            let mut next = self.wanted[source].nodes[node].next.iter();
            let next = next.find(|(token, _)| token.as_bytes() == key);
            next.map(|(_, next)| (source, *next))
        });
        let cursors: SmallVec<[Cursor; 2]> = cursors.collect();
        let edge = self
            .shapes
            .edge(self.wanted, text, number, &cursors, depth)?;
        let noted = &mut self.shapes.objects[object as usize];
        let (_, edges) = noted.keys.get_mut(key).expect("the key was just added");
        edges.push(edge);
        // Go round from the first to the last, which is this one, and back.
        let first = edges[0];
        if let [.., before, _] = edges[..] {
            self.shapes.edges[before as usize].twin = edge;
            self.shapes.edges[edge as usize].twin = first;
        }
        Ok(edge)
    }

    /// Read the value of `edge`, and give where it ends.
    #[inline]
    fn value(&mut self, text: &[u8], edge: u32, at: usize) -> Read<usize> {
        match self.shapes.edges[edge as usize].to {
            Use::Skip => self.skip(text, edge, at),
            Use::Column { source, column } => {
                self.records[source as usize].filled += 1;
                self.column(text, column as usize, at)
            }
            Use::Later(column) => {
                let found = self.scalar(text, at)?;
                self.later[column as usize] = found;
                Ok(found.after())
            }
            Use::Records(uses) => match text[at] {
                b'[' => self.array_of_records(text, edge, uses, at + 1),
                _ => Err(GiveUp),
            },
            Use::Enter(uses) => match text[at] {
                b'{' => {
                    let object = match self.shapes.edges[edge as usize].object {
                        NONE => {
                            let cursors = self.shapes.cursors[uses as usize].clone();
                            self.new_object(edge, cursors)?
                        }
                        object => object,
                    };
                    self.object(text, object, at + 1)
                }
                // Nothing is inside a value that is missing.
                b'n' => Ok(word(text, at)?.end),
                _ => Err(GiveUp),
            },
            Use::Several(uses) => self.several(text, uses, at),
        }
    }

    /// Check a value that no field reads.
    #[inline]
    fn skip(&mut self, text: &[u8], edge: u32, at: usize) -> Read<usize> {
        match text[at] {
            b'0'..=b'9' if matches!(text[at + 1], b',' | b'}') => Ok(at + 1),
            b'0'..=b'9' | b'-' => self.number(text, at),
            b'"' => Ok(self.string(text, at + 1)?.0 + 1),
            b'{' => {
                let object = match self.shapes.edges[edge as usize].object {
                    NONE => self.new_object(edge, SmallVec::new())?,
                    object => object,
                };
                self.object(text, object, at + 1)
            }
            b'[' => self.array(text, edge, at + 1),
            _ => Ok(word(text, at)?.end),
        }
    }

    fn new_object(&mut self, edge: u32, cursors: SmallVec<[Cursor; 2]>) -> Read<u32> {
        let records = SmallVec::new();
        self.shapes.object(edge, cursors, records, self.deepest)
    }

    /// Check an array that no field reads anything of.
    fn array(&mut self, text: &[u8], edge: u32, at: usize) -> Read<usize> {
        let element = match self.shapes.edges[edge as usize].array {
            NONE => {
                let depth = self.shapes.edges[edge as usize].depth + 1;
                if depth > self.deepest {
                    return Err(GiveUp);
                }
                let element = self.shapes.edge(self.wanted, &[], 0, &[], depth)?;
                self.shapes.edges[edge as usize].array = element;
                element
            }
            element => element,
        };
        let mut at = self.space(text, at)?;
        if text[at] == b']' {
            return Ok(at + 1);
        }
        loop {
            at = self.skip(text, element, at)?;
            at = self.space(text, at)?;
            match text[at] {
                b',' => at = self.space(text, at + 1)?,
                b']' => return Ok(at + 1),
                _ => return Err(GiveUp),
            }
        }
    }

    /// A value that several fields read, or a field and something inside it.
    #[cold]
    fn several(&mut self, text: &[u8], uses: u32, at: usize) -> Read<usize> {
        let cursors = self.shapes.cursors[uses as usize].clone();
        let node = |&(source, node): &Cursor| &self.wanted[source].nodes[node];
        let found = self.scalar(text, at)?;
        let leads_on = cursors.iter().any(|cursor| !node(cursor).next.is_empty());
        let has_array = cursors.iter().any(|cursor| node(cursor).array.is_some());
        // Nothing is inside a value that is missing.
        if has_array || leads_on && found.kind != Kind::Nothing {
            return Err(GiveUp);
        }
        for (source, node) in cursors {
            let wanted = &self.wanted[source];
            for &field in &wanted.nodes[node].fields {
                let column = self.records[source].first_column + field;
                if wanted.is_own(field) {
                    self.records[source].filled += 1;
                    self.give(text, column, found)?;
                } else {
                    self.later[column] = found;
                }
            }
        }
        Ok(found.after())
    }

    /// Add the value at `at` to a column.
    #[inline]
    fn column(&mut self, text: &[u8], column: usize, at: usize) -> Read<usize> {
        match text[at] {
            b'"' => {
                let (end, escaped) = self.string(text, at + 1)?;
                if escaped {
                    let found = Found {
                        kind: Kind::Escaped,
                        start: at + 1,
                        end,
                    };
                    self.give(text, column, found)?;
                } else {
                    self.takes[column].text(&text[at + 1..end], Form::Text)?;
                }
                Ok(end + 1)
            }
            b'0'..=b'9' | b'-' => {
                let first = at + usize::from(text[at] == b'-');
                let digits = scan::Digits::of(scan::word(text, first));
                if digits.end_before(b',') || digits.end_before(b'}') {
                    let end = first + digits.count();
                    self.takes[column].small_number(&text[at..end], digits.value())?;
                    return Ok(end);
                }
                let end = self.number(text, at)?;
                self.takes[column].number(&text[at..end])?;
                Ok(end)
            }
            b'{' | b'[' => Err(GiveUp),
            _ => {
                let found = word(text, at)?;
                self.give(text, column, found)?;
                Ok(found.end)
            }
        }
    }

    /// The value at `at`, which is no object or array.
    fn scalar(&self, text: &[u8], at: usize) -> Read<Found> {
        match text[at] {
            b'"' => {
                let (end, escaped) = self.string(text, at + 1)?;
                Ok(Found {
                    kind: if escaped { Kind::Escaped } else { Kind::Text },
                    start: at + 1,
                    end,
                })
            }
            b'0'..=b'9' | b'-' => Ok(Found {
                kind: Kind::Number,
                start: at,
                end: self.number(text, at)?,
            }),
            b'{' | b'[' => Err(GiveUp),
            _ => word(text, at),
        }
    }

    /// Add a value found before to a column.
    fn give(&mut self, text: &[u8], column: usize, found: Found) -> Read<()> {
        let take = &mut self.takes[column];
        let written = &text[found.start..found.end];
        match found.kind {
            Kind::Nothing => take.missing(None),
            Kind::Text => take.text(written, Form::Text),
            Kind::Number => take.number(written),
            Kind::True => take.boolean(true),
            Kind::False => take.boolean(false),
            Kind::Escaped => {
                self.scratch.clear();
                unescape(text, found.start, found.end, &mut self.scratch)?;
                take.text(&self.scratch, Form::Text)
            }
        }
    }

    /// Read the elements of an array of records, from after its bracket.
    fn array_of_records(&mut self, text: &[u8], edge: u32, uses: u32, at: usize) -> Read<usize> {
        let object = match self.shapes.edges[edge as usize].object {
            NONE => self.new_records(edge, uses)?,
            object => object,
        };
        self.begin_arrays(object);
        let mut at = self.space(text, at)?;
        if text[at] == b']' {
            return Ok(at + 1);
        }
        if self.stops && self.is_outermost(object) {
            match self.passed.iter().find(|(first, _)| *first == at) {
                Some((_, after)) => return Ok(*after),
                None => {
                    self.stopped = Some((object, at));
                    return Ok(at);
                }
            }
        }
        match self.elements(text, object, &mut at, Stop::Never)? {
            Ended::After(end) => Ok(end),
            Ended::Before(_) => Err(GiveUp),
        }
    }

    /// Note the elements of the array that is the value of `edge`.
    fn new_records(&mut self, edge: u32, uses: u32) -> Read<u32> {
        let cursors = self.shapes.cursors[uses as usize].clone();
        let records = cursors.iter().filter_map(|&(source, node)| {
            let depth = self.wanted[source].nodes[node].array?;
            Some((source, depth))
        });
        let records: SmallVec<[(usize, usize); 2]> = records.collect();
        let elements = records.iter();
        let elements =
            elements.map(|&(source, depth)| (source, self.wanted[source].elements[depth]));
        let elements = elements.collect();
        // The array is one level, and its elements are the next.
        self.shapes.edges[edge as usize].depth += 1;
        let object = self.shapes.object(edge, elements, records, self.deepest);
        self.shapes.edges[edge as usize].depth -= 1;
        object
    }

    /// The source that reads something of the elements that are at `object`, and the depth
    /// of their array: the first one, or `nth` after it.
    #[inline(always)]
    fn reads(&self, object: u32, nth: usize) -> Option<(usize, usize)> {
        self.shapes.objects[object as usize]
            .records
            .get(nth)
            .copied()
    }

    /// Whether the elements that are at `object` are those of an outermost array.
    fn is_outermost(&self, object: u32) -> bool {
        let records = &self.shapes.objects[object as usize].records;
        records.iter().any(|(_, depth)| *depth == 0)
    }

    /// Note that an array starts whose elements are at `object`.
    #[inline]
    fn begin_arrays(&mut self, object: u32) {
        let mut nth = 0;
        while let Some((source, depth)) = self.reads(object, nth) {
            nth += 1;
            let records = &mut self.records[source];
            match depth.checked_sub(1) {
                None => records.found = true,
                Some(around) => records.around[around].found = true,
            }
            records.before = records.rows;
        }
    }

    /// Read elements from the one at `at` until the array ends, or up to `stop`.
    fn elements(&mut self, text: &[u8], object: u32, at: &mut usize, stop: Stop) -> Read<Ended> {
        let stop = match stop {
            Stop::From(place) => place,
            Stop::Never => usize::MAX,
        };
        let mut index = 0u32;
        let ended = loop {
            if *at >= stop {
                break Ended::Before(*at);
            }
            if text[*at] != b'{' {
                return Err(GiveUp);
            }
            *at = self.element(text, object, index, *at)?;
            index += 1;
            if text[*at] != b',' {
                *at = self.space(text, *at)?;
                match text[*at] {
                    b',' => {}
                    b']' => break Ended::After(*at + 1),
                    _ => return Err(GiveUp),
                }
            }
            *at += 1;
            if text[*at] != b'{' {
                *at = self.space(text, *at)?;
            }
        };
        let mut nth = 0;
        while let Some((source, depth)) = self.reads(object, nth) {
            nth += 1;
            let records = &mut self.records[source];
            if depth == 0 {
                records.elements += index;
            }
            if depth > 0 && depth == records.around.len() && records.rows > records.before {
                records.nest.ends.push(records.rows as u32);
                let around = records.around.iter().map(|around| around.index);
                records.nest.around.extend(around);
            }
        }
        Ok(ended)
    }

    /// Read element `index`, whose brace is at `at`, and give where it ends.
    #[inline]
    fn element(&mut self, text: &[u8], object: u32, index: u32, at: usize) -> Read<usize> {
        let mut nth = 0;
        while let Some((source, depth)) = self.reads(object, nth) {
            nth += 1;
            let records = &mut self.records[source];
            if depth == records.around.len() {
                records.filled = 0;
                continue;
            }
            records.around[depth] = Around {
                rows: records.rows,
                index,
                found: false,
            };
            let first = records.first_column;
            for field in &self.wanted[source].around[depth] {
                self.later[first + field] = Found::default();
            }
        }
        let end = self.object(text, object, at + 1)?;
        let mut nth = 0;
        while let Some((source, depth)) = self.reads(object, nth) {
            nth += 1;
            if depth == self.records[source].around.len() {
                self.end_record(source)?;
            } else {
                self.end_around(text, source, depth)?;
            }
        }
        Ok(end)
    }

    /// Finish a record: a field without a value is missing.
    #[inline]
    fn end_record(&mut self, source: usize) -> Read<()> {
        let records = &mut self.records[source];
        records.rows += 1;
        if records.filled < records.own {
            return self.fill_missing(source);
        }
        Ok(())
    }

    fn fill_missing(&mut self, source: usize) -> Read<()> {
        let first = self.records[source].first_column;
        let wanted = &self.wanted[source];
        // The columns of the record's own fields have as many values as each other.
        let own = (0..wanted.fields.len()).filter(|&field| wanted.is_own(field));
        let own: SmallVec<[usize; 16]> = own.map(|field| first + field).collect();
        let len = |take: &Take<'_>| take.filling.len();
        let most = own.iter().map(|&column| len(&self.takes[column])).max();
        let least = own.iter().map(|&column| len(&self.takes[column])).min();
        let (most, least) = (most.unwrap_or(0), least.unwrap_or(0));
        // With no value at all in this record, no column is ahead of the others.
        let to = if self.records[source].filled == 0 {
            least + 1
        } else {
            most
        };
        for column in own {
            if len(&self.takes[column]) < to {
                self.takes[column].missing(None)?;
            }
        }
        Ok(())
    }

    /// Finish an element that has records inside it: they all have its fields.
    fn end_around(&mut self, text: &[u8], source: usize, depth: usize) -> Read<()> {
        let records = &self.records[source];
        let around = &records.around[depth];
        if !around.found {
            return Err(GiveUp);
        }
        let rows = records.rows - around.rows;
        if rows == 0 {
            return Ok(());
        }
        let first = records.first_column;
        let wanted = &self.wanted[source];
        for &field in &wanted.around[depth] {
            let column = first + field;
            self.give(text, column, self.later[column])?;
            self.takes[column].filling.repeat(rows - 1);
        }
        Ok(())
    }

    /// Where the string that starts at `start` has its closing quote, and whether it has
    /// escapes.
    #[inline]
    fn string(&self, text: &[u8], start: usize) -> Read<(usize, bool)> {
        let mut at = start;
        let (mut escaped, mut foreign) = (false, false);
        loop {
            let (stops, high) = scan::string_stops(scan::block(text, at));
            if stops == 0 {
                foreign |= high != 0;
                at += 16;
                continue;
            }
            let first = stops.trailing_zeros();
            foreign |= high & ((1 << first) - 1) != 0;
            at += first as usize;
            match text[at] {
                b'"' => break,
                b'\\' => {
                    escaped = true;
                    at = escape(text, at + 1)?.1;
                }
                _ => return Err(GiveUp),
            }
        }
        let valid = !foreign || std::str::from_utf8(&text[start..at]).is_ok();
        match valid && at - start <= self.longest {
            true => Ok((at, escaped)),
            false => Err(GiveUp),
        }
    }

    /// Where the number at `at` ends.
    #[inline]
    fn number(&self, text: &[u8], at: usize) -> Read<usize> {
        let first = at + usize::from(text[at] == b'-');
        let digits = scan::Digits::of(scan::word(text, first));
        let end = first + digits.count();
        if digits.end_before(b',') || digits.end_before(b'}') || digits.end_before(b']') {
            return Ok(end);
        }
        self.any_number(text, at)
    }

    /// [`JsonReader::number`] for any number: its digits, a fraction and an exponent.
    fn any_number(&self, text: &[u8], start: usize) -> Read<usize> {
        let digits = |mut at: usize| {
            let from = at;
            while text[at].is_ascii_digit() {
                at += 1;
            }
            if at == from { Err(GiveUp) } else { Ok(at) }
        };
        let first = start + usize::from(text[start] == b'-');
        let mut at = digits(first)?;
        if text[first] == b'0' && at > first + 1 {
            return Err(GiveUp);
        }
        if text[at] == b'.' {
            at = digits(at + 1)?;
        }
        if matches!(text[at], b'e' | b'E') {
            at += 1 + usize::from(matches!(text[at + 1], b'+' | b'-'));
            at = digits(at)?;
        }
        match at - start <= self.longest {
            true => Ok(at),
            false => Err(GiveUp),
        }
    }
}

/// `true`, `false` or `null` at `at`.
#[inline]
fn word(text: &[u8], at: usize) -> Read<Found> {
    let found = |kind, len| Found {
        kind,
        start: at,
        end: at + len,
    };
    match &text[at..at + 5] {
        [b'n', b'u', b'l', b'l', _] => Ok(found(Kind::Nothing, 4)),
        [b't', b'r', b'u', b'e', _] => Ok(found(Kind::True, 4)),
        b"false" => Ok(found(Kind::False, 5)),
        _ => Err(GiveUp),
    }
}

/// The character that the escape after the backslash before `at` stands for, and where the
/// escape ends.
#[cold]
fn escape(text: &[u8], at: usize) -> Read<(char, usize)> {
    let hex = |at: usize| -> Read<u32> {
        text[at..at + 4].iter().try_fold(0, |code, &byte| {
            let digit = char::from(byte).to_digit(16).ok_or(GiveUp)?;
            Ok(code << 4 | digit)
        })
    };
    let found = match text[at] {
        byte @ (b'"' | b'\\' | b'/') => char::from(byte),
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let first = hex(at + 1)?;
            if let Some(found) = char::from_u32(first) {
                return Ok((found, at + 5));
            }
            // Half of a pair, which must be followed by the other half.
            let paired = first < 0xdc00 && text[at + 5] == b'\\' && text[at + 6] == b'u';
            let second = if paired { hex(at + 7)? } else { 0 };
            if !(0xdc00..0xe000).contains(&second) {
                return Err(GiveUp);
            }
            let code = 0x10000 + ((first - 0xd800) << 10 | (second - 0xdc00));
            let found = char::from_u32(code).ok_or(GiveUp)?;
            return Ok((found, at + 11));
        }
        _ => return Err(GiveUp),
    };
    Ok((found, at + 1))
}

/// Add the string between `start` and `end` to `to`, without its escapes.
fn unescape(text: &[u8], start: usize, end: usize, to: &mut Vec<u8>) -> Read<()> {
    let mut at = start;
    while at < end {
        if text[at] != b'\\' {
            to.push(text[at]);
            at += 1;
            continue;
        }
        let (found, after) = escape(text, at + 1)?;
        to.extend_from_slice(found.encode_utf8(&mut [0; 4]).as_bytes());
        at = after;
    }
    Ok(())
}

/// Lines of records, each a JSON value of its own.
impl JsonReader<'_> {
    /// Read the lines of `text` from `at` to `end`, where a line ends or the file does.
    fn lines(&mut self, text: &[u8], at: usize, end: usize) -> Read<()> {
        let root = self.root()?;
        let object = match self.shapes.edges[root as usize].object {
            NONE => match self.shapes.edges[root as usize].to {
                Use::Records(uses) => self.new_records(root, uses)?,
                _ => return Err(GiveUp),
            },
            object => object,
        };
        self.begin_arrays(object);
        let mut at = at;
        let mut index = 0;
        while at < end {
            at = self.space(text, at)?;
            if text[at] != b'{' {
                return Err(GiveUp);
            }
            at = self.element(text, object, index, at)?;
            index += 1;
            at = self.space(text, at).or_else(|_| self.line_end(text, at))?;
            match text[at] {
                b'\n' => at += 1,
                _ if at == end => {}
                _ => return Err(GiveUp),
            }
        }
        let mut nth = 0;
        while let Some((source, _)) = self.reads(object, nth) {
            nth += 1;
            self.records[source].elements += index;
        }
        Ok(())
    }

    /// Read some lines of a file as a part of their own.
    pub(super) fn part_of_lines(
        &mut self,
        text: &[u8],
        at: usize,
        end: usize,
        file: usize,
    ) -> Read<()> {
        self.begin();
        self.lines(text, at, end)?;
        for source in 0..self.wanted.len() {
            self.note_file(source, file);
        }
        Ok(())
    }

    /// The line ending that only white space precedes.
    fn line_end(&self, text: &[u8], mut at: usize) -> Read<usize> {
        while matches!(text[at], b' ' | b'\r' | b'\t') {
            at += 1;
        }
        Ok(at)
    }
}

/// One document read by several threads.
impl<'a> JsonReader<'a> {
    /// Read the document up to the elements of the next outermost array that no thread has
    /// read yet, and give where they start. None when the whole document is read, and
    /// `passed` has every such array.
    pub(super) fn next_array(
        &mut self,
        text: &[u8],
        len: usize,
        passed: &[Passed],
    ) -> Read<Option<(u32, usize)>> {
        self.begin();
        self.stops = true;
        self.stopped = None;
        self.passed = passed.to_vec();
        self.whole(text, len)?;
        Ok(self.stopped.take())
    }

    /// Read the elements of an outermost array from the one at `at`.
    pub(super) fn part(
        &mut self,
        text: &[u8],
        object: u32,
        at: usize,
        stop: Stop,
        file: usize,
    ) -> Read<Ended> {
        self.begin();
        self.begin_arrays(object);
        let mut at = at;
        let ended = self.elements(text, object, &mut at, stop)?;
        for source in 0..self.wanted.len() {
            self.note_file(source, file);
        }
        Ok(ended)
    }

    /// Where an element seems to start, at `from` or after it: an object with the first
    /// keys that the last ones had. An object inside an element can look the same.
    pub(super) fn element_from(
        &self,
        text: &[u8],
        object: u32,
        from: usize,
        to: usize,
    ) -> Option<usize> {
        (from..to).find(|&at| {
            text[at] == b'{'
                && self.starts_alike(text, object, at + 1)
                && text[..at].trim_ascii_end().last() == Some(&b',')
        })
    }

    /// Whether the object whose first key is at `at` has the first keys of `object`.
    fn starts_alike(&self, text: &[u8], object: u32, mut at: usize) -> bool {
        const COMPARED: usize = 4;
        let mut expected = self.shapes.objects[object as usize].first[0];
        for _ in 0..COMPARED {
            if !self.stands(text, expected & !SLOW, at) {
                return false;
            }
            let edge = &self.shapes.edges[(expected & !SLOW) as usize];
            let Some(end) = self.beyond(text, at + edge.len as usize) else {
                return false;
            };
            expected = edge.next;
            if expected == NONE || text[end] != b',' {
                break;
            }
            at = end + 1;
        }
        true
    }

    /// Where the value at `at` ends, going by its quotes and brackets alone.
    fn beyond(&self, text: &[u8], mut at: usize) -> Option<usize> {
        let mut depth = 0usize;
        loop {
            match text[at] {
                b'"' => at = self.string(text, at + 1).ok()?.0,
                b'{' | b'[' => depth += 1,
                b'}' | b']' | b',' if depth == 0 => return Some(at),
                b'}' | b']' => depth -= 1,
                0 => return None,
                _ => {}
            }
            at += 1;
        }
    }

    /// Whether every source found its array in the document that [`JsonReader::next_array`]
    /// read, and the fields it has once, for the records in `parts`. Gives how much memory
    /// these take.
    pub(super) fn finish(&mut self, text: &[u8], parts: &mut [Vec<Part>]) -> Read<usize> {
        let mut bytes = 0;
        for source in 0..self.wanted.len() {
            if !self.records[source].found {
                return Err(GiveUp);
            }
            let first = self.records[source].first_column;
            for part in parts.iter_mut().map(|part| &mut part[source]) {
                let rows = part.files.iter().map(|file| file.rows).sum();
                self.fill_document(text, source, rows)?;
                for &field in &self.wanted[source].document {
                    let filling = self.takes[first + field].filled();
                    bytes += filling.held_bytes();
                    part.columns[field] = filling;
                }
            }
        }
        Ok(bytes)
    }
}
