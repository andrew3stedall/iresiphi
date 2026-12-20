//! Turn one workbook cell into a typed value, and describe the cell as it was stored.
use super::{
    err,
    formats::Format,
    values::{misfit, value_from_text},
    xlsx_settings::{XlsxQuantization, XlsxSettings},
};
use crate::model::*;
use crate::scalar::Decimal;
use calamine::Data;
use smol_str::ToSmolStr;

/// The value of a cell that is not plain text, and the name of the conversion that
/// made it when the stored number does not say the value exactly.
pub(super) fn cell_value(
    (name, field): (&str, &Field),
    cell: &Data,
    format: Format<'_>,
    settings: &XlsxSettings,
    epoch1904: bool,
) -> Result<(Value, Option<&'static str>)> {
    let quantization = || {
        let declared = settings.quantization.get(name).copied();
        declared.ok_or_else(|| {
            err(
                "XLSX_QUANTIZATION_REQUIRED",
                format!(
                    "field {name}: a decimal read from a number cell needs its scale and rounding in decimal_quantization"
                ),
            )
        })
    };
    let date = |serial: f64| {
        if settings.excel_dates.contains(name) {
            excel_date(name, serial, epoch1904)
        } else {
            Err(err(
                "INVALID_BINDING",
                format!(
                    "field {name}: a date read from a number cell must be listed in excel_dates"
                ),
            ))
        }
    };
    let timestamp_serial = |serial: f64| {
        if !settings.excel_dates.contains(name) {
            return Err(err(
                "INVALID_BINDING",
                format!(
                    "field {name}: a timestamp read from a number cell must be listed in excel_dates"
                ),
            ));
        }
        let tz = match format {
            Format::Timestamp {
                timezone: Some(tz), ..
            } => tz,
            _ => {
                return Err(err(
                    "INVALID_BINDING",
                    format!(
                        "field {name}: an Excel timestamp serial has no time zone; declare timezone in the binding"
                    ),
                ));
            }
        };
        excel_timestamp(name, serial, epoch1904, tz)
    };
    let value = match (cell, &field.data_type) {
        (Data::Empty, _) => value_from_text(None, name, field, Format::Plain)?,
        (Data::Error(_), _) => {
            return Err(err(
                "XLSX_CELL_ERROR",
                format!("field {name}: the cell holds a spreadsheet error"),
            )
            .with_remediation(
                "Correct the cell, or the formula that fills it, and save the workbook again.",
            ));
        }
        (Data::Bool(value), Type::Boolean) => Value::Boolean { value: *value },
        (Data::Int(value), Type::Int64) => Value::Int64 {
            value: value.to_smolstr(),
        },
        (Data::Float(value), Type::Int64) => {
            // Beyond 2^53 a stored double no longer identifies one integer.
            if !value.is_finite() || value.fract() != 0.0 || value.abs() >= 9007199254740992.0 {
                let instead = "a fraction or a number too large to be stored exactly";
                return Err(misfit(name, field, instead, value.to_string()));
            }
            Value::Int64 {
                value: (*value as i64).to_smolstr(),
            }
        }
        (Data::Int(value), Type::Decimal) => {
            let scale = quantization()?.scale;
            let coefficient = num_bigint::BigInt::from(*value)
                * num_bigint::BigInt::from(10).pow(u32::from(scale));
            let decimal = Decimal::from_big(coefficient, scale)
                .map_err(|e| err("PRECISION_OVERFLOW", format!("field {name}: {e}")))?;
            Value::Decimal {
                value: decimal.to_smolstr(),
            }
        }
        (Data::Float(value), Type::Decimal) => {
            let value = numeric_decimal(*value, name, quantization()?)?;
            return Ok((value, Some("shortest_roundtrip_decimal")));
        }
        (Data::DateTime(value), Type::Date) => {
            if settings.excel_dates.contains(name) && value.is_duration() {
                let found = value.as_f64().to_string();
                return Err(misfit(name, field, "a duration", found));
            }
            date(value.as_f64())?
        }
        (Data::DateTimeIso(value), Type::Date) => {
            value_from_text(Some(value), name, field, format)?
        }
        (Data::Int(value), Type::Date) => date(*value as f64)?,
        (Data::Float(value), Type::Date) => date(*value)?,
        (Data::DateTime(value), Type::Timestamp) => {
            if settings.excel_dates.contains(name) && value.is_duration() {
                let found = value.as_f64().to_string();
                return Err(misfit(name, field, "a duration", found));
            }
            timestamp_serial(value.as_f64())?
        }
        (Data::DateTimeIso(value), Type::Timestamp) => {
            value_from_text(Some(value), name, field, format)?
        }
        (Data::Int(value), Type::Timestamp) => timestamp_serial(*value as f64)?,
        (Data::Float(value), Type::Timestamp) => timestamp_serial(*value)?,
        _ => {
            let (kind, observed) = xlsx_observed(cell);
            let instead = format!("a {} cell", kind.replace('_', " "));
            return Err(misfit(name, field, &instead, observed));
        }
    };
    Ok((value, None))
}

