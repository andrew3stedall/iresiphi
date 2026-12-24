//! Private, positional format for a temporary target file, and for the key records a
//! run holds in memory. The source's projection and constant provenance are shared by
//! every row of either.
use crate::{
    model::{Row, SourceReference, ValueRef},
    record::{FieldMap, FieldNames},
};
use serde_json::Value as Json;

/// Fields needed by a calculation, in the order they are stored in each row.
pub(crate) struct Projection {
    names: FieldNames,
    selected: Vec<bool>,
}

impl Projection {
    pub(crate) fn new(names: &FieldNames, mut needed: impl FnMut(&str) -> bool) -> Self {
        let selected: Vec<bool> = names.iter().map(|name| needed(name)).collect();
        let names = names
            .iter()
            .zip(&selected)
            .filter(|(_, selected)| **selected)
            .map(|(name, _)| name.clone())
            .collect();
        Self {
            names: std::sync::Arc::new(names),
            selected,
        }
    }
}

fn put_len(to: &mut Vec<u8>, len: usize) {
    // Most projected values and locations fit in one byte of length.
    let short = len.min(u8::MAX as usize) as u8;
    to.push(short);
    if short == u8::MAX {
        to.extend_from_slice(&(len as u64).to_le_bytes());
    }
}

fn put_text(to: &mut Vec<u8>, text: &str) {
    put_len(to, text.len());
    to.extend_from_slice(text.as_bytes());
}

fn put_value(to: &mut Vec<u8>, value: ValueRef<'_>) {
    let (tag, text) = match value {
        ValueRef::Null => (0, None),
        ValueRef::Boolean(false) => (1, None),
        ValueRef::Boolean(true) => (2, None),
        ValueRef::String(text) => (3, Some(text)),
        ValueRef::Int64(text) => (4, Some(text)),
        ValueRef::Decimal(text) => (5, Some(text)),
        ValueRef::Date(text) => (6, Some(text)),
        ValueRef::Timestamp(text) => (7, Some(text)),
    };
    to.push(tag);
    if let Some(text) = text {
        put_text(to, text);
    }
}

/// An original workbook text cell has seven public fields. Three vary,
/// and the workbook date system fits in the tag following the cell tag.
struct TextCell<'a> {
    location: &'a str,
    text: &'a str,
    date_system: &'a str,
}

impl<'a> TextCell<'a> {
    fn from_json(fields: &'a serde_json::Map<String, Json>) -> Option<Self> {
        if fields.len() != 7
            || fields.get("cell_type")?.as_str()? != "string"
            || !["conversion", "formula", "quantization"]
                .iter()
                .all(|key| fields.get(*key).is_some_and(Json::is_null))
        {
            return None;
        }
        let date_system = fields.get("date_system")?.as_str()?;
        if !matches!(date_system, "1900" | "1904") {
            return None;
        }
        Some(Self {
            location: fields.get("cell")?.as_str()?,
            text: fields.get("observed")?.as_str()?,
            date_system,
        })
    }

    fn encode(&self, to: &mut Vec<u8>) {
        to.push(7);
        to.push(u8::from(self.date_system == "1904"));
        put_text(to, self.location);
        put_text(to, self.text);
    }

    /// JSON size of a text cell's observation apart from its two strings.
    /// Both supported date systems have the same length.
    const FIXED_SIZE: u128 = br#"{"cell":,"cell_type":"string","conversion":null,"date_system":"1900","formula":null,"observed":,"quantization":null}"#.len() as u128;

    fn into_json(self) -> Json {
        serde_json::json!({
            "cell": self.location,
            "cell_type": "string",
            "conversion": null,
            "date_system": self.date_system,
            "formula": null,
            "observed": self.text,
            "quantization": null,
        })
    }
}

fn put_json(to: &mut Vec<u8>, value: &Json) {
    match value {
        Json::Null => to.push(0),
        Json::Bool(false) => to.push(1),
        Json::Bool(true) => to.push(2),
        Json::String(text) => {
            to.push(3);
            put_text(to, text);
        }
        Json::Number(number) => {
            to.push(4);
            put_text(to, number.as_str());
        }
        Json::Array(values) => {
            to.push(5);
            put_len(to, values.len());
            for value in values {
                put_json(to, value);
            }
        }
        Json::Object(values) => {
            if let Some(cell) = TextCell::from_json(values) {
                cell.encode(to);
                return;
            }
            to.push(6);
            put_len(to, values.len());
            for (name, value) in values {
                put_text(to, name);
                put_json(to, value);
            }
        }
    }
}

