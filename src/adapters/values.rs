//! Turn the text of a field into a typed value, and say what is wrong with one that
//! does not fit.
use super::{
    err,
    formats::{DATE_FORMAT, Format, NUMBER_FORMAT, TIMESTAMP_FORMAT},
};
use crate::model::*;
use crate::scalar::{ScalarError, has_exponent, plain_text};
use smol_str::ToSmolStr;
use std::borrow::Cow;
use std::collections::BTreeSet;

/// Identity components as plain JSON scalars, for opted-in diagnostic values.
pub(super) fn identity_values(row: crate::held::Held<'_>, keys: &[String]) -> serde_json::Value {
    serde_json::Value::Object(
        keys.iter()
            .map(|k| (k.clone(), plain_value(&row.value(k).to_value())))
            .collect(),
    )
}

/// A typed value as a plain JSON scalar (numbers stay exact text).
pub fn plain_value(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Boolean { value } => serde_json::Value::Bool(*value),
        Value::Int64 { value }
        | Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Date { value }
        | Value::Timestamp { value } => serde_json::Value::String(value.to_string()),
    }
}

/// Value failures collected across a whole source, so the diagnostic carries the
/// exact number of affected records and bounded references, not only the first.
/// Structural, policy and budget errors still stop reading at once. A reader that does not
/// know yet where its records are says which one failed by its position.
pub(super) struct ValueFailures<P = SourceReference> {
    first: Option<Error>,
    codes: BTreeSet<String>,
    count: usize,
    samples: Vec<P>,
    /// What each sample holds, for a policy that asks for diagnostic values.
    values: Vec<serde_json::Value>,
}

impl<P> Default for ValueFailures<P> {
    fn default() -> Self {
        Self {
            first: None,
            codes: BTreeSet::new(),
            count: 0,
            samples: Vec::new(),
            values: Vec::new(),
        }
    }
}

impl<P: Clone> ValueFailures<P> {
    /// Codes that describe one record's value rather than the source's structure.
    const CODES: [&'static str; 7] = [
        "INVALID_VALUE",
        "INVALID_DECIMAL",
        "PRECISION_OVERFLOW",
        "INVALID_DATE",
        "INVALID_TIMESTAMP",
        "NULL_REQUIRED",
        "XLSX_CELL_ERROR",
    ];
    /// Count a record whose value failed, or return any other error unchanged.
    pub(super) fn record(&mut self, mut error: Error, place: &P) -> Result<()> {
        if !Self::is_of_value(&error) {
            return Err(error);
        }
        self.count += 1;
        self.codes.insert(error.code.clone());
        if self.samples.len() < Error::SAMPLE_CAP {
            self.samples.push(place.clone());
            self.values.push(error.found.take().unwrap_or_default());
        }
        self.first.get_or_insert(error);
        Ok(())
    }

    /// Whether an error is about the value of one record.
    pub(super) fn is_of_value(error: &Error) -> bool {
        Self::CODES.contains(&error.code.as_str())
    }

    /// `count` records that failed, of which `first` is the error of the first, and `samples`
    /// has the first ones with what each holds.
    pub(super) fn known(
        first: Error,
        codes: BTreeSet<String>,
        count: usize,
        samples: Vec<(P, serde_json::Value)>,
    ) -> Self {
        let (samples, values) = samples.into_iter().unzip();
        Self {
            first: Some(first),
            codes,
            count,
            samples,
            values,
        }
    }

    /// How many records failed.
    pub(super) fn count(&self) -> usize {
        self.count
    }
}

impl ValueFailures<usize> {
    /// Add what was found in records that come after `before` others.
    pub(super) fn append(&mut self, later: Self, before: usize) {
        let room = Error::SAMPLE_CAP - self.samples.len();
        let samples = later.samples.into_iter().map(|row| before + row);
        self.samples.extend(samples.take(room));
        self.values.extend(later.values.into_iter().take(room));
        self.count += later.count;
        self.codes.extend(later.codes);
        self.first = self.first.take().or(later.first);
    }

    /// The same, once it is known where each record is.
    pub(super) fn placed(self, place: impl Fn(usize) -> SourceReference) -> ValueFailures {
        ValueFailures {
            first: self.first,
            codes: self.codes,
            count: self.count,
            samples: self.samples.into_iter().map(place).collect(),
            values: self.values,
        }
    }
}

