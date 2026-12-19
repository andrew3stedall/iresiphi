//! Add each population, and each output that another output reads, to the sources, so
//! that the rest of the code treats them like any other source.
use super::{
    declarations::{finished_columns, source},
    error,
    expressions::expression_type,
    output_scope::{Purpose, aggregate_type, computed_type, line_scope},
    ownership::{Ownership, combined_ownership, ownership},
};
use crate::model::*;
use std::collections::BTreeSet;

/// The rows of `out` as a source for a later output. A field's `path` holds its
/// [`Ownership`], which an output's rows have no other use for. A column whose
/// type is wrong is left out: checking `out` itself reports it first.
fn output_rows(r: &Recipe, out: &Output) -> Source {
    let grouped = !out.aggregates.is_empty();
    let owner = |e: &Expr| ownership(e, r, &out.anchor);
    let column = |name: &str| out.columns.iter().find(|c| c.name == name);
    let in_group = |name: &str| match out.aggregates.iter().find(|a| a.name == name) {
        Some(a) if a.context => Ownership::Broadcast,
        Some(a) if matches!(a.function, AggregateFunction::Min | AggregateFunction::Max) => {
            match line_scope(&a.expr, out, Purpose::Lineage).map(|e| owner(&e)) {
                Ok(Ownership::Repeated) => Ownership::Repeated,
                _ => Ownership::Owned,
            }
        }
        Some(_) => Ownership::Owned,
        None => column(name).map_or(Ownership::Constant, |c| owner(&c.expr)),
    };
    let typed = |name: &str| -> Result<(Option<Type>, Ownership)> {
        if out.allocations.iter().any(|a| a.name == name) {
            return Ok((Some(Type::Decimal), Ownership::Owned));
        }
        if grouped {
            if let Some(c) = out.computed.iter().find(|c| c.name == name) {
                let read = |_: &str, name: &str, _: &[String]| in_group(name);
                let owner = combined_ownership(&c.expr, r, &read, &mut BTreeSet::new());
                return Ok((computed_type(&c.expr, &c.name, r, out)?, owner));
            }
            if let Some(a) = out.aggregates.iter().find(|a| a.name == name) {
                return Ok((aggregate_type(a, r, out)?, in_group(name)));
            }
        }
        let c = column(name).ok_or_else(|| error("MISSING_REFERENCE", name))?;
        Ok((expression_type(&c.expr, r)?, owner(&c.expr)))
    };
    let fields = finished_columns(out)
        .into_iter()
        .filter_map(|name| {
            let (data_type, owner) = typed(name).ok()?;
            let rows = Field {
                path: owner.name().into(),
                data_type: data_type.unwrap_or(Type::String),
                nullable: true,
                header: false,
            };
            Some((name.to_owned(), rows))
        })
        .collect();
    let grain = if grouped {
        out.group_by.clone()
    } else {
        source(r, &out.anchor)
            .map(|s| s.grain.clone())
            .unwrap_or_default()
    };
    Source {
        id: out.id.clone(),
        projection: Projection {
            each: Vec::new(),
            array: None,
            fields,
        },
        identity: grain.clone(),
        grain,
        unique: Vec::new(),
    }
}

/// A copy of `r` in which each population is also a source: the recipient's
/// fields plus the period field, with the recipient identity and grain extended
/// by the period. Relationships, expressions and outputs then address members
/// the same way they address any source. The rows of an output that another output
/// reads are a source in the same way. Never serialized: canonical JSON and
/// hashes come from the declared recipe.
pub(crate) fn expand(r: &Recipe) -> Recipe {
    let mut expanded = r.clone();
    for p in &r.populations {
        let recipients = r.source(&p.recipients);
        let mut fields = recipients
            .map(|s| s.projection.fields.clone())
            .unwrap_or_default();
        fields.insert(
            p.period.field.clone(),
            Field {
                path: String::new(),
                data_type: Type::String,
                nullable: false,
                header: false,
            },
        );
        let extend = |keys: Option<&Vec<String>>| {
            let mut keys = keys.cloned().unwrap_or_default();
            keys.push(p.period.field.clone());
            keys
        };
        expanded.sources.push(Source {
            id: p.id.clone(),
            projection: Projection {
                each: Vec::new(),
                array: None,
                fields,
            },
            identity: extend(recipients.map(|s| &s.identity)),
            grain: extend(recipients.map(|s| &s.grain)),
            unique: Vec::new(),
        });
    }
    // In declared order, so an output reads what the ones before it finished.
    let read: BTreeSet<&String> = r
        .outputs
        .iter()
        .flat_map(|o| std::iter::once(&o.anchor).chain(&o.stack))
        .collect();
    for out in &r.outputs {
        if !out.stack.is_empty() {
            stack_ownership(&mut expanded, out);
        }
        if read.contains(&out.id) {
            let rows = output_rows(&expanded, out);
            expanded.sources.push(rows);
        }
    }
    expanded
}

/// A stacked output reads its anchor's columns from the rows of every part, so a
/// column is owned only as far as it is owned in all of them: a value repeated from
/// a coarser record in one part is never added up in the stack. The anchor's rows
/// take the most restricted ownership of the parts.
fn stack_ownership(expanded: &mut Recipe, out: &Output) {
    // Only an output's rows hold ownership in their paths. Stacking onto anything
    // else is reported by the check of the stack.
    let parts_are_outputs = std::iter::once(&out.anchor)
        .chain(&out.stack)
        .all(|id| expanded.output(id).is_some());
    if !parts_are_outputs {
        return;
    }
    let rank = |path: &str| match path {
        "broadcast" => 3,
        "repeated" => 2,
        "owned" => 1,
        _ => 0,
    };
    let parts: Vec<Source> = out
        .stack
        .iter()
        .filter_map(|id| expanded.sources.iter().rev().find(|s| s.id == *id).cloned())
        .collect();
    let Some(anchor) = expanded
        .sources
        .iter_mut()
        .rev()
        .find(|s| s.id == out.anchor)
    else {
        return;
    };
    for (name, field) in anchor.projection.fields.iter_mut() {
        for part in &parts {
            if let Some(other) = part.projection.fields.get(name)
                && rank(&other.path) > rank(&field.path)
            {
                field.path = other.path.clone();
            }
        }
    }
}
