//! What an allocation shares a quantity out over: each member of a population, its
//! weight and its partition.
use super::{
    batches::{BatchErrors, Failure, LINE_CHUNK, Part},
    check, engine_error,
    expressions::{LineTotals, OutputExpression, features, share_totals},
    lookups::{Matches, Outcome, resolve_path},
    records::{Fetched, Records, View, fetch_batch, spill_projections},
    status::RowStatus,
};
use crate::model::*;
use crate::parallel;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

/// The members of an output's population, as one of its allocations sees them.
#[derive(Default)]
pub(super) struct AllocationMembers {
    pub(super) members: Vec<crate::allocation::Member>,
    /// For each member, the lookups its weight read that did not resolve. They
    /// become part of a recipient's row status.
    pub(super) weight_reasons: Vec<Vec<Outcome>>,
    /// Serialized bytes of all of them.
    pub(super) bytes: usize,
}

/// The expressions of an allocation, prepared once for all members.
struct Shares<'a> {
    features: BTreeMap<&'a str, &'a Expr>,
    recipient_filter: Option<OutputExpression<'a>>,
    weight: OutputExpression<'a>,
}

impl<'a> Shares<'a> {
    fn new(recipe: &'a Recipe, output: &Output, a: &'a Allocation) -> Self {
        let features = features(recipe);
        let new = |expr| OutputExpression::new(expr, recipe, output, &features);
        let mut recipient_filter = a.recipient_filter.as_ref().map(new);
        let mut weight = new(&a.weight);
        share_totals(recipient_filter.iter_mut().chain([&mut weight]));
        Self {
            features,
            recipient_filter,
            weight,
        }
    }
}

/// What a worker made of one part of the members.
struct MadeMembers {
    part: Part,
    /// Each member, why its weight did not resolve, and its serialized bytes.
    entries: Vec<(crate::allocation::Member, Vec<Outcome>, usize)>,
    failure: Option<Failure>,
}

/// Every member of `output`'s population as allocation `a` sees it: whether it is a
/// recipient, its weight and its partition. Members are derived in batches of
/// `limits.batch_rows`, each first reading the spilled records it reaches. The
/// serialized bytes of what is kept are added to `retained`.
pub(super) fn allocation_members(
    records: Records<'_>,
    matches: &Matches,
    (output, a): (&Output, &Allocation),
    policy: &Policy,
    retained: &mut usize,
    cancel: &AtomicBool,
) -> Result<AllocationMembers> {
    let recipe = records.recipe;
    let count = records.count(&output.anchor);
    let anchor = recipe.source(&output.anchor);
    let identity = anchor.map(|s| s.identity.as_slice()).unwrap_or_default();
    let projections = spill_projections(
        records,
        std::iter::once(&a.weight).chain(&a.recipient_filter),
        (&output.anchor, identity),
    );
    let shares = Shares::new(recipe, output, a);
    let fetch = |lines| {
        let reads = (output.anchor.as_str(), Some(&projections));
        fetch_batch(records, matches, reads, lines, cancel)
    };
    let member = |index, fetched: &Fetched| {
        if index % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let view = View {
            held: records.sources,
            batch: None,
            fetched,
        };
        let row = view.row(&output.anchor, index);
        let (member, reasons) = allocation_member(
            recipe,
            &view,
            matches,
            (output, a, &shares),
            (index, row),
            identity,
        )?;
        let bytes = entry_size(&member, &reasons)?;
        Ok((member, reasons, bytes))
    };
    let work = |part: Part| {
        let mut entries = Vec::with_capacity(part.lines.len());
        let failure = match fetch(part.lines.clone()) {
            Err(error) => Some(Failure::Read(error)),
            Ok(fetched) => part
                .lines
                .clone()
                .try_for_each(|index| {
                    entries.push(member(index, &fetched)?);
                    Ok(())
                })
                .map_err(Failure::Line)
                .err(),
        };
        MadeMembers {
            part,
            entries,
            failure,
        }
    };
    let mut kept = AllocationMembers {
        members: Vec::with_capacity(count),
        weight_reasons: Vec::with_capacity(count),
        bytes: 0,
    };
    let mut keep = |entries: Vec<_>| {
        for (member, reasons, bytes) in entries {
            kept.bytes = kept.bytes.saturating_add(bytes);
            *retained = retained.saturating_add(bytes);
            if *retained > policy.limits.retained_bytes {
                let created = kept.members.len();
                return Err(over_retained_bytes(output, a, *retained, created, policy));
            }
            kept.members.push(member);
            kept.weight_reasons.push(reasons);
        }
        Ok(())
    };
    let batch = policy.limits.batch_rows.max(1);
    let size = batch.min(LINE_CHUNK);
    let threads = if count > size { parallel::workers() } else { 1 };
    let mut errors = BatchErrors::default();
    parallel::ordered(
        threads,
        work,
        |submit| Part::all(count, batch, size).try_for_each(submit),
        |made| {
            check(cancel)?;
            errors.apply(&made.part, made.failure, fetch, |failure| {
                keep(made.entries)?;
                failure.map_or(Ok(()), Err)
            })
        },
    )?;
    Ok(kept)
}

