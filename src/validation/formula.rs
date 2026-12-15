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
        Aggregate {
            relationship,
            function,
            field,
            expr,
            filter,
        } => {
            let input = expr.as_deref().map(formula).or_else(|| field.clone());
            let over = match input {
                Some(input) => format!("{input} over {relationship}"),
                None => relationship.clone(),
            };
            reduced(*function, &over, filter.as_deref())
        }
    }
}

/// A measure of a grouped output as a formula.
pub(crate) fn measure_formula(a: &GroupAggregate) -> String {
    let input = match a.function {
        AggregateFunction::CountRecords => "rows".into(),
        _ => formula(&a.expr),
    };
    reduced(a.function, &input, a.filter.as_ref())
}

fn reduced(function: AggregateFunction, input: &str, filter: Option<&Expr>) -> String {
    let name = match function {
        AggregateFunction::CountRecords => "count",
        AggregateFunction::CountNonNull => "count not null",
        AggregateFunction::CountDistinct => "count distinct",
        AggregateFunction::Sum => "sum",
        AggregateFunction::Min => "min",
        AggregateFunction::Max => "max",
    };
    let only = filter.map_or(String::new(), |f| format!(" where {}", formula(f)));
    format!("{name}({input}{only})")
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
        | Pad { .. }
        | DaysBetween { .. }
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
        Value::Int64 { value } | Value::Decimal { value } | Value::Date { value } => {
            value.to_string()
        }
    }
}

fn type_name(t: &Type) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|t| t["kind"].as_str().map(str::to_owned))
        .unwrap_or_default()
}
