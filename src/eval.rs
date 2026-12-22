//! Calculate one expression of a recipe. The caller says what each field or
//! feature is worth through a resolver; this module applies the operations. A
//! missing input gives a missing result, and decimals stay exact.
use crate::{
    model::*,
    scalar::Decimal,
    validation::{canonical_value, children, expression_type, value_type},
};
use smol_str::{SmolStr, StrExt, ToSmolStr};
use std::cmp::Ordering;
fn fail(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, Phase::Execution, message)
}
fn decimal(v: &Value) -> Result<Decimal> {
    if let Value::Decimal { value } = v {
        Decimal::parse(value).map_err(|e| fail(e.code("INVALID_VALUE"), e.to_string()))
    } else {
        Err(fail("TYPE_MISMATCH", "decimal required"))
    }
}
fn dv(d: Decimal) -> Value {
    Value::Decimal {
        value: d.to_smolstr(),
    }
}
fn integer(v: &Value) -> Result<i64> {
    if let Value::Int64 { value } = v {
        value.parse().map_err(|_| fail("INVALID_VALUE", "Int64"))
    } else {
        Err(fail("TYPE_MISMATCH", "Int64 required"))
    }
}
fn truth(v: &Value) -> Result<Option<bool>> {
    match v {
        Value::Null => Ok(None),
        Value::Boolean { value } => Ok(Some(*value)),
        _ => Err(fail("TYPE_MISMATCH", "Boolean required")),
    }
}
fn text(v: &Value) -> Result<&SmolStr> {
    if let Value::String { value } = v {
        Ok(value)
    } else {
        Err(fail("TYPE_MISMATCH", "text required"))
    }
}
fn date(v: &Value) -> Result<&SmolStr> {
    if let Value::Date { value } = v {
        Ok(value)
    } else {
        Err(fail("TYPE_MISMATCH", "date required"))
    }
}
fn timestamp(v: &Value) -> Result<&SmolStr> {
    if let Value::Timestamp { value } = v {
        Ok(value)
    } else {
        Err(fail("TYPE_MISMATCH", "timestamp required"))
    }
}
fn date_part(value: Value, part: crate::dates::DatePart, timezone: Option<&str>) -> Result<Value> {
    if value == Value::Null {
        return Ok(Value::Null);
    }
    let extracted = match &value {
        Value::Date { value } => {
            if part == crate::dates::DatePart::Hour {
                return Err(fail("TYPE_MISMATCH", "hour requires a timestamp"));
            }
            if timezone.is_some() {
                return Err(fail(
                    "INVALID_EXPRESSION",
                    "timezone applies only to timestamps",
                ));
            }
            crate::dates::date_part_date(value, part)?
        }
        Value::Timestamp { value } => crate::dates::date_part_timestamp(value, part, timezone)?,
        _ => return Err(fail("TYPE_MISMATCH", "date or timestamp required")),
    };
    Ok(Value::Int64 {
        value: extracted.to_smolstr(),
    })
}
/// `date` moved by `count` days or months, or null when either is.
fn moved(from: Value, count: Value, by: fn(&str, i64) -> Result<SmolStr>) -> Result<Value> {
    if from == Value::Null || count == Value::Null {
        return Ok(Value::Null);
    }
    let value = by(date(&from)?, integer(&count)?)?;
    Ok(Value::Date { value })
}
/// `change` applied to a text, or null for a null.
fn on_text(value: Value, change: impl FnOnce(&SmolStr) -> Result<SmolStr>) -> Result<Value> {
    if value == Value::Null {
        return Ok(value);
    }
    let value = change(text(&value)?)?;
    Ok(Value::String { value })
}
fn bv(b: Option<bool>) -> Value {
    b.map(|value| Value::Boolean { value })
        .unwrap_or(Value::Null)
}
pub fn compare(a: &Value, b: &Value) -> Result<Option<Ordering>> {
    if matches!(a, Value::Null) || matches!(b, Value::Null) {
        return Ok(None);
    }
    Ok(Some(match (a, b) {
        (Value::Decimal { .. }, Value::Decimal { .. }) => decimal(a)?.cmp_value(decimal(b)?),
        (Value::Int64 { .. }, Value::Int64 { .. }) => integer(a)?.cmp(&integer(b)?),
        (Value::String { value: a }, Value::String { value: b })
        | (Value::Date { value: a }, Value::Date { value: b }) => a.cmp(b),
        (Value::Timestamp { value: a }, Value::Timestamp { value: b }) => {
            crate::dates::compare_timestamps(a, b)?
        }
        (Value::Boolean { value: a }, Value::Boolean { value: b }) => a.cmp(b),
        _ => {
            return Err(fail(
                "TYPE_MISMATCH",
                "comparison requires compatible types",
            ));
        }
    }))
}
pub fn cast(value: Value, target: &Type) -> Result<Value> {
    if value == Value::Null {
        return Ok(value);
    }
    let value = canonical_value(&value)?;
    let result = match target {
        Type::String => Value::String {
            value: match value {
                Value::String { value }
                | Value::Date { value }
                | Value::Timestamp { value }
                | Value::Int64 { value }
                | Value::Decimal { value } => value,
                Value::Boolean { value } => value.to_smolstr(),
                Value::Null => unreachable!(),
            },
        },
        Type::Int64 => {
            let n = match &value {
                Value::Int64 { .. } => integer(&value)?,
                Value::String { value } => value
                    .parse::<i64>()
                    .map_err(|_| fail("INVALID_CAST", "invalid Int64 text"))?,
                Value::Decimal { .. } => {
                    let d = decimal(&value)?;
                    let divisor = 10i128.pow(d.scale.into());
                    if d.coefficient % divisor != 0 {
                        return Err(fail("INVALID_CAST", "inexact integer cast"));
                    }
                    i64::try_from(d.coefficient / divisor)
                        .map_err(|_| fail("ARITHMETIC_OVERFLOW", "integer narrowing"))?
                }
                _ => return Err(fail("INVALID_CAST", "cannot convert value to Int64")),
            };
            Value::Int64 {
                value: n.to_smolstr(),
            }
        }
        Type::Decimal => match &value {
            Value::String { value } => {
                let d = Decimal::parse(value).map_err(|e| {
                    fail(
                        if e.is_overflow() {
                            "ARITHMETIC_OVERFLOW"
                        } else {
                            "INVALID_CAST"
                        },
                        e.to_string(),
                    )
                })?;
                dv(d)
            }
            Value::Int64 { value } => dv(
                Decimal::parse(value).map_err(|e| fail("ARITHMETIC_OVERFLOW", e.to_string()))?
            ),
            Value::Decimal { .. } => value,
            _ => return Err(fail("INVALID_CAST", "cannot convert value to decimal")),
        },
        Type::Date => match value {
            Value::Date { value } | Value::String { value } => Value::Date { value },
            _ => return Err(fail("INVALID_CAST", "date requires explicit ISO text")),
        },
        Type::Timestamp => match value {
            Value::Timestamp { value } => Value::Timestamp { value },
            Value::String { value } => Value::Timestamp {
                value: crate::dates::canonical_timestamp(&value, Phase::Execution)
                    .map_err(|e| fail("INVALID_CAST", e.message))?,
            },
            _ => {
                return Err(fail(
                    "INVALID_CAST",
                    "timestamp cast requires explicit ISO text with UTC offset; use to_timestamp with a declared timezone for dates",
                ));
            }
        },
        Type::Boolean => match value {
            Value::Boolean { value } => Value::Boolean { value },
            Value::String { value } if value == "true" || value == "false" => Value::Boolean {
                value: value == "true",
            },
            _ => return Err(fail("INVALID_CAST", "invalid Boolean cast")),
        },
    };
    value_type(&result).map_err(|e| fail("INVALID_CAST", e.message))?;
    Ok(result)
}
/// Evaluate checked scalar expressions. The executor resolves explicit field paths;
/// aggregates are evaluated at their declared population boundary by that executor.
pub fn eval<F>(expr: &Expr, recipe: &Recipe, resolver: &mut F) -> Result<Value>
where
    F: FnMut(&str, &str, &[String]) -> Result<Value>,
{
    // Inference first ensures an unselected case branch cannot hide unsupported semantics.
    expression_type(expr, recipe)?;
    eval_validated(expr, recipe, resolver)
}

