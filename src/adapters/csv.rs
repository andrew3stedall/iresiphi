//! Read CSV files.
use super::{
    budgets::limit,
    check_cancel,
    column_rows::RowSink,
    csv_settings::CsvDialect,
    decode::{CHUNK_ROWS, Decoded, Refused, Shared, Split, decode_records},
    err,
    formats::Formats,
    leave_out::NotRecords,
    values::value_from_text,
};
use crate::model::*;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::atomic::AtomicBool;

/// The fields of one record, unquoted.
pub(super) type CsvRecord<'a> = smallvec::SmallVec<[Cow<'a, str>; 8]>;

/// Strict RFC 4180 record reader. Unlike lenient readers it rejects unterminated or
/// stray quotes, text after a closing quote and bare carriage returns, and it never
/// skips blank lines (they are one-field records, so they fail the width check).
/// Field bytes are bounded while scanning and cancellation is checked between chunks.
pub(super) struct CsvRecords<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
    pub(super) dialect: &'a CsvDialect,
    pub(super) field_bytes: usize,
    pub(super) cancel: &'a AtomicBool,
    pub(super) next_check: usize,
}

impl<'a> CsvRecords<'a> {
    pub(super) fn new(
        bytes: &'a [u8],
        dialect: &'a CsvDialect,
        field_bytes: usize,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            bytes: bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes),
            pos: 0,
            dialect,
            field_bytes,
            cancel,
            next_check: 0,
        }
    }
    pub(super) fn invalid(&self, what: &str) -> Error {
        let text = match self.dialect.converted {
            true => " of its text as UTF-8",
            false => "",
        };
        err("INVALID_CSV", format!("{what} at byte {}{text}", self.pos))
    }
    fn not_utf8(&self) -> Error {
        self.invalid("invalid UTF-8").with_remediation(
            "If the file is in another encoding, name it in its binding, such as encoding \"windows-1252\" or \"utf-16\".",
        )
    }
    pub(super) fn push(&self, field: &mut Vec<u8>, b: u8) -> Result<()> {
        limit(field.len() < self.field_bytes, "CSV field bytes")?;
        field.push(b);
        Ok(())
    }
    /// The header record, in which every name occurs once. The lines above it are text of
    /// any kind, and are not read.
    pub(super) fn header(&mut self) -> Result<CsvRecord<'a>> {
        let headers = self.header_record()?;
        let mut seen = BTreeSet::new();
        if headers.iter().any(|h| !seen.insert(h)) {
            return Err(err("INVALID_CSV", "duplicate header").with_remediation(HEADER_HINT));
        }
        Ok(headers)
    }
    /// The record on the header row, whatever it holds.
    pub(super) fn header_record(&mut self) -> Result<CsvRecord<'a>> {
        let row = self.dialect.header_row;
        for _ in 1..row {
            check_cancel(self.cancel)?;
            let line = self.bytes[self.pos..].iter().position(|b| *b == b'\n');
            self.pos = line.map_or(self.bytes.len(), |end| self.pos + end + 1);
            if self.pos == self.bytes.len() {
                break;
            }
        }
        self.next_record()?.ok_or_else(|| match row {
            1 => err("INVALID_CSV", "CSV header record is required"),
            _ => err(
                "INVALID_CSV",
                format!(
                    "the file ends before line {row}, where header_row says the column names are"
                ),
            ),
        })
    }
    pub(super) fn next_record(&mut self) -> Result<Option<CsvRecord<'a>>> {
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let (delimiter, quote) = (self.dialect.delimiter, self.dialect.quote);
        let mut record = smallvec::SmallVec::new();
        loop {
            let mut field = Vec::new();
            let start = self.pos;
            let mut quoted = false;
            if self.bytes.get(self.pos) == Some(&quote) {
                quoted = true;
                self.pos += 1;
                loop {
                    if self.pos >= self.next_check {
                        check_cancel(self.cancel)?;
                        self.next_check = self.pos + 65536;
                    }
                    match self.bytes.get(self.pos) {
                        None => return Err(self.invalid("unterminated quoted field")),
                        Some(&b) if b == quote => {
                            if self.bytes.get(self.pos + 1) == Some(&quote) {
                                self.push(&mut field, quote)?;
                                self.pos += 2;
                            } else {
                                self.pos += 1;
                                break;
                            }
                        }
                        Some(&b) => {
                            self.push(&mut field, b)?;
                            self.pos += 1;
                        }
                    }
                }
            }
            // After an unquoted run or a closing quote: delimiter, line ending or EOF.
            let (end_of_record, end) = loop {
                if self.pos >= self.next_check {
                    check_cancel(self.cancel)?;
                    self.next_check = self.pos + 65536;
                }
                match self.bytes.get(self.pos) {
                    None => break (true, self.pos),
                    Some(&b) if b == delimiter => {
                        self.pos += 1;
                        break (false, self.pos - 1);
                    }
                    Some(b'\n') => {
                        self.pos += 1;
                        break (true, self.pos - 1);
                    }
                    Some(b'\r') if self.bytes.get(self.pos + 1) == Some(&b'\n') => {
                        self.pos += 2;
                        break (true, self.pos - 2);
                    }
                    Some(b'\r') => return Err(self.invalid("bare carriage return")),
                    Some(_) if quoted => return Err(self.invalid("text after closing quote")),
                    Some(&b) if b == quote => return Err(self.invalid("quote in unquoted field")),
                    Some(_) => {
                        limit(self.pos - start < self.field_bytes, "CSV field bytes")?;
                        self.pos += 1;
                    }
                }
            };
            let field = if quoted {
                Cow::Owned(String::from_utf8(field).map_err(|_| self.not_utf8())?)
            } else {
                Cow::Borrowed(
                    std::str::from_utf8(&self.bytes[start..end]).map_err(|_| self.not_utf8())?,
                )
            };
            record.push(field);
            if end_of_record {
                return Ok(Some(record));
            }
        }
    }
}