/// The decimal digits of `n`, written at the end of `buffer`.
pub(crate) fn decimal_digits(mut n: u32, buffer: &mut [u8; 10]) -> &str {
    let mut start = buffer.len();
    loop {
        start -= 1;
        buffer[start] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buffer[start..]).expect("ASCII digits")
}

/// Append one record to a buffer, which may already hold earlier records.
fn encode_fields(to: &mut Vec<u8>, row: &Row) {
    put_text(to, &row.reference.location);
    for value in row.fields.values() {
        put_value(to, value.into());
    }
}

pub(crate) fn encode(to: &mut Vec<u8>, row: &Row) {
    debug_assert!(row.fields.keys().eq(row.raw.keys()));
    let start = to.len();
    encode_fields(to, row);
    for value in row.raw.values() {
        put_json(to, value);
    }
    let checksum = crc32fast::hash(&to[start..]);
    to.extend_from_slice(&checksum.to_le_bytes());
}

/// Encode text cells straight into a file-bound record, retaining the size
/// of the public JSON observation for admission accounting.
///
/// Each cell is given as the start of its address up to the row number
/// (`Sheet!B`), that text's size as a JSON string, and the cell's text. The
/// row number is shared by every cell and never needs escaping.
pub(crate) fn encode_xlsx_text<'a>(
    row: &Row,
    date_system: &str,
    row_number: u32,
    cells: impl Iterator<Item = (&'a str, u128, &'a str)>,
) -> (Vec<u8>, usize) {
    use crate::admission::{row_json_size_with_originals, string_size};
    let mut encoded = Vec::with_capacity(48 * row.fields.len());
    encode_fields(&mut encoded, row);
    let mut digits = [0u8; 10];
    let digits = decimal_digits(row_number, &mut digits);
    let date_system = u8::from(date_system == "1904");
    let mut raw_size = 2 + row.fields.len().saturating_sub(1) as u128;
    for (name, (prefix, prefix_size, text)) in row.fields.keys().zip(cells) {
        // As `TextCell::encode` writes the cell `{prefix}{digits}`.
        encoded.push(7);
        encoded.push(date_system);
        put_len(&mut encoded, prefix.len() + digits.len());
        encoded.extend_from_slice(prefix.as_bytes());
        encoded.extend_from_slice(digits.as_bytes());
        put_text(&mut encoded, text);
        raw_size += string_size(name)
            + 1
            + TextCell::FIXED_SIZE
            + prefix_size
            + digits.len() as u128
            + string_size(text);
    }
    let checksum = crc32fast::hash(&encoded);
    encoded.extend_from_slice(&checksum.to_le_bytes());
    (encoded, row_json_size_with_originals(row, raw_size))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        let (value, remaining) = self.0.split_at_checked(size)?;
        self.0 = remaining;
        Some(value)
    }

    fn tag(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn len(&mut self) -> Option<usize> {
        let short = self.tag()?;
        if short != u8::MAX {
            return Some(short.into());
        }
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().ok()?)).ok()
    }

    fn text(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.text_bytes()?).ok()
    }

    fn text_bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.len()?;
        self.take(len)
    }

    fn skip_value(&mut self) -> Option<()> {
        match self.tag()? {
            0..=2 => {}
            3..=7 => {
                self.text_bytes()?;
            }
            _ => return None,
        }
        Some(())
    }

    fn value(&mut self) -> Option<ValueRef<'a>> {
        Some(match self.tag()? {
            0 => ValueRef::Null,
            1 => ValueRef::Boolean(false),
            2 => ValueRef::Boolean(true),
            3 => ValueRef::String(self.text()?),
            4 => ValueRef::Int64(self.text()?),
            5 => ValueRef::Decimal(self.text()?),
            6 => ValueRef::Date(self.text()?),
            7 => ValueRef::Timestamp(self.text()?),
            _ => return None,
        })
    }

    fn json(&mut self, depth: usize) -> Option<Json> {
        // A projected observation is shallow. Bound recursion if the file changes.
        if depth > 128 {
            return None;
        }
        Some(match self.tag()? {
            0 => Json::Null,
            1 => Json::Bool(false),
            2 => Json::Bool(true),
            3 => Json::String(self.text()?.to_owned()),
            4 => Json::Number(self.text()?.parse().ok()?),
            5 => {
                let len = self.len()?;
                if len > self.0.len() {
                    return None;
                }
                let values = (0..len)
                    .map(|_| self.json(depth + 1))
                    .collect::<Option<_>>()?;
                Json::Array(values)
            }
            6 => {
                let len = self.len()?;
                if len > self.0.len() {
                    return None;
                }
                let mut values = serde_json::Map::new();
                for _ in 0..len {
                    let name = self.text()?.to_owned();
                    if values.insert(name, self.json(depth + 1)?).is_some() {
                        return None;
                    }
                }
                Json::Object(values)
            }
            7 => {
                let date_system = match self.tag()? {
                    0 => "1900",
                    1 => "1904",
                    _ => return None,
                };
                TextCell {
                    location: self.text()?,
                    text: self.text()?,
                    date_system,
                }
                .into_json()
            }
            _ => return None,
        })
    }
}