impl ValueFailures {
    /// One error for the source: what is wrong with the first record that
    /// failed, where it is, and how many failed. Its code is kept when every
    /// failure has it; mixed kinds get a source-wide code and are listed.
    pub(super) fn finish(self, policy: &Policy) -> Result<()> {
        let Some(mut error) = self.first else {
            return Ok(());
        };
        let place = self.samples[0].place();
        if !place.is_empty() {
            error.message.insert_str(0, &format!("{place}, "));
        }
        if self.count > 1 {
            error.message += &format!("; {} records failed", self.count);
        }
        if self.codes.len() > 1 {
            let codes: Vec<_> = self.codes.into_iter().collect();
            error.message += &format!(", with {}", codes.join(", "));
            error.code = "INVALID_VALUE".into();
        }
        Err(error
            .with_affected(self.count, self.samples.iter())
            .with_values(policy.diagnostic_values, self.values))
    }
}

/// Field names shared by every record a source projection reads.
pub(crate) fn projected_names(source: &Source) -> crate::record::FieldNames {
    std::sync::Arc::new(source.projection.fields.keys().cloned().collect())
}

/// An empty record of a projection; filling its fields in name order keeps the
/// shared name list.
pub(crate) fn blank_row(names: &crate::record::FieldNames, reference: &SourceReference) -> Row {
    Row {
        fields: crate::record::FieldMap::with_names(names.clone()),
        // Allocated on the first original.
        raw: crate::record::FieldMap::empty(names.clone()),
        reference: reference.clone(),
    }
}

/// What a field of this type accepts, as an error names it.
pub(super) fn expected(data_type: &Type) -> &'static str {
    match data_type {
        Type::String => "text",
        Type::Boolean => "true or false",
        Type::Int64 => "a whole number",
        Type::Decimal => "a decimal number such as 12.50",
        Type::Date => "a date written YYYY-MM-DD",
        Type::Timestamp => {
            "a timestamp written YYYY-MM-DDTHH:MM:SSZ (or with an explicit UTC offset)"
        }
    }
}

/// The error for a stored value that does not fit its field. `instead` says
/// what kind of thing is stored there, without quoting it: the value itself
/// stays in `found`, which only a policy with diagnostic values publishes.
#[cold]
pub(super) fn misfit(name: &str, field: &Field, instead: &str, found: impl Into<String>) -> Error {
    let expected = expected(&field.data_type);
    let mut error = err(
        "INVALID_VALUE",
        match instead {
            "" => format!("field {name}: expected {expected}"),
            _ => format!("field {name}: expected {expected}, not {instead}"),
        },
    )
    .with_remediation(
        "Correct the value in the file, or declare the field with the type that the file holds.",
    );
    error.found = Some(serde_json::json!({ name: found.into() }));
    error
}

/// The error for text that is not written as `format` says.
#[cold]
fn written_otherwise(name: &str, field: &Field, format: Format<'_>, text: &str) -> Error {
    let mut error = misfit(name, field, "", text);
    let whole = field.data_type == Type::Int64;
    let (expected, setting) = match (format, &field.data_type) {
        (Format::Date(format), _) => (format!("a date written {}", format.pattern), DATE_FORMAT),
        (
            Format::Timestamp {
                format: Some(format),
                ..
            },
            _,
        ) => (
            format!("a timestamp written {}", format.pattern),
            TIMESTAMP_FORMAT,
        ),
        (Format::Number(format), _) => {
            let kind = if whole { "a whole" } else { "a decimal" };
            let sample = format.sample(whole);
            (format!("{kind} number such as {sample}"), NUMBER_FORMAT)
        }
        // Without a digit it is no date or number in any format.
        _ if !text.bytes().any(|b| b.is_ascii_digit()) => return error,
        (_, Type::Date) => {
            return error.with_remediation(
                "If the file writes its dates another way, say how in its binding, such as date_format \"DD/MM/YYYY\" for CSV, JSON and XLSX files. Otherwise correct the value in the file.",
            );
        }
        (_, Type::Timestamp) => {
            return error.with_remediation(
                "Supply an ISO 8601 timestamp with an explicit offset (such as Z or +10:00), or declare timezone / timestamp_format in the binding.",
            );
        }
        (_, Type::Decimal | Type::Int64) => {
            return error.with_remediation(
                "If the file writes its numbers another way, say how in its binding, such as number_format {\"thousands\": \",\", \"symbol\": \"$\"} for CSV, JSON and XLSX files. Otherwise correct the value in the file.",
            );
        }
        _ => return error,
    };
    error.message = format!("field {name}: expected {expected}, as the binding's {setting} says");
    error.with_remediation("Correct the value in the file, or the format in its binding.")
}

