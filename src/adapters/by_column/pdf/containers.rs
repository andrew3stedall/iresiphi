//! Check a PDF before the library opens it. It unpacks the tables that say where objects are, and
//! the streams that have objects in them, and then makes all pages at once. A small file can have
//! that take any amount of memory. So what looks like such a stream is measured here, wherever it
//! is in the file, and the pages are counted with none of them made.
use super::super::super::budgets::limit;
use super::super::super::check_cancel;
use super::contents::{self, Kid};
use super::unpacked::{Room, is_space, measure, unpack, within};
use super::{invalid, unsupported};
use crate::model::*;
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Null, Object, ObjectIdentifier};
use hayro_syntax::reader::{Readable, Reader, ReaderContext, ReaderExt, Skippable};
use hayro_syntax::{Pdf, PdfData};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// About what the library keeps for each object that a table says the place of.
const PER_ROW: usize = 64;
/// About what it keeps for each object that is in a stream with others.
const PER_MEMBER: usize = 32;

/// Fail when the file is encrypted, or when it cannot be opened within the limits.
pub(super) fn check(bytes: &[u8], limits: &Limits, cancel: &AtomicBool) -> Result<()> {
    let chain = Chain::of(bytes, cancel)?;
    let found = Found::all(bytes, cancel)?;
    if chain.is_encrypted().unwrap_or_else(|| found.is_encrypted()) {
        return Err(encrypted());
    }
    let room = Room {
        most: limits.pdf_stream_bytes(),
        cancel,
    };
    found.check_sizes(&chain, room)?;
    found.check_lengths(room)?;
    count_pages(bytes, &chain, &found, limits.pdf_pages(), cancel)
}

pub(super) fn encrypted() -> Error {
    unsupported("the PDF is encrypted")
        .with_remediation("Save the document without a password or restrictions.")
}

fn damaged() -> Error {
    invalid("the tables of the PDF are damaged")
}

pub(super) fn not_a_pdf() -> Error {
    invalid("the file is not a PDF that can be read")
}

pub(super) fn has_room_for(pages: usize, most: usize) -> Result<()> {
    limit(pages <= most, "PDF page count exceeds limits.pdf_pages")
}

/// A stream that the library unpacks to open the file, or could. What it has starts here and
/// goes on to the end of the file, as how long it is can be said in an object of its own.
struct Container<'a> {
    /// Where its dictionary starts.
    start: usize,
    dict: Dict<'a>,
    data: &'a [u8],
}

impl Container<'_> {
    /// Whether it says where objects are.
    fn is_table(&self) -> bool {
        self.dict.contains_key(b"W") && self.dict.contains_key(b"Size")
    }

    /// Whether it has objects in it.
    fn has_objects(&self) -> bool {
        self.dict.contains_key(b"N") && self.dict.contains_key(b"First")
    }

    /// How long the three numbers of each row are, and with the first of them the whole row.
    fn row(&self) -> Option<(usize, usize)> {
        let [kind, place, more] = self.dict.get::<[u8; 3]>(b"W")?;
        // The library reads one byte of the kind, however long it is.
        let kind = usize::from(kind.min(1));
        Some((kind, kind + usize::from(place) + usize::from(more)))
    }

    /// About the bytes that the library takes for it.
    fn takes(&self, room: Room<'_>) -> Result<usize> {
        let number = |key: &[u8]| self.dict.get::<usize>(key);
        let is_packed = self.dict.contains_key(b"Filter") || self.dict.contains_key(b"F");
        // Without a filter nothing is unpacked, and nothing says how long it is.
        let (bytes, held) = match is_packed {
            true => {
                let bytes = measure(&self.dict, self.data, room)?.bytes;
                (bytes, bytes)
            }
            false => (0, self.data.len()),
        };
        let rows = self.row().filter(|_| self.is_table()).map(|(_, row)| {
            let index = self.dict.get::<Array<'_>>(b"Index");
            let stated = index.map(|index| {
                let counts = index.iter::<(u32, u32)>().map(|(_, count)| count as usize);
                counts.fold(0, usize::saturating_add)
            });
            let stated = stated.or_else(|| number(b"Size")).unwrap_or(0);
            stated.min(held / row.max(1))
        });
        let members = self.has_objects().then(|| {
            // A number and a place take four bytes with what is between them.
            number(b"N").unwrap_or(usize::MAX).min(held / 4)
        });
        let rows = rows.unwrap_or(0).saturating_mul(PER_ROW);
        let members = members.unwrap_or(0).saturating_mul(PER_MEMBER);
        Ok(bytes.max(rows).saturating_add(members))
    }
}

