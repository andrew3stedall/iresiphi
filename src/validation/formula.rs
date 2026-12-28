//! Write an expression as a short formula, for a person to read.
use crate::model::*;

/// `e` as a formula. A field is written `source.field`, or `relationship.field` when a
/// lookup finds it, as a lookup key is written in a recipe.
pub(crate) fn formula(e: &Expr) -> String {
    use Expr::*;
    match e {
        Literal { value } => literal(value),
        Field {
            source,
            field,
            path,
        } if path.is_empty() => format!("{source}.{field}"),
        Field { field, path, .. } => format!("{}.{field}", path.join(".")),
        Feature { id } => id.clone(),
        Add { left, right } => binary(left, "+", right),
        Subtract { left, right } => binary(left, "−", right),
        Multiply { left, right } => binary(left, "×", right),
        Equal { left, right } => binary(left, "=", right),
        Less { left, right } => binary(left, "<", right),
        LessEqual { left, right } => binary(left, "≤", right),
        And { left, right } => binary(left, "and", right),
        Or { left, right } => binary(left, "or", right),
        Divide {
            left,
            right,
            scale,
            rounding,
            on_zero,
        } => {
            let zero = match on_zero {
                OnZero::Error => "",
                OnZero::Null => ", null when dividing by zero",
            };
            let quotient = binary(left, "÷", right);
            format!("round({quotient}, {}{zero})", places(*scale, *rounding))
        }
        Not { expr } => format!("not {}", operand(expr)),
        IsNull { expr } => format!("{} is null", operand(expr)),
        ValidOn {
            date,
            valid_from,
            valid_to,
        } => format!(
            "{} ≤ {} < {}",
            operand(valid_from),
            operand(date),
            operand(valid_to)
        ),
        Coalesce { values } => format!("first not null of ({})", list(values)),
        Case {
            condition,
            then,
            otherwise,
        } => format!(
            "if {} then {} else {}",
            formula(condition),
            formula(then),
            formula(otherwise)
        ),
        Cast { expr, data_type } => format!("{}({})", type_name(data_type), formula(expr)),
        Quantize {
            expr,
            scale,
            rounding,
        } => format!("round({}, {})", formula(expr), places(*scale, *rounding)),
        Trim { expr } => format!("trim({})", formula(expr)),
        Upper { expr } => format!("upper({})", formula(expr)),
        Lower { expr } => format!("lower({})", formula(expr)),
        JoinText { values, separator } if separator.is_empty() => {
            format!("join({})", list(values))
        }
        JoinText { values, separator } => {
            format!("join({} with {separator:?} between)", list(values))
        }
        Slice { expr, start, end } => {
            let end = end.map_or("the end".into(), |end| end.to_string());
            format!("characters({} from {start} to {end})", formula(expr))
        }
        Part {
            expr,
            separator,
            index,
        } => format!("part({} by {separator:?}, {index})", formula(expr)),
        Replace { expr, old, new } => {
            format!("replace({}, {old:?} with {new:?})", formula(expr))
        }
        RegexMatch { expr, pattern } => {
            format!("regex_match({}, {:?})", formula(expr), pattern.source())
        }
        RegexExtract {
            expr,
            pattern,
            group,
        } => format!(
            "regex_extract({}, {:?}, {group})",
            formula(expr),
            pattern.source()
        ),
        RegexReplace {
            expr,
            pattern,
            replacement,
        } => format!(
            "regex_replace({}, {:?}, {replacement:?})",
            formula(expr),
            pattern.source()
        ),
        Pad {
            expr,
            length,
            fill,
            side,
        } => format!(
            "pad({}, {length} with {fill:?} at the {side})",
            formula(expr)
        ),
        AddDays { expr, days } => format!("{} + {} days", operand(expr), operand(days)),
        AddMonths { expr, months } => format!("{} + {} months", operand(expr), operand(months)),
        DaysBetween { start, end } => format!("days({} to {})", operand(start), operand(end)),
        ToDate { expr, timezone } => format!("to_date({}, {timezone:?})", formula(expr)),
        ToTimestamp { expr, timezone } => format!("to_timestamp({}, {timezone:?})", formula(expr)),
        Year { expr, timezone } => zoned("year", expr, timezone.as_deref()),
        Quarter { expr, timezone } => zoned("quarter", expr, timezone.as_deref()),
        Month { expr, timezone } => zoned("month", expr, timezone.as_deref()),
        Week { expr, timezone } => zoned("week", expr, timezone.as_deref()),
        Day { expr, timezone } => zoned("day", expr, timezone.as_deref()),
        DayOfWeek { expr, timezone } => zoned("day_of_week", expr, timezone.as_deref()),
        Hour { expr, timezone } => zoned("hour", expr, timezone.as_deref()),
        Truncate {
            expr,
            unit,
            timezone,
        } => match timezone {
            Some(tz) => format!("truncate({}, {unit}, {tz:?})", formula(expr)),
            None => format!("truncate({}, {unit})", formula(expr)),
        },
        AddSeconds { expr, seconds } => {
            format!("{} + {} seconds", operand(expr), operand(seconds))
        }
        SecondsBetween { start, end } => {
            format!("seconds({} to {})", operand(start), operand(end))
        }
        Aggregate {
            relationship,
            function,
            order_statistic,
            field,
            expr,
            filter,
        } => {
            let input = expr.as_deref().map(formula).or_else(|| field.clone());
            let over = match input {
                Some(input) => format!("{input} over {relationship}"),
                None => relationship.clone(),
            };
            reduced(
                *function,
                &over,
                filter.as_deref(),
                order_statistic.as_deref(),
            )
        }
    }
}

