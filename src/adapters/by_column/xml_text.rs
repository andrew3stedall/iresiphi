//! The texts of a workbook's XML, as Calamine reads them.
//!
//! Most texts stand in the file the way they are. Some have references to characters, or
//! spaces around them. What Calamine makes of anything else is not worked out here:
//! [`super::workbook::texts_of`] asks it.
use super::scan::{block, cell_stops};
use super::{GiveUp, Read};
use crate::columns::Span;
use quick_xml::events::{BytesStart, Event};

/// Whether `text` starts with a character written as `_xHHHH_`, by its code in UTF-16. Any
/// other underscore stands for itself.
#[inline]
fn is_escape(text: &[u8]) -> bool {
    match text.first_chunk::<7>() {
        Some([b'_', b'x', code @ .., b'_']) => code.iter().all(u8::is_ascii_hexdigit),
        _ => false,
    }
}

/// A text up to the tag that follows it.
pub(super) struct Raw {
    pub(super) end: usize,
    /// Whether it stands there the way it is, but for the spaces around it.
    pub(super) plain: bool,
}

/// Look at the text from byte `at` on. The file is valid UTF-8, and a zero follows it.
#[inline(always)]
pub(super) fn raw_text(file: &[u8], at: usize) -> Read<Raw> {
    let (mut end, mut plain) = (at, true);
    loop {
        if end + 16 > file.len() {
            return Err(GiveUp);
        }
        let stops = cell_stops(block(file, end));
        if stops == 0 {
            end += 16;
            continue;
        }
        end += stops.trailing_zeros() as usize;
        match file[end] {
            b'<' => return Ok(Raw { end, plain }),
            0 => return Err(GiveUp),
            b'\t' | b'\n' => {}
            b'_' if !is_escape(&file[end..]) => {}
            _ => plain = false,
        }
        end += 1;
    }
}

fn is_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

/// How many of the `len` bytes from `start` on are spaces before a text, and how long the
/// text is without those around it.
#[inline(always)]
pub(super) fn trimmed(file: &[u8], start: usize, len: usize) -> (usize, usize) {
    let text = &file[start..start + len];
    let is_bare = |end: Option<&u8>| end.is_none_or(|byte| !is_space(byte));
    if is_bare(text.first()) && is_bare(text.last()) {
        return (0, len);
    }
    let before = text.iter().take_while(|byte| is_space(byte)).count();
    let after = text[before..].iter().rev();
    (
        before,
        len - before - after.take_while(|byte| is_space(byte)).count(),
    )
}

/// Add what `raw` says to `beside`, and give where it is there. `trims` says that spaces
/// around it are no part of it. None for a text that takes more than this to read.
pub(super) fn decoded(raw: &[u8], trims: bool, beside: &mut Vec<u8>) -> Option<Span> {
    let start = beside.len();
    let text = push_decoded(raw, beside).map(|()| &beside[start..]);
    let escape = |text: &[u8]| (0..text.len()).any(|at| is_escape(&text[at..]));
    let Some(text) = text.filter(|text| !escape(text)) else {
        beside.truncate(start);
        return None;
    };
    let (before, len) = match trims {
        true => trimmed(text, 0, text.len()),
        false => (0, text.len()),
    };
    Some(Span::beside(start + before, len))
}

fn push_decoded(raw: &[u8], to: &mut Vec<u8>) -> Option<()> {
    let is_text = |byte: &u8| *byte >= b' ' || matches!(byte, b'\t' | b'\n');
    let mut rest = raw;
    while let Some(at) = rest.iter().position(|byte| *byte == b'&') {
        let (text, reference) = rest.split_at(at);
        to.extend_from_slice(text);
        let end = reference.iter().take(12).position(|byte| *byte == b';')?;
        let character = match &reference[1..end] {
            b"amp" => '&',
            b"lt" => '<',
            b"gt" => '>',
            b"quot" => '"',
            b"apos" => '\'',
            [b'#', number @ ..] => character(number)?,
            _ => return None,
        };
        to.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
        rest = &reference[end + 1..];
    }
    to.extend_from_slice(rest);
    raw.iter().all(is_text).then_some(())
}

/// The character with a number, of those that can stand in a text themselves.
fn character(number: &[u8]) -> Option<char> {
    let (digits, radix, most) = match number {
        [b'x', digits @ ..] => (digits, 16, 6),
        digits => (digits, 10, 7),
    };
    let known = (1..=most).contains(&digits.len()) && digits.iter().all(u8::is_ascii_hexdigit);
    let digits = std::str::from_utf8(digits).ok().filter(|_| known)?;
    let character = char::from_u32(u32::from_str_radix(digits, radix).ok()?)?;
    (character >= ' ' || matches!(character, '\t' | '\n')).then_some(character)
}