/// How much is still read to find the streams. What is not closed is read to the end of the file
/// before that shows, and a small file can have very many of those.
struct Effort<'c> {
    left: usize,
    cancel: &'c AtomicBool,
}

impl<'c> Effort<'c> {
    /// Several times the size, as one part is read more than once, and enough for a small file.
    fn for_file(bytes: &[u8], cancel: &'c AtomicBool) -> Self {
        let left = bytes.len().saturating_mul(16).saturating_add(64 << 20);
        Self { left, cancel }
    }

    /// Read what starts at `reader`, which stays there when it is damaged.
    fn read<'a, T>(
        &mut self,
        reader: &mut Reader<'a>,
        read: impl Fn(&mut Reader<'a>) -> Option<T>,
    ) -> Result<Option<T>> {
        check_cancel(self.cancel)?;
        let start = reader.offset();
        let found = read(reader);
        let spent = match found {
            Some(_) => reader.offset() - start,
            None => {
                reader.jump(start);
                tried(reader.clone().tail().unwrap_or_default())
            }
        };
        self.left = self.left.checked_sub(spent).ok_or_else(damaged)?;
        Ok(found)
    }
}

/// The last spaces and comments that were gone through. One long comment can have very many places
/// in it that look like the start of something, and all of them lead to its end.
#[derive(Default)]
struct Comments(Range<usize>);

impl Comments {
    fn skip(&mut self, reader: &mut Reader<'_>) {
        reader.skip_white_spaces();
        if reader.peek_byte() == Some(b'%') {
            let start = reader.offset();
            if !self.0.contains(&start) {
                reader.skip_white_spaces_and_comments();
                self.0 = start..reader.offset();
            }
            reader.jump(self.0.end);
        }
    }

    /// Read the start of an object as the library does. `reader` stays when there is none.
    fn object_id(&mut self, reader: &mut Reader<'_>) -> Option<ObjectIdentifier> {
        let mut after = reader.clone();
        let number = after.read_without_context::<u32>()?;
        self.skip(&mut after);
        let generation = after.read_without_context::<i32>()?;
        self.skip(&mut after);
        after.forward_tag(b"obj")?;
        *reader = after;
        Some(ObjectIdentifier::new(number, generation))
    }
}

/// How far the library goes into the damaged object at the start of `bytes`, before it sees that.
/// It says nothing of that itself.
fn tried(bytes: &[u8]) -> usize {
    /// The library reads none that are deeper.
    const DEEPEST: usize = 512;
    // Whether each list or dictionary that is open is a list.
    let mut open = Vec::new();
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        let rest = &bytes[at..];
        let length = |is_part: &dyn Fn(u8) -> bool| {
            1 + rest[1..].iter().take_while(|byte| is_part(**byte)).count()
        };
        at += match byte {
            b'<' if rest.starts_with(b"<<") => {
                open.push(false);
                2
            }
            b'[' => {
                open.push(true);
                1
            }
            b'>' if rest.starts_with(b">>") => {
                if open.pop() != Some(false) {
                    return at;
                }
                2
            }
            b']' => {
                open.pop_if(|is_list| *is_list);
                1
            }
            b'(' => match text_length(rest) {
                Some(length) => length,
                None => return bytes.len(),
            },
            b'<' => {
                let length = length(&|byte| byte.is_ascii_hexdigit() || is_space(byte));
                if rest.get(length) != Some(&b'>') {
                    return at + length;
                }
                length + 1
            }
            b'%' => length(&|byte| !matches!(byte, b'\r' | b'\n')),
            _ => 1,
        };
        if open.is_empty() || open.len() > DEEPEST {
            break;
        }
    }
    at
}