/// What to do when the header is not the row that was read as it.
pub(super) const HEADER_HINT: &str = "Read the column by the name the file gives it. If the names are not on the first line, say which line they are on in the binding, such as header_row 4.";

/// The text a cell says. One that starts with two backslashes loses one, so that `\\N`
/// reads as the text `\N` and not as null.
pub(super) fn text_of(cell: &str) -> &str {
    match cell.starts_with("\\\\") {
        true => &cell[1..],
        false => cell,
    }
}

/// Whether a record of a file with `width` columns is one to leave out, counting it if so.
/// A blank line has no cells to tell apart, so each of them is blank.
pub(super) fn is_left_out(left_out: &NotRecords<'_>, record: &CsvRecord<'_>, width: usize) -> bool {
    let blank_line = width > 1 && record.len() == 1 && record[0].is_empty();
    left_out.has(|column| match blank_line {
        true => Some(""),
        false => record.get(column).map(|cell| cell.as_ref()),
    })
}

/// Push the records of a CSV file into `rows`. Returns how many rows were left out.
pub(super) fn read_csv(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    cancel: &AtomicBool,
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<usize> {
    let dialect = CsvDialect::from_binding(binding)?;
    let mut reader = CsvRecords::new(bytes, &dialect, policy.limits.field_bytes, cancel);
    let headers = reader.header()?;
    let formats = Formats::from_binding(source, binding)?;
    let columns: Vec<_> = source
        .projection
        .fields
        .iter()
        .map(|(name, f)| {
            let path = f.path.strip_prefix('/').unwrap_or(&f.path);
            headers
                .iter()
                .position(|h| h == path)
                .map(|i| (name, f, i, formats.of(name)))
                .ok_or_else(|| {
                    let names = headers.iter().map(|h| h.as_ref());
                    super::schemas::missing_column("CSV column", name, path, source, names, policy)
                })
        })
        .collect::<Result<_>>()?;
    let left_out = dialect
        .leave_out
        .locate(|name| headers.iter().position(|h| h == name))?;
    let leave_out = |record: &CsvRecord<'_>| is_left_out(&left_out, record, headers.len());
    let shared = Shared::new(source, reference);
    let decode = |shared: &Shared, number: usize, record: CsvRecord<'_>| -> Result<Decoded> {
        check_cancel(cancel)?;
        if record.len() != headers.len() {
            return Err(err(
                "INVALID_CSV",
                format!(
                    "record {number} has {} fields; header declares {}",
                    record.len(),
                    headers.len()
                ),
            )
            .with_remediation(
                "Correct the row in the file. If it is not a record, such as a total, leave it out in the binding, such as leave_out {\"Invoice\": \"Total\"}.",
            ));
        }
        let mut row = shared.blank();
        let _ = write!(row.reference.location, "record:{number}");
        for (name, field, col, format) in &columns {
            let original = record[*col].as_ref();
            let missing = dialect.is_missing(original, field);
            match value_from_text(
                (!missing).then_some(text_of(original)),
                name,
                field,
                *format,
            ) {
                Ok(value) => row.fields.insert_borrowed(name, value),
                Err(error) => return Ok(Err(Box::new((error, row.reference)))),
            };
            row.raw
                .insert_borrowed(name, serde_json::Value::String(original.into()));
        }
        Ok(Ok(row))
    };
    // One job reads on from the header; several read parts of the file that end
    // with a line ending. A part that reads without error ended between two
    // records, which is where the next one starts.
    let jobs = if split.threads < 2 {
        vec![(reader, 0, None)]
    } else {
        let data = &reader.bytes[reader.pos..];
        csv_parts(data, dialect.quote, cancel)?
            .into_iter()
            .map(|part| {
                let reader = CsvRecords {
                    bytes: &data[part.bytes],
                    pos: 0,
                    dialect: &dialect,
                    field_bytes: policy.limits.field_bytes,
                    cancel,
                    next_check: 0,
                };
                (reader, part.first, Some(part.records))
            })
            .collect()
    };
    decode_records(
        split,
        |submit| jobs.into_iter().try_for_each(submit),
        |(mut reader, first, records): (CsvRecords<'_>, usize, Option<usize>), emit| {
            let shared = shared.copy();
            let mut read = 0;
            while let Some(record) = reader.next_record()? {
                read += 1;
                if !leave_out(&record) {
                    emit(decode(&shared, dialect.header_row + first + read, record)?)?;
                }
            }
            if records.is_some_and(|records| records != read) {
                return Err(reader.invalid("a part of the file did not split into its records"));
            }
            Ok(())
        },
        cancel,
        Refused::End,
        rows,
    )?;
    Ok(left_out.found())
}