fn over_retained_bytes(
    output: &Output,
    a: &Allocation,
    retained: usize,
    created: usize,
    policy: &Policy,
) -> Error {
    Error::new(
        "RESOURCE_LIMIT",
        Phase::Execution,
        format!(
            "entries of allocation {} bring retained source and allocation bytes to {retained}, more than limits.retained_bytes ({}); {created} entries were created",
            a.name, policy.limits.retained_bytes
        ),
    )
    .with_subject(format!("output:{}/allocation:{}", output.id, a.name))
    .with_check("budget")
}

/// The serialized bytes of what allocation keeps of one member until every
/// partition is assigned.
fn entry_size(member: &crate::allocation::Member, reasons: &[Outcome]) -> Result<usize> {
    let reasons: Vec<(RowStatus, &Option<String>)> =
        reasons.iter().map(|o| (o.status, &o.reason)).collect();
    crate::admission::serialized_size(&(
        &member.identity,
        member.recipient,
        &member.weight,
        member.partition,
        &member.via,
        reasons,
    ))
    .map_err(engine_error)
}

/// One member as allocation `a` sees it, and the lookups its weight read that
/// did not resolve.
fn allocation_member(
    recipe: &Recipe,
    view: &View<'_>,
    matches: &Matches,
    (output, a, shares): (&Output, &Allocation, &Shares<'_>),
    (index, row): (usize, &Row),
    identity: &[String],
) -> Result<(crate::allocation::Member, Vec<Outcome>)> {
    let mut totals = LineTotals::default();
    let mut evaluate = |expr: &OutputExpression<'_>, reasons: &mut Vec<Outcome>| {
        let mut ignored_hops = vec![];
        expr.evaluate(
            recipe,
            &shares.features,
            (view, matches, index),
            &mut totals,
            &mut |s, f, p| {
                resolve_path(
                    recipe,
                    view,
                    matches,
                    (&output.anchor, index),
                    reasons,
                    &mut ignored_hops,
                    (s, f, p),
                )
            },
        )
    };
    // Recipient filter: before normalization; false and unknown exclude.
    let recipient = match &shares.recipient_filter {
        None => true,
        Some(filter) => evaluate(filter, &mut vec![])? == (Value::Boolean { value: true }),
    };
    let mut reasons = vec![];
    let weight = if recipient {
        evaluate(&shares.weight, &mut reasons)?
    } else {
        Value::Null
    };
    reasons.retain(|o| o.status != RowStatus::Matched || o.agreed_duplicates);
    let outcome = &matches.outcomes[&a.via][index];
    let partition = (outcome.status == RowStatus::Matched
        && matches.candidates[&a.via][index].len() == 1)
        .then(|| matches.candidates[&a.via][index][0] as usize);
    let member = crate::allocation::Member {
        reference: row.reference.clone(),
        identity: identity
            .iter()
            .map(|k| row.fields.get(k).cloned().unwrap_or(Value::Null))
            .collect(),
        recipient,
        weight,
        partition,
        via: partition.is_none().then(|| {
            outcome
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} {}", a.via, outcome.status))
        }),
    };
    Ok((member, if recipient { reasons } else { vec![] }))
}