pub(crate) fn eval_validated<F>(expr: &Expr, recipe: &Recipe, resolver: &mut F) -> Result<Value>
where
    F: FnMut(&str, &str, &[String]) -> Result<Value>,
{
    eval_bound(
        expr,
        &|id| recipe.feature(id).map(|f| &f.expr),
        resolver,
        &mut |_| {
            Err(fail(
                "UNSUPPORTED_OPERATION",
                "aggregate requires executor population context",
            ))
        },
    )
}

pub(crate) fn eval_bound<'a, F>(
    expr: &'a Expr,
    feature: &impl Fn(&str) -> Option<&'a Expr>,
    resolver: &mut F,
    aggregate: &mut impl FnMut(&Expr) -> Result<Value>,
) -> Result<Value>
where
    F: FnMut(&str, &str, &[String]) -> Result<Value>,
{
    evaluate(expr, feature, resolver, aggregate, 0)
}

fn evaluate<'a, F>(
    expr: &'a Expr,
    feature: &impl Fn(&str) -> Option<&'a Expr>,
    resolver: &mut F,
    aggregate: &mut impl FnMut(&Expr) -> Result<Value>,
    depth: usize,
) -> Result<Value>
where
    F: FnMut(&str, &str, &[String]) -> Result<Value>,
{
    if depth > 256 {
        return Err(fail("RESOURCE_LIMIT", "expression depth exceeds 256"));
    }
    let mut next = |e: &'a Expr| evaluate(e, feature, resolver, aggregate, depth + 1);
    use Expr::*;
    match expr {
        Literal { value } => canonical_value(value),
        Field {
            source,
            field,
            path,
        } => resolver(source, field, path),
        Feature { id } => next(feature(id).ok_or_else(|| fail("MISSING_REFERENCE", id))?),
        Coalesce { values } => {
            for e in values {
                let value = next(e)?;
                if value != Value::Null {
                    return Ok(value);
                }
            }
            Ok(Value::Null)
        }
        Case {
            condition,
            then,
            otherwise,
        } => {
            if truth(&next(condition)?)? == Some(true) {
                next(then)
            } else {
                next(otherwise)
            }
        }
        Aggregate { .. } => aggregate(expr),
        // The commonest operations, without a list of their operands.
        Add { left, right }
        | Subtract { left, right }
        | Multiply { left, right }
        | Equal { left, right }
        | Less { left, right }
        | LessEqual { left, right }
        | And { left, right }
        | Or { left, right } => {
            let left = next(left)?;
            let right = next(right)?;
            of_two(expr, &left, &right)
        }
        _ => {
            let mut values = Operands::new();
            for operand in children(expr) {
                values.push(next(operand)?);
            }
            operation(expr, values)
        }
    }
}

