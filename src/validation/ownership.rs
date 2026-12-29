//! Whether a value belongs to its own record or is repeated from a coarser one, which a
//! lookup found or which surrounds the record in its file. Only a value the record owns
//! may be added up.
use super::{
    declarations::field,
    error,
    expressions::{children, expression_type},
};
use crate::model::*;
use std::collections::BTreeSet;

/// The grain a value belongs to, relative to an output anchor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ownership {
    /// A literal: no grain.
    Constant,
    /// Owned by the recipient (anchor) record, including per-anchor detail aggregates.
    Owned,
    /// Read from an outer level of the record's own file, so it is the same on every
    /// record below that level.
    Repeated,
    /// Repeated context from a coarser record along a to-one path.
    Broadcast,
    /// A window result or an already reduced context value.
    Context,
}

impl Ownership {
    pub(super) fn name(self) -> &'static str {
        match self {
            Ownership::Constant => "constant",
            Ownership::Owned => "owned",
            Ownership::Repeated => "repeated",
            Ownership::Broadcast | Ownership::Context => "broadcast",
        }
    }
    /// The ownership that `expand` recorded for a column that another output reads.
    pub(super) fn of_column(r: &Recipe, output: &str, column: &str) -> Self {
        match field(r, output, column).map(|f| f.path.as_str()) {
            Ok("constant") => Ownership::Constant,
            Ok("owned") => Ownership::Owned,
            Ok("repeated") => Ownership::Repeated,
            Ok("reduced_context") => Ownership::Context,
            _ => Ownership::Broadcast,
        }
    }
}

/// The ownership of a field that `anchor` has itself: a source, a population, which
/// has its recipients' fields, or an output that a later one reads.
pub(super) fn own_field(r: &Recipe, anchor: &str, name: &str) -> Ownership {
    if r.output(anchor).is_some() {
        return Ownership::of_column(r, anchor, name);
    }
    let read = r.population(anchor).map_or(anchor, |p| &p.recipients);
    match r.source(read) {
        Some(source) if source.projection.repeats(name) => Ownership::Repeated,
        _ => Ownership::Owned,
    }
}

/// Ownership of an expression. Any additive broadcast or repeated term makes the
/// result so (summing it would count the context once per recipient), while a
/// product with a recipient-owned factor is owned by the recipient, such as a line
/// quantity times a broadcast unit rate. So is a date or a count of days made from one
/// of the recipient's own, such as the days from a broadcast due date to the day a
/// line was paid. A quotient follows its numerator: a line
/// charge over a broadcast total is owned, a broadcast fee over a line quantity
/// is not.
///
/// A column of an output keeps its own ownership when a later output reads it, so
/// a repeated value does not become additive by being renamed or added to.
pub(super) fn ownership(e: &Expr, r: &Recipe, anchor: &str) -> Ownership {
    let read = |source: &str, name: &str, path: &[String]| {
        if !path.is_empty() || source != anchor {
            Ownership::Broadcast
        } else {
            own_field(r, anchor, name)
        }
    };
    combined_ownership(e, r, &read, &mut BTreeSet::new())
}

/// [`ownership`] with `read` giving the ownership of each field. `seen` holds the
/// features being followed.
pub(super) fn combined_ownership(
    e: &Expr,
    r: &Recipe,
    read: &dyn Fn(&str, &str, &[String]) -> Ownership,
    seen: &mut BTreeSet<String>,
) -> Ownership {
    let combine = |parts: Vec<Ownership>, product: bool| {
        let has = |o| parts.contains(&o);
        if product && has(Ownership::Owned) {
            return Ownership::Owned;
        }
        [
            Ownership::Context,
            Ownership::Broadcast,
            Ownership::Repeated,
            Ownership::Owned,
        ]
        .into_iter()
        .find(|o| has(*o))
        .unwrap_or(Ownership::Constant)
    };
    match e {
        Expr::Literal { .. } => Ownership::Constant,
        Expr::Field {
            source,
            field,
            path,
        } => read(source, field, path),
        Expr::Aggregate { .. } => Ownership::Owned,
        Expr::Feature { id } => {
            if !seen.insert(id.clone()) {
                return Ownership::Constant;
            }
            let result = r.feature(id).map_or(Ownership::Constant, |f| {
                combined_ownership(&f.expr, r, read, seen)
            });
            seen.remove(id);
            result
        }
        Expr::Multiply { left: a, right: b }
        | Expr::AddDays { expr: a, days: b }
        | Expr::AddMonths { expr: a, months: b }
        | Expr::DaysBetween { start: a, end: b }
        | Expr::AddSeconds {
            expr: a,
            seconds: b,
        }
        | Expr::SecondsBetween { start: a, end: b } => combine(
            vec![
                combined_ownership(a, r, read, seen),
                combined_ownership(b, r, read, seen),
            ],
            true,
        ),
        // A share of something is owned as that something is. Only a constant
        // numerator leaves the divisor to decide.
        Expr::Divide { left, right, .. } => match combined_ownership(left, r, read, seen) {
            Ownership::Constant => combined_ownership(right, r, read, seen),
            owner => owner,
        },
        Expr::Case {
            then, otherwise, ..
        } => combine(
            vec![
                combined_ownership(then, r, read, seen),
                combined_ownership(otherwise, r, read, seen),
            ],
            false,
        ),
        _ => combine(
            children(e)
                .into_iter()
                .map(|child| combined_ownership(child, r, read, seen))
                .collect(),
            false,
        ),
    }
}

/// Refuse to add up `e` over the records of `anchor` when it repeats on them from an
/// outer level of their file. `what` names the sum.
pub(super) fn check_not_repeated(what: &str, e: &Expr, r: &Recipe, anchor: &str) -> Result<()> {
    if ownership(e, r, anchor) != Ownership::Repeated {
        return Ok(());
    }
    let field = repeated_field(e, r, &mut BTreeSet::new()).unwrap_or(anchor.into());
    Err(error(
        "GRAIN_VIOLATION",
        format!(
            "{what} sums {field}, which comes from an outer level of the file and repeats on every record below it, so it would be counted once for each"
        ),
    )
    .with_remediation(
        "Read the field in a source with one row per record of that level, and sum it there.",
    ))
}

/// The first field in `e` that repeats, as `source.field`.
fn repeated_field(e: &Expr, r: &Recipe, seen: &mut BTreeSet<String>) -> Option<String> {
    match e {
        Expr::Field {
            source,
            field,
            path,
        } => (path.is_empty() && own_field(r, source, field) == Ownership::Repeated)
            .then(|| format!("{source}.{field}")),
        Expr::Feature { id } if seen.insert(id.clone()) => {
            repeated_field(&r.feature(id)?.expr, r, seen)
        }
        _ => children(e)
            .into_iter()
            .find_map(|child| repeated_field(child, r, seen)),
    }
}

/// A population-output column is additive when it is numeric and owned by the
/// member; broadcast context and constants are excluded from totals.
pub(crate) fn additive(r: &Recipe, out: &Output, c: &Column) -> bool {
    matches!(
        expression_type(&c.expr, r),
        Ok(Some(Type::Int64 | Type::Decimal))
    ) && ownership(&c.expr, r, &out.anchor) == Ownership::Owned
}
