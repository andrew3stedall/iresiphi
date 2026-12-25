//! Write rows as the lines of a CSV file, straight from the columns they stand in. The
//! lines are those that writing one value after another gives: `\N` for a missing value, a
//! second backslash before a text that starts with one, and quotes only where the text
//! needs them.
pub(crate) use super::sizes::NULL_SIZE;
use super::sizes::{digits, kind_size, text_size};
use super::{Cell, Cells, Coefficients, Decimals, Nulls, PADDING, Scales, Vector, View};
use crate::admission::string_size;
use crate::bundle::push_csv_text;
use crate::scalar::Decimal;
use std::borrow::Cow;

/// Rows prepared together. Their values then fit in the cache of a processor.
const BLOCK_ROWS: usize = 1024;

/// The size that `rows` maps with the fields `names` have in JSON, without their values.
pub(crate) fn maps_size<'n>(names: impl Iterator<Item = &'n str>, rows: usize) -> usize {
    let (mut fields, mut size) = (0usize, 2);
    for name in names {
        fields += 1;
        size += string_size(name) as usize + 1;
    }
    rows * (size + fields.saturating_sub(1))
}

/// Add the first `rows` rows of `columns` to `to`. Gives the size of the values as typed
/// JSON values together.
pub(crate) fn write(columns: &[Vector], rows: usize, to: &mut Vec<u8>) -> usize {
    let mut size = 0;
    // Text that is the same in every row, before the first value that varies and after each.
    let mut before = Vec::new();
    let mut varying: Vec<(&Vector, Vec<u8>)> = Vec::new();
    for (nth, column) in columns.iter().enumerate() {
        let last = nth + 1 == columns.len();
        let end = if last { b'\n' } else { b',' };
        if column.is_one() {
            let same = varying.last_mut().map_or(&mut before, |(_, after)| after);
            push_cell(same, column.cell(0));
            same.push(end);
            size += column.json_size(rows);
        } else {
            varying.push((column, vec![end]));
        }
    }
    let padded = |mut text: Vec<u8>| {
        let len = text.len();
        text.resize(len + PADDING, 0);
        (text, len)
    };
    let before = padded(before);
    let varying: Vec<_> = varying
        .into_iter()
        .map(|(column, after)| (column, padded(after)))
        .collect();
    for first in (0..rows).step_by(BLOCK_ROWS) {
        let rows = BLOCK_ROWS.min(rows - first);
        let columns: Vec<Vector> = varying.iter().map(|(c, _)| c.after(first)).collect();
        let columns = columns.iter().zip(&varying);
        let mut fields: Vec<Field<'_>> = columns
            .map(|(column, (_, (after, len)))| Field::new(column, rows, (after, *len)))
            .collect();
        write_block(&mut fields, rows, (&before.0, before.1), to);
        size += fields
            .iter()
            .map(|field| field.json_size(rows))
            .sum::<usize>();
    }
    size
}

/// Add one value to `to` as the field of a CSV line.
fn push_cell(to: &mut Vec<u8>, value: Cell<'_>) {
    match value {
        Cell::Null => to.extend_from_slice(b"\\N"),
        Cell::Boolean(value) => to.extend_from_slice(if value { b"true" } else { b"false" }),
        Cell::Int64(value) => to.extend_from_slice(value.to_string().as_bytes()),
        Cell::Decimal(value) => to.extend_from_slice(value.to_string().as_bytes()),
        Cell::Date(value) => to.extend_from_slice(&value.text()),
        Cell::String(value) | Cell::Timestamp(value) => push_csv_text(to, value.as_bytes()),
    }
}

/// The values of one column for the rows of a block.
struct Field<'a> {
    values: Values<'a>,
    nulls: Nulls,
    /// What stands after the value in every row, with [`PADDING`] bytes more.
    after: (&'a [u8], usize),
    /// Bytes that the texts take between the quotes of JSON strings. Those of numbers are
    /// added up as they are written.
    text: usize,
    /// The size that a typed value has beside its text.
    kind: usize,
    /// Most bytes the values take in the file.
    most: usize,
}

