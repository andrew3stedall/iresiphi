//! Read a result directory back into typed rows, and refuse one that is incomplete or
//! whose files do not match its schema.
use crate::{
    bundle::{MANIFEST_FILE, SCHEMA_FILE, bundle_file_name, fail, io_error},
    bundle_columnar::{self, BundleFormat, TableSchema},
    model::{Error, Result, Type, Value},
};
use serde::Deserialize;
use smol_str::SmolStr;
use std::{collections::BTreeMap, fs::File, path::Path};

fn valid_bundle_date(text: &str) -> bool {
    if let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = *text.as_bytes() {
        let digits = [y0, y1, y2, y3, m0, m1, d0, d1].map(|b| b.wrapping_sub(b'0'));
        if digits.iter().all(|&d| d <= 9) {
            let [y0, y1, y2, y3, m0, m1, d0, d1] = digits.map(u32::from);
            let year = y0 * 1000 + y1 * 100 + y2 * 10 + y3;
            return chrono::NaiveDate::from_ymd_opt(year as i32, m0 * 10 + m1, d0 * 10 + d1)
                .is_some();
        }
    }
    // Chrono also accepts dates with variable-width or signed components.
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

type CellResult<T> = std::result::Result<T, &'static str>;

fn bundle_boolean(text: &str) -> CellResult<bool> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("boolean"),
    }
}

fn check_bundle_int(text: &str) -> CellResult<()> {
    text.parse::<i64>().map(|_| ()).map_err(|_| "int64")
}

fn check_bundle_date(text: &str) -> CellResult<()> {
    valid_bundle_date(text).then_some(()).ok_or("date")
}

fn check_bundle_timestamp(text: &str) -> CellResult<()> {
    crate::dates::parse_timestamp_strict(text, crate::model::Phase::Delivery)
        .map(|_| ())
        .map_err(|_| "timestamp")
}

fn check_bundle_decimal(text: &str) -> CellResult<()> {
    crate::scalar::Decimal::validate_fixed_text(text).map_err(|_| "decimal")
}

fn update_bundle_text(
    value: &mut SmolStr,
    text: &str,
    validate: impl FnOnce(&str) -> CellResult<()>,
) -> CellResult<()> {
    // Equal short text already passed validation in this column. For long
    // fields, skip the comparison so a common prefix does not cost a second scan.
    if text.len() <= 16 && value == text {
        return Ok(());
    }
    validate(text)?;
    *value = text.into();
    Ok(())
}

/// Each slot belongs to one physical column of a fixed type. Its value can
/// drive decoding until a null cell or the eager reader takes it out.
fn decode_into(text: &str, data_type: Option<&Type>, slot: &mut Value) -> CellResult<()> {
    let text = match text.as_bytes() {
        [b'\\', b'N'] => {
            *slot = Value::Null;
            return Ok(());
        }
        [b'\\', b'\\', ..] => &text[1..],
        [b'\\', ..] => return Err("undoubled leading backslash"),
        _ => text,
    };
    match slot {
        Value::String { value } => update_bundle_text(value, text, |_| Ok(())),
        Value::Int64 { value } => update_bundle_text(value, text, check_bundle_int),
        Value::Date { value } => update_bundle_text(value, text, check_bundle_date),
        Value::Timestamp { value } => update_bundle_text(value, text, check_bundle_timestamp),
        Value::Decimal { value } => update_bundle_text(value, text, check_bundle_decimal),
        Value::Boolean { value } => {
            *value = bundle_boolean(text)?;
            Ok(())
        }
        Value::Null => {
            *slot = match data_type {
                Some(Type::Boolean) => Value::Boolean {
                    value: bundle_boolean(text)?,
                },
                Some(Type::String) => Value::String { value: text.into() },
                Some(Type::Int64) => {
                    check_bundle_int(text)?;
                    Value::Int64 { value: text.into() }
                }
                Some(Type::Date) => {
                    check_bundle_date(text)?;
                    Value::Date { value: text.into() }
                }
                Some(Type::Timestamp) => {
                    check_bundle_timestamp(text)?;
                    Value::Timestamp { value: text.into() }
                }
                Some(Type::Decimal) => {
                    check_bundle_decimal(text)?;
                    Value::Decimal { value: text.into() }
                }
                None => return Err("non-null value in a column without a declared type"),
            };
            Ok(())
        }
    }
}

#[cold]
fn bundle_cell_error(table: &str, name: &str, row: usize, why: &str) -> Error {
    fail(
        "INVALID_BUNDLE",
        format!("table {table:?}, column {name:?}, row {row}: {why}"),
    )
}

/// The decoded rows of one bundle table, read one CSV record at a time.
struct TableRows<'a> {
    table: &'a str,
    names: &'a [&'a str],
    types: Vec<Option<Type>>,
    reader: csv::Reader<File>,
    record: csv::StringRecord,
    values: Vec<Value>,
    row: usize,
}

impl TableRows<'_> {
    /// Decode the next record into the reused value buffer, in physical column order.
    fn next(&mut self) -> Result<Option<&mut [Value]>> {
        if !self
            .reader
            .read_record(&mut self.record)
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?
        {
            return Ok(None);
        }
        self.row += 1;
        for (index, ((data_type, text), value)) in self
            .types
            .iter()
            .zip(self.record.iter())
            .zip(&mut self.values)
            .enumerate()
        {
            if let Err(why) = decode_into(text, data_type.as_ref(), value) {
                return Err(bundle_cell_error(
                    self.table,
                    self.names[index],
                    self.row,
                    why,
                ));
            }
        }
        Ok(Some(&mut self.values))
    }
}

type VisitRows<'a> = dyn FnOnce(&mut dyn FnMut(&mut [Value]) -> Result<()>) -> Result<()> + 'a;

