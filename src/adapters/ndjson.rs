//! Read NDJSON files, which hold one JSON value on each line.
//!
//! The lines become the elements of a JSON array, and the JSON reader reads that.
use super::{
    check_cancel, err,
    json::{mark_length, string_stop},
};
use crate::model::*;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The bytes of a file, which others may hold too.
struct Shared(Arc<Vec<u8>>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The JSON document a file of `binding` holds: its bytes without a byte order mark, which
/// are not copied, or for NDJSON an array of its lines.
pub(super) fn json_document(
    binding: &Binding,
    bytes: Arc<Vec<u8>>,
    cancel: &AtomicBool,
) -> Result<Bytes> {
    let mark = mark_length(&bytes);
    match binding.adapter {
        Adapter::Ndjson => array_of_lines(&bytes[mark..], cancel).map(Bytes::from),
        _ => Ok(Bytes::from_owner(Shared(bytes)).slice(mark..)),
    }
}

/// The lines of `file` as one JSON array. Each stays on its own line there, so that an
/// error of the JSON reader names the line of the file. Blank lines may only end the
/// file: skipping one elsewhere would hide a record that was lost.
pub(super) fn array_of_lines(file: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>> {
    const CHECK_EVERY: usize = 1024;
    let lines = file.trim_ascii_end();
    let mut array = Vec::with_capacity(lines.len() + lines.len() / 32 + 2);
    array.push(b'[');
    if !lines.is_empty() {
        for (i, line) in lines.split(|b| *b == b'\n').enumerate() {
            if i % CHECK_EVERY == 0 {
                check_cancel(cancel)?;
            }
            if i > 0 {
                array.extend_from_slice(b",\n");
            }
            let problem = if line.trim_ascii().is_empty() {
                "is blank"
            } else if !holds_one_value(line) {
                "does not hold one complete JSON value"
            } else {
                array.extend_from_slice(line);
                continue;
            };
            return Err(
                err("INVALID_JSON", format!("line {} {problem}", i + 1)).with_remediation(
                    "Write each record as one JSON value on a line of its own. If the file is a single JSON document, read it as json.",
                ),
            );
        }
    }
    array.push(b']');
    Ok(array)
}

/// Whether the brackets and strings opened on `line` close on it, and nothing follows.
/// The JSON reader finds whatever else is wrong with the value, but it would join a
/// value that is split over lines, and take `1, 2` as two records.
fn holds_one_value(line: &[u8]) -> bool {
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(byte) = line.get(i) {
        match byte {
            b'"' => {
                i = string_stop(line, i + 1);
                while line.get(i) == Some(&b'\\') {
                    i = string_stop(line, i + 2);
                }
                if i >= line.len() {
                    return false;
                }
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth > 1 => depth -= 1,
            b'}' | b']' => return depth == 1 && line[i + 1..].trim_ascii().is_empty(),
            b',' if depth == 0 => return false,
            _ => {}
        }
        i += 1;
    }
    depth == 0
}

/// `source` as the JSON reader reads it from an array of lines. Without an `array` a
/// field is read from the key that its path names, as a CSV field is from its column.
pub(super) fn source_of_lines(source: &Source) -> Result<Source> {
    let mut source = source.clone();
    let projection = &mut source.projection;
    if let Some(array) = projection
        .array
        .as_deref()
        .filter(|array| !array.is_empty())
    {
        return Err(err(
            "INVALID_PROJECTION",
            format!("the rows of an NDJSON file are its lines, so there is no array at {array:?}"),
        )
        .with_remediation("Leave array out of the source. With nested, start from \"\"."));
    }
    if let Some((name, _)) = projection.fields.iter().find(|(_, field)| field.header) {
        return Err(err(
            "INVALID_PROJECTION",
            format!(
                "field {name} is a header field, and nothing surrounds the lines of an NDJSON file"
            ),
        ));
    }
    if projection.array.is_none() {
        projection.array = Some(String::new());
        for field in projection.fields.values_mut() {
            if !field.path.is_empty() && !field.path.starts_with('/') {
                field.path = format!("/{}", field.path.replace('~', "~0").replace('/', "~1"));
            }
        }
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn array(file: &str) -> Result<String> {
        let array = array_of_lines(file.as_bytes(), &AtomicBool::new(false))?;
        Ok(String::from_utf8(array).unwrap())
    }

    #[test]
    fn a_byte_order_mark_is_left_out_without_a_copy_of_the_file() {
        let binding: Binding =
            serde_json::from_value(serde_json::json!({"adapter": "json", "path": "a.json"}))
                .unwrap();
        for (file, mark) in [("\u{feff}[]", 3), ("[]", 0)] {
            let bytes = Arc::new(file.as_bytes().to_vec());
            let document = json_document(&binding, bytes.clone(), &AtomicBool::new(false)).unwrap();
            assert_eq!(&document[..], b"[]");
            assert_eq!(document.as_ptr(), bytes[mark..].as_ptr());
        }
    }

    #[test]
    fn lines_become_elements_on_their_own_lines() {
        for (file, document) in [
            ("", "[]"),
            ("\n \r\n", "[]"),
            ("{}", "[{}]"),
            ("{}\n", "[{}]"),
            ("{\"a\":[1,2]}\n5\n", "[{\"a\":[1,2]},\n5]"),
            ("{}\r\n{}\r\n\r\n", "[{}\r,\n{}]"),
            (r#""a,]\"\\""#, r#"["a,]\"\\"]"#),
        ] {
            assert_eq!(array(file).unwrap(), document, "{file:?}");
        }
    }

    #[test]
    fn a_line_that_is_not_one_value_is_refused() {
        for (file, message) in [
            ("{}\n\n{}", "line 2 is blank"),
            ("\n{}", "line 1 is blank"),
            ("{\"a\":1\n,\"b\":2}", "line 1 does not hold"),
            ("{}\n[1\n2]", "line 2 does not hold"),
            ("{}\n{},{}", "line 2 does not hold"),
            ("{}\n{} {}", "line 2 does not hold"),
            ("1, 2", "line 1 does not hold"),
            ("]", "line 1 does not hold"),
            ("{}]\n[{}", "line 1 does not hold"),
            ("\"a\nb\"", "line 1 does not hold"),
            ("\"a\\", "line 1 does not hold"),
        ] {
            let error = array(file).unwrap_err();
            assert_eq!(error.code, "INVALID_JSON", "{file:?}");
            assert!(
                error.message.starts_with(message),
                "{file:?}: {}",
                error.message
            );
        }
    }
}
