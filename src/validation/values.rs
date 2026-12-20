//! Check a single value and write it in its one canonical form.
use super::error;
use crate::model::*;
use smol_str::ToSmolStr;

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
            crate::scalar::Decimal::parse(value)
                .map_err(|e| error(e.code("INVALID_VALUE"), e.to_string()))?;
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
        Value::Timestamp { value } => {
            crate::dates::parse_timestamp_strict(value, Phase::Validation)?;
            Some(Type::Timestamp)
        }
    })
}

/// Validate a tagged value and return its canonical transport form. A decimal
/// keeps the fractional digits it was written with.
///
/// ```
/// use iresiphi::{model::Value, validation::canonical_value};
///
/// let canonical = |text: &str| {
///     canonical_value(&Value::Decimal { value: text.into() })
/// };
/// assert_eq!(canonical("+007.5")?, Value::Decimal { value: "7.5".into() });
/// assert_eq!(canonical("7.50")?, Value::Decimal { value: "7.50".into() });
/// assert_eq!(canonical("-0")?, Value::Decimal { value: "0".into() });
/// # Ok::<(), iresiphi::model::Error>(())
/// ```
pub fn canonical_value(v: &Value) -> Result<Value> {
    value_type(v)?;
    Ok(match v {
        Value::Int64 { value } => Value::Int64 {
            value: value.parse::<i64>().expect("validated").to_smolstr(),
        },
        Value::Decimal { value } => Value::Decimal {
            value: crate::scalar::Decimal::parse(value)
                .expect("validated")
                .to_smolstr(),
        },
        Value::Timestamp { value } => Value::Timestamp {
            value: crate::dates::canonical_timestamp(value, Phase::Validation).expect("validated"),
        },
        other => other.clone(),
    })
}
