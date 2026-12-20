//! Whether two records with equal keys also meet the date and range conditions of
//! their relationship.
use crate::held::Held;
use crate::model::*;

pub(super) fn range_interval_valid(rk: &RangeKey, row: Held<'_>) -> Result<bool> {
    let lo = row.value(&rk.lower);
    let hi = row.value(&rk.upper);
    if lo == ValueRef::Null || hi == ValueRef::Null {
        return Ok(true);
    }
    let ord = crate::eval::compare(&lo.to_value(), &hi.to_value())?;
    Ok(match rk.bounds {
        RangeBounds::Inclusive => ord != Some(std::cmp::Ordering::Greater),
        RangeBounds::HalfOpen | RangeBounds::UpperInclusive | RangeBounds::Exclusive => {
            ord == Some(std::cmp::Ordering::Less)
        }
    })
}

fn range_matches(rk: &RangeKey, left: Held<'_>, right: Held<'_>) -> Result<bool> {
    let val = left.value(&rk.value).to_value();
    if matches!(val, Value::Null) {
        return Ok(false);
    }
    let lo = right.value(&rk.lower).to_value();
    let lower_ok = match lo {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(&val, &lo)?) {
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
    let hi = right.value(&rk.upper).to_value();
    let upper_ok = match hi {
        Value::Null => true,
        _ => match (rk.bounds, crate::eval::compare(&val, &hi)?) {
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

/// An ordered date or UTC timestamp instant for validity interval comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TemporalKey<'a> {
    Date(&'a str),
    Timestamp(i128),
}

pub(super) fn temporal_key<'a>(row: Held<'a>, name: &str) -> Result<TemporalKey<'a>> {
    match row.value(name) {
        ValueRef::Date(value) => Ok(TemporalKey::Date(value)),
        ValueRef::Timestamp(value) => Ok(TemporalKey::Timestamp(
            crate::dates::timestamp_epoch_nanos(value)?,
        )),
        _ => Err(Error::new(
            "INVALID_DATE",
            Phase::Data,
            format!("required date or timestamp {name}"),
        )),
    }
}

pub(super) fn qualified(rel: &Relationship, left: Held<'_>, right: Held<'_>) -> Result<bool> {
    if let Some(v) = &rel.validity {
        let d = temporal_key(left, &v.date)?;
        let start = temporal_key(right, &v.valid_from)?;
        let end = match right.value(&v.valid_to) {
            ValueRef::Null => None,
            _ => Some(temporal_key(right, &v.valid_to)?),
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

pub(super) fn ranges_qualified(
    rel: &Relationship,
    left: Held<'_>,
    right: Held<'_>,
) -> Result<bool> {
    for rk in &rel.range_keys {
        if !range_matches(rk, left, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}