/// The error for text that no decimal is written as. `misfit` is the one for text that
/// does not fit its field.
#[cold]
fn not_decimal(name: &str, text: &str, cause: &ScalarError, misfit: Error) -> Error {
    if cause.is_overflow() {
        let mut error = err("PRECISION_OVERFLOW", format!("field {name}: {cause}"));
        error.found = misfit.found;
        return error;
    }
    let mut error = misfit;
    error.code = "INVALID_DECIMAL".into();
    if has_exponent(text) {
        error.message += ", not a number with an exponent";
        error.remediation = Some(
            "Write every digit of the number in the file, such as 150 in place of 1.5E2.".into(),
        );
    }
    error
}

#[inline]
pub(super) fn value_from_text(
    text: Option<&str>,
    field_name: &str,
    field: &Field,
    format: Format<'_>,
) -> Result<Value> {
    let Some(text) = text else {
        return if field.nullable {
            Ok(Value::Null)
        } else {
            Err(err(
                "NULL_REQUIRED",
                format!("field {field_name}: the value is missing, and the field is not nullable"),
            )
            .with_remediation("Supply the value in the file. If the row is not a record, such as a total in a CSV or XLSX file, leave it out in the binding with leave_out.")
            .with_loosening("Declare the field nullable."))
        };
    };
    let bad = || {
        if text.is_empty() {
            return misfit(field_name, field, "empty text", text).with_remediation(
                "Empty text is not a missing value here. Where the value is missing, write null in JSON, leave the cell empty in XLSX, or store NULL in SQLite. Then declare the field nullable.",
            );
        }
        written_otherwise(field_name, field, format, text)
    };
    Ok(match field.data_type {
        Type::String => Value::String { value: text.into() },
        Type::Boolean => Value::Boolean {
            value: match text {
                "true" => true,
                "false" => false,
                _ => return Err(bad()),
            },
        },
        Type::Int64 => {
            let plain = match format {
                Format::Number(format) => Cow::Owned(format.read(text).ok_or_else(bad)?),
                _ => Cow::Borrowed(text),
            };
            let n = plain.parse::<i64>().map_err(|_| bad())?;
            Value::Int64 {
                value: n.to_smolstr(),
            }
        }
        Type::Decimal => {
            let plain = match format {
                Format::Number(format) => Cow::Owned(format.read(text).ok_or_else(|| {
                    let mut error = bad();
                    error.code = "INVALID_DECIMAL".into();
                    error
                })?),
                _ => Cow::Borrowed(text),
            };
            match plain_text(&plain) {
                Ok(value) => Value::Decimal { value },
                Err(cause) => return Err(not_decimal(field_name, text, &cause, bad())),
            }
        }
        Type::Date => {
            if let Format::Date(format) = format {
                let value = format.read(text).ok_or_else(bad)?.into();
                return Ok(Value::Date { value });
            }
            if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
                return Err(bad());
            }
            let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| bad())?;
            if date.format("%Y-%m-%d").to_string() != text {
                return Err(bad());
            }
            Value::Date { value: text.into() }
        }
        Type::Timestamp => {
            let (ts_format, timezone) = match format {
                Format::Timestamp { format, timezone } => (format, timezone),
                _ => (None, None),
            };
            if let Some(ts_format) = ts_format {
                let value = match ts_format.read_timestamp(text, timezone) {
                    Ok(value) => value,
                    Err(Some(mut error)) => {
                        error.found = Some(serde_json::json!({ field_name: text }));
                        return Err(error);
                    }
                    Err(None) => return Err(bad()),
                };
                return Ok(Value::Timestamp { value });
            }
            let utc = match crate::dates::parse_timestamp_adapter(text, timezone, Phase::Source) {
                Ok(utc) => utc,
                Err(mut error) => {
                    error.found = Some(serde_json::json!({ field_name: text }));
                    return Err(error);
                }
            };
            let value = crate::dates::format_timestamp_utc(utc, Phase::Source)?;
            Value::Timestamp { value }
        }
    })
}