/// A run of whole records of a CSV file.
pub(super) struct CsvPart {
    pub(super) bytes: std::ops::Range<usize>,
    /// Position of its first record among all data records, and how many it has.
    pub(super) first: usize,
    pub(super) records: usize,
}

/// Cut `data` into parts of [`CHUNK_ROWS`] records. A line ending outside quotes ends a
/// record; in a file [`CsvRecords`] rejects the parts may be wrong, and reading
/// them fails.
fn csv_parts(data: &[u8], quote: u8, cancel: &AtomicBool) -> Result<Vec<CsvPart>> {
    let mut parts = Vec::new();
    let (mut start, mut first, mut records) = (0, 0, 0);
    let mut quoted = false;
    for (n, block) in data.chunks(1 << 16).enumerate() {
        check_cancel(cancel)?;
        for (i, &b) in block.iter().enumerate() {
            if b == quote {
                quoted = !quoted;
            } else if b == b'\n' && !quoted {
                records += 1;
                if records == CHUNK_ROWS {
                    let end = (n << 16) + i + 1;
                    parts.push(CsvPart {
                        bytes: start..end,
                        first,
                        records,
                    });
                    (start, first, records) = (end, first + records, 0);
                }
            }
        }
    }
    if start < data.len() {
        // The last record may have no line ending.
        records += usize::from(data.last() != Some(&b'\n'));
        parts.push(CsvPart {
            bytes: start..data.len(),
            first,
            records,
        });
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parts_read_the_records_of_one_pass() {
        let dialect = CsvDialect {
            delimiter: b',',
            quote: b'"',
            nulls: Vec::new(),
            header_row: 1,
            converted: false,
            leave_out: Default::default(),
        };
        let cancel = AtomicBool::new(false);
        let records = |bytes: &[u8]| {
            let mut reader = CsvRecords {
                bytes,
                pos: 0,
                dialect: &dialect,
                field_bytes: 100,
                cancel: &cancel,
                next_check: 0,
            };
            std::iter::from_fn(move || reader.next_record().unwrap())
                .map(|record| record.into_iter().map(Cow::into_owned).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        };
        // Quoted line endings and quotes fall on either side of a part's end,
        // and the last record has no line ending of its own.
        let mut data = String::new();
        for i in 0..3 * CHUNK_ROWS + 7 {
            match i % 3 {
                0 => data.push_str(&format!("{i},\"a\nb\r\n\"\"c\"\r\n")),
                1 => data.push_str(&format!("{i},\u{feff}plain\n")),
                _ => data.push_str(&format!("\"{i}\n\",\n")),
            }
        }
        data.push_str("last,\"x\"");
        let parts = csv_parts(data.as_bytes(), b'"', &cancel).unwrap();
        assert_eq!(parts.len(), 4);
        let mut read = Vec::new();
        for part in parts {
            assert_eq!(part.first, read.len());
            let found = records(&data.as_bytes()[part.bytes]);
            assert_eq!(found.len(), part.records);
            read.extend(found);
        }
        assert_eq!(read, records(data.as_bytes()));
    }
}