/// Apply arithmetic, a comparison or `and` and `or`. Like [`operation`], it stays out of
/// `evaluate`.
#[inline(never)]
fn of_two(expr: &Expr, a: &Value, b: &Value) -> Result<Value> {
    use Expr::*;
    match expr {
        Add { .. } | Subtract { .. } | Multiply { .. } => {
            if *a == Value::Null || *b == Value::Null {
                return Ok(Value::Null);
            }
            match (a, b) {
                (Value::Int64 { .. }, Value::Int64 { .. }) => {
                    let a = integer(a)?;
                    let b = integer(b)?;
                    let n = match expr {
                        Add { .. } => a.checked_add(b),
                        Subtract { .. } => a.checked_sub(b),
                        _ => a.checked_mul(b),
                    }
                    .ok_or_else(|| fail("ARITHMETIC_OVERFLOW", "Int64 arithmetic"))?;
                    Ok(Value::Int64 {
                        value: n.to_smolstr(),
                    })
                }
                (Value::Decimal { .. }, Value::Decimal { .. }) => {
                    let a = decimal(a)?;
                    let b = decimal(b)?;
                    let result = match expr {
                        Add { .. } => a.checked_add(b),
                        Subtract { .. } => a.checked_sub(b),
                        _ => a.checked_mul(b),
                    }
                    .map_err(|e| fail("ARITHMETIC_OVERFLOW", e.to_string()))?;
                    Ok(dv(result))
                }
                _ => Err(fail("TYPE_MISMATCH", "numeric arithmetic")),
            }
        }
        Equal { .. } | Less { .. } | LessEqual { .. } => {
            let order = compare(a, b)?;
            Ok(bv(order.map(|x| match expr {
                Equal { .. } => x == Ordering::Equal,
                Less { .. } => x == Ordering::Less,
                _ => x != Ordering::Greater,
            })))
        }
        And { .. } | Or { .. } => {
            let a = truth(a)?;
            let b = truth(b)?;
            Ok(bv(if matches!(expr, And { .. }) {
                match (a, b) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                }
            } else {
                match (a, b) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), Some(false)) => Some(false),
                    _ => None,
                }
            }))
        }
        _ => unreachable!("`evaluate` sends no other operation here"),
    }
}