/// Open each table of a complete bundle in schema order and validate its schema.
fn for_each_table(
    bundle: &Path,
    mut table: impl FnMut(&str, &[&str], Box<VisitRows<'_>>) -> Result<()>,
) -> Result<()> {
    let read = |file: &str| -> Result<serde_json::Value> {
        let bytes = std::fs::read(bundle.join(file)).map_err(io_error)?;
        serde_json::from_slice(&bytes).map_err(|e| fail("INVALID_BUNDLE", e.to_string()))
    };
    if read(MANIFEST_FILE)?.get("complete") != Some(&serde_json::Value::Bool(true)) {
        return Err(fail("INVALID_BUNDLE", "bundle manifest is not complete"));
    }
    let schema = read(SCHEMA_FILE)?;
    let format = if let Some(columnar) = schema.get("columnar") {
        match BundleFormat::deserialize(&columnar["format"]) {
            Ok(format @ (BundleFormat::Arrow | BundleFormat::Parquet)) => format,
            _ => return Err(fail("INVALID_BUNDLE", "invalid columnar table format")),
        }
    } else {
        BundleFormat::Csv
    };
    let layout = if format == BundleFormat::Csv {
        "csv"
    } else {
        "columnar"
    };
    let files = schema[layout]["files"]
        .as_object()
        .ok_or_else(|| fail("INVALID_BUNDLE", "schema lists no files"))?;
    for (name, file) in files {
        let file = file
            .as_str()
            .filter(|f| {
                bundle_file_name(f.as_bytes())
                    && Path::new(f)
                        .extension()
                        .is_some_and(|ext| ext == format.extension())
            })
            .ok_or_else(|| fail("INVALID_BUNDLE", "invalid table file name"))?;
        let columns = schema["tables"][name]["columns"]
            .as_array()
            .ok_or_else(|| fail("INVALID_BUNDLE", format!("no columns for {name}")))?;
        let names: Vec<&str> = columns
            .iter()
            .map(|column| column["name"].as_str().unwrap_or_default())
            .collect();
        if format != BundleFormat::Csv {
            let file = File::open(bundle.join(file)).map_err(io_error)?;
            let typed = TableSchema::new(&schema["tables"][name]["columns"])?;
            table(
                name,
                &names,
                Box::new(move |visit| bundle_columnar::visit(file, format, typed, visit)),
            )?;
            continue;
        }
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_path(bundle.join(file))
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?;
        let headers = reader
            .headers()
            .map_err(|e| fail("INVALID_BUNDLE", e.to_string()))?;
        if !headers
            .iter()
            .map(Some)
            .eq(columns.iter().map(|c| c["name"].as_str()))
        {
            return Err(fail("INVALID_BUNDLE", format!("header mismatch in {name}")));
        }
        let mut rows = TableRows {
            table: name,
            names: &names,
            types: columns
                .iter()
                .map(|column| Type::deserialize(&column["type"]).ok())
                .collect(),
            reader,
            record: csv::StringRecord::new(),
            values: vec![Value::Null; names.len()],
            row: 0,
        };
        table(
            name,
            &names,
            Box::new(move |visit| {
                while let Some(values) = rows.next()? {
                    visit(values)?;
                }
                Ok(())
            }),
        )?;
    }
    Ok(())
}

/// Read a committed bundle back into typed tables using its companion schema.
/// A bundle without a complete-marker manifest is refused.
///
/// The result holds every row of every table, one map per row, so memory grows
/// with the whole bundle. Rust callers that consume rows in order can use
/// [`visit_bundle_rows`] instead, which applies the same validation and holds
/// one row at a time.
pub fn read_bundle(bundle: &Path) -> Result<BTreeMap<String, Vec<BTreeMap<String, Value>>>> {
    let mut tables = BTreeMap::new();
    for_each_table(bundle, |table, names, rows| {
        // Fill each map in key order from the physical row. Repeated names
        // still have every cell validated, and the last value is retained.
        let mut positions = BTreeMap::new();
        for (index, &name) in names.iter().enumerate() {
            positions.insert(name, index);
        }
        let sorted_indexes: Vec<_> = positions.values().copied().collect();
        let empty_row: BTreeMap<_, _> = positions
            .into_keys()
            .map(|name| (name.to_owned(), Value::Null))
            .collect();
        let mut decoded = Vec::new();
        rows(&mut |values| {
            let mut row = empty_row.clone();
            for (value, &index) in row.values_mut().zip(&sorted_indexes) {
                *value = std::mem::replace(&mut values[index], Value::Null);
            }
            decoded.push(row);
            Ok(())
        })?;
        tables.insert(table.to_owned(), decoded);
        Ok(())
    })?;
    Ok(tables)
}

/// Stream a committed bundle's rows to `visit` without collecting them.
///
/// Tables are visited in the order [`read_bundle`] returns them, and rows in
/// physical CSV order. Each call receives the table name, the schema's column
/// names and the row's typed values, both in physical column order, so a
/// repeated column name appears once per column. A table without rows gets no
/// calls. The value slice is reused between calls; clone what you keep.
///
/// Validation is the same as [`read_bundle`]'s, and its errors are the same
/// errors. Rows are delivered as they are read, so rows before a malformed
/// row, header or table have already been visited when the error is returned.
/// An error returned by `visit` stops reading and is returned unchanged.
///
/// Memory holds the schema, one CSV record and one decoded row, independent of
/// the number of rows.
pub fn visit_bundle_rows(
    bundle: &Path,
    mut visit: impl FnMut(&str, &[&str], &[Value]) -> Result<()>,
) -> Result<()> {
    for_each_table(bundle, |table, names, rows| {
        rows(&mut |values| visit(table, names, values))
    })
}
