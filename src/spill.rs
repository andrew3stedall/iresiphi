//! Private, positional format for a temporary target file. The source's
//! projection and constant provenance are shared by every row in the file.
use crate::{
    model::{Row, SourceReference, Value},
    record::{FieldMap, FieldNames},
};
use serde_json::Value as Json;

fn put_len(to: &mut Vec<u8>, len: usize) {
    to.extend_from_slice(&(len as u64).to_le_bytes());
}

fn put_text(to: &mut Vec<u8>, text: &str) {
    put_len(to, text.len());
    to.extend_from_slice(text.as_bytes());
}

fn put_value(to: &mut Vec<u8>, value: &Value) {
    let (tag, text) = match value {
        Value::Null => (0, None),
        Value::Boolean { value: false } => (1, None),
        Value::Boolean { value: true } => (2, None),
        Value::String { value } => (3, Some(value)),
        Value::Int64 { value } => (4, Some(value)),
        Value::Decimal { value } => (5, Some(value)),
        Value::Date { value } => (6, Some(value)),
    };
    to.push(tag);
    if let Some(text) = text {
        put_text(to, text);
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
            to.push(6);
            put_len(to, values.len());
            for (name, value) in values {
                put_text(to, name);
                put_json(to, value);
            }
        }
    }
}

pub(crate) fn encode(to: &mut Vec<u8>, row: &Row, names: &FieldNames) {
    debug_assert!(row.fields.keys().eq(names.iter()));
    debug_assert!(row.raw.keys().eq(names.iter()));
    to.clear();
    put_text(to, &row.reference.location);
    for value in row.fields.values() {
        put_value(to, value);
    }
    for value in row.raw.values() {
        put_json(to, value);
    }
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
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().ok()?)).ok()
    }

    fn text(&mut self) -> Option<&'a str> {
        let len = self.len()?;
        std::str::from_utf8(self.take(len)?).ok()
    }

    fn value(&mut self) -> Option<Value> {
        let tag = self.tag()?;
        match tag {
            0 => return Some(Value::Null),
            1 => return Some(Value::Boolean { value: false }),
            2 => return Some(Value::Boolean { value: true }),
            _ => {}
        }
        let value = self.text()?.to_owned();
        Some(match tag {
            3 => Value::String { value },
            4 => Value::Int64 { value },
            5 => Value::Decimal { value },
            6 => Value::Date { value },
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
            _ => return None,
        })
    }
}

pub(crate) fn decode(bytes: &[u8], names: &FieldNames, shared: &SourceReference) -> Option<Row> {
    let mut reader = Reader(bytes);
    let location = reader.text()?.to_owned();
    let fields = (0..names.len())
        .map(|_| reader.value())
        .collect::<Option<_>>()?;
    let raw = (0..names.len())
        .map(|_| reader.json(0))
        .collect::<Option<_>>()?;
    reader.0.is_empty().then(|| Row {
        fields: FieldMap::from_values(names.clone(), fields),
        reference: SourceReference {
            location,
            ..shared.clone()
        },
        raw: FieldMap::from_values(names.clone(), raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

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
                        value: "🧾\u{1f}\t".into(),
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
        encode(&mut encoded, &row, &names);
        let decoded = decode(&encoded, &names, &reference).unwrap();
        assert_eq!(original, serde_json::to_vec(&decoded).unwrap());
        assert_eq!(original.len(), crate::admission::row_json_size(&row));
        assert!(decode(&encoded[..encoded.len() - 1], &names, &reference).is_none());
    }
}
