//! What it takes the library to find where the images end that are in the content of a page itself.
//! Nothing says where: it takes the first `EI` after which the content seems to go on, and looks
//! at all that follows for that. That can have images again, so a very short content can take
//! forever. The same is done here, but each image is looked at only once.
use super::super::super::check_cancel;
use super::effort::tried;
use super::unpacked::{Room, is_space, within};
use crate::model::Result;
use hayro_syntax::content::ops::TypedInstruction as Op;
use hayro_syntax::content::{Operator, TypedIter};
use hayro_syntax::object::{MaybeRef, Name, Object};
use hayro_syntax::reader::{Reader, ReaderExt};
use std::collections::HashMap;

/// What each step counts for, beside the bytes that it goes over.
const PER_STEP: usize = 32;
/// How many bytes are looked through for two letters in the time in which one is read.
const LOOKED_THROUGH: usize = 16;
/// How many bytes can be read in the time in which one is unpacked and drawn.
const PER_BYTE: usize = 4;
/// Images of which each is looked at to find the end of the one before. The library goes on
/// until it has no room left.
const DEEPEST: usize = 32;
/// After so many operators the library is sure that they are not from an image.
const SURE: usize = 20;
/// And an operator with more values than this ends the content.
const OPERANDS: usize = 33;

const START: &[u8] = b"BI";
const END: &[u8] = b"EI";

/// About how many bytes of content could be drawn while the library looks for the ends of the
/// images in `content`. Fails when it is more than there is room.
pub(super) fn effort(content: &[u8], room: Room<'_>) -> Result<usize> {
    if !content.windows(2).any(|pair| pair == START) {
        return Ok(0);
    }
    let mut images = Images {
        content,
        room,
        known: HashMap::new(),
        next: [START, END].map(|letters| Next {
            letters,
            from: usize::MAX,
            found: None,
        }),
        spent: 0,
        depth: 0,
    };
    let mut reader = Reader::new(content);
    while images.operator(&mut reader)?.is_some() {
        check_cancel(room.cancel)?;
    }
    Ok(images.spent / PER_BYTE)
}

struct Images<'a, 'c> {
    content: &'a [u8],
    room: Room<'c>,
    /// Where the images end that were looked at, by where they start, and what that took.
    known: HashMap<usize, (Option<usize>, usize)>,
    /// The start and the end that were found last.
    next: [Next; 2],
    spent: usize,
    depth: usize,
}

/// The first place of two letters that is not before another place.
struct Next {
    letters: &'static [u8],
    from: usize,
    found: Option<usize>,
}

impl Next {
    fn find(&mut self, content: &[u8], from: usize) -> Option<usize> {
        let is_same = self.from <= from && self.found.is_none_or(|found| from <= found);
        if !is_same {
            let rest = content.get(from..).unwrap_or_default();
            let found = rest.windows(2).position(|pair| pair == self.letters);
            (self.from, self.found) = (from, found.map(|at| from + at));
        }
        self.found
    }
}

enum Found {
    Image,
    Other,
}

