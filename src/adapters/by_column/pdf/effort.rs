//! How much of a damaged file is read before giving up on it. What is not closed is read to the
//! end of the file before that shows, and there can be very much of that in a small file.
use super::super::super::check_cancel;
use super::containers::damaged;
use super::unpacked::is_space;
use crate::model::Result;
use hayro_syntax::object::ObjectIdentifier;
use hayro_syntax::reader::{Reader, ReaderExt};
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// How much is still read to find the streams of a file.
pub(super) struct Effort<'c> {
    left: usize,
    cancel: &'c AtomicBool,
}

impl<'c> Effort<'c> {
    /// Several times the size, as one part is read more than once, and more. The code of a program
    /// can be attached to a file, and most of it can look like objects without an end.
    pub(super) fn for_file(bytes: &[u8], cancel: &'c AtomicBool) -> Self {
        const MORE: usize = 512 << 20;
        let left = bytes.len().saturating_mul(16).saturating_add(MORE);
        Self { left, cancel }
    }

    pub(super) fn go_on(&self) -> Result<()> {
        check_cancel(self.cancel)
    }

    /// Read what starts at `reader`, which stays there when it is damaged.
    pub(super) fn read<'a, T>(
        &mut self,
        reader: &mut Reader<'a>,
        read: impl Fn(&mut Reader<'a>) -> Option<T>,
    ) -> Result<Option<T>> {
        self.go_on()?;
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
pub(super) struct Comments(Range<usize>);

impl Comments {
    pub(super) fn skip(&mut self, reader: &mut Reader<'_>) {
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
    pub(super) fn object_id(&mut self, reader: &mut Reader<'_>) -> Option<ObjectIdentifier> {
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
pub(super) fn tried(bytes: &[u8]) -> usize {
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
