//! Whether two records with equal keys also meet the date and range conditions of
//! their relationship.
use crate::model::*;

pub(super) fn range_interval_valid(rk: &RangeKey, row: &Row) -> Result<bool> {
    let lo = row.fields.get(&rk.lower).unwrap_or(&Value::Null);
    let hi = row.fields.get(&rk.upper).unwrap_or(&Value::Null);
    if matches!(lo, Value::Null) || matches!(hi, Value::Null) {
        return Ok(true);
    }
    let ord = crate::eval::compare(lo, hi)?;
    Ok(match rk.bounds {
        RangeBounds::Inclusive => ord != Some(std::cmp::Ordering::Greater),
        RangeBounds::HalfOpen | RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
            ord == Some(std::cmp::Ordering::Less)
        }
    })
}

fn range_matches(rk: &RangeKey, left: &Row, right: &Row) -> Result<bool> {
    let val = left.fields.get(&rk.value).unwrap_or(&Value::Null);
    if matches!(val, Value::Null) {
        return Ok(false);
    }
    let lo = right.fields.get(&rk.lower).unwrap_or(&Value::Null);
    let lower_ok = match lo {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(val, lo)?) {
            (
                RangeBounds::HalfOpen | RangeBounds::Inclusive,
                Some(std::cmp::Ordering::Equal | std::cmp::Ordering::Greater),
            ) => true,
            (
                RangeBounds::UpperInclusive | RangeBounds::Exclusive,
                Some(std::cmp::Ordering::Greater),
            ) => true,
            _ => false,
        },
    };
    if !lower_ok {
        return Ok(false);
    }
    let hi = right.fields.get(&rk.upper).unwrap_or(&Value::Null);
    let upper_ok = match hi {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(val, hi)?) {
            (
                RangeBounds::Inclusive | RangeBounds::UpperInclusive,
                Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal),
            ) => true,
            (RangeBounds::HalfOpen | RangeBounds::Exclusive, Some(std::cmp::Ordering::Less)) => {
                true
            }
            _ => false,
        },
    };
    Ok(upper_ok)
}

pub(super) fn date_key<'a>(row: &'a Row, name: &str) -> Result<&'a str> {
    match row.fields.get(name) {
        Some(Value::Date { value }) => Ok(value),
        _ => Err(Error::new(
            "INVALID_DATE",
            Phase::Data,
            format!("required date {name}"),
        )),
    }
}

pub(super) fn qualified(rel: &Relationship, left: &Row, right: &Row) -> Result<bool> {
    if let Some(v) = &rel.validity {
        let d = date_key(left, &v.date)?;
        let start = date_key(right, &v.valid_from)?;
        let end = match right.fields.get(&v.valid_to) {
            Some(Value::Null) => None,
            _ => Some(date_key(right, &v.valid_to)?),
        };
        if end.is_some_and(|e| e <= start) {
            return Err(Error::new(
                "INVALID_INTERVAL",
                Phase::Data,
                "rate interval must have start < end",
            ));
        }
        if !(d >= start && end.is_none_or(|e| d < e)) {
            return Ok(false);
        }
    }
    ranges_qualified(rel, left, right)
}

pub(super) fn ranges_qualified(rel: &Relationship, left: &Row, right: &Row) -> Result<bool> {
    for rk in &rel.range_keys {
        if !range_matches(rk, left, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}