impl<'a> Images<'a, '_> {
    fn spend(&mut self, effort: usize) -> Result<()> {
        self.spent = self.spent.saturating_add(effort);
        within(self.spent / PER_BYTE <= self.room.most)
    }

    /// Go over the next operator with its values. None when the library finds no more.
    fn operator(&mut self, reader: &mut Reader<'a>) -> Result<Option<Found>> {
        let mut operands = 0;
        loop {
            reader.skip_white_spaces_and_comments();
            let start = reader.offset();
            let Some(first) = reader.peek_byte() else {
                return Ok(None);
            };
            if matches!(
                first,
                b'.' | b'+' | b'-' | b'0'..=b'9' | b'/' | b'[' | b'<' | b'('
            ) {
                if reader.read_without_context::<Object<'_>>().is_some() {
                    operands += 1;
                    if operands > OPERANDS {
                        return Ok(None);
                    }
                    continue;
                }
                reader.jump(start);
                self.spend(tried(&self.content[start..]))?;
                if reader.read_without_context::<Operator<'_>>().is_none() {
                    return Ok(None);
                }
                operands = 0;
            } else if let Some(operator) = reader.read_without_context::<Operator<'_>>() {
                if &*operator != START {
                    return Ok(Some(Found::Other));
                }
                let end = self.image(reader.offset())?;
                return Ok(end.map(|end| {
                    reader.jump(end);
                    Found::Image
                }));
            } else {
                // One that belongs to nothing is left out.
                reader.jump(start);
                let is_end = first == b'>' && reader.peek_tag(b">>").is_some();
                if is_end || reader.read_byte().is_none() {
                    return Ok(None);
                }
            }
        }
    }

    /// Where the image ends whose dictionary starts at `start`.
    fn image(&mut self, start: usize) -> Result<Option<usize>> {
        if let Some((end, effort)) = self.known.get(&start).copied() {
            self.spend(effort)?;
            return Ok(end);
        }
        within(self.depth < DEEPEST)?;
        self.depth += 1;
        let before = self.spent;
        let end = self.end(start)?;
        self.depth -= 1;
        self.known.insert(start, (end, self.spent - before));
        Ok(end)
    }

    fn end(&mut self, start: usize) -> Result<Option<usize>> {
        let Some(mut at) = self.dictionary(start)? else {
            return Ok(None);
        };
        if !self.content.get(at).copied().is_some_and(is_space) {
            return Ok(None);
        }
        at += 1;
        loop {
            check_cancel(self.room.cancel)?;
            let Some(end) = self.end_after(at)? else {
                return Ok(None);
            };
            let after = end + 2;
            let follows = self.content.get(after).copied();
            if follows.is_some_and(|byte| !is_space(byte)) {
                at = after + 1;
            } else if self.goes_on(after)? {
                return Ok(Some(after));
            } else {
                at = after;
            }
        }
    }

    fn start_after(&mut self, from: usize) -> Result<Option<usize>> {
        let found = self.next[0].find(self.content, from);
        self.found(from, found)
    }

    fn end_after(&mut self, from: usize) -> Result<Option<usize>> {
        let found = self.next[1].find(self.content, from);
        self.found(from, found)
    }

    fn found(&mut self, from: usize, found: Option<usize>) -> Result<Option<usize>> {
        let passed = found.unwrap_or(self.content.len()).saturating_sub(from);
        self.spend(PER_STEP + passed / LOOKED_THROUGH)?;
        Ok(found)
    }

    /// Whether what starts at `after` is content, and not still an image.
    fn goes_on(&mut self, after: usize) -> Result<bool> {
        let mut texts = Texts { at: after, open: 0 };
        let mut at = after;
        let mut is_content = false;
        let mut start = self.start_after(at)?;
        while at < self.content.len() {
            check_cancel(self.room.cancel)?;
            if start.is_some_and(|start| start < at) {
                start = self.start_after(at)?;
            }
            // The library looks for this one each time, however far away it is.
            let end = self.end_after(at)?;
            let (found, is_end) = match (start, end) {
                (Some(start), Some(end)) => (start.min(end), end < start),
                (Some(start), None) => (start, false),
                (None, Some(end)) => (end, true),
                (None, None) => break,
            };
            if is_end {
                self.spend(found.saturating_sub(texts.at))?;
                if !texts.are_plain(self.content, found) {
                    return Ok(false);
                }
                if !is_content && !self.is_content(after)? {
                    return Ok(false);
                }
                is_content = true;
            } else if self.dictionary(found + 2)?.is_some() {
                break;
            }
            at = found + 1;
        }
        Ok(true)
    }

    /// Whether the content at `start` begins with text that is shown, or with many operators.
    fn is_content(&mut self, start: usize) -> Result<bool> {
        let mut reader = Reader::new(self.content);
        reader.jump(start);
        for _ in 0..SURE {
            let from = reader.offset();
            let Some(found) = self.operator(&mut reader)? else {
                return Ok(false);
            };
            if matches!(found, Found::Image) {
                continue;
            }
            let one = &self.content[from..reader.offset()];
            self.spend(one.len())?;
            match TypedIter::new(one).next() {
                None => return Ok(false),
                Some(
                    Op::ShowText(_)
                    | Op::ShowTexts(_)
                    | Op::NextLineAndShowText(_)
                    | Op::ShowTextWithParameters(_),
                ) => return Ok(true),
                Some(_) => {}
            }
        }
        Ok(self.operator(&mut reader)?.is_some())
    }

    /// Where the dictionary of an image ends that starts at `start`.
    fn dictionary(&mut self, start: usize) -> Result<Option<usize>> {
        let mut reader = Reader::new(self.content);
        reader.jump(start);
        loop {
            reader.skip_white_spaces_and_comments();
            if reader.forward_tag(b"ID").is_some() {
                break;
            }
            let is_named = reader.read_without_context::<Name<'_>>().is_some();
            if is_named {
                reader.skip_white_spaces_and_comments();
            }
            let value = reader.offset();
            if !is_named || reader.skip::<MaybeRef<Object<'_>>>(false).is_none() {
                self.spend(value - start + PER_STEP)?;
                if is_named {
                    self.spend(tried(&self.content[value..]))?;
                }
                return Ok(None);
            }
        }
        self.spend(reader.offset() - start + PER_STEP)?;
        Ok(Some(reader.offset()))
    }
}

/// Goes over content to see whether it has letters that only an image or a text can have.
struct Texts {
    at: usize,
    /// How many brackets of a text are open.
    open: usize,
}

impl Texts {
    /// Whether all is plain up to `end`, outside of texts.
    fn are_plain(&mut self, content: &[u8], end: usize) -> bool {
        while self.at < end {
            let byte = content[self.at];
            match byte {
                // What follows this in a text means nothing by itself.
                b'\\' if self.open > 0 => self.at += 1,
                b'(' => self.open += 1,
                b')' if self.open > 0 => self.open -= 1,
                _ if self.open == 0 && !byte.is_ascii() => return false,
                _ => {}
            }
            self.at += 1;
        }
        true
    }
}