/// Append the fields of `row` named in `keep`, which is in name order, and its
/// location. The bytes stay in memory, so they carry no checksum.
pub(crate) fn encode_key(to: &mut Vec<u8>, row: &Row, keep: &FieldNames) {
    let mut fields = row.fields.iter();
    let values = keep.iter().map(|name| {
        let value = fields.find(|(held, _)| *held == name);
        let (_, value) = value.expect("a record holds every projected field");
        ValueRef::from(value)
    });
    encode_key_values(to, values, &row.reference.location);
}

/// Append a record of `values` at `location` as [`encode_key`] does.
pub(crate) fn encode_key_values<'a>(
    to: &mut Vec<u8>,
    values: impl Iterator<Item = ValueRef<'a>>,
    location: &str,
) {
    for value in values {
        put_value(to, value);
    }
    put_text(to, location);
}

const KEY_RECORD: &str = "a key record reads as it was written";

/// The values at `positions`, which ascend, of a record [`encode_key`] wrote.
pub(crate) fn key_values_at(
    bytes: &[u8],
    positions: impl IntoIterator<Item = usize>,
) -> impl Iterator<Item = ValueRef<'_>> {
    let mut reader = Reader(bytes);
    let mut last = None;
    let mut next = 0;
    positions.into_iter().map(move |position| {
        if let Some((at, value)) = last
            && at == position
        {
            return value;
        }
        for _ in next..position {
            reader.skip_value().expect(KEY_RECORD);
        }
        let value = reader.value().expect(KEY_RECORD);
        next = position + 1;
        last = Some((position, value));
        value
    })
}

/// The `fields` values of a record [`encode_key`] wrote.
pub(crate) fn key_values(
    bytes: &[u8],
    fields: usize,
) -> impl ExactSizeIterator<Item = ValueRef<'_>> {
    let mut reader = Reader(bytes);
    (0..fields).map(move |_| reader.value().expect(KEY_RECORD))
}

/// The location of a record of `fields` values that [`encode_key`] wrote.
pub(crate) fn key_location(bytes: &[u8], fields: usize) -> &str {
    let mut reader = Reader(bytes);
    for _ in 0..fields {
        reader.skip_value().expect(KEY_RECORD);
    }
    reader.text().expect(KEY_RECORD)
}