enum Values<'a> {
    Int64(Cow<'a, [i64]>),
    /// Decimals with this scale.
    Narrow(Cow<'a, [i64]>, usize),
    Decimal(Vec<Decimal>),
    /// Ten bytes for each.
    Date(Vec<[u8; 10]>),
    Boolean(Cow<'a, [bool]>),
    /// Texts that stand in the file as they are, and the buffer with [`PADDING`] bytes more
    /// after the last.
    Text(Cow<'a, [View]>, &'a [u8]),
    /// Texts written for the file, where the first starts and each ends, and a buffer like
    /// that of the others.
    Quoted(Vec<usize>, Vec<u8>),
}

impl<'a> Field<'a> {
    fn new(column: &'a Vector, rows: usize, after: (&'a [u8], usize)) -> Self {
        let nulls = column.nulls(rows);
        let mut text = 0;
        let (values, most) = match &column.column.cells {
            Cells::Int64(_) => {
                let all = column.integers(rows).expect("integers");
                (Values::Int64(all), rows * 20)
            }
            Cells::Boolean(_) => {
                let all = column.booleans(rows).expect("booleans");
                (Values::Boolean(all), rows * 5)
            }
            Cells::Date(_) => {
                let all = column.dates(rows).expect("dates");
                let texts = all.iter().map(|day| day.text()).collect();
                (Values::Date(texts), rows * 10)
            }
            Cells::Decimal(Decimals {
                coefficients: Coefficients::Narrow(all),
                scales: Scales::One(scale),
            }) => {
                let scale = usize::from(*scale);
                let most = rows * (scale.max(19) + 3);
                (Values::Narrow(column.values(rows, all), scale), most)
            }
            Cells::Decimal(_) => {
                let all = column.decimals(rows).expect("decimals");
                // The longest has 39 digits, a sign and a point.
                (Values::Decimal(all), rows * 48)
            }
            Cells::String(texts) | Cells::Timestamp(texts) => {
                let views = column.views(rows, texts);
                let present = |row: &usize| !nulls.as_ref().is_some_and(|nulls| nulls[*row]);
                let is_plain = texts.arena.plain_in_json();
                for row in (0..rows).filter(present) {
                    text += match is_plain {
                        true => views[row].len(),
                        false => text_size(Cell::String(texts.arena.text(views[row]))),
                    };
                }
                if texts.arena.plain_in_csv() {
                    let most = views.iter().map(|view| view.len()).sum::<usize>();
                    (Values::Text(views, texts.arena.padded()), most + rows * 2)
                } else {
                    let mut bytes = Vec::new();
                    let mut ends = Vec::with_capacity(rows + 1);
                    ends.push(0);
                    for row in 0..rows {
                        if present(&row) {
                            push_csv_text(&mut bytes, texts.arena.text(views[row]).as_bytes());
                        }
                        ends.push(bytes.len());
                    }
                    let most = bytes.len() + rows * 2;
                    bytes.resize(bytes.len() + PADDING, 0);
                    (Values::Quoted(ends, bytes), most)
                }
            }
        };
        Self {
            values,
            nulls,
            after,
            text,
            kind: kind_size(&column.column.cells),
            most: most + rows * after.1,
        }
    }

    /// The size of the values as typed JSON values.
    fn json_size(&self, rows: usize) -> usize {
        let missing = self
            .nulls
            .as_ref()
            .map_or(0, |nulls| nulls.iter().filter(|&&null| null).count());
        missing * NULL_SIZE + (rows - missing) * self.kind + self.text
    }
}

/// Copy the `len` bytes at `from` to `to`. For a short text this copies a whole block.
///
/// # Safety
///
/// `from` has `len` bytes to read and [`PADDING`] more, `to` has as many to write, and they
/// do not overlap.
#[inline(always)]
unsafe fn copy(from: *const u8, len: usize, to: *mut u8) {
    const { assert!(PADDING >= 16) };
    // SAFETY: as the caller promised.
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, 16);
        if len > 16 {
            std::ptr::copy_nonoverlapping(from.add(16), to.add(16), len - 16);
        }
    }
}

