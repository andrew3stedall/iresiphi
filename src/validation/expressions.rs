//! Give the type of an expression, or say why it has none.
use super::{
    declarations::{field, part_of, relationship},
    error,
    ownership::check_not_repeated,
    values::value_type,
};
use crate::{model::*, text::LONGEST_PAD};
use smallvec::{SmallVec, smallvec};
use std::collections::BTreeSet;

pub(super) fn check_scale(scale: u8) -> Result<()> {
    if scale > crate::scalar::MAX_PRECISION {
        return Err(error("INVALID_TYPE", "decimal scale must be at most 38"));
    }
    Ok(())
}

/// The one type that both values have.
fn compatible(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>> {
    match (a, b) {
        (None, b) => Ok(b),
        (a, None) => Ok(a),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        _ => Err(error("TYPE_MISMATCH", "explicit cast required")),
    }
}

/// Fail unless the type is Boolean, or that of a bare null.
pub(super) fn boolean(t: Option<Type>) -> Result<()> {
    if t.is_some() && t != Some(Type::Boolean) {
        return Err(error("TYPE_MISMATCH", "Boolean required"));
    }
    Ok(())
}

/// The type of an operation on text, which is text. Fails for any other input.
fn text(t: Option<Type>) -> Result<Option<Type>> {
    match t {
        None | Some(Type::String) => Ok(Some(Type::String)),
        _ => Err(error("TYPE_MISMATCH", "text required; cast it to string")),
    }
}

/// Fail unless the type is a date, or that of a bare null.
fn date(t: Option<Type>) -> Result<()> {
    match t {
        None | Some(Type::Date) => Ok(()),
        _ => Err(error("TYPE_MISMATCH", "date required; cast it to date")),
    }
}

/// Fail unless the type is a timestamp, or that of a bare null.
fn timestamp(t: Option<Type>) -> Result<()> {
    match t {
        None | Some(Type::Timestamp) => Ok(()),
        _ => Err(error(
            "TYPE_MISMATCH",
            "timestamp required; cast or convert it to timestamp",
        )),
    }
}

/// Validate a declared timezone string statically.
fn check_timezone(tz: &str) -> Result<()> {
    crate::dates::DeclaredTimeZone::parse(tz, Phase::Validation).map(|_| ())
}

/// Validate date/timestamp part extraction and return `Type::Int64`.
fn date_or_timestamp_part(
    t: Option<Type>,
    timezone: Option<&str>,
    hour_only: bool,
) -> Result<Option<Type>> {
    if let Some(tz) = timezone {
        check_timezone(tz)?;
    }
    match t {
        None => Ok(Some(Type::Int64)),
        Some(Type::Timestamp) => Ok(Some(Type::Int64)),
        Some(Type::Date) if hour_only => Err(error(
            "TYPE_MISMATCH",
            "hour requires a timestamp; a calendar date has no time of day",
        )),
        Some(Type::Date) if timezone.is_some() => Err(error(
            "INVALID_EXPRESSION",
            "timezone applies only to timestamps; a calendar date has no time zone",
        )),
        Some(Type::Date) => Ok(Some(Type::Int64)),
        _ => Err(error(
            "TYPE_MISMATCH",
            if hour_only {
                "timestamp required"
            } else {
                "date or timestamp required"
            },
        )),
    }
}

fn not_empty(op: &str, name: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(error(
            "INVALID_EXPRESSION",
            format!("{op} requires a {name} of at least one character"),
        ));
    }
    Ok(())
}

/// The type of an expression. `None` is the type of a bare null, which fits any other.
pub fn expression_type(e: &Expr, r: &Recipe) -> Result<Option<Type>> {
    expression_depth(e, r)?;
    infer(e, r, &mut BTreeSet::new())
}