pub(crate) fn decode(
    bytes: &[u8],
    names: &FieldNames,
    shared: &SourceReference,
    projection: Option<&Projection>,
) -> Option<Row> {
    // Even projected reads check the original bytes they skip.
    let (bytes, checksum) = bytes.split_last_chunk::<4>()?;
    if crc32fast::hash(bytes) != u32::from_le_bytes(*checksum) {
        return None;
    }
    let mut reader = Reader(bytes);
    let location = reader.text()?.to_owned();
    let (fields, raw) = if let Some(projection) = projection {
        let mut fields = Vec::with_capacity(projection.names.len());
        for &selected in &projection.selected {
            if selected {
                fields.push(reader.value()?.to_value());
            } else {
                reader.skip_value()?;
            }
        }
        // The original observations follow all typed fields. Only evidence
        // reads them, or requires typed fields outside the calculation.
        (
            FieldMap::from_values(projection.names.clone(), fields),
            FieldMap::new(),
        )
    } else {
        let fields = (0..names.len())
            .map(|_| reader.value().map(ValueRef::to_value))
            .collect::<Option<_>>()?;
        let raw = (0..names.len())
            .map(|_| reader.json(0))
            .collect::<Option<_>>()?;
        if !reader.0.is_empty() {
            return None;
        }
        (
            FieldMap::from_values(names.clone(), fields),
            FieldMap::from_values(names.clone(), raw),
        )
    };
    Some(Row {
        fields,
        reference: SourceReference {
            location,
            ..shared.clone()
        },
        raw,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Value;
    use std::sync::Arc;

    #[test]
    fn directly_spilled_workbook_text_matches_the_complete_observation() {
        let names = Arc::new(vec!["title".into()]);
        let location = "Résumé!A2";
        let text = "A\t\"quote\"";
        let mut row = Row {
            fields: FieldMap::from_values(
                names.clone(),
                vec![Value::String { value: text.into() }],
            ),
            raw: FieldMap::new(),
            reference: SourceReference {
                source: "sheet".into(),
                binding: "workbook".into(),
                fingerprint: "abc".into(),
                location: "Résumé!2".into(),
            },
        };
        let prefix = "Résumé!A";
        let prefix_size = crate::admission::string_size(prefix);
        let (encoded, size) =
            encode_xlsx_text(&row, "1900", 2, [(prefix, prefix_size, text)].into_iter());
        row.raw = FieldMap::from_values(
            names.clone(),
            vec![serde_json::json!({
                "cell": location, "cell_type": "string", "conversion": null, "date_system": "1900",
                "formula": null, "observed": text, "quantization": null,
            })],
        );
        let mut complete = Vec::new();
        encode(&mut complete, &row);
        assert_eq!(encoded, complete);
        assert_eq!(size, serde_json::to_vec(&row).unwrap().len());
        assert_eq!(
            decode(&encoded, &names, &row.reference, None).unwrap().raw,
            row.raw
        );
    }

    #[test]
    fn positional_spill_preserves_values_and_the_public_row_size() {
        let names = Arc::new(vec![
            "a\n".into(),
            "b".into(),
            "c".into(),
            "d".into(),
            "e".into(),
            "f".into(),
            "g".into(),
        ]);
        let reference = SourceReference {
            source: "sheet".into(),
            binding: "binding:\\path".into(),
            fingerprint: "abc".into(),
            location: "item \"2\"".into(),
        };
        let row = Row {
            fields: FieldMap::from_values(
                names.clone(),
                vec![
                    Value::Null,
                    Value::Boolean { value: false },
                    Value::Boolean { value: true },
                    Value::String {
                        value: format!("🧾\u{1f}\t{}", "x".repeat(255)).into(),
                    },
                    Value::Int64 {
                        value: "9007199254740993".into(),
                    },
                    Value::Decimal {
                        value: "-0.100".into(),
                    },
                    Value::Date {
                        value: "2026-12-08".into(),
                    },
                ],
            ),
            raw: FieldMap::from_values(
                names.clone(),
                vec![
                    Json::Null,
                    Json::Bool(false),
                    Json::Bool(true),
                    Json::String("🧾\u{1f}\t".into()),
                    serde_json::from_str("99999999999999999999999999999").unwrap(),
                    serde_json::json!([["nested"], false]),
                    serde_json::json!({"b": 2, "a": "first"}),
                ],
            ),
            reference: reference.clone(),
        };
        let original = serde_json::to_vec(&row).unwrap();
        let mut encoded = Vec::new();
        encode(&mut encoded, &row);
        let decoded = decode(&encoded, &names, &reference, None).unwrap();
        assert_eq!(original, serde_json::to_vec(&decoded).unwrap());
        assert_eq!(original.len(), crate::admission::row_json_size(&row));
        assert!(decode(&encoded[..encoded.len() - 1], &names, &reference, None).is_none());

        let projection = Projection::new(&names, |name| matches!(name, "c" | "e" | "g"));
        let projected = decode(&encoded, &names, &reference, Some(&projection)).unwrap();
        assert_eq!(projected.reference, reference);
        assert_eq!(
            projected.fields.iter().collect::<Vec<_>>(),
            row.fields
                .iter()
                .filter(|(name, _)| matches!(name.as_str(), "c" | "e" | "g"))
                .collect::<Vec<_>>()
        );
        assert!(projected.raw.is_empty());

        // Corruption in the raw tail is detected even without decoding it.
        let last_raw_byte = encoded.len() - 5;
        encoded[last_raw_byte] ^= 0x80;
        assert!(decode(&encoded, &names, &reference, Some(&projection)).is_none());
    }
}
