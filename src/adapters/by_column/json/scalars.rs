//! The single values of a JSON document: where each stands, what its escapes stand for, and
//! what a field makes of one that is not simply its text.
use super::super::Checked;
use super::super::takes::{Take, boxed};
use super::{Halt, Walked};
use crate::adapters::{err, formats::Format, json::JSON_PATH_HINT, values::misfit};
use crate::columns::Form;
use crate::model::*;

/// Where a value stands in the document being read.
#[derive(Clone, Copy, Default)]
pub(super) struct Found {
    pub(super) kind: Kind,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Found {
    /// Something that has no text of its own.
    pub(super) fn of(kind: Kind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    /// Where the value ends, its closing quote included.
    pub(super) fn after(self) -> usize {
        self.end + usize::from(matches!(self.kind, Kind::Text | Kind::Escaped))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Kind {
    /// The pointer names nothing: a key or an element is missing, or something around it is
    /// `null`.
    #[default]
    Absent,
    Null,
    Text,
    /// A string with escapes.
    Escaped,
    Number,
    True,
    False,
    /// An object or an array.
    Composite,
    /// The pointer goes on into a value that has nothing inside.
    IntoScalar,
    /// This step of the pointer goes into an array, but is no index.
    IntoArray(u32),
}

/// `true`, `false` or `null` at `at`.
#[inline]
pub(super) fn word(text: &[u8], at: usize) -> Walked<Found> {
    let found = |kind, len| Found {
        kind,
        start: at,
        end: at + len,
    };
    match &text[at..at + 5] {
        [b'n', b'u', b'l', b'l', _] => Ok(found(Kind::Null, 4)),
        [b't', b'r', b'u', b'e', _] => Ok(found(Kind::True, 4)),
        b"false" => Ok(found(Kind::False, 5)),
        _ => Err(Halt::Invalid),
    }
}

/// The character that the escape after the backslash before `at` stands for, and where the
/// escape ends.
#[cold]
pub(super) fn escape(text: &[u8], at: usize) -> Walked<(char, usize)> {
    let hex = |at: usize| -> Walked<u32> {
        text[at..at + 4].iter().try_fold(0, |code, &byte| {
            let digit = char::from(byte).to_digit(16).ok_or(Halt::Invalid)?;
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
                return Err(Halt::Invalid);
            }
            let code = 0x10000 + ((first - 0xd800) << 10 | (second - 0xdc00));
            let found = char::from_u32(code).ok_or(Halt::Invalid)?;
            return Ok((found, at + 11));
        }
        _ => return Err(Halt::Invalid),
    };
    Ok((found, at + 1))
}

/// Add the string between `start` and `end` to `to`, without its escapes.
pub(super) fn unescape(text: &[u8], start: usize, end: usize, to: &mut Vec<u8>) -> Walked<()> {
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

impl Take<'_> {
    /// Add the value of a JSON number.
    #[inline]
    pub(super) fn number(&mut self, text: &[u8]) -> Checked<()> {
        // Digits alone can be a date in a declared format. A declared number format says
        // nothing about the numbers of JSON itself.
        if !matches!(self.format, Format::Date(_)) && self.filling.push_number(text).is_some() {
            return Ok(());
        }
        self.other_number(text)
    }

    /// [`Take::number`] for one that the column does not know as it is written, or that is no
    /// value of the field.
    #[cold]
    fn other_number(&mut self, text: &[u8]) -> Checked<()> {
        let text = std::str::from_utf8(text).expect("a number is ASCII");
        // This writes an exponent in one way.
        let number: serde_json::Number = text.parse().expect("the number is checked");
        let text = number.as_str();
        let is_number = matches!(self.field.data_type, Type::Int64 | Type::Decimal);
        let format = match self.format {
            _ if is_number => Format::Plain,
            format @ Format::Date(_) => format,
            _ => return Err(self.unlike("a JSON number", text)),
        };
        self.written(text, text, format, Form::Number)
    }

    /// Add a value that is no text and no number.
    pub(super) fn other(&mut self, kind: Kind) -> Checked<()> {
        let is_true = kind == Kind::True;
        match kind {
            Kind::True | Kind::False => match self.filling.push_boolean(is_true) {
                Some(()) => Ok(()),
                None => Err(self.unlike("a JSON true or false", &is_true.to_string())),
            },
            Kind::Absent | Kind::Null if self.field.nullable => {
                self.filling.push_missing(None);
                Ok(())
            }
            _ => Err(self.nothing(kind)),
        }
    }

    #[cold]
    fn unlike(&self, stored: &str, found: &str) -> Box<Error> {
        boxed(misfit(self.name, self.field, stored, found))
    }

    /// Why there is no value where there has to be one.
    #[cold]
    fn nothing(&self, kind: Kind) -> Box<Error> {
        let (name, path) = (self.name, &self.field.path);
        boxed(match kind {
            // A pointer that names nothing is told apart from a `null`: the first is usually
            // a renamed or moved key, which only the recipe can repair.
            Kind::Absent if self.field.header => err(
                "INVALID_PROJECTION",
                format!("declared JSON field {path} is not present in the source"),
            )
            .with_remediation(JSON_PATH_HINT),
            Kind::Absent => err(
                "NULL_REQUIRED",
                format!(
                    "field {name}: the record has nothing at {path}, and the field is not nullable"
                ),
            )
            .with_remediation(JSON_PATH_HINT)
            .with_loosening("Declare the field nullable."),
            Kind::Null => err(
                "NULL_REQUIRED",
                format!("field {name}: the value at {path} is null, and the field is not nullable"),
            )
            .with_remediation("Supply the value in the file.")
            .with_loosening("Declare the field nullable."),
            Kind::Composite => return self.unlike("an object or array", "<object or array>"),
            _ => err(
                "INVALID_VALUE",
                format!("field {name}: {}", astray(path, kind)),
            ),
        })
    }
}

/// Why `pointer` leads to nothing in a document, where the walk along it ended as `kind` says.
pub(super) fn astray(pointer: &str, kind: Kind) -> String {
    match kind {
        Kind::IntoArray(step) => {
            let steps = crate::adapters::json::json_pointer_tokens(pointer);
            let step = &steps.expect("the pointer is checked")[step as usize];
            format!("{pointer} indexes an array with {step:?}")
        }
        _ => format!("{pointer} descends into a JSON scalar"),
    }
}