/// Write the digits of `number`. Gives how many there are.
///
/// # Safety
///
/// `to` has 20 bytes to write.
#[inline(always)]
unsafe fn write_digits(mut number: u64, to: *mut u8) -> usize {
    const PAIRS: [[u8; 2]; 100] = {
        let mut pairs = [[0; 2]; 100];
        let mut at = 0;
        while at < 100 {
            pairs[at] = [b'0' + (at / 10) as u8, b'0' + (at % 10) as u8];
            at += 1;
        }
        pairs
    };
    let len = digits(number);
    let mut end = len;
    // SAFETY: a number of 64 bits has at most 20 digits, and `len` counts these exactly, so
    // every write is within them.
    unsafe {
        while number >= 100 {
            let pair = PAIRS[(number % 100) as usize];
            number /= 100;
            end -= 2;
            to.add(end).cast::<[u8; 2]>().write_unaligned(pair);
        }
        if number >= 10 {
            to.cast::<[u8; 2]>().write_unaligned(PAIRS[number as usize]);
        } else {
            to.write(b'0' + number as u8);
        }
    }
    len
}

/// Write the decimal with this coefficient and scale. Gives how many bytes it takes.
///
/// # Safety
///
/// `to` has `scale.max(19) + 3` bytes to write.
#[inline(always)]
unsafe fn write_decimal(coefficient: i64, scale: usize, to: *mut u8) -> usize {
    let sign = usize::from(coefficient < 0);
    let number = coefficient.unsigned_abs();
    let len = digits(number);
    // SAFETY: the sign, the digits with zeros up to one before the point, and the point.
    unsafe {
        to.write(b'-');
        let to = to.add(sign);
        if scale == 0 {
            return sign + write_digits(number, to);
        }
        let zeros = (scale + 1).saturating_sub(len);
        std::ptr::write_bytes(to, b'0', zeros);
        write_digits(number, to.add(zeros));
        let whole = zeros + len - scale;
        std::ptr::copy(to.add(whole), to.add(whole + 1), scale);
        to.add(whole).write(b'.');
        sign + zeros + len + 1
    }
}