/// Where the element ends that has the texts from byte `at` on, up to `closing`, which is its
/// end tag. None unless nothing in it can hide where it ends.
pub(super) fn element_end(file: &[u8], at: usize, closing: &[u8]) -> Option<usize> {
    let mut next = at;
    loop {
        let start = next + file[next..].iter().position(|byte| *byte == b'<')?;
        if file[start..].starts_with(closing) {
            return Some(start);
        }
        let rest = &file[start + 1..];
        let end = rest.iter().position(|byte| matches!(byte, b'<' | b'>'))?;
        let tag = &rest[..end];
        let quotes = tag.iter().filter(|byte| **byte == b'"').count();
        if rest[end] != b'>'
            || matches!(tag.first(), None | Some(b'!' | b'?'))
            || quotes % 2 != 0
            || tag.contains(&b'\'')
            || tag.contains(&0)
        {
            return None;
        }
        next = start + 1 + end + 1;
    }
}

/// What an XML file has up to its first element with some name.
pub(super) enum Start {
    /// The element starts, and its content is from this byte on.
    Open(usize),
    /// The element is empty, and the file goes on at this byte.
    Empty(usize),
}

/// Go through the start of `file` up to its first element `name`. Nothing stands there but
/// other elements, which `check` looks at, and what says that the file is UTF-8.
pub(super) fn start_of(
    file: &[u8],
    name: &str,
    mut check: impl FnMut(&BytesStart<'_>) -> Read<()>,
) -> Read<Start> {
    let mut reader = quick_xml::Reader::from_reader(file);
    loop {
        let event = reader.read_event().map_err(|_| GiveUp)?;
        let at = || usize::try_from(reader.buffer_position()).map_err(|_| GiveUp);
        match event {
            Event::Start(element) if element.name().as_ref() == name => {
                return Ok(Start::Open(at()?));
            }
            Event::Empty(element) if element.name().as_ref() == name => {
                return Ok(Start::Empty(at()?));
            }
            Event::Start(element) | Event::Empty(element) => {
                // Calamine looks for the name without what stands before a colon.
                if element.local_name().as_ref() == name {
                    return Err(GiveUp);
                }
                check(&element)?;
            }
            Event::End(_) => {}
            Event::Decl(declared) => match declared.encoding() {
                None => {}
                Some(Ok(encoding)) if encoding.eq_ignore_ascii_case("utf-8") => {}
                _ => return Err(GiveUp),
            },
            Event::Text(text) if text.as_ref().trim().is_empty() => {}
            _ => return Err(GiveUp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::scan::PADDING;
    use super::*;

    fn file(text: &str) -> Vec<u8> {
        let mut file = text.as_bytes().to_vec();
        file.resize(text.len() + PADDING, 0);
        file
    }

    #[test]
    fn a_text_ends_at_the_next_tag_and_says_whether_it_is_plain() {
        let long = "a text of more than sixteen bytes, ünd _more_ of it";
        for before in ["", long] {
            for (text, plain) in [
                ("", true),
                ("a_b", true),
                ("line\nand\ttab", true),
                ("é", true),
                ("_x00g0_", true),
                ("a &amp; b", false),
                ("_x0041_", false),
                ("a\rb", false),
                ("a > b", false),
                ("\u{1}", false),
            ] {
                let text = format!("{before}{text}");
                let raw = raw_text(&file(&format!("{text}</t>")), 0).unwrap();
                assert_eq!((raw.end, raw.plain), (text.len(), plain), "{text:?}");
            }
        }
        assert!(raw_text(&file("no end"), 0).is_err());
        assert!(raw_text(&file(""), 0).is_err());
    }

    #[test]
    fn an_element_ends_where_nothing_hides_it() {
        let end = |text: &str| element_end(&file(text), 0, b"</si>");
        assert_eq!(end("<t>a</t></si><si>"), Some(8));
        assert_eq!(end("</si>"), Some(0));
        assert_eq!(
            end("<r><rPr><b/><sz val=\"11\"/></rPr><t>a</t></r></si>"),
            Some(44)
        );
        for hidden in [
            "<t>a</t>",
            "<!-- </si> --></si>",
            "<![CDATA[</si>]]></si>",
            "<t a=\"</si>\">",
            "<t a='</si>'>b</t></si>",
            "<t a='\"'>b</t></si>",
            "<?a?></si>",
        ] {
            assert_eq!(end(hidden), None, "{hidden}");
        }
    }

    #[test]
    fn the_start_of_a_file_has_nothing_unusual() {
        let no_check = |element: &BytesStart<'_>| match element.name().as_ref() {
            "wrong" => Err(GiveUp),
            _ => Ok(()),
        };
        let at = |text: &str| match start_of(text.as_bytes(), "rows", no_check) {
            Ok(Start::Open(at)) => Some((at, false)),
            Ok(Start::Empty(at)) => Some((at, true)),
            Err(GiveUp) => None,
        };
        assert_eq!(at("<a><rows>"), Some((9, false)));
        assert_eq!(at("<a><b c=\"1\"/><rows/></a>"), Some((20, true)));
        let declared = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n<rows>";
        assert_eq!(at(declared), Some((declared.len(), false)));
        for unusual in [
            "",
            "<a></a>",
            "<a>text<rows>",
            "<a><!-- <rows> --><rows>",
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?><rows>",
            "<?xml version=\"1.0\" encoding=\"latin1\"?><rows>",
            "<!DOCTYPE a><rows>",
            "<a></b><rows>",
            "<a><x:rows><rows>",
            "<a><wrong/><rows>",
        ] {
            assert_eq!(at(unusual), None, "{unusual}");
        }
    }
}