/// `visiting` holds the features being typed, so that one that reads itself is found.
fn infer(e: &Expr, r: &Recipe, visiting: &mut BTreeSet<String>) -> Result<Option<Type>> {
    use Expr::*;
    match e {
        Literal { value } => value_type(value),
        Field {
            source,
            field,
            path,
        } => field_type(r, source, field, path),
        Feature { id } => {
            if !visiting.insert(id.clone()) {
                return Err(error("CYCLIC_DEPENDENCY", id));
            }
            let feature = r
                .feature(id)
                .ok_or_else(|| error("MISSING_REFERENCE", format!("feature {id}")))?;
            let result = infer(&feature.expr, r, visiting);
            visiting.remove(id);
            result
        }
        Divide {
            left, right, scale, ..
        } => {
            check_scale(*scale)?;
            quotient_type(infer(left, r, visiting)?, infer(right, r, visiting)?)
        }
        Add { left, right } | Subtract { left, right } | Multiply { left, right } => {
            arithmetic_type(infer(left, r, visiting)?, infer(right, r, visiting)?)
        }
        Equal { left, right } | Less { left, right } | LessEqual { left, right } => {
            let a = infer(left, r, visiting)?;
            let b = infer(right, r, visiting)?;
            compatible(a, b)?;
            Ok(Some(Type::Boolean))
        }
        And { left, right } | Or { left, right } => {
            boolean(infer(left, r, visiting)?)?;
            boolean(infer(right, r, visiting)?)?;
            Ok(Some(Type::Boolean))
        }
        Not { expr } => {
            boolean(infer(expr, r, visiting)?)?;
            Ok(Some(Type::Boolean))
        }
        IsNull { expr } => {
            infer(expr, r, visiting)?;
            Ok(Some(Type::Boolean))
        }
        ValidOn {
            date,
            valid_from,
            valid_to,
        } => {
            let mut domain: Option<Type> = None;
            for part in [date, valid_from, valid_to] {
                match infer(part, r, visiting)? {
                    None => {}
                    Some(t @ (Type::Date | Type::Timestamp)) => {
                        if let Some(prev) = &domain
                            && prev != &t
                        {
                            return Err(error(
                                "TYPE_MISMATCH",
                                "validity predicate cannot mix dates and timestamps; convert explicitly with to_date or to_timestamp",
                            ));
                        }
                        domain = Some(t);
                    }
                    _ => {
                        return Err(error(
                            "TYPE_MISMATCH",
                            "validity predicate requires dates or timestamps",
                        ));
                    }
                }
            }
            Ok(Some(Type::Boolean))
        }
        Coalesce { values } => {
            if values.is_empty() {
                return Err(error("INVALID_EXPRESSION", "coalesce requires values"));
            }
            let mut ty = None;
            for v in values {
                ty = compatible(ty, infer(v, r, visiting)?)?;
            }
            Ok(ty)
        }
        Case {
            condition,
            then,
            otherwise,
        } => {
            boolean(infer(condition, r, visiting)?)?;
            compatible(infer(then, r, visiting)?, infer(otherwise, r, visiting)?)
        }
        Cast { expr, data_type } => cast_type(infer(expr, r, visiting)?, data_type),
        Quantize { expr, scale, .. } => {
            if !matches!(infer(expr, r, visiting)?, None | Some(Type::Decimal)) {
                return Err(error("TYPE_MISMATCH", "quantize requires decimal"));
            }
            check_scale(*scale)?;
            Ok(Some(Type::Decimal))
        }
        Trim { expr } | Upper { expr } | Lower { expr } | Slice { expr, .. } => {
            text(infer(expr, r, visiting)?)
        }
        JoinText { values, .. } => {
            if values.is_empty() {
                return Err(error("INVALID_EXPRESSION", "join_text requires values"));
            }
            for v in values {
                text(infer(v, r, visiting)?)?;
            }
            Ok(Some(Type::String))
        }
        Part {
            expr, separator, ..
        } => {
            not_empty("part", "separator", separator)?;
            text(infer(expr, r, visiting)?)
        }
        Replace { expr, old, .. } => {
            not_empty("replace", "old", old)?;
            text(infer(expr, r, visiting)?)
        }
        RegexMatch { expr, pattern } => {
            pattern.regex(Phase::Validation)?;
            text(infer(expr, r, visiting)?)?;
            Ok(Some(Type::Boolean))
        }
        RegexExtract {
            expr,
            pattern,
            group,
        } => {
            let regex = pattern.regex(Phase::Validation)?;
            if *group >= regex.captures_len() {
                return Err(error(
                    "INVALID_REGEX",
                    "capture group is absent from the regular expression",
                ));
            }
            text(infer(expr, r, visiting)?)
        }
        RegexReplace { expr, pattern, .. } => {
            pattern.regex(Phase::Validation)?;
            text(infer(expr, r, visiting)?)
        }
        Pad {
            expr, length, fill, ..
        } => {
            if fill.chars().count() != 1 {
                return Err(error(
                    "INVALID_EXPRESSION",
                    format!("pad fills with one character, not {fill:?}"),
                ));
            }
            if !(1..=LONGEST_PAD).contains(length) {
                return Err(error(
                    "INVALID_EXPRESSION",
                    format!("pad makes a text of 1 to {LONGEST_PAD} characters, not {length}"),
                ));
            }
            text(infer(expr, r, visiting)?)
        }
        AddDays { expr, days: count }
        | AddMonths {
            expr,
            months: count,
        } => {
            date(infer(expr, r, visiting)?)?;
            if !matches!(infer(count, r, visiting)?, None | Some(Type::Int64)) {
                return Err(error(
                    "TYPE_MISMATCH",
                    "a number of days or months must be an integer; cast it to int64",
                ));
            }
            Ok(Some(Type::Date))
        }
        DaysBetween { start, end } => {
            date(infer(start, r, visiting)?)?;
            date(infer(end, r, visiting)?)?;
            Ok(Some(Type::Int64))
        }
        ToDate { expr, timezone } => {
            check_timezone(timezone)?;
            timestamp(infer(expr, r, visiting)?)?;
            Ok(Some(Type::Date))
        }
        ToTimestamp { expr, timezone } => {
            check_timezone(timezone)?;
            match infer(expr, r, visiting)? {
                None | Some(Type::Date | Type::String) => Ok(Some(Type::Timestamp)),
                _ => Err(error(
                    "TYPE_MISMATCH",
                    "to_timestamp requires a date or text expression",
                )),
            }
        }
        Year { expr, timezone }
        | Quarter { expr, timezone }
        | Month { expr, timezone }
        | Week { expr, timezone }
        | Day { expr, timezone }
        | DayOfWeek { expr, timezone } => {
            date_or_timestamp_part(infer(expr, r, visiting)?, timezone.as_deref(), false)
        }
        Hour { expr, timezone } => {
            date_or_timestamp_part(infer(expr, r, visiting)?, timezone.as_deref(), true)
        }
        Truncate {
            expr,
            unit,
            timezone,
        } => {
            if let Some(tz) = timezone.as_deref() {
                check_timezone(tz)?;
            }
            let sub_day = matches!(
                unit,
                TruncateUnit::Hour | TruncateUnit::Minute | TruncateUnit::Second
            );
            match infer(expr, r, visiting)? {
                None => Ok(None),
                Some(Type::Timestamp) => Ok(Some(Type::Timestamp)),
                Some(Type::Date) if sub_day => Err(error(
                    "TYPE_MISMATCH",
                    format!(
                        "cannot truncate a calendar date to {unit}; only timestamps have sub-day units"
                    ),
                )),
                Some(Type::Date) if timezone.is_some() => Err(error(
                    "INVALID_EXPRESSION",
                    "timezone applies only to timestamps; a calendar date has no time zone",
                )),
                Some(Type::Date) => Ok(Some(Type::Date)),
                _ => Err(error(
                    "TYPE_MISMATCH",
                    "truncate requires a date or timestamp",
                )),
            }
        }
        AddSeconds { expr, seconds } => {
            timestamp(infer(expr, r, visiting)?)?;
            if !matches!(infer(seconds, r, visiting)?, None | Some(Type::Int64)) {
                return Err(error(
                    "TYPE_MISMATCH",
                    "a number of seconds must be an integer; cast it to int64",
                ));
            }
            Ok(Some(Type::Timestamp))
        }
        SecondsBetween { start, end } => {
            timestamp(infer(start, r, visiting)?)?;
            timestamp(infer(end, r, visiting)?)?;
            Ok(Some(Type::Int64))
        }
        Aggregate {
            relationship: id,
            function,
            order_statistic,
            field,
            expr,
            filter,
        } => {
            let rel = relationship(r, id)?;
            if expr.is_some() && (field.is_some() || *function == AggregateFunction::CountRecords) {
                return Err(two_inputs(rel, field.is_some()));
            }
            let input = || detail_type(r, rel, field.as_deref(), expr.as_deref(), visiting);
            let result = reduced_type(*function, order_statistic.as_deref(), input)?;
            // Only an observed detail collection is reduced per anchor; reducing the
            // candidates of a to-one lookup would select among ambiguous context.
            if rel.cardinality != Cardinality::OneToMany {
                return Err(error(
                    "GRAIN_VIOLATION",
                    format!(
                        "aggregate over {} requires a one_to_many detail relationship; a to-one lookup is broadcast context",
                        rel.id
                    ),
                ));
            }
            if matches!(
                function,
                AggregateFunction::Sum | AggregateFunction::Median | AggregateFunction::Percentile
            ) {
                let named = field.as_ref().map(|field| Field {
                    source: rel.to.clone(),
                    field: field.clone(),
                    path: vec![],
                });
                if let Some(input) = expr.as_deref().or(named.as_ref()) {
                    check_not_repeated(&format!("the total over {id}"), input, r, &rel.to)?;
                }
            }
            if let Some(p) = filter {
                boolean(infer(p, r, visiting)?)?;
                detail_input(p, r, rel, &mut BTreeSet::new())?;
            }
            Ok(result)
        }
    }
}