/// A measure of a grouped output as a formula.
pub(crate) fn measure_formula(a: &GroupAggregate) -> String {
    let input = match a.function {
        AggregateFunction::CountRecords => "rows".into(),
        _ => formula(&a.expr),
    };
    reduced(
        a.function,
        &input,
        a.filter.as_ref(),
        a.order_statistic.as_deref(),
    )
}

fn reduced(
    function: AggregateFunction,
    input: &str,
    filter: Option<&Expr>,
    options: Option<&OrderStatistic>,
) -> String {
    let name = match function {
        AggregateFunction::CountRecords => "count",
        AggregateFunction::CountNonNull => "count not null",
        AggregateFunction::CountDistinct => "count distinct",
        AggregateFunction::Sum => "sum",
        AggregateFunction::Min => "min",
        AggregateFunction::Max => "max",
        AggregateFunction::Median => "median",
        AggregateFunction::Percentile => "percentile",
    };
    let only = filter.map_or(String::new(), |f| format!(" where {}", formula(f)));
    let options = options.map_or(String::new(), |options| {
        let fraction = options.fraction.as_ref().map_or(String::new(), |fraction| {
            format!(", fraction {}", literal(fraction))
        });
        format!(
            "{fraction}, {:?}, {}",
            options.interpolation,
            places(options.scale, options.rounding)
        )
    });
    format!("{name}({input}{options}{only})")
}

fn binary(left: &Expr, sign: &str, right: &Expr) -> String {
    format!("{} {sign} {}", operand(left), operand(right))
}

/// `e` inside another expression, in brackets unless it reads as one term.
fn operand(e: &Expr) -> String {
    use Expr::*;
    let text = formula(e);
    match e {
        Literal { .. }
        | Field { .. }
        | Feature { .. }
        | Cast { .. }
        | Quantize { .. }
        | Divide { .. }
        | Trim { .. }
        | Upper { .. }
        | Lower { .. }
        | JoinText { .. }
        | Slice { .. }
        | Part { .. }
        | Replace { .. }
        | RegexMatch { .. }
        | RegexExtract { .. }
        | RegexReplace { .. }
        | Pad { .. }
        | DaysBetween { .. }
        | ToDate { .. }
        | ToTimestamp { .. }
        | Year { .. }
        | Quarter { .. }
        | Month { .. }
        | Week { .. }
        | Day { .. }
        | DayOfWeek { .. }
        | Hour { .. }
        | Truncate { .. }
        | SecondsBetween { .. }
        | Aggregate { .. } => text,
        _ => format!("({text})"),
    }
}

fn places(scale: u8, rounding: crate::scalar::Rounding) -> String {
    use crate::scalar::Rounding::*;
    match rounding {
        HalfEven => format!("{scale}"),
        TowardZero => format!("{scale} toward zero"),
        Ceiling => format!("{scale} upward"),
        AwayFromZero => format!("{scale} away from zero"),
        HalfAwayFromZero => format!("{scale} half away from zero"),
    }
}

fn list(values: &[Expr]) -> String {
    values.iter().map(formula).collect::<Vec<_>>().join(", ")
}

fn literal(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Boolean { value } => value.to_string(),
        Value::String { value } => format!("{value:?}"),
        Value::Int64 { value }
        | Value::Decimal { value }
        | Value::Date { value }
        | Value::Timestamp { value } => value.to_string(),
    }
}

fn zoned(name: &str, expr: &Expr, timezone: Option<&str>) -> String {
    match timezone {
        Some(tz) => format!("{name}({}, {tz:?})", formula(expr)),
        None => format!("{name}({})", formula(expr)),
    }
}

fn type_name(t: &Type) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|t| t["kind"].as_str().map(str::to_owned))
        .unwrap_or_default()
}