/// The values of an operation's operands, in the order [`children`] lists them.
type Operands = smallvec::SmallVec<[Value; 3]>;

/// Apply an operation that needs the value of every operand. It stays out of
/// `evaluate`, which calls itself: whatever stack this takes would otherwise be taken
/// again for each level of an expression.
#[inline(never)]
fn operation(expr: &Expr, values: Operands) -> Result<Value> {
    let mut values = values.into_iter();
    let mut next = || values.next().expect("a value for each operand");
    use Expr::*;
    match expr {
        Not { .. } => Ok(bv(truth(&next())?.map(|x| !x))),
        IsNull { .. } => Ok(Value::Boolean {
            value: next() == Value::Null,
        }),
        ValidOn { .. } => {
            let date = next();
            let start = next();
            let end = next();
            match (&date, &start) {
                (Value::Date { value: date }, Value::Date { value: start }) => match &end {
                    Value::Null => Ok(bv(Some(start <= date))),
                    Value::Date { value: end } if end <= start => Err(fail(
                        "INVALID_INTERVAL",
                        "validity interval requires valid_from < valid_to",
                    )),
                    // ISO YYYY-MM-DD text orders chronologically.
                    Value::Date { value: end } => Ok(bv(Some(start <= date && date < end))),
                    _ => Err(fail("TYPE_MISMATCH", "valid_to must be a date")),
                },
                (Value::Timestamp { value: ts }, Value::Timestamp { value: start }) => match &end {
                    Value::Null => Ok(bv(Some(
                        crate::dates::compare_timestamps(start, ts)? != Ordering::Greater,
                    ))),
                    Value::Timestamp { value: end } => {
                        if crate::dates::compare_timestamps(end, start)? != Ordering::Greater {
                            return Err(fail(
                                "INVALID_INTERVAL",
                                "validity interval requires valid_from < valid_to",
                            ));
                        }
                        let after_start =
                            crate::dates::compare_timestamps(start, ts)? != Ordering::Greater;
                        let before_end =
                            crate::dates::compare_timestamps(ts, end)? == Ordering::Less;
                        Ok(bv(Some(after_start && before_end)))
                    }
                    _ => Err(fail("TYPE_MISMATCH", "valid_to must be a timestamp")),
                },
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                _ => Err(fail(
                    "TYPE_MISMATCH",
                    "valid_on requires matching dates or timestamps",
                )),
            }
        }
        Divide {
            scale,
            rounding,
            on_zero,
            ..
        } => {
            let a = next();
            let b = next();
            // A missing number gives null before the divisor is looked at.
            if a == Value::Null || b == Value::Null {
                return Ok(Value::Null);
            }
            let (a, b) = match (&a, &b) {
                (Value::Int64 { .. }, Value::Int64 { .. }) => {
                    (integer(&a)?.into(), integer(&b)?.into())
                }
                (Value::Decimal { .. }, Value::Decimal { .. }) => (decimal(&a)?, decimal(&b)?),
                _ => return Err(fail("TYPE_MISMATCH", "numeric division")),
            };
            if b.coefficient == 0 {
                return match on_zero {
                    OnZero::Null => Ok(Value::Null),
                    OnZero::Error => Err(fail("DIVISION_BY_ZERO", "a divisor is zero")),
                };
            }
            Ok(dv(a
                .divide(b, *scale, *rounding)
                .map_err(|e| fail("ARITHMETIC_OVERFLOW", e.to_string()))?))
        }
        Cast { data_type, .. } => cast(next(), data_type),
        Quantize {
            scale, rounding, ..
        } => {
            let value = next();
            if value == Value::Null {
                return Ok(value);
            }
            Ok(dv(decimal(&value)?
                .quantize(*scale, *rounding)
                .map_err(|e| fail("ARITHMETIC_OVERFLOW", e.to_string()))?))
        }
        Trim { .. } => on_text(next(), |t| Ok(t.trim().into())),
        Upper { .. } => on_text(next(), |t| Ok(t.to_uppercase_smolstr())),
        // Not smol_str's own, which gives a Greek sigma the wrong form at the end of a word.
        Lower { .. } => on_text(next(), |t| Ok(t.to_lowercase().into())),
        JoinText { separator, .. } => {
            let mut parts = smallvec::SmallVec::<[SmolStr; 4]>::new();
            let mut missing = false;
            // Each is calculated, so that a null does not hide a later failure.
            for value in values.by_ref() {
                match value {
                    Value::Null => missing = true,
                    value => parts.push(text(&value)?.clone()),
                }
            }
            if missing {
                return Ok(Value::Null);
            }
            let value = crate::text::join(&parts, separator)?;
            Ok(Value::String { value })
        }
        Slice { start, end, .. } => {
            on_text(next(), |t| Ok(crate::text::slice(t, *start, *end).into()))
        }
        Part {
            separator, index, ..
        } => {
            let value = next();
            if value == Value::Null {
                return Ok(value);
            }
            let part = crate::text::part(text(&value)?, separator, *index);
            Ok(part.map_or(Value::Null, |part| Value::String { value: part.into() }))
        }
        Replace { old, new, .. } => on_text(next(), |t| crate::text::replace(t, old, new)),
        RegexMatch { pattern, .. } => match next() {
            Value::Null => Ok(Value::Null),
            Value::String { value } => Ok(Value::Boolean {
                value: pattern.regex(Phase::Execution)?.is_match(&value),
            }),
            _ => Err(fail("TYPE_MISMATCH", "regex_match requires text")),
        },
        RegexExtract { pattern, group, .. } => match next() {
            Value::Null => Ok(Value::Null),
            Value::String { value } => Ok(pattern
                .regex(Phase::Execution)?
                .captures(&value)
                .and_then(|captures| captures.get(*group))
                .map_or(Value::Null, |found| Value::String {
                    value: found.as_str().into(),
                })),
            _ => Err(fail("TYPE_MISMATCH", "regex_extract requires text")),
        },
        RegexReplace {
            pattern,
            replacement,
            ..
        } => on_text(next(), |text| {
            crate::text::regex_replace(text, pattern.regex(Phase::Execution)?, replacement)
        }),
        Pad {
            length, fill, side, ..
        } => on_text(next(), |t| {
            Ok(crate::text::pad(t, *length, fill, *side == PadSide::Start))
        }),
        AddDays { .. } => moved(next(), next(), crate::dates::add_days),
        AddMonths { .. } => moved(next(), next(), crate::dates::add_months),
        DaysBetween { .. } => {
            let start = next();
            let end = next();
            if start == Value::Null || end == Value::Null {
                return Ok(Value::Null);
            }
            let days = crate::dates::days_between(date(&start)?, date(&end)?)?;
            Ok(Value::Int64 {
                value: days.to_smolstr(),
            })
        }
        ToDate { timezone, .. } => {
            let value = next();
            if value == Value::Null {
                return Ok(Value::Null);
            }
            Ok(Value::Date {
                value: crate::dates::timestamp_to_date(timestamp(&value)?, timezone)?,
            })
        }
        ToTimestamp { timezone, .. } => {
            let value = next();
            match value {
                Value::Null => Ok(Value::Null),
                Value::Date { value } => Ok(Value::Timestamp {
                    value: crate::dates::date_to_timestamp(&value, timezone)?,
                }),
                Value::String { value } => Ok(Value::Timestamp {
                    value: crate::dates::text_to_timestamp(&value, timezone)?,
                }),
                _ => Err(fail(
                    "TYPE_MISMATCH",
                    "to_timestamp requires a date or text",
                )),
            }
        }
        Year { timezone, .. } => {
            date_part(next(), crate::dates::DatePart::Year, timezone.as_deref())
        }
        Quarter { timezone, .. } => {
            date_part(next(), crate::dates::DatePart::Quarter, timezone.as_deref())
        }
        Month { timezone, .. } => {
            date_part(next(), crate::dates::DatePart::Month, timezone.as_deref())
        }
        Week { timezone, .. } => {
            date_part(next(), crate::dates::DatePart::Week, timezone.as_deref())
        }
        Day { timezone, .. } => date_part(next(), crate::dates::DatePart::Day, timezone.as_deref()),
        DayOfWeek { timezone, .. } => date_part(
            next(),
            crate::dates::DatePart::DayOfWeek,
            timezone.as_deref(),
        ),
        Hour { timezone, .. } => {
            date_part(next(), crate::dates::DatePart::Hour, timezone.as_deref())
        }
        Truncate { unit, timezone, .. } => {
            let value = next();
            match value {
                Value::Null => Ok(Value::Null),
                Value::Date { value } => {
                    if timezone.is_some() {
                        return Err(fail(
                            "INVALID_EXPRESSION",
                            "timezone applies only to timestamps",
                        ));
                    }
                    Ok(Value::Date {
                        value: crate::dates::truncate_date(&value, *unit)?,
                    })
                }
                Value::Timestamp { value } => Ok(Value::Timestamp {
                    value: crate::dates::truncate_timestamp(&value, *unit, timezone.as_deref())?,
                }),
                _ => Err(fail("TYPE_MISMATCH", "truncate requires date or timestamp")),
            }
        }
        AddSeconds { .. } => {
            let from = next();
            let count = next();
            if from == Value::Null || count == Value::Null {
                return Ok(Value::Null);
            }
            Ok(Value::Timestamp {
                value: crate::dates::add_seconds(timestamp(&from)?, integer(&count)?)?,
            })
        }
        SecondsBetween { .. } => {
            let start = next();
            let end = next();
            if start == Value::Null || end == Value::Null {
                return Ok(Value::Null);
            }
            let seconds = crate::dates::seconds_between(timestamp(&start)?, timestamp(&end)?)?;
            Ok(Value::Int64 {
                value: seconds.to_smolstr(),
            })
        }
        Literal { .. }
        | Add { .. }
        | Subtract { .. }
        | Multiply { .. }
        | Equal { .. }
        | Less { .. }
        | LessEqual { .. }
        | And { .. }
        | Or { .. }
        | Field { .. }
        | Feature { .. }
        | Coalesce { .. }
        | Case { .. }
        | Aggregate { .. } => unreachable!("`evaluate` handles these itself"),
    }
}
