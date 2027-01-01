//! Warn about a comparison of `_status` with a word that the rows never have. It finds
//! nothing, or everything, so a table of exceptions could stay empty without a reason.
use super::{error, expressions::children};
use crate::engine::RowStatus;
use crate::model::*;
use std::collections::BTreeSet;

/// What a row of a source or a population can be.
const LINE: [RowStatus; 4] = [
    RowStatus::Matched,
    RowStatus::Unmatched,
    RowStatus::Ambiguous,
    RowStatus::Duplicate,
];
/// What a row of a summary can be.
const GROUP: [RowStatus; 3] = [
    RowStatus::Matched,
    RowStatus::Unresolved,
    RowStatus::Incomplete,
];

fn is_summary(out: &Output) -> bool {
    !out.aggregates.is_empty() || !out.group_by.is_empty()
}

/// Every status that the rows `out` reads can have, through stacks and windows.
fn read_statuses(r: &Recipe, out: &Output) -> BTreeSet<RowStatus> {
    let mut found = BTreeSet::new();
    let (mut parts, mut seen) = (vec![out], BTreeSet::new());
    while let Some(part) = parts.pop() {
        for id in std::iter::once(&part.anchor).chain(&part.stack) {
            match r.output(id) {
                None => found.extend(LINE),
                Some(read) if is_summary(read) => found.extend(GROUP),
                Some(read) if seen.insert(&read.id) => parts.push(read),
                Some(_) => {}
            }
        }
    }
    found
}

/// The texts that `e` compares the status of a row of `out` with.
fn compared<'e>(e: &'e Expr, out: &Output, found: &mut Vec<&'e str>) {
    if let Expr::Equal { left, right } = e {
        for (one, other) in [(left, right), (right, left)] {
            if let Expr::Field { source, field, .. } = &**one
                && *source == out.id
                && field == "_status"
                && let Expr::Literal {
                    value: Value::String { value },
                } = &**other
            {
                found.push(value);
            }
        }
    }
    for child in children(e) {
        compared(child, out, found);
    }
}

/// A warning for each word that a predicate or a calculated column of `r` compares a
/// status with and that no row it runs for can have.
pub(super) fn impossible_statuses(r: &Recipe) -> Vec<Error> {
    let mut warnings = Vec::new();
    for out in &r.outputs {
        let lines = read_statuses(r, out);
        let own = match is_summary(out) {
            true => GROUP.into(),
            false => lines.clone(),
        };
        let id = &out.id;
        let measures = out.aggregates.iter().filter_map(|a| {
            let subject = format!("output:{id}/aggregate:{}", a.name);
            Some((subject, a.filter.as_ref()?, &lines))
        });
        let computed = out.computed.iter();
        let computed =
            computed.map(|c| (format!("output:{id}/computed:{}", c.name), &c.expr, &own));
        let filter = out.filter.iter();
        let filter = filter.map(|e| (format!("output:{id}/filter"), e, &own));
        for (subject, e, possible) in filter.chain(measures).chain(computed) {
            let mut words = Vec::new();
            compared(e, out, &mut words);
            let mut said = BTreeSet::new();
            words.retain(|word| said.insert(*word));
            for word in words {
                if possible.iter().any(|status| status.as_str() == word) {
                    continue;
                }
                let can: Vec<_> = possible.iter().map(|status| status.as_str()).collect();
                let message = format!(
                    "{subject} compares _status with {word:?}, which none of its rows can have; they can be {}",
                    can.join(", ")
                );
                let warning = error("IMPOSSIBLE_STATUS", message)
                    .warning()
                    .with_subject(subject.clone())
                    .with_check("expressions")
                    .with_outputs(vec![id.clone()])
                    .with_remediation(
                        "Compare with a status that the rows can have. _status != \"matched\" finds every row with a problem.",
                    );
                warnings.push(warning);
            }
        }
    }
    warnings
}