/// Add `rows` rows to `to`: `before` and then each of `fields` with what comes after it.
fn write_block(fields: &mut [Field<'_>], rows: usize, before: (&[u8], usize), to: &mut Vec<u8>) {
    let most: usize = fields.iter().map(|field| field.most).sum();
    // Short texts are copied in whole blocks, which may go past their end.
    to.reserve(most + rows * before.1 + 2 * PADDING);
    let start = to.as_mut_ptr();
    // SAFETY: the space reserved holds the most bytes that every value can take, with what
    // stands around the values, and a block of `PADDING` bytes after the last. `at` only
    // moves past what was written. The texts and `before` and `after` have `PADDING` bytes
    // after them, and none of them is in the space reserved.
    unsafe {
        let mut at = start.add(to.len());
        for row in 0..rows {
            if before.1 > 0 {
                copy(before.0.as_ptr(), before.1, at);
                at = at.add(before.1);
            }
            for field in &mut *fields {
                if field.nulls.as_ref().is_some_and(|nulls| nulls[row]) {
                    at.cast::<[u8; 2]>().write_unaligned(*b"\\N");
                    at = at.add(2);
                } else {
                    match &field.values {
                        Values::Int64(all) => {
                            let value = all[row];
                            let sign = usize::from(value < 0);
                            at.write(b'-');
                            let len = sign + write_digits(value.unsigned_abs(), at.add(sign));
                            field.text += len;
                            at = at.add(len);
                        }
                        Values::Text(views, bytes) => {
                            let view = views[row];
                            let text = &bytes[view.start()..][..view.len() + PADDING];
                            copy(text.as_ptr(), view.len(), at);
                            at = at.add(view.len());
                        }
                        Values::Quoted(ends, bytes) => {
                            let (from, to) = (ends[row], ends[row + 1]);
                            let text = &bytes[from..to + PADDING];
                            copy(text.as_ptr(), to - from, at);
                            at = at.add(to - from);
                        }
                        Values::Narrow(all, scale) => {
                            let len = write_decimal(all[row], *scale, at);
                            field.text += len;
                            at = at.add(len);
                        }
                        Values::Decimal(all) => {
                            let text = all[row].to_string();
                            std::ptr::copy_nonoverlapping(text.as_ptr(), at, text.len());
                            field.text += text.len();
                            at = at.add(text.len());
                        }
                        Values::Date(all) => {
                            at.cast::<[u8; 10]>().write_unaligned(all[row]);
                            field.text += 10;
                            at = at.add(10);
                        }
                        Values::Boolean(all) => {
                            let text: &[u8] = if all[row] { b"true" } else { b"false" };
                            std::ptr::copy_nonoverlapping(text.as_ptr(), at, text.len());
                            field.text += text.len();
                            at = at.add(text.len());
                        }
                    }
                }
                copy(field.after.0.as_ptr(), field.after.1, at);
                at = at.add(field.after.1);
            }
        }
        let len = at.offset_from(start) as usize;
        debug_assert!(len <= to.capacity());
        to.set_len(len);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Building, NOWHERE};
    use super::*;
    use crate::model::Value;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn text(value: &Value) -> String {
        let text = match value {
            Value::Null => return "\\N".into(),
            Value::Boolean { value } => value.to_string(),
            Value::Int64 { value }
            | Value::Decimal { value }
            | Value::Date { value }
            | Value::String { value }
            | Value::Timestamp { value } => value.to_string(),
        };
        match text.strip_prefix('\\') {
            Some(rest) => format!("\\\\{rest}"),
            None => text,
        }
    }

    /// What writing one value after another gives, and the size of the values.
    fn one_by_one(columns: &[Vector], rows: usize) -> (Vec<u8>, usize) {
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::Any(b'\n'))
            .from_writer(Vec::new());
        let mut size = 0;
        for row in 0..rows {
            let values = columns.iter().map(|column| column.cell(row).to_value());
            let values: Vec<Value> = values.collect();
            writer.write_record(values.iter().map(text)).unwrap();
            let named = values.into_iter().enumerate();
            let named: BTreeMap<String, Value> = named
                .map(|(nth, value)| (format!("c{nth}\""), value))
                .collect();
            size += crate::admission::result_row_size(&named);
        }
        (writer.into_inner().unwrap(), size)
    }

    fn column(values: &[Cell<'_>]) -> Vector {
        let mut building = Building::default();
        values
            .iter()
            .try_for_each(|value| building.push(*value))
            .unwrap();
        Vector::of(Arc::new(building.finish()))
    }

    #[test]
    fn a_block_of_rows_is_what_writing_each_value_gives() {
        let decimal = |text: &str| Cell::Decimal(Decimal::parse(text).unwrap());
        let day = |text: &str| Cell::Date(super::super::Day::parse(text.as_bytes()).unwrap());
        let long = "long text ".repeat(9);
        let longest = |coefficient, scale| Cell::Decimal(Decimal { coefficient, scale });
        let kinds: [Vec<Cell<'_>>; 10] = [
            [0, 7, -8, 10, 99, 100, -12345, i64::MAX, i64::MIN]
                .map(Cell::Int64)
                .to_vec(),
            ["0.00", "0.05", "-0.05", "12.34", "-9223372036854775.807"]
                .map(decimal)
                .to_vec(),
            ["0.00", "0.05", "-0.05", "12.34", "99.99"]
                .map(decimal)
                .to_vec(),
            ["1", "-20", "123456789012345678901234567890"]
                .map(decimal)
                .to_vec(),
            vec![
                longest(i128::MIN, 38),
                longest(-1, 38),
                longest(i128::MIN, 0),
            ],
            vec![Cell::Boolean(true), Cell::Boolean(false)],
            ["2024-02-29", "0001-01-01", "9999-12-31"].map(day).to_vec(),
            ["", "a", "sixteen letters.", "Größe", &long]
                .map(Cell::String)
                .to_vec(),
            ["a,b", "say \"hi\"", "line\nend\r", "\\N", "\\", "ü\t", ""]
                .map(Cell::String)
                .to_vec(),
            ["2024-01-01T00:00:00Z"].map(Cell::Timestamp).to_vec(),
        ];
        for rows in [0, 1, 5, 1024, 2500] {
            for missing in [0, 3] {
                let columns: Vec<Vector> = kinds
                    .iter()
                    .enumerate()
                    .map(|(nth, values)| {
                        let values: Vec<_> = (0..rows)
                            .map(|row| match (row + nth) % 7 < missing {
                                true => Cell::Null,
                                false => values[row % values.len()],
                            })
                            .collect();
                        column(&values)
                    })
                    .collect();
                let turned = Arc::new((0..rows as u32).rev().collect::<Vec<_>>());
                let some = |row: u32| if row % 3 == 0 { NOWHERE } else { row };
                let some = Arc::new((0..rows as u32).map(some).collect::<Vec<_>>());
                let read = columns.iter().map(|column| column.pick(&turned));
                let sparse = columns.iter().map(|column| column.pick(&some));
                let one = |value| Vector::one(value).unwrap();
                let same = [
                    one(Cell::String("matched")),
                    one(Cell::Null),
                    one(Cell::String("a,\"b\"")),
                    one(Cell::Int64(-5)),
                    one(Cell::Boolean(true)),
                ];
                let mixed = [&same[..2], &columns[..3], &same[2..], &columns[3..], &same];
                let sets: [Vec<Vector>; 6] = [
                    columns.clone(),
                    read.collect(),
                    sparse.collect(),
                    mixed.concat(),
                    same.to_vec(),
                    vec![same[0].clone(), columns[0].clone()],
                ];
                for columns in &sets {
                    let mut written = b"before\n".to_vec();
                    let values = write(columns, rows, &mut written);
                    let sizes = columns.iter().map(|column| column.json_size(rows));
                    assert_eq!(sizes.sum::<usize>(), values);
                    let names: Vec<_> = (0..columns.len()).map(|nth| format!("c{nth}\"")).collect();
                    let names = maps_size(names.iter().map(String::as_str), rows);
                    let (expected, size) = one_by_one(columns, rows);
                    let expected = [&b"before\n"[..], &expected].concat();
                    assert_eq!(
                        String::from_utf8(written).unwrap(),
                        String::from_utf8(expected).unwrap()
                    );
                    assert_eq!(names + values, size);
                }
            }
        }
    }

    #[test]
    fn a_text_that_its_quotes_make_long_is_written_whole() {
        // Longer than a view can be, once each of its quotes is written twice.
        let quotes = "\"".repeat(9 << 20);
        let column = column(&[Cell::String(&quotes), Cell::String("a,b")]);
        let mut written = Vec::new();
        write(std::slice::from_ref(&column), 2, &mut written);
        assert!(written == one_by_one(&[column], 2).0);
    }

    #[test]
    fn every_power_of_ten_is_written_with_all_its_digits() {
        for power in 0..19 {
            for near in [-1, 0, 1] {
                for number in [10i64.pow(power) + near, -10i64.pow(power) + near] {
                    for scale in [0, 1, 2, 18, 19, 30, 38] {
                        let mut text = [0u8; 48];
                        // SAFETY: the buffer is larger than any decimal.
                        let len = unsafe { write_decimal(number, scale, text.as_mut_ptr()) };
                        let decimal = Decimal {
                            coefficient: number.into(),
                            scale: scale as u8,
                        };
                        let text = std::str::from_utf8(&text[..len]).unwrap();
                        assert_eq!(text, decimal.to_string());
                    }
                }
            }
        }
    }
}
