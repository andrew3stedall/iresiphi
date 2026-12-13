//! Whether a value belongs to its own record or is repeated from a coarser one. Only a
//! value the record owns may be added up.
use super::{
    declarations::{declared_output, field},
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
    /// Repeated context from a coarser record along a to-one path.
    Broadcast,
}

impl Ownership {
    pub(super) fn name(self) -> &'static str {
        match self {
            Ownership::Constant => "constant",
            Ownership::Owned => "owned",
            Ownership::Broadcast => "broadcast",
        }
    }
    /// The ownership that `expand` recorded for a column that another output reads.
    pub(super) fn of_column(r: &Recipe, output: &str, column: &str) -> Self {
        match field(r, output, column).map(|f| f.path.as_str()) {
            Ok("constant") => Ownership::Constant,
            Ok("owned") => Ownership::Owned,
            _ => Ownership::Broadcast,
        }
    }
}

/// Ownership of an expression. Any additive broadcast term makes the result
/// broadcast (summing it would count the context once per recipient), while a
/// product with a recipient-owned factor is owned by the recipient, such as a line
/// quantity times a broadcast unit rate. A quotient follows its numerator: a line
/// charge over a broadcast total is owned, a broadcast fee over a line quantity
/// is not.
///
/// A column of an output keeps its own ownership when a later output reads it, so
/// a repeated value does not become additive by being renamed or added to.
pub(super) fn ownership(e: &Expr, r: &Recipe, anchor: &str) -> Ownership {
    let read = |source: &str, name: &str, path: &[String]| {
        if !path.is_empty() || source != anchor {
            Ownership::Broadcast
        } else if declared_output(r, anchor).is_some() {
            Ownership::of_column(r, anchor, name)
        } else {
            Ownership::Owned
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
        match (product, has(Ownership::Owned), has(Ownership::Broadcast)) {
            (true, true, _) | (false, true, false) => Ownership::Owned,
            (_, _, true) => Ownership::Broadcast,
            _ => Ownership::Constant,
        }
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
            let result = r
                .features
                .iter()
                .find(|f| f.id == *id)
                .map_or(Ownership::Constant, |f| {
                    combined_ownership(&f.expr, r, read, seen)
                });
            seen.remove(id);
            result
        }
        Expr::Multiply { left, right } => combine(
            vec![
                combined_ownership(left, r, read, seen),
                combined_ownership(right, r, read, seen),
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

/// A population-output column is additive when it is numeric and owned by the
/// member; broadcast context and constants are excluded from totals.
pub(crate) fn additive(r: &Recipe, out: &Output, c: &Column) -> bool {
    matches!(
        expression_type(&c.expr, r),
        Ok(Some(Type::Int64 | Type::Decimal))
    ) && ownership(&c.expr, r, &out.anchor) == Ownership::Owned
}