/// How long the text in brackets at the start of `bytes` is. None when it has no end.
fn text_length(bytes: &[u8]) -> Option<usize> {
    let mut depth = 0;
    let mut is_escaped = false;
    for (at, byte) in bytes.iter().enumerate() {
        match byte {
            _ if is_escaped => is_escaped = false,
            b'\\' => is_escaped = true,
            b'(' => depth += 1,
            b')' if depth == 1 => return Some(at + 1),
            b')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// What there is in the file that matters for opening it.
#[derive(Default)]
struct Found<'a> {
    containers: Vec<Container<'a>>,
    /// Where the dictionaries of those start, as each can be found in two ways.
    known: HashSet<usize>,
    /// The objects that are not in a stream.
    objects: HashSet<ObjectIdentifier>,
    /// What the ends of the file say, and the last catalog that there is.
    ends: Vec<End>,
    catalog: Option<ObjectIdentifier>,
}

/// What a dictionary with a catalog says, which is the end of a file or of one that is in it.
struct End {
    root: Option<ObjectIdentifier>,
    is_encrypted: bool,
}

impl<'a> Found<'a> {
    fn all(bytes: &'a [u8], cancel: &AtomicBool) -> Result<Self> {
        let mut found = Self::default();
        let mut effort = Effort::for_file(bytes, cancel);
        found.by_place(bytes, &mut effort)?;
        found.in_order(bytes, &mut effort)?;
        Ok(found)
    }

    /// Find what a table can name the place of. That can be anywhere, also inside of a stream.
    fn by_place(&mut self, bytes: &'a [u8], effort: &mut Effort<'_>) -> Result<()> {
        let none = ReaderContext::dummy();
        let (mut comments, mut last) = (Comments::default(), None);
        for (at, pair) in bytes.windows(2).enumerate() {
            let (tag, is_object) = match pair {
                b"ob" => (&b"obj"[..], true),
                b"tr" => (&b"trailer"[..], false),
                _ => continue,
            };
            if !bytes[at..].starts_with(tag) {
                continue;
            }
            let follows_number = bytes[..at]
                .last()
                .is_some_and(|before| before.is_ascii_digit() || is_space(*before));
            if is_object && !follows_number {
                continue;
            }
            let mut reader = Reader::new(bytes);
            reader.jump(at + tag.len());
            comments.skip(&mut reader);
            let start = reader.offset();
            if last.replace(start) == Some(start) || reader.peek_tag(b"<<").is_none() {
                continue;
            }
            if let Some(dict) = effort.read(&mut reader, |reader| Dict::read(reader, &none))? {
                self.add(dict, start, reader);
            }
        }
        Ok(())
    }

    /// Go through the file as the library does when it makes the table again.
    fn in_order(&mut self, bytes: &'a [u8], effort: &mut Effort<'_>) -> Result<()> {
        let none = ReaderContext::dummy();
        let mut reader = Reader::new(bytes);
        let (mut comments, mut last) = (Comments::default(), None);
        while let Some(byte) = reader.peek_byte() {
            check_cancel(effort.cancel)?;
            let start = reader.offset();
            if byte.is_ascii_digit()
                && let Some(id) = comments.object_id(&mut reader)
            {
                let mut object = reader.clone();
                object.skip_white_spaces_and_comments();
                let skipped = effort.read(&mut object, |object| Object::skip(object, false))?;
                if skipped.is_some() {
                    self.objects.insert(id);
                    last = Some(id);
                }
            } else if reader.peek_tag(b"<<").is_some()
                && let Some(dict) = effort.read(&mut reader, |reader| Dict::read(reader, &none))?
            {
                let kind = dict.get::<Name<'_>>(b"Type");
                if kind.as_deref() == Some(b"Catalog") {
                    self.catalog = last;
                }
                if dict.contains_key(b"Root") {
                    self.ends.push(End {
                        root: dict.get_ref(b"Root").map(Into::into),
                        is_encrypted: is_encrypted(&dict),
                    });
                }
                self.add(dict, start, reader.clone());
            } else {
                reader.forward_while(|byte| !is_space(byte));
                if reader.offset() == start {
                    reader.read_byte();
                }
            }
        }
        Ok(())
    }

    /// Keep what matters of a dictionary that starts at a place and is followed by `after`.
    fn add(&mut self, dict: Dict<'a>, start: usize, mut after: Reader<'a>) {
        after.skip_white_spaces_and_comments();
        let mut data = after.tail().unwrap_or_default().strip_prefix(b"stream");
        while let Some(rest) =
            data.and_then(|data| data.strip_prefix(b" ").or(data.strip_prefix(b"\t")))
        {
            data = Some(rest);
        }
        let data = data.and_then(|data| {
            let line = data.strip_prefix(b"\r\n").or(data.strip_prefix(b"\n"));
            line.or(data.strip_prefix(b"\r"))
        });
        let container = data.map(|data| Container { start, dict, data });
        if let Some(container) = container
            && (container.is_table() || container.has_objects())
            && self.known.insert(start)
        {
            self.containers.push(container);
        }
    }

    /// Whether a file is encrypted that has no table where it says. The last end is that of the
    /// file, or of one that is attached to it. An encrypted one that is attached comes before
    /// the end of a file that is not.
    fn is_encrypted(&self) -> bool {
        for end in self.ends.iter().rev() {
            if end.is_encrypted {
                return true;
            }
            if end.root.is_some_and(|root| self.objects.contains(&root)) {
                return false;
            }
        }
        false
    }

    /// Fail when all streams that can be unpacked to open the file have more than there is room.
    fn check_sizes(&self, chain: &Chain<'_>, room: Room<'_>) -> Result<()> {
        let mut again = chain.again();
        let rows = again.values().map(|(_, rows)| *rows);
        let rows = rows.fold(0, usize::saturating_add);
        let mut left = room.most;
        let mut take = |bytes: usize| {
            within(bytes <= left)?;
            left -= bytes;
            Ok(left)
        };
        let mut most = take(rows.saturating_mul(PER_ROW))?;
        for container in &self.containers {
            if !is_plain(&container.dict) {
                return Err(damaged());
            }
            let takes = container.takes(Room { most, ..room })?;
            let (times, _) = again.remove(&container.start).unwrap_or_default();
            most = take(takes.saturating_mul(times + 1))?;
        }
        Ok(())
    }

    /// Fail when a stream with objects has its length in another such stream. The library would
    /// have to open one after the other, all at the same time.
    fn check_lengths(&self, room: Room<'_>) -> Result<()> {
        let lengths = self.containers.iter().filter(|one| one.has_objects());
        let lengths = lengths.flat_map(|one| {
            let named = [&b"Length"[..], b"N", b"First"].map(|key| one.dict.get_ref(key));
            named.into_iter().flatten().map(ObjectIdentifier::from)
        });
        let lengths: HashSet<_> = lengths.collect();
        if lengths.is_empty() {
            return Ok(());
        }
        if !lengths.is_subset(&self.objects) {
            return Err(damaged());
        }
        let numbers: HashSet<_> = lengths.iter().map(|id| id.obj_number).collect();
        for table in self.containers.iter().filter(|one| one.is_table()) {
            let Some((1, length)) = table.row() else {
                continue;
            };
            let data = unpack(&table.dict, table.data, room)?.data;
            let index = table.dict.get::<Array<'_>>(b"Index");
            let parts: Vec<_> = match index {
                Some(index) => index.iter::<(u32, u32)>().collect(),
                None => vec![(0, u32::MAX)],
            };
            let objects = parts
                .into_iter()
                .flat_map(|(from, count)| (0..count).map(move |nth| from.wrapping_add(nth)));
            let mut rows = data.chunks_exact(length).zip(objects);
            if rows.any(|(row, number)| row[0] == 2 && numbers.contains(&number)) {
                return Err(damaged());
            }
        }
        Ok(())
    }
}

fn is_encrypted(dict: &Dict<'_>) -> bool {
    dict.contains_key(b"Encrypt") && dict.get::<Null>(b"Encrypt").is_none()
}

/// Whether the filters of a stream are named in its own dictionary. Another object could name
/// others than are measured here.
fn is_plain(dict: &Dict<'_>) -> bool {
    [&b"F"[..], b"Filter", b"DP", b"DecodeParms"]
        .into_iter()
        .all(|key| match dict.get_raw::<Object<'_>>(key) {
            Some(MaybeRef::Ref(_)) => false,
            Some(MaybeRef::NotRef(Object::Array(array))) => array
                .raw_iter()
                .all(|one| matches!(one, MaybeRef::NotRef(_))),
            _ => true,
        })
}

/// The numbers of the objects that a copy of the file gets, which no file has itself: a catalog,
/// its empty list of pages, and one that says whether the table of the copy is in use.
const EMPTY: u32 = u32::MAX - 8;
const LIST: u32 = EMPTY + 1;
const IN_TABLE: u32 = EMPTY + 2;

/// Fail when the document has more pages than `most`. The library gives no way to count them
/// without all being made. So it opens a copy that has one more end, whose list of pages is
/// empty, and that still has all other objects.
fn count_pages(
    bytes: &[u8],
    chain: &Chain<'_>,
    found: &Found<'_>,
    most: usize,
    cancel: &AtomicBool,
) -> Result<()> {
    if let Some(newest) = chain.sections.first() {
        let pdf = without_pages(bytes, chain.place)?;
        // The last is only found when the table is as it was, and not made again.
        let has_table = pdf
            .xref()
            .get::<Object<'_>>(ObjectIdentifier::new(IN_TABLE, 0));
        if has_table.is_some()
            && let Some(root) = newest.dict.get_ref(b"Root").map(Into::into)
            && lists_pages(&pdf, root)
        {
            return count(&pdf, root, most, cancel);
        }
    }
    let pdf = without_pages(bytes, i32::MAX)?;
    let mut roots = found.ends.iter().map(|end| end.root);
    let listed = roots.rfind(|root| match root {
        Some(root) => pdf
            .xref()
            .get::<Dict<'_>>(*root)
            .is_some_and(|root| root.contains_key(b"Pages")),
        None => false,
    });
    let root = listed.flatten().or(found.catalog);
    count(&pdf, root.ok_or_else(not_a_pdf)?, most, cancel)
}

fn lists_pages(pdf: &Pdf, root: ObjectIdentifier) -> bool {
    let root = pdf.xref().get::<Dict<'_>>(root);
    root.is_some_and(|root| root.get_ref(b"Pages").is_some())
}

fn count(pdf: &Pdf, root: ObjectIdentifier, most: usize, cancel: &AtomicBool) -> Result<()> {
    let walk = || {
        let (mut pages, mut lists) = (0, 0);
        contents::walk(pdf, root, |kid| {
            check_cancel(cancel)?;
            match kid {
                Kid::Page(..) => pages += 1,
                Kid::Pages => lists += 1,
            }
            has_room_for(pages, most)?;
            // No document needs so many, and lists that share others can take forever.
            match lists <= most.saturating_mul(4).max(1024) {
                true => Ok(()),
                false => Err(damaged()),
            }
        })
    };
    if walk()?.is_none() {
        // An object that is not in its place has all of them looked for again.
        for _ in pdf.objects() {
            check_cancel(cancel)?;
        }
        // The library would go on with the pages after one that is missing.
        walk()?.ok_or_else(contents::missing)?;
    }
    Ok(())
}

/// Open a copy of the file that has an empty list of pages, and whose table goes on at `place`.
/// The library makes the table again when there is none at that place, and then finds the second
/// of the two ends.
fn without_pages(bytes: &[u8], place: i32) -> Result<Pdf> {
    let mut copy = Vec::with_capacity(bytes.len() + 512);
    copy.extend_from_slice(bytes);
    let mut starts = Vec::new();
    for (number, object) in [
        (EMPTY, format!("<</Type/Catalog/Pages {LIST} 0 R>>")),
        (LIST, "<</Type/Pages/Kids[]>>".to_owned()),
    ] {
        copy.push(b'\n');
        starts.push(copy.len());
        copy.extend(format!("{number} 0 obj{object}endobj").bytes());
    }
    // Only a table can find this one, as it does not start after a space.
    copy.extend(b"\nx");
    starts.push(copy.len());
    copy.extend(format!("{IN_TABLE} 0 obj true endobj\n").bytes());
    let table = copy.len();
    copy.extend(format!("xref\n{EMPTY} {}\n", starts.len()).bytes());
    for start in starts {
        copy.extend(format!("{start:010} 00000 n \n").bytes());
    }
    let first = format!("trailer<</Size 1/Root {EMPTY} 0 R/Prev {place}>> ");
    let second = format!("trailer <</Root {EMPTY} 0 R>>");
    let end = format!("{first}\n{second}\nstartxref\n{table}\n%%EOF");
    copy.extend(end.bytes());
    Pdf::new(PdfData::from(Arc::new(copy))).map_err(|_| not_a_pdf())
}

/// The tables that the last end of the file leads to, in the order in which the library reads them.
#[derive(Default)]
struct Chain<'a> {
    /// Where the first is said to be.
    place: i32,
    sections: Vec<Section<'a>>,
}