/// The type of a field, which is read here or along a path of to-one relationships.
fn field_type(r: &Recipe, source: &str, name: &str, path: &[String]) -> Result<Option<Type>> {
    let mut end = None;
    for id in path {
        let rel = relationship(r, id)?;
        if end.is_some_and(|x| x != &rel.from) {
            return Err(error("INVALID_PATH", "disconnected relationship path"));
        }
        if rel.cardinality == Cardinality::OneToMany {
            return Err(error("GRAIN_VIOLATION", "scalar detail requires aggregate"));
        }
        end = Some(&rel.to);
    }
    if end.is_some_and(|x| x != source) {
        return Err(error("INVALID_PATH", "path does not reach source"));
    }
    Ok(Some(field(r, source, name)?.data_type.clone()))
}

fn quotient_type(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>> {
    let same = a == b || a.is_none() || b.is_none();
    if same && matches!(a.or(b), None | Some(Type::Int64 | Type::Decimal)) {
        return Ok(Some(Type::Decimal));
    }
    Err(error(
        "TYPE_MISMATCH",
        "division requires two integers or two decimals",
    ))
}

/// The type of a sum, a difference or a product.
fn arithmetic_type(a: Option<Type>, b: Option<Type>) -> Result<Option<Type>> {
    match (a, b) {
        (None, None) => Ok(None),
        (None, Some(t)) | (Some(t), None) if matches!(t, Type::Int64 | Type::Decimal) => {
            Ok(Some(t))
        }
        (Some(Type::Int64), Some(Type::Int64)) => Ok(Some(Type::Int64)),
        (Some(Type::Decimal), Some(Type::Decimal)) => Ok(Some(Type::Decimal)),
        _ => Err(error(
            "TYPE_MISMATCH",
            "arithmetic requires same numeric domains",
        )),
    }
}

fn cast_type(from: Option<Type>, to: &Type) -> Result<Option<Type>> {
    let allowed = match (&from, to) {
        (None, _) | (_, Type::String) | (Some(Type::String), _) => true,
        (Some(Type::Int64), Type::Decimal) | (Some(Type::Decimal), Type::Int64) => true,
        (Some(a), b) => a == b,
    };
    if !allowed {
        return Err(error("INVALID_CAST", "unsupported explicit conversion"));
    }
    Ok(Some(to.clone()))
}

/// An aggregate reduces one thing: a field, an expression, or the records themselves.
fn two_inputs(rel: &Relationship, has_field: bool) -> Error {
    let why = if has_field {
        "and field; declare the one it reduces"
    } else {
        "but count_records counts records and reads no value"
    };
    error(
        "INVALID_RECIPE",
        format!("aggregate over {} declares expr {why}", rel.id),
    )
}

/// The type of what an aggregate reads from each detail record.
fn detail_type(
    r: &Recipe,
    rel: &Relationship,
    name: Option<&str>,
    expr: Option<&Expr>,
    visiting: &mut BTreeSet<String>,
) -> Result<Option<Type>> {
    match (name, expr) {
        (_, Some(e)) => {
            detail_input(e, r, rel, &mut BTreeSet::new())?;
            infer(e, r, visiting)
        }
        (Some(name), None) => Ok(Some(field(r, &rel.to, name)?.data_type.clone())),
        (None, None) => Err(error("MISSING_REFERENCE", "aggregate field or expr")),
    }
}

/// The type an aggregate function gives. `input` types what it reduces, and is not
/// called for a function that reads no value.
pub(super) fn reduced_type(
    function: AggregateFunction,
    order_statistic: Option<&OrderStatistic>,
    input: impl FnOnce() -> Result<Option<Type>>,
) -> Result<Option<Type>> {
    let ordered = matches!(
        function,
        AggregateFunction::Median | AggregateFunction::Percentile
    );
    match (ordered, order_statistic) {
        (false, Some(_)) | (true, None) => {
            return Err(error(
                "INVALID_EXPRESSION",
                "only median and percentile require order_statistic options",
            ));
        }
        (true, Some(options)) => {
            check_scale(options.scale)?;
            crate::scalar::statistic_fraction(function, options, Phase::Validation)?;
        }
        (false, None) => {}
    }
    match function {
        AggregateFunction::CountRecords => Ok(Some(Type::Int64)),
        AggregateFunction::CountNonNull | AggregateFunction::CountDistinct => {
            input()?;
            Ok(Some(Type::Int64))
        }
        AggregateFunction::Sum => match input()? {
            t @ (None | Some(Type::Decimal | Type::Int64)) => Ok(t),
            _ => Err(error("TYPE_MISMATCH", "sum requires numeric input")),
        },
        AggregateFunction::Min | AggregateFunction::Max => input(),
        AggregateFunction::Median | AggregateFunction::Percentile => match input()? {
            None | Some(Type::Decimal | Type::Int64) => Ok(Some(Type::Decimal)),
            _ => Err(error(
                "TYPE_MISMATCH",
                "median and percentile require numeric input",
            )),
        },
    }
}

/// What an aggregate reduces, and its input predicate, read only the detail record
/// being reduced: a lookup inside a total would need a status of its own.
fn detail_input(
    e: &Expr,
    r: &Recipe,
    rel: &Relationship,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    match e {
        Expr::Field { source, path, .. } => {
            if *source != rel.to || !path.is_empty() {
                return Err(error(
                    "INVALID_PATH",
                    format!(
                        "an aggregate over {} may read only {} fields; to total a looked-up value, make an output with a row per {} record, then group it",
                        rel.id, rel.to, rel.to
                    ),
                ));
            }
        }
        Expr::Aggregate { .. } => {
            return Err(error(
                "GRAIN_VIOLATION",
                "an aggregate's expr and filter cannot contain nested aggregates",
            ));
        }
        Expr::Feature { id } => {
            if seen.insert(id.clone()) {
                if let Some(f) = r.feature(id) {
                    detail_input(&f.expr, r, rel, seen)?;
                }
            }
        }
        _ => {
            for child in children(e) {
                detail_input(child, r, rel, seen)?;
            }
        }
    }
    Ok(())
}

/// A null that has the type `t`.
pub(super) fn typed_null(t: Option<Type>) -> Expr {
    let null = Expr::Literal { value: Value::Null };
    match t {
        Some(data_type) => Expr::Cast {
            expr: Box::new(null),
            data_type,
        },
        None => null,
    }
}

/// The expressions directly inside `e`.
pub(crate) fn children(e: &Expr) -> SmallVec<[&Expr; 3]> {
    use Expr::*;
    match e {
        Add { left, right }
        | Subtract { left, right }
        | Multiply { left, right }
        | Divide { left, right, .. }
        | Equal { left, right }
        | Less { left, right }
        | LessEqual { left, right }
        | And { left, right }
        | Or { left, right } => smallvec![&**left, &**right],
        Not { expr }
        | IsNull { expr }
        | Cast { expr, .. }
        | Quantize { expr, .. }
        | Trim { expr }
        | Upper { expr }
        | Lower { expr }
        | Slice { expr, .. }
        | Part { expr, .. }
        | Replace { expr, .. }
        | RegexMatch { expr, .. }
        | RegexExtract { expr, .. }
        | RegexReplace { expr, .. }
        | Pad { expr, .. }
        | ToDate { expr, .. }
        | ToTimestamp { expr, .. }
        | Year { expr, .. }
        | Quarter { expr, .. }
        | Month { expr, .. }
        | Week { expr, .. }
        | Day { expr, .. }
        | DayOfWeek { expr, .. }
        | Hour { expr, .. }
        | Truncate { expr, .. } => smallvec![&**expr],
        AddDays { expr, days: count }
        | AddMonths {
            expr,
            months: count,
        }
        | AddSeconds {
            expr,
            seconds: count,
        } => smallvec![&**expr, &**count],
        DaysBetween { start, end } | SecondsBetween { start, end } => {
            smallvec![&**start, &**end]
        }
        ValidOn {
            date,
            valid_from,
            valid_to,
        } => smallvec![&**date, &**valid_from, &**valid_to],
        Coalesce { values } | JoinText { values, .. } => values.iter().collect(),
        Case {
            condition,
            then,
            otherwise,
        } => smallvec![&**condition, &**then, &**otherwise],
        Aggregate { expr, filter, .. } => expr.iter().chain(filter).map(|e| &**e).collect(),
        Literal { .. } | Field { .. } | Feature { .. } => smallvec![],
    }
}

/// Every field that `e` reads, in the order it names them, as its source, the
/// relationships it is read through and its name. Features are followed.
pub(super) fn fields_read<'a>(e: &'a Expr, r: &'a Recipe) -> Vec<(&'a str, &'a [String], &'a str)> {
    let mut reads = Vec::new();
    let mut followed = BTreeSet::new();
    let mut pending = vec![e];
    while let Some(e) = pending.pop() {
        match e {
            Expr::Field {
                source,
                field,
                path,
            } => reads.push((source.as_str(), path.as_slice(), field.as_str())),
            Expr::Feature { id } => {
                if followed.insert(id) {
                    pending.extend(r.feature(id).map(|f| &f.expr));
                }
            }
            _ => pending.extend(children(e).into_iter().rev()),
        }
    }
    reads
}

