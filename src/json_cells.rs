//! JSON written straight into a quoted cell of a CSV file, in which every quote stands twice.
//!
//! The evidence of one line takes kilobytes, nearly all of them texts without anything to
//! escape. So texts are looked through and copied in blocks, and not byte by byte as
//! `serde_json` does it. The JSON is the same.
use crate::json_string::{escape_mask, escaped};
use serde::Serialize;
use serde::ser::{self, Error as _, Serializer};
use serde_json::{Error, Result};
use std::io::Write;

/// The bytes of a text that are looked at together.
const BLOCK: usize = 16;

/// The name that `serde_json` gives to a number and its only field, which has its text.
const NUMBER: &str = "$serde_json::private::Number";

/// Append `value` as a cell. Gives the size of the JSON by itself.
pub(crate) fn push_cell(output: &mut Vec<u8>, value: &impl Serialize) -> Result<usize> {
    let start = output.len();
    output.push(b'"');
    let mut cell = Cell {
        output,
        doubled: 0,
        is_number: false,
    };
    let written = value.serialize(&mut cell);
    let doubled = cell.doubled;
    if let Err(error) = written {
        output.truncate(start);
        return Err(error);
    }
    let size = output.len() - start - 1 - doubled;
    output.push(b'"');
    Ok(size)
}

struct Cell<'o> {
    output: &'o mut Vec<u8>,
    /// How many quotes it has that the JSON by itself does not have.
    doubled: usize,
    /// The next text is that of a number, which stands without quotes.
    is_number: bool,
}

impl Cell<'_> {
    fn string(&mut self, text: &str) {
        self.output.extend_from_slice(b"\"\"");
        self.characters(text);
        self.output.extend_from_slice(b"\"\"");
        self.doubled += 2;
    }

    fn characters(&mut self, text: &str) {
        let mut left = text.as_bytes();
        while !left.is_empty() {
            let (block, len) = match left.first_chunk::<BLOCK>() {
                Some(block) => (*block, BLOCK),
                None => (padded(left), left.len()),
            };
            // A bit for each byte to escape, and one after the last byte.
            let marks = escape_mask(&block) & ((1 << len) - 1) | 1 << len;
            let plain = marks.trailing_zeros() as usize;
            let end = self.output.len() + plain;
            self.output.extend_from_slice(&block);
            self.output.truncate(end);
            left = &left[plain..];
            if let Some((byte, rest)) = left.split_first().filter(|_| plain < len) {
                self.escape(*byte);
                left = rest;
            }
        }
    }

    #[cold]
    fn escape(&mut self, byte: u8) {
        let (escape, len) = escaped(byte);
        self.output.extend_from_slice(&escape[..len]);
        if byte == b'"' {
            self.output.push(b'"');
            self.doubled += 1;
        }
    }

    fn number(&mut self, number: impl std::fmt::Display) -> Result<()> {
        write!(self.output, "{number}").expect("a buffer takes any text");
        Ok(())
    }
}

/// Less than a block of bytes, and zeros after them.
#[inline(always)]
fn padded(bytes: &[u8]) -> [u8; BLOCK] {
    let len = bytes.len();
    // The first and the last bytes, which are partly the same ones.
    let word = if let (Some(first), Some(last)) = (bytes.first_chunk(), bytes.last_chunk()) {
        let last = u128::from(u64::from_le_bytes(*last)) << (8 * (len - 8));
        u128::from(u64::from_le_bytes(*first)) | last
    } else if let (Some(first), Some(last)) = (bytes.first_chunk(), bytes.last_chunk()) {
        let last = u64::from(u32::from_le_bytes(*last)) << (8 * (len - 4));
        u128::from(u64::from(u32::from_le_bytes(*first)) | last)
    } else {
        let next = |word, byte: &u8| word << 8 | u128::from(*byte);
        bytes.iter().rev().fold(0, next)
    };
    word.to_le_bytes()
}

/// The items of an array or the fields of an object.
struct Items<'c, 'o> {
    cell: &'c mut Cell<'o>,
    is_first: bool,
    end: &'static [u8],
}

impl<'c, 'o> Items<'c, 'o> {
    fn new(cell: &'c mut Cell<'o>, start: &[u8], end: &'static [u8]) -> Self {
        cell.output.extend_from_slice(start);
        Self {
            cell,
            is_first: true,
            end,
        }
    }