/// One table, with the dictionary that comes with it.
struct Section<'a> {
    /// Where it starts, or the dictionary of a table that is a stream.
    start: usize,
    /// How many objects it lists, when it is text.
    rows: usize,
    dict: Dict<'a>,
}

impl<'a> Chain<'a> {
    /// The library follows no more than these.
    const LONGEST: usize = 256;

    fn of(bytes: &'a [u8], cancel: &AtomicBool) -> Result<Self> {
        const START: &[u8] = b"startxref";
        let mut chain = Self::default();
        let Some(at) = bytes.windows(START.len()).rposition(|part| part == START) else {
            return Ok(chain);
        };
        let mut reader = Reader::new(bytes);
        reader.jump(at + START.len());
        reader.skip_white_spaces_and_comments();
        let Some(place) = reader.read_without_context::<i32>() else {
            return Ok(chain);
        };
        chain.place = place;
        let (mut left, mut seen) = (vec![place], HashSet::new());
        while let Some(place) = left.pop() {
            check_cancel(cancel)?;
            if seen.len() >= Self::LONGEST || !seen.insert(place) {
                continue;
            }
            let Some(section) = Section::at(bytes, place) else {
                // Without the first there is no chain.
                if chain.sections.is_empty() {
                    break;
                }
                continue;
            };
            for key in [&b"XRefStm"[..], b"Prev"] {
                left.extend(section.dict.get::<i32>(key));
            }
            chain.sections.push(section);
        }
        Ok(chain)
    }

