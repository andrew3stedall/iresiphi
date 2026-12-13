//! Check a single value and write it in its one canonical form.
use super::error;
use crate::model::*;

fn iso_date_shape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// The type of a value, which is none for a null. Fails when its text does not fit.
pub fn value_type(v: &Value) -> Result<Option<Type>> {
    Ok(match v {
        Value::Null => None,
        Value::Boolean { .. } => Some(Type::Boolean),
        Value::String { .. } => Some(Type::String),
        Value::Int64 { value } => {
            value
                .parse::<i64>()
                .map_err(|_| error("INVALID_VALUE", "invalid Int64"))?;
            Some(Type::Int64)
        }
        Value::Decimal { value } => {
            crate::scalar::Decimal::parse(value).map_err(|e| {
                let code = if e.is_overflow() {
                    "PRECISION_OVERFLOW"
                } else {
                    "INVALID_VALUE"
                };
                error(code, e.to_string())
            })?;
            Some(Type::Decimal)
        }
        Value::Date { value } => {
            if !iso_date_shape(value) {
                return Err(error("INVALID_VALUE", "date must be YYYY-MM-DD"));
            }
            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map_err(|_| error("INVALID_VALUE", "invalid calendar date"))?;
            Some(Type::Date)
        }
    })
}

/// Validate a tagged value and return its canonical transport form
/// (`+007.5` at scale 2 becomes `7.50`; `-0` becomes `0`).
pub fn canonical_value(v: &Value) -> Result<Value> {
    value_type(v)?;
    Ok(match v {
        Value::Int64 { value } => Value::Int64 {
            value: value.parse::<i64>().expect("validated").to_string(),
        },
        Value::Decimal { value } => Value::Decimal {
            value: crate::scalar::Decimal::parse(value)
                .expect("validated")
                .to_string(),
        },
        other => other.clone(),
    })
}
