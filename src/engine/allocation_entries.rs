//! What an allocation shares a quantity out over: each member of a population, its
//! weight and its partition.
use super::{
    LINE_CHUNK,
    expressions::{LineTotals, OutputExpression, features, share_totals},
    lookups::{Matches, Outcome, resolve_path},
    records::{Fetched, Records, fetch_batch},
    status::RowStatus,
    unmade,
};
use crate::model::*;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// For each member with any, the lookups its weight read that did not resolve. They
/// become part of a recipient's row status.
pub(super) type WeightReasons = BTreeMap<usize, Vec<Outcome>>;

/// The expressions of an allocation, prepared once for all members.
pub(super) struct Shares<'a> {
    pub(super) features: BTreeMap<&'a str, &'a Expr>,
    pub(super) recipient_filter: Option<OutputExpression<'a>>,
    pub(super) weight: OutputExpression<'a>,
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

/// The members of `output`'s population as `allocation` sees them, one by one: for what the
/// lookups of a weight say, and for what is wrong with a member that fails.
pub(super) struct Entries<'a> {
    records: Records<'a>,
    matches: &'a Matches,
    output: &'a Output,
    allocation: &'a Allocation,
    pub(super) shares: Shares<'a>,
    /// The identity fields of a member.
    pub(super) identity: &'a [String],
    pub(super) cancel: &'a AtomicBool,
}

impl<'a> Entries<'a> {
    pub(super) fn new(
        records: Records<'a>,
        matches: &'a Matches,
        (output, allocation): (&'a Output, &'a Allocation),
        cancel: &'a AtomicBool,
    ) -> Self {
        let recipe = records.recipe;
        let anchor = recipe.source(&output.anchor);
        let identity = anchor.map(|s| s.identity.as_slice()).unwrap_or_default();
        Self {
            records,
            matches,
            output,
            allocation,
            shares: Shares::new(recipe, output, allocation),
            identity,
            cancel,
        }
    }

    /// The records that `members` read.
    pub(super) fn fetch(&self, members: &[usize]) -> Fetched {
        fetch_batch(self.records, self.matches, &self.output.anchor, members)
    }

    /// The lookups that the weight of member `index` read and that did not resolve. Fails
    /// when the member does.
    pub(super) fn check(&self, index: usize, fetched: &Fetched) -> Result<Vec<Outcome>> {
        let (recipe, anchor) = (self.records.recipe, self.output.anchor.as_str());
        let mut totals = LineTotals::default();
        let mut evaluate = |expr: &OutputExpression<'_>, reasons: &mut Vec<Outcome>| {
            let mut ignored_hops = vec![];
            expr.evaluate(
                recipe,
                &self.shares.features,
                (fetched, self.matches, index),
                &mut totals,
                &mut |source, field, path| {
                    resolve_path(
                        recipe,
                        fetched,
                        self.matches,
                        (anchor, index),
                        reasons,
                        &mut ignored_hops,
                        (source, field, path),
                    )
                },
            )
        };
        let mut reasons = vec![];
        // The filter comes before anything is shared out. False and unknown both leave out.
        if let Some(filter) = &self.shares.recipient_filter {
            if evaluate(filter, &mut vec![])? != (Value::Boolean { value: true }) {
                return Ok(reasons);
            }
        }
        evaluate(&self.shares.weight, &mut reasons)?;
        reasons.retain(|o| o.status != RowStatus::Matched || o.agreed_duplicates);
        Ok(reasons)
    }

    /// What is wrong with the first of `members` that fails.
    pub(super) fn first_error(&self, members: Range<usize>) -> Error {
        let members: Vec<usize> = members.collect();
        let mut errors = members.chunks(LINE_CHUNK).flat_map(|members| {
            let fetched = self.fetch(members);
            let checked = members.iter();
            checked
                .filter_map(|&member| self.check(member, &fetched).err())
                .next()
        });
        errors.next().unwrap_or_else(|| {
            let name = &self.allocation.name;
            let message = format!("members of allocation {name} fail together and not alone");
            unmade(self.cancel, message)
        })
    }

    /// The error for `count` entries that do not fit beside what the run holds already.
    pub(super) fn over_retained_bytes(&self, retained: usize, count: usize, most: usize) -> Error {
        let name = &self.allocation.name;
        Error::new(
            "RESOURCE_LIMIT",
            Phase::Execution,
            format!(
                "the {count} entries of allocation {name} bring retained source and allocation bytes to {retained}, more than limits.retained_bytes ({most})"
            ),
        )
        .with_subject(format!("output:{}/allocation:{name}", self.output.id))
        .with_check("budget")
    }
}
