//! The settings of a workbook binding: which sheet and header row, and how number
//! cells become decimals and dates.
use super::{
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    leave_out::{LEAVE_OUT, LeaveOut},
};
use crate::model::*;
use crate::scalar::Rounding;
use std::collections::{BTreeMap, BTreeSet};

/// Declared conversion rule for binary-double numeric cells of an XLSX decimal field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(super) struct XlsxQuantization {
    pub(super) scale: u8,
    pub(super) rounding: Rounding,
}

/// Explicit XLSX binding policy, validated before the workbook is opened.
pub(super) struct XlsxSettings {
    pub(super) sheet: String,
    /// Zero-based worksheet row holding the declared column names.
    pub(super) header_row: u32,
    /// Declared scale and rounding for numeric cells of decimal fields, keyed by field name.
    pub(super) quantization: BTreeMap<String, XlsxQuantization>,
    /// Date fields whose numeric cells are declared to be Excel date serials.
    pub(super) excel_dates: BTreeSet<String>,
    pub(super) leave_out: LeaveOut,
}

pub(super) fn xlsx_settings(source: &Source, binding: &Binding) -> Result<XlsxSettings> {
    let invalid = |message: String| err("INVALID_BINDING", message);
    for key in binding.settings.keys() {
        let known = [
            "sheet",
            "header_row",
            "decimal_quantization",
            "excel_dates",
            LEAVE_OUT,
            DATE_FORMAT,
            TIMESTAMP_FORMAT,
            TIMEZONE,
            NUMBER_FORMAT,
        ];
        if !known.contains(&key.as_str()) {
            return Err(invalid(format!("unknown XLSX binding setting {key}")));
        }
    }
    let sheet = binding
        .settings
        .get("sheet")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            invalid("XLSX sheet must be explicitly named".into()).with_remediation(
                "Name the sheet in the binding. To see which sheets a workbook has, inspect it without one.",
            )
        })?
        .to_owned();
    let header_row = binding
        .settings
        .get("header_row")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| invalid("XLSX one-based header_row must be declared".into()))?;
    if header_row == 0 || header_row > u32::MAX as u64 {
        return Err(invalid("header_row out of range".into()));
    }
    let fields = &source.projection.fields;
    let quantization = match binding.settings.get("decimal_quantization") {
        Some(value) => quantization_rules(value, fields)?,
        None => BTreeMap::new(),
    };
    let mut excel_dates = BTreeSet::new();
    if let Some(value) = binding.settings.get("excel_dates") {
        let unlisted = || invalid("excel_dates must list declared date or timestamp fields".into());
        for name in value.as_array().ok_or_else(unlisted)? {
            let name = name
                .as_str()
                .filter(|n| {
                    matches!(
                        fields.get(*n).map(|f| &f.data_type),
                        Some(Type::Date | Type::Timestamp)
                    )
                })
                .ok_or_else(unlisted)?;
            excel_dates.insert(name.to_owned());
        }
    }
    Ok(XlsxSettings {
        sheet,
        header_row: header_row as u32 - 1,
        quantization,
        excel_dates,
        leave_out: LeaveOut::from_binding(binding)?,
    })
}

/// The `decimal_quantization` setting: the scale and rounding of each decimal field
/// that is read from number cells.
fn quantization_rules(
    value: &serde_json::Value,
    fields: &BTreeMap<String, Field>,
) -> Result<BTreeMap<String, XlsxQuantization>> {
    let invalid = |message: String| err("INVALID_BINDING", message);
    let rules = value.as_object().ok_or_else(|| {
        invalid(
            "decimal_quantization must map decimal field names to {\"scale\": <0..=38>, \"rounding\": ...}"
                .into(),
        )
    })?;
    let mut quantization = BTreeMap::new();
    for (name, rule) in rules {
        if !matches!(fields.get(name).map(|f| &f.data_type), Some(Type::Decimal)) {
            return Err(invalid(format!(
                "decimal_quantization names {name}, which is not a declared decimal field"
            )));
        }
        let rule = rule.as_object().ok_or_else(|| {
            invalid(format!(
                "decimal_quantization for {name} must be an object with \"scale\" and \"rounding\""
            ))
        })?;
        for key in rule.keys() {
            if !["scale", "rounding"].contains(&key.as_str()) {
                return Err(invalid(format!(
                    "unknown decimal_quantization key {key} for {name}"
                )));
            }
        }
        let scale = rule
            .get("scale")
            .and_then(|v| v.as_u64())
            .and_then(|s| u8::try_from(s).ok())
            .filter(|&s| s <= crate::scalar::MAX_PRECISION)
            .ok_or_else(|| {
                invalid(format!(
                    "decimal_quantization for {name} requires an integer scale between 0 and 38"
                ))
            })?;
        let rounding = match rule.get("rounding").and_then(|v| v.as_str()) {
            Some("half_even") => Rounding::HalfEven,
            Some("toward_zero") => Rounding::TowardZero,
            Some("ceiling") => Rounding::Ceiling,
            Some("away_from_zero") => Rounding::AwayFromZero,
            _ => {
                return Err(invalid(
                    "numeric XLSX decimal rounding must be half_even, toward_zero, ceiling or away_from_zero".into(),
                ));
            }
        };
        quantization.insert(name.clone(), XlsxQuantization { scale, rounding });
    }
    Ok(quantization)
}