/// Stable cell-kind name and observed representation recorded as source evidence.
/// Numbers use Rust's shortest round-trip formatting of the stored binary value.
pub(super) fn xlsx_observed(cell: &Data) -> (&'static str, String) {
    match cell {
        Data::Empty => ("blank", String::new()),
        Data::String(text) => ("string", text.clone()),
        Data::Float(number) => ("number", format!("{number}")),
        Data::Int(number) => ("number", number.to_string()),
        Data::Bool(value) => ("boolean", value.to_string()),
        Data::Error(error) => ("error", error.to_string()),
        Data::DateTime(serial) => ("date_serial", format!("{}", serial.as_f64())),
        Data::DateTimeIso(text) => ("iso_date", text.clone()),
        Data::DurationIso(text) => ("iso_duration", text.clone()),
    }
}

pub(super) fn excel_date(field_name: &str, serial: f64, epoch1904: bool) -> Result<Value> {
    let invalid = |problem: &str| {
        let mut error = err("INVALID_DATE", format!("field {field_name}: {problem}"));
        error.found = Some(serde_json::json!({ field_name: serial.to_string() }));
        error
    };
    if !serial.is_finite()
        || serial.fract() != 0.0
        // Serial 0 in the 1900 system is the fictitious 1900-01-00.
        || serial < if epoch1904 { 0.0 } else { 1.0 }
        || serial > 3_000_000.0
        || (!epoch1904 && serial == 60.0)
    {
        return Err(invalid(
            "the number is not a whole day of the Excel calendar",
        ));
    }
    let epoch = chrono::NaiveDate::from_ymd_opt(
        if epoch1904 { 1904 } else { 1899 },
        if epoch1904 { 1 } else { 12 },
        if epoch1904 { 1 } else { 31 },
    )
    .unwrap();
    let days = serial as i64 - if !epoch1904 && serial > 60.0 { 1 } else { 0 };
    let date = epoch
        .checked_add_signed(chrono::Duration::days(days))
        .ok_or_else(|| invalid("Excel date out of range"))?;
    let text = date.format("%Y-%m-%d").to_string();
    if text.len() != 10 {
        return Err(invalid("Excel date outside ISO four-digit year range"));
    }
    Ok(Value::Date { value: text.into() })
}

pub(super) fn excel_timestamp(
    field_name: &str,
    serial: f64,
    epoch1904: bool,
    timezone: crate::dates::DeclaredTimeZone,
) -> Result<Value> {
    let invalid = |problem: &str| {
        let mut error = err(
            "INVALID_TIMESTAMP",
            format!("field {field_name}: {problem}"),
        );
        error.found = Some(serde_json::json!({ field_name: serial.to_string() }));
        error
    };
    let day_serial = serial.floor();
    if !serial.is_finite()
        || day_serial < if epoch1904 { 0.0 } else { 1.0 }
        || day_serial > 3_000_000.0
        || (!epoch1904 && day_serial == 60.0)
    {
        return Err(invalid(
            "the number is not a valid date-time of the Excel calendar",
        ));
    }
    let epoch = chrono::NaiveDate::from_ymd_opt(
        if epoch1904 { 1904 } else { 1899 },
        if epoch1904 { 1 } else { 12 },
        if epoch1904 { 1 } else { 31 },
    )
    .unwrap();
    let days = day_serial as i64
        - if !epoch1904 && day_serial > 60.0 {
            1
        } else {
            0
        };
    let date = epoch
        .checked_add_signed(chrono::Duration::days(days))
        .ok_or_else(|| invalid("Excel timestamp out of range"))?;
    let frac = serial - day_serial;
    let nanos = (frac * 86_400_000_000_000.0).round() as i64;
    let naive = date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .checked_add_signed(chrono::TimeDelta::nanoseconds(nanos))
        .ok_or_else(|| invalid("Excel timestamp out of range"))?;
    let utc = timezone
        .local_to_utc(naive, Phase::Source)
        .map_err(|mut e| {
            e.found = Some(serde_json::json!({ field_name: serial.to_string() }));
            e
        })?;
    let value = crate::dates::format_timestamp_utc(utc, Phase::Source)?;
    Ok(Value::Timestamp { value })
}

/// Convert a finite stored double to its shortest round-trip decimal text, then apply
/// the declared checked quantization. This does not recover an originally intended decimal.
fn numeric_decimal(number: f64, field_name: &str, policy: XlsxQuantization) -> Result<Value> {
    if !number.is_finite() {
        return Err(err(
            "INVALID_DECIMAL",
            format!("field {field_name}: nonfinite XLSX numeric cell"),
        ));
    }
    // Rust writes every digit of a double, and never an exponent.
    let text = number.to_string();
    let source_scale = text.split('.').nth(1).map(str::len).unwrap_or(0);
    let scale = policy.scale;
    let digits = text.replace('.', "");
    let mut coefficient =
        num_bigint::BigInt::parse_bytes(digits.as_bytes(), 10).ok_or_else(|| {
            err(
                "INVALID_DECIMAL",
                format!("field {field_name}: invalid observed number"),
            )
        })?;
    if source_scale > scale as usize {
        let divisor = num_bigint::BigInt::from(10).pow((source_scale - scale as usize) as u32);
        coefficient = crate::scalar::div_round(&coefficient, &divisor, policy.rounding);
    } else {
        coefficient *= num_bigint::BigInt::from(10).pow((scale as usize - source_scale) as u32);
    }
    let decimal = Decimal::from_big(coefficient, scale).map_err(|e| {
        err(
            e.code("INVALID_DECIMAL"),
            format!("field {field_name}: {e}"),
        )
    })?;
    Ok(Value::Decimal {
        value: decimal.to_smolstr(),
    })
}