    /// Those of the only field of an object, the variant of an enum.
    fn of_variant(cell: &'c mut Cell<'o>, variant: &str, start: &[u8], end: &'static [u8]) -> Self {
        cell.output.push(b'{');
        cell.string(variant);
        cell.output.push(b':');
        Self::new(cell, start, end)
    }

    fn next(&mut self) {
        if !self.is_first {
            self.cell.output.push(b',');
        }
        self.is_first = false;
    }

    fn item(&mut self, value: &(impl Serialize + ?Sized)) -> Result<()> {
        self.next();
        value.serialize(&mut *self.cell)
    }

    fn field(&mut self, name: &str, value: &(impl Serialize + ?Sized)) -> Result<()> {
        self.next();
        self.cell.string(name);
        self.cell.output.push(b':');
        value.serialize(&mut *self.cell)
    }

    fn end(self) -> Result<()> {
        self.cell.output.extend_from_slice(self.end);
        Ok(())
    }
}

impl<'c, 'o> Serializer for &'c mut Cell<'o> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Items<'c, 'o>;
    type SerializeTuple = Items<'c, 'o>;
    type SerializeTupleStruct = Items<'c, 'o>;
    type SerializeTupleVariant = Items<'c, 'o>;
    type SerializeMap = Items<'c, 'o>;
    type SerializeStruct = Items<'c, 'o>;
    type SerializeStructVariant = Items<'c, 'o>;

    fn serialize_bool(self, value: bool) -> Result<()> {
        let text: &[u8] = if value { b"true" } else { b"false" };
        self.output.extend_from_slice(text);
        Ok(())
    }
    fn serialize_i8(self, value: i8) -> Result<()> {
        self.number(value)
    }
    fn serialize_i16(self, value: i16) -> Result<()> {
        self.number(value)
    }
    fn serialize_i32(self, value: i32) -> Result<()> {
        self.number(value)
    }
    fn serialize_i64(self, value: i64) -> Result<()> {
        self.number(value)
    }
    fn serialize_u8(self, value: u8) -> Result<()> {
        self.number(value)
    }
    fn serialize_u16(self, value: u16) -> Result<()> {
        self.number(value)
    }
    fn serialize_u32(self, value: u32) -> Result<()> {
        self.number(value)
    }
    fn serialize_u64(self, value: u64) -> Result<()> {
        self.number(value)
    }
    fn serialize_f32(self, value: f32) -> Result<()> {
        self.serialize_f64(value.into())
    }
    fn serialize_f64(self, _: f64) -> Result<()> {
        Err(Error::custom("evidence has no floating-point numbers"))
    }
    fn serialize_char(self, value: char) -> Result<()> {
        self.serialize_str(value.encode_utf8(&mut [0; 4]))
    }
    #[inline]
    fn serialize_str(self, value: &str) -> Result<()> {
        if self.is_number {
            self.output.extend_from_slice(value.as_bytes());
        } else {
            self.string(value);
        }
        Ok(())
    }
    fn serialize_bytes(self, value: &[u8]) -> Result<()> {
        self.collect_seq(value)
    }
    fn serialize_none(self) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<()> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<()> {
        self.output.extend_from_slice(b"null");
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<()> {
        self.serialize_str(variant)
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<()> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<()> {
        let mut fields = Items::new(self, b"{", b"}");
        fields.field(variant, value)?;
        fields.end()
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Items<'c, 'o>> {
        Ok(Items::new(self, b"[", b"]"))
    }
    fn serialize_tuple(self, _: usize) -> Result<Items<'c, 'o>> {
        Ok(Items::new(self, b"[", b"]"))
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Items<'c, 'o>> {
        Ok(Items::new(self, b"[", b"]"))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Items<'c, 'o>> {
        Ok(Items::of_variant(self, variant, b"[", b"]}"))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Items<'c, 'o>> {
        Ok(Items::new(self, b"{", b"}"))
    }
    #[inline]
    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Items<'c, 'o>> {
        if name == NUMBER {
            self.is_number = true;
            return Ok(Items::new(self, b"", b""));
        }
        Ok(Items::new(self, b"{", b"}"))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Items<'c, 'o>> {
        Ok(Items::of_variant(self, variant, b"{", b"}}"))
    }
}

impl ser::SerializeSeq for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.item(value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeTuple for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.item(value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeTupleStruct for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.item(value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeTupleVariant for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.item(value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeMap for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        self.next();
        let start = self.cell.output.len();
        key.serialize(&mut *self.cell)?;
        match self.cell.output.get(start) {
            Some(b'"') => Ok(()),
            _ => Err(Error::custom("key must be a string")),
        }
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.cell.output.push(b':');
        value.serialize(&mut *self.cell)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeStruct for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    #[inline]
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<()> {
        if self.cell.is_number {
            value.serialize(&mut *self.cell)?;
            self.cell.is_number = false;
            return Ok(());
        }
        self.field(name, value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

impl ser::SerializeStructVariant for Items<'_, '_> {
    type Ok = ();
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<()> {
        self.field(name, value)
    }
    fn end(self) -> Result<()> {
        self.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The cell that the text of `serde_json` makes, and the size of that text.
    fn expected(value: &impl Serialize) -> (Vec<u8>, usize) {
        let json = serde_json::to_string(value).unwrap();
        let cell = format!("\"{}\"", json.replace('"', "\"\""));
        (cell.into_bytes(), json.len())
    }

    fn check(value: &impl Serialize) {
        let mut found = b"before".to_vec();
        let size = push_cell(&mut found, value).unwrap();
        let (cell, json) = expected(value);
        assert_eq!(&found[..6], b"before");
        let found = String::from_utf8_lossy(&found[6..]);
        assert_eq!(found, String::from_utf8_lossy(&cell));
        assert_eq!(size, json);
    }

    #[test]
    fn a_text_is_written_as_serde_json_writes_it() {
        // Each byte that has an escape, and others beside them, at every position of texts
        // that end in every position of a block.
        let special = (0..0x22).chain([0x5b, 0x5c, 0x5d, 0x7f]).map(char::from);
        for character in special.chain(['é', '€', '😀']) {
            for len in 0..40 {
                for at in 0..=len {
                    let mut text = "abcdefghijklmnopqrstuvwxyz0123456789ABCD"[..len].to_owned();
                    text.insert(at, character);
                    check(&text);
                    text.insert(at / 2, character);
                    check(&text);
                }
            }
        }
        check(&"");
    }

    #[test]
    fn every_kind_of_value_is_written_as_serde_json_writes_it() {
        #[derive(Serialize)]
        enum Kind {
            Unit,
            One(&'static str),
            Two(i8, Option<char>),
            Named { a: u16, b: Vec<()> },
        }
        #[derive(Serialize)]
        struct Unit;
        #[derive(Serialize)]
        struct Pair(i64, u64);
        #[derive(Serialize)]
        struct Wrapped(BTreeMap<String, Kind>);
        #[derive(Serialize)]
        struct All<'a> {
            json: &'a serde_json::Value,
            numbers: (i16, i32, u8, u32, Pair),
            none: Option<bool>,
            #[serde(skip_serializing_if = "Option::is_none")]
            left_out: Option<bool>,
            unit: Unit,
            wrapped: Wrapped,
        }
        let json = serde_json::from_str(
            r#"{"":[],"a \"b\"":[1,-2.50,1e400,123456789012345678901234567890.10,true,false,null,
                {},{"deep":[[["\\\n"]]]}],"n":0}"#,
        );
        let kinds = [
            Kind::Unit,
            Kind::One("x\"y"),
            Kind::Two(-1, Some('"')),
            Kind::Named {
                a: 65_535,
                b: vec![(), ()],
            },
        ];
        let names = ["unit", "one", "two \"2\"", "named"].map(str::to_owned);
        check(&All {
            json: &json.unwrap(),
            numbers: (-300, i32::MIN, 255, 7, Pair(i64::MIN, u64::MAX)),
            none: None,
            left_out: None,
            unit: Unit,
            wrapped: Wrapped(names.into_iter().zip(kinds).collect()),
        });
        check(&[Some(true), None]);
        check(&serde_json::Value::Null);
    }

    #[test]
    fn nothing_is_left_of_a_value_that_cannot_be_written() {
        let mut output = b"before".to_vec();
        assert!(push_cell(&mut output, &("x", 1.5)).is_err());
        assert!(push_cell(&mut output, &BTreeMap::from([(1, "x")])).is_err());
        assert_eq!(output, b"before");
    }
}
