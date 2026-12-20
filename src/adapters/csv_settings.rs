//! The settings of a CSV binding: how the text is split, where the column names are, and
//! which cells and rows hold nothing.
use super::{
    bindings::setting_byte,
    encodings::{ENCODING, TextEncoding},
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    leave_out::{LEAVE_OUT, LeaveOut},
};
use crate::model::*;

pub(super) const HEADER_ROW: &str = "header_row";

pub(super) const CSV_SETTINGS: &[&str] = &[
    "delimiter",
    "quote",
    "null_tokens",
    HEADER_ROW,
    ENCODING,
    LEAVE_OUT,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

/// How a binding says its file is written: RFC 4180 quoting and LF or CRLF endings,
/// with the column names on one line.
pub(super) struct CsvDialect {
    pub(super) delimiter: u8,
    pub(super) quote: u8,
    /// Cells that mean a missing value, whatever the type of their field.
    pub(super) nulls: Vec<String>,
    /// The line of the file that holds the column names, counted from 1. Nothing above it
    /// is read.
    pub(super) header_row: usize,
    /// Whether the text was turned into UTF-8 to be read, so that its bytes are not those
    /// of the file.
    pub(super) converted: bool,
    pub(super) leave_out: LeaveOut,
}

impl CsvDialect {
    pub(super) fn from_binding(binding: &Binding) -> Result<Self> {
        let delimiter = setting_byte(binding, "delimiter", b',')?;
        let quote = setting_byte(binding, "quote", b'"')?;
        let reserved = [b'\r', b'\n', b'\\'];
        if delimiter == quote || reserved.contains(&delimiter) || reserved.contains(&quote) {
            return Err(err(
                "INVALID_BINDING",
                "CSV delimiter and quote must differ and must not be a line ending or backslash",
            ));
        }
        let not_strings = || err("INVALID_BINDING", "null_tokens must be an array of strings");
        let nulls = match binding.settings.get("null_tokens") {
            None => vec!["\\N".to_owned()],
            Some(serde_json::Value::Array(tokens)) => tokens
                .iter()
                .map(|t| t.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(not_strings)?,
            Some(_) => return Err(not_strings()),
        };
        let header_row = match binding.settings.get(HEADER_ROW) {
            None => 1,
            Some(row) => row
                .as_u64()
                .and_then(|row| usize::try_from(row).ok())
                .filter(|row| *row > 0)
                .ok_or_else(|| {
                    err(
                        "INVALID_BINDING",
                        "header_row must be the line of the column names, counted from 1",
                    )
                })?,
        };
        Ok(Self {
            delimiter,
            quote,
            nulls,
            header_row,
            converted: !TextEncoding::from_binding(binding)?.is_utf8(),
            leave_out: LeaveOut::from_binding(binding)?,
        })
    }
    /// Whether `cell` holds no value. An empty cell does not, except for text: there
    /// it may be a value of its own, so only the binding can say that it is missing.
    pub(super) fn is_missing(&self, cell: &str, field: &Field) -> bool {
        (cell.is_empty() && field.data_type != Type::String) || self.nulls.iter().any(|n| n == cell)
    }
}