    /// None when there is no table where the file says.
    fn is_encrypted(&self) -> Option<bool> {
        let mut sections = self.sections.iter().peekable();
        sections.peek()?;
        Some(sections.any(|section| is_encrypted(&section.dict)))
    }

    /// The sections that are read more than once, as several places before one lead to it: how
    /// many more times each is, and the rows of text in all of those.
    fn again(&self) -> HashMap<usize, (usize, usize)> {
        let (mut seen, mut again) = (HashSet::new(), HashMap::new());
        for section in &self.sections {
            if !seen.insert(section.start) {
                let (times, rows) = again.entry(section.start).or_insert((0, 0));
                *times += 1;
                *rows += section.rows;
            }
        }
        again
    }
}

impl<'a> Section<'a> {
    fn at(bytes: &'a [u8], place: i32) -> Option<Self> {
        let none = ReaderContext::dummy();
        let mut reader = Reader::new(bytes);
        reader.jump(usize::try_from(place).ok()?);
        reader.skip_white_spaces_and_comments();
        let mut start = reader.offset();
        let mut rows = 0;
        if reader
            .read_with_context::<ObjectIdentifier>(&none)
            .is_some()
        {
            reader.skip_white_spaces_and_comments();
            start = reader.offset();
        } else {
            reader.forward_tag(b"xref")?;
            reader.skip_white_spaces();
            while reader.read_without_context::<u32>().is_some() {
                reader.skip_white_spaces();
                let part = reader.read_without_context::<u32>()? as usize;
                reader.skip_white_spaces();
                // Each row has 20 bytes.
                reader.skip_bytes(20 * part)?;
                reader.skip_white_spaces();
                rows += part.max(1);
            }
            reader.forward_tag(b"trailer")?;
            reader.skip_white_spaces();
        }
        let dict = reader.read_with_context::<Dict<'_>>(&none)?;
        Some(Self { start, rows, dict })
    }
}