/// Conservative bound for recursive typing on an ordinary 2 MiB host thread.
/// Check iteratively before expansion (which clones expressions) or validation.
pub(crate) const EXPRESSION_DEPTH: usize = 18;

pub(super) fn expression_depth(e: &Expr, r: &Recipe) -> Result<()> {
    let mut pending = vec![(e, 0, Vec::<&str>::new())];
    while let Some((expr, depth, mut features)) = pending.pop() {
        if depth > EXPRESSION_DEPTH {
            return Err(error(
                "EXPRESSION_DEPTH",
                "expression exceeds the maximum depth of 18 (including feature references)",
            ));
        }
        if let Expr::Feature { id } = expr {
            // Leave cycles to the existing cycle diagnostic.
            if !features.contains(&id.as_str()) {
                if let Some(f) = r.feature(id) {
                    features.push(id);
                    pending.push((&f.expr, depth + 1, features));
                }
            }
        } else {
            for child in children(expr) {
                pending.push((child, depth + 1, features.clone()));
            }
        }
    }
    Ok(())
}

/// A fault for each expression of `r` that is too deep to check.
pub(super) fn too_deep(r: &Recipe) -> Vec<Error> {
    let mut roots: Vec<(String, &Expr)> = Vec::new();
    for rel in &r.relationships {
        let calculations = rel
            .matching_inputs()
            .chain(&rel.to_keys)
            .filter_map(|key| key.calculation.as_ref());
        roots.extend(calculations.map(|e| (format!("relationship:{}", rel.id), e)));
    }
    for f in &r.features {
        roots.push((format!("feature:{}", f.id), &f.expr));
    }
    for p in r.populations_by_id() {
        let filter = p.filter.iter();
        roots.extend(filter.map(|e| (format!("population:{}", p.id), e)));
    }
    for o in &r.outputs {
        let part = |kind: &str, name: &str| part_of(o, kind, name);
        for c in &o.columns {
            roots.push((part("column", &c.name), &c.expr));
        }
        let eligibility = o.eligibility.iter();
        roots.extend(eligibility.map(|e| (format!("output:{}/eligibility", o.id), e)));
        let filter = o.filter.iter();
        roots.extend(filter.map(|e| (format!("output:{}/filter", o.id), e)));
        for a in &o.aggregates {
            let read = std::iter::once(&a.expr).chain(&a.filter);
            roots.extend(read.map(|e| (part("aggregate", &a.name), e)));
        }
        for c in &o.computed {
            roots.push((part("computed", &c.name), &c.expr));
        }
        for a in &o.allocations {
            let read = std::iter::once(&a.weight).chain(&a.recipient_filter);
            roots.extend(read.map(|e| (part("allocation", &a.name), e)));
        }
    }
    let deep = |(subject, root): (String, &Expr)| {
        let fault = expression_depth(root, r).err()?;
        Some(fault.with_subject(subject))
    };
    roots.into_iter().filter_map(deep).collect()
}
