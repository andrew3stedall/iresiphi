//! Share quantities out over the members of a population by column. `crate::allocation` has
//! the rules, and divides the numbers that need more than 128 bits.
use super::super::{
    LINE_CHUNK,
    allocation_entries::{Entries, Shares, WeightReasons},
    check, engine_error,
    finished_rows::in_parts,
    lines::{Allocated, Inputs},
    lookups::Outcome,
    matched::MatchLists,
    status::RowStatus,
    unmade,
};
use super::chunks::{Chunk, Columns, fields_of, marked};
use super::reads::Reads;
use crate::admission::{serialized_size, string_size};
use crate::allocation::{self, Assignments, Declared, Recipients, Reference, ten};
use crate::columns::{
    Cell, Cells, Coefficients, Column, Decimals, NOWHERE, Nulls, Scales, Vector, digits, part_of,
};
use crate::model::*;
use crate::scalar::MAX_PRECISION;
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;

/// Members whose weights a worker calculates at a time.
const PART_MEMBERS: usize = 16_384;
/// The least amount that is no decimal.
const TOO_LARGE: u128 = 10u128.pow(MAX_PRECISION as u32);

/// Run `allocation` of `output` over every member of its population. The run holds
/// `retained` bytes beside the entries. Gives what theirs are, too.
pub(in crate::engine) fn allocate<'a>(
    reads: &mut Reads<'a>,
    inputs: Inputs<'a>,
    (output, allocation): (&'a Output, &'a Allocation),
    retained: usize,
) -> Result<(Allocated<'a>, usize)> {
    let Inputs {
        records,
        matches,
        policy,
        cancel,
        ..
    } = inputs;
    let entries = Entries::new(records, matches, (output, allocation), cancel);
    let members = Members::new(reads, inputs, &entries, (output, allocation))?;
    let (count, bytes) = (members.count, members.bytes);
    let retained = retained.saturating_add(bytes);
    if retained > policy.limits.retained_bytes {
        return Err(entries.over_retained_bytes(retained, count, policy.limits.retained_bytes));
    }
    let declared = Declared {
        output,
        allocation,
        quantities: records.sources[&allocation.quantity.source].whole(),
        diagnostic_values: policy.diagnostic_values,
        cancel,
    };
    let held = records.every(&output.anchor);
    let reference = |member: u32| held.at(member as usize).reference();
    let mut outcome = members.allocate(&declared, &reference)?;
    outcome.summary["entries"] = count.into();
    outcome.summary["entry_bytes"] = bytes.into();
    let allocated = Allocated {
        declared: allocation,
        outcome,
        weight_reasons: members.weight_reasons,
    };
    Ok((allocated, bytes))
}

/// The members of a population as an allocation sees them.
struct Members {
    count: usize,
    /// Which of them are no recipients. None when all of them are.
    left_out: Nulls,
    /// The weight of each recipient.
    weights: Vector,
    /// Their identity, one field after another.
    identity: Vec<Vector>,
    /// The quantity record that each belongs to, or [`NOWHERE`].
    partitions: Arc<Vec<u32>>,
    /// Those that belong to none, in order, and what their lookup says.
    without: Vec<(u32, Arc<str>)>,
    weight_reasons: WeightReasons,
    /// The serialized bytes of their entries.
    bytes: usize,
}

/// What the weights and the filter of `shares` read of each of the `count` members, and the
/// members for which the lookups of a weight say more than its value. None when no column
/// holds it.
fn columns_of<'a>(
    reads: &mut Reads<'a>,
    inputs: Inputs<'a>,
    shares: &Shares<'a>,
    (output, count): (&'a Output, usize),
) -> Option<(Columns<'a>, Vec<bool>)> {
    let Shares {
        features,
        recipient_filter,
        weight,
    } = shares;
    // Lookups that a filter reads do not say anything of a member.
    let (mut weighing, mut choosing) = (BTreeSet::new(), BTreeSet::new());
    fields_of(weight.expr, features, &mut weighing)?;
    if let Some(filter) = recipient_filter {
        fields_of(filter.expr, features, &mut choosing)?;
    }
    let mut columns = Columns::default();
    let mut odd = vec![false; count];
    for name in weighing.union(&choosing) {
        let says_more = columns.add_field(reads, &output.anchor, *name)?;
        if let Some(marks) = says_more.filter(|_| weighing.contains(name)) {
            let marked = odd.iter_mut().zip(&*marks);
            marked.for_each(|(odd, own)| *odd |= own);
        }
    }
    for expression in recipient_filter.iter().chain([weight]) {
        columns.add_totals(reads, expression, features, inputs.matches)?;
    }
    Some((columns, odd))
}

/// Some members that follow each other.
struct Weighed {
    left_out: Nulls,
    weights: Vector,
    count: usize,
}

/// Which of the members of `chunk` are recipients, and what those weigh. None when the
/// filter fails for one, or the weight of a recipient.
fn weigh<'a>(chunk: &Chunk<'_, 'a>, shares: &Shares<'a>) -> Option<Weighed> {
    let kept = match &shares.recipient_filter {
        Some(filter) => chunk.selects(&chunk.whole(filter, false)?)?,
        None => None,
    };
    let found = chunk.whole(&shares.weight, false)?;
    let is_kept = |row: usize| kept.as_ref().is_none_or(|kept| kept[row]);
    let mut failed = found.failed.iter().flatten().enumerate();
    if failed.any(|(row, failed)| *failed && is_kept(row)) {
        return None;
    }
    let weights = match &kept {
        None => found.values,
        Some(_) => {
            let place = |row| if is_kept(row) { row as u32 } else { NOWHERE };
            let places = (0..chunk.rows).map(place).collect();
            found.values.pick(&Arc::new(places))
        }
    };
    Some(Weighed {
        left_out: kept.map(|kept| kept.iter().map(|kept| !kept).collect()),
        weights,
        count: chunk.rows,
    })
}

impl Members {
    fn new<'a>(
        reads: &mut Reads<'a>,
        inputs: Inputs<'a>,
        entries: &Entries<'a>,
        (output, allocation): (&'a Output, &'a Allocation),
    ) -> Result<Self> {
        let Inputs {
            records,
            matches,
            cancel,
            ..
        } = inputs;
        let count = records.count(&output.anchor);
        let no_column = || {
            let name = &allocation.name;
            unmade(
                cancel,
                format!("no column holds what allocation {name} reads"),
            )
        };
        if count >= NOWHERE as usize {
            return Err(no_column());
        }
        let (columns, odd) =
            columns_of(reads, inputs, &entries.shares, (output, count)).ok_or_else(no_column)?;
        let mut parts = Vec::new();
        in_parts(
            0..count,
            part_of(PART_MEMBERS),
            cancel,
            |part| {
                let features = &entries.shares.features;
                let chunk = Chunk::new(&columns, features, &output.id, part.clone());
                weigh(&chunk, &entries.shares).ok_or_else(|| entries.first_error(part))
            },
            |part| {
                parts.push(part);
                Ok(())
            },
        )?;
        let any_left_out = parts.iter().any(|part| part.left_out.is_some());
        let left_out = any_left_out.then(|| {
            let mut all = Vec::with_capacity(count);
            for part in &parts {
                match &part.left_out {
                    Some(own) => all.extend_from_slice(own),
                    None => all.resize(all.len() + part.count, false),
                }
            }
            all
        });
        let weights = parts.into_iter().map(|part| (part.weights, part.count));
        let weights = Vector::join(weights.collect()).ok_or_else(no_column)?;

        let outcomes = &matches.outcomes[&allocation.via];
        let found = &matches.candidates[&allocation.via];
        let unresolved = outcomes.odd(|outcome| outcome.status != RowStatus::Matched);
        let partitions = match (found, &unresolved) {
            (MatchLists::Single(all), None) => Arc::clone(all),
            _ => {
                let resolved = |member: usize| !unresolved.as_ref().is_some_and(|all| all[member]);
                let partition = |member: usize| match found[member] {
                    [one] if resolved(member) => one,
                    _ => NOWHERE,
                };
                Arc::new((0..count).map(partition).collect())
            }
        };
        // Many members share an outcome.
        let mut texts: HashMap<*const Outcome, Arc<str>, ahash::RandomState> = HashMap::default();
        let nowhere = partitions.iter().zip(0..).filter(|(at, _)| **at == NOWHERE);
        let without = nowhere.map(|(_, member)| {
            let outcome = &outcomes[member as usize];
            let text = texts.entry(outcome).or_insert_with(|| {
                let own = outcome.reason.clone();
                own.unwrap_or_else(|| format!("{} {}", allocation.via, outcome.status))
                    .into()
            });
            (member, Arc::clone(text))
        });
        let without = without.collect();

        let identity = entries.identity.iter();
        let identity = identity.map(|name| reads.own(&output.anchor, name));
        let mut members = Self {
            count,
            left_out,
            weights,
            identity: identity.collect::<Option<_>>().ok_or_else(no_column)?,
            partitions,
            without,
            weight_reasons: WeightReasons::new(),
            bytes: 0,
        };
        members.find_reasons(&odd, entries)?;
        members.bytes = members.entry_bytes()?;
        Ok(members)
    }

    fn is_recipient(&self, member: usize) -> bool {
        !self.left_out.as_ref().is_some_and(|out| out[member])
    }

    /// Find what the lookups say that the weights of the recipients among the `odd` members
    /// read.
    fn find_reasons(&mut self, odd: &[bool], entries: &Entries<'_>) -> Result<()> {
        let odd = marked(odd).into_iter().map(|member| member as usize);
        let odd: Vec<usize> = odd.filter(|&member| self.is_recipient(member)).collect();
        for members in odd.chunks(LINE_CHUNK) {
            check(entries.cancel)?;
            let fetched = entries.fetch(members);
            for &member in members {
                let reasons = entries.check(member, &fetched)?;
                if !reasons.is_empty() {
                    self.weight_reasons.insert(member, reasons);
                }
            }
        }
        Ok(())
    }

    /// What an entry for each of them takes as JSON: a list of its identity, whether it is a
    /// recipient, its weight, its partition, why it has none and what its lookups say.
    fn entry_bytes(&self) -> Result<usize> {
        let fixed = "[[],true,,,,[]]".len() + self.identity.len().saturating_sub(1);
        let left_out = self.left_out.iter().flatten();
        let mut bytes = self.count * fixed + left_out.filter(|out| **out).count();
        for values in self.identity.iter().chain([&self.weights]) {
            bytes += values.json_size(self.count);
        }
        let null = "null".len();
        for &partition in &*self.partitions {
            bytes += match partition {
                NOWHERE => null,
                partition => digits(partition.into()) + null,
            };
        }
        for (_, via) in &self.without {
            bytes += string_size(via) as usize;
        }
        for reasons in self.weight_reasons.values() {
            let reasons = reasons.iter().map(|own| (own.status, &own.reason));
            let reasons: Vec<(RowStatus, &Option<String>)> = reasons.collect();
            bytes += serialized_size(&reasons).map_err(engine_error)? - "[]".len();
        }
        Ok(bytes)
    }

    /// Fail when a recipient weighs less than zero, or has no weight and needs one.
    fn check_weights(&self, declared: &Declared<'_>, reference: Reference<'_>) -> Result<()> {
        let rows = self.count;
        let missing = self.weights.nulls(rows);
        let is_missing = |member: usize| missing.as_ref().is_some_and(|all| all[member]);
        let recipients = (0..rows).filter(|&member| self.is_recipient(member));
        let those = |is: &dyn Fn(usize) -> bool| -> Vec<u32> {
            let those = recipients.clone().filter(|&member| is(member));
            those.map(|member| member as u32).collect()
        };
        let is_below_zero = |member: usize| match self.weights.cell(member) {
            Cell::Int64(weight) => weight < 0,
            Cell::Decimal(weight) => weight.coefficient < 0,
            _ => false,
        };
        let negative = those(&is_below_zero);
        if !negative.is_empty() {
            return Err(declared.negative_weights(&negative, reference));
        }
        if declared.allocation.null_weight != Some(NullWeight::Zero) && missing.is_some() {
            let null = those(&is_missing);
            if !null.is_empty() {
                return Err(declared.null_weights(&null, reference));
            }
        }
        Ok(())
    }

    /// Their weights at the largest scale of a recipient's, and that scale. None when they
    /// are no numbers.
    fn scaled_weights(&self) -> Option<(Weights, u8)> {
        let missing = self.weights.nulls(self.count);
        let is_missing = |member: usize| missing.as_ref().is_some_and(|all| all[member]);
        if (0..self.count).all(is_missing) {
            return Some((Weights::Narrow(vec![0; self.count]), 0));
        }
        if let Some(all) = self.weights.integers(self.count) {
            let weight = |(at, &weight): (usize, &i64)| match is_missing(at) {
                true => 0,
                false => u128::from(weight.unsigned_abs()),
            };
            let weights = all.iter().enumerate().map(weight);
            return Some((Weights::Narrow(weights.collect()), 0));
        }
        let all = self.weights.decimals(self.count)?;
        let present = all.iter().enumerate().filter(|(at, _)| !is_missing(*at));
        let scale = present.map(|(_, weight)| weight.scale).max()?;
        let each = all
            .iter()
            .enumerate()
            .map(|(at, weight)| match is_missing(at) {
                true => (0, 0),
                false => (weight.coefficient.unsigned_abs(), scale - weight.scale),
            });
        let narrow = each.clone().map(|(weight, places)| {
            let factor = 10u128.checked_pow(places.into())?;
            weight.checked_mul(factor)
        });
        let weights = match narrow.collect() {
            Some(narrow) => Weights::Narrow(narrow),
            None => {
                let wide = each.map(|(weight, places)| BigInt::from(weight) * ten(places.into()));
                Weights::Wide(wide.collect())
            }
        };
        Some((weights, scale))
    }

    /// Share the quantities out over them.
    fn allocate(
        &self,
        declared: &Declared<'_>,
        reference: Reference<'_>,
    ) -> Result<allocation::Outcome> {
        self.check_weights(declared, reference)?;
        let weights = self.scaled_weights();
        let weights = weights.ok_or_else(|| declared.not_numeric())?;
        self.share_out(declared, reference, weights)
    }

    /// The same for `weights` that have a scale.
    fn share_out(
        &self,
        declared: &Declared<'_>,
        reference: Reference<'_>,
        (weights, weight_scale): (Weights, u8),
    ) -> Result<allocation::Outcome> {
        let mut divided = Divided::new(self, weights, (declared, reference));
        let shared = declared.share(weight_scale, &mut divided)?;
        let values = divided.values(declared.allocation.scale);

        let mut without = self.without.iter().peekable();
        let mut texts: BTreeMap<Option<&str>, Arc<str>> = BTreeMap::new();
        let mut unresolved = Vec::new();
        for (&partition, member) in self.partitions.iter().zip(0..) {
            let via = without.next_if(|(at, _)| *at == member);
            let partition = (partition != NOWHERE).then_some(partition as usize);
            if self.is_recipient(member as usize) && shared.is_missing(partition) {
                let via = via.map(|(_, via)| &**via);
                let text = texts.entry(via);
                let text = text.or_insert_with(|| declared.unresolved(via).into());
                unresolved.push((member, Arc::clone(text)));
            }
        }
        let samples = unresolved.iter().take(Error::SAMPLE_CAP);
        let samples = samples.map(|(member, _)| reference(*member));
        let missing = (unresolved.len(), samples.collect());
        let left_out = self.left_out.iter().flatten().filter(|out| **out).count();
        let assignments = Assignments {
            values,
            weights: self.weights.clone(),
            left_out: self.left_out.clone(),
            partitions: Arc::clone(&self.partitions),
            unresolved,
        };
        declared.outcome(shared, assignments, self.count - left_out, missing)
    }

    /// The order of the identities of two members.
    fn compare_identity(&self, a: u32, b: u32) -> Ordering {
        let orders = self.identity.iter().map(|values| {
            match (values.cell(a as usize), values.cell(b as usize)) {
                (Cell::Int64(a), Cell::Int64(b)) => a.cmp(&b),
                (Cell::String(a), Cell::String(b)) => a.cmp(b),
                (Cell::Date(a), Cell::Date(b)) => a.cmp(&b),
                (a, b) => allocation::compare_identity(&[a.to_value()], &[b.to_value()]),
            }
        });
        let mut orders = orders.filter(|order| order.is_ne());
        orders.next().unwrap_or(Ordering::Equal)
    }
}

/// The weights of all members at one scale.
enum Weights {
    Narrow(Vec<u128>),
    /// When one of them does not fit.
    Wide(Vec<BigInt>),
}

impl Weights {
    fn of(&self, member: u32) -> BigInt {
        match self {
            Self::Narrow(all) => all[member as usize].into(),
            Self::Wide(all) => all[member as usize].clone(),
        }
    }
}

/// The recipients of each partition, and what they get.
struct Divided<'m> {
    members: &'m Members,
    declared: &'m Declared<'m>,
    reference: Reference<'m>,
    weights: Weights,
    /// The recipients, those of one partition after those of another, in member order.
    recipients: Vec<u32>,
    /// Where those of each partition start, and where the last ones end.
    starts: Vec<usize>,
    /// What each member gets, in units of the last place of the result.
    assigned: Vec<i128>,
    /// Which members get nothing, not even zero.
    missing: Vec<bool>,
}

impl<'m> Divided<'m> {
    fn new(
        members: &'m Members,
        weights: Weights,
        (declared, reference): (&'m Declared<'m>, Reference<'m>),
    ) -> Self {
        let mut starts = vec![0; declared.quantities.len() + 1];
        let each = members.partitions.iter().zip(0..);
        let each = each.filter(|&(&partition, member)| {
            partition != NOWHERE && members.is_recipient(member as usize)
        });
        for (&partition, _) in each.clone() {
            starts[partition as usize + 1] += 1;
        }
        let mut end = 0;
        for start in &mut starts {
            end += *start;
            *start = end;
        }
        let mut next = starts.clone();
        let mut recipients = vec![0; end];
        for (&partition, member) in each {
            let place = &mut next[partition as usize];
            recipients[*place] = member;
            *place += 1;
        }
        Self {
            members,
            declared,
            reference,
            weights,
            recipients,
            starts,
            assigned: vec![0; members.count],
            missing: vec![true; members.count],
        }
    }

    /// Where the recipients of `partition` are among all of them.
    fn places(&self, partition: usize) -> Range<usize> {
        self.starts[partition]..self.starts[partition + 1]
    }

    /// Divide `quantity` by the weights of the recipients of `partition`. Gives the sum of
    /// what they get. None when a number is too large.
    fn divide(&mut self, partition: usize, quantity: u128) -> Option<u128> {
        let recipients = &self.recipients[self.places(partition)];
        let Weights::Narrow(weights) = &self.weights else {
            return None;
        };
        let residual = self.declared.allocation.residual;
        let weights = recipients.iter().map(|&at| weights[at as usize]);
        let total = weights.clone().try_fold(0u128, u128::checked_add)?;
        let mut remainders = Vec::with_capacity(recipients.len());
        let mut sum = 0u128;
        for (&member, weight) in recipients.iter().zip(weights) {
            let (mut amount, left) = divide(quantity.checked_mul(weight)?, total);
            match residual {
                ResidualPolicy::LargestRemainder => remainders.push(left),
                ResidualPolicy::Report => {
                    let half = left.cmp(&(total - left));
                    let up = half.is_gt() || half.is_eq() && amount % 2 == 1;
                    amount += u128::from(up);
                }
            }
            sum = sum.checked_add(amount)?;
            self.assigned[member as usize] = i128::try_from(amount).ok()?;
        }
        if residual == ResidualPolicy::LargestRemainder {
            // Fewer units than there are recipients, one each for those that come first.
            let left = usize::try_from(quantity - sum).ok()?;
            let mut first: Vec<u32> = (0..recipients.len() as u32).collect();
            if left > 0 && left < first.len() {
                first.select_nth_unstable_by(left - 1, |&a, &b| {
                    let (a, b) = (a as usize, b as usize);
                    let larger = remainders[b].cmp(&remainders[a]);
                    let earlier = || self.members.compare_identity(recipients[a], recipients[b]);
                    larger.then_with(earlier).then(a.cmp(&b))
                });
            }
            for &place in &first[..left] {
                self.assigned[recipients[place as usize] as usize] += 1;
            }
            sum = quantity;
        }
        for &member in recipients {
            self.missing[member as usize] = false;
            if self.assigned[member as usize].unsigned_abs() >= TOO_LARGE {
                return None;
            }
        }
        Some(sum)
    }

    /// The same for numbers of any size.
    fn divide_exactly(&mut self, partition: usize, quantity: &BigInt) -> Result<BigInt> {
        let Declared {
            allocation, cancel, ..
        } = self.declared;
        let recipients = &self.recipients[self.places(partition)];
        let weights: Vec<BigInt> = recipients.iter().map(|&at| self.weights.of(at)).collect();
        let mut first: Vec<usize> = (0..recipients.len()).collect();
        first.sort_by(|&a, &b| self.members.compare_identity(recipients[a], recipients[b]));
        let mut ranks = vec![0; first.len()];
        for (rank, place) in first.into_iter().enumerate() {
            ranks[place] = rank;
        }
        let amounts = allocation::split(quantity, &weights, allocation.residual, &ranks, cancel)?;
        for (&member, amount) in recipients.iter().zip(&amounts) {
            let amount = amount.to_i128();
            let amount = amount.filter(|amount| amount.unsigned_abs() < TOO_LARGE);
            let too_large = || self.declared.too_large((self.reference)(member));
            self.assigned[member as usize] = amount.ok_or_else(too_large)?;
            self.missing[member as usize] = false;
        }
        Ok(amounts.iter().sum())
    }

    /// The amounts, which have `scale` decimal places.
    fn values(self, scale: u8) -> Vector {
        let narrow = self.assigned.iter().map(|&amount| i64::try_from(amount));
        let coefficients = match narrow.collect() {
            Ok(narrow) => Coefficients::Narrow(narrow),
            Err(_) => Coefficients::Wide(self.assigned),
        };
        let decimals = Decimals {
            coefficients,
            scales: Scales::One(scale),
        };
        let missing = self.missing.contains(&true).then_some(self.missing);
        Vector::of(Arc::new(Column::calculated(
            Cells::Decimal(decimals),
            missing,
        )))
    }
}

impl Recipients for Divided<'_> {
    fn of(&self, partition: usize) -> (usize, BigInt) {
        let recipients = &self.recipients[self.places(partition)];
        let sum = match &self.weights {
            Weights::Narrow(all) => {
                let mut weights = recipients.iter().map(|&at| all[at as usize]);
                weights.try_fold(0u128, u128::checked_add)
            }
            Weights::Wide(_) => None,
        };
        let exact = || recipients.iter().map(|&at| self.weights.of(at)).sum();
        (recipients.len(), sum.map_or_else(exact, BigInt::from))
    }

    fn share(&mut self, partition: usize, units: &BigInt) -> Result<(BigInt, BigInt)> {
        check(self.declared.cancel)?;
        let quantity = units.abs();
        let sum = quantity.to_u128();
        let sum = sum.and_then(|quantity| self.divide(partition, quantity));
        let mut sum = match sum {
            Some(sum) => sum.into(),
            None => self.divide_exactly(partition, &quantity)?,
        };
        if units.is_negative() {
            sum = -sum;
            for &member in &self.recipients[self.places(partition)] {
                self.assigned[member as usize] *= -1;
            }
        }
        let residual = units - &sum;
        Ok((sum, residual))
    }
}

/// The quotient and the remainder of two numbers. Most of them are small, and dividing
/// those takes a fraction of the time.
#[inline]
fn divide(number: u128, by: u128) -> (u128, u128) {
    match (u64::try_from(number), u64::try_from(by)) {
        (Ok(number), Ok(by)) => ((number / by).into(), (number % by).into()),
        _ => (number / by, number % by),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Building;
    use serde_json::{Value as Json, json};
    use std::sync::atomic::AtomicBool;

    struct Random(u64);

    impl Random {
        fn below(&mut self, most: u64) -> u64 {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            (self.0 >> 33) % most
        }
        fn one_in(&mut self, count: u64) -> bool {
            self.below(count) == 0
        }
        /// A number of up to `digits` digits that is not less than zero.
        fn digits(&mut self, digits: u64) -> i128 {
            let digits = self.below(digits + 1) as u32;
            let number = u128::from(self.below(1 << 30)) << 60 | u128::from(self.below(1 << 30));
            let number = number.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
            (number % 10u128.pow(digits)) as i128
        }
    }

    fn decimal(coefficient: i128, scale: u8) -> Value {
        Value::Decimal {
            value: allocation::render(&coefficient.into(), scale).into(),
        }
    }

    fn vector(values: impl Iterator<Item = Value>) -> Vector {
        let mut building = Building::default();
        values.for_each(|value| building.push(Cell::of(&value).unwrap()).unwrap());
        Vector::of(Arc::new(building.finish()))
    }

    fn reference(location: String) -> SourceReference {
        SourceReference {
            source: "s".into(),
            binding: "b".into(),
            fingerprint: "f".into(),
            location,
        }
    }

    /// One member of a population.
    struct Member {
        reference: SourceReference,
        identity: Vec<Value>,
        recipient: bool,
        weight: Value,
        partition: Option<usize>,
        via: Option<String>,
    }

    /// Members whose weights have about `digits` digits.
    fn members(random: &mut Random, count: usize, partitions: u64, digits: u64) -> Vec<Member> {
        let whole = random.one_in(2);
        let (null, without, left_out) = (random.below(9), random.below(9), random.below(9));
        let member = |at: usize| {
            let recipient = left_out == 0 || !random.one_in(left_out + 1);
            let partition = random.below(partitions + 1) as usize;
            let partition = (without == 0 || partition < partitions as usize)
                .then_some(partition % partitions as usize);
            let weight = match random.digits(digits) {
                _ if !recipient || null > 0 && random.one_in(null * 4) => Value::Null,
                weight if whole => Value::Int64 {
                    value: (weight % i128::from(i64::MAX)).to_string().into(),
                },
                weight => decimal(weight, random.below(5) as u8),
            };
            Member {
                reference: reference(at.to_string()),
                // Some have the same, though those of a population never do.
                identity: vec![
                    Value::Int64 {
                        value: random.below(3).to_string().into(),
                    },
                    Value::String {
                        value: format!("member {}", random.below(40)).into(),
                    },
                ],
                recipient,
                weight,
                partition,
                via: partition.is_none().then(|| format!("via {}", at % 2)),
            }
        };
        (0..count).map(member).collect()
    }

    fn by_column(members: &[Member]) -> Members {
        let left_out: Vec<bool> = members.iter().map(|member| !member.recipient).collect();
        let without = members.iter().zip(0..);
        let without = without.filter_map(|(member, at)| Some((at, member.via.as_deref()?.into())));
        let place = |member: &Member| member.partition.map_or(NOWHERE, |place| place as u32);
        Members {
            count: members.len(),
            left_out: left_out.contains(&true).then_some(left_out),
            weights: vector(members.iter().map(|member| member.weight.clone())),
            identity: (0..2)
                .map(|at| vector(members.iter().map(|member| member.identity[at].clone())))
                .collect(),
            partitions: Arc::new(members.iter().map(place).collect()),
            without: without.collect(),
            weight_reasons: WeightReasons::new(),
            bytes: 0,
        }
    }

    /// What comes of an allocation, in full.
    fn told(made: Result<allocation::Outcome>, count: usize) -> Json {
        match made {
            Err(error) => json!(error),
            Ok(outcome) => {
                let member = |at| {
                    let member = outcome.member(at);
                    let told = json!([member.value, member.unresolved, member.recipient]);
                    json!([told, outcome.evidence(at)])
                };
                json!({
                    "members": (0..count).map(member).collect::<Vec<_>>(),
                    "unresolved": outcome.unresolved().collect::<Vec<_>>(),
                    "partitions": outcome.partitions,
                    "summary": outcome.summary,
                    "warnings": outcome.warnings,
                })
            }
        }
    }

    /// Dividing machine integers gives what the exact division gives.
    #[test]
    fn shares_are_the_same_with_numbers_of_any_size() {
        let output = json!({"id": "out", "anchor": "people", "columns": []});
        let output: Output = serde_json::from_value(output).unwrap();
        let cancel = AtomicBool::new(false);
        // How many cases were shared out, by their policy, and how many had wide numbers.
        let (mut made, mut wide) = ([0; 2], 0);
        for seed in 0..3000 {
            let random = &mut Random(seed);
            (0..3).for_each(|_| _ = random.below(2));
            let partitions = 1 + random.below(4);
            let digits = [1, 2, 6, 18, 25, 38][random.below(6) as usize];
            let count = random.below(60) as usize;
            let members = members(random, count, partitions, digits);
            let scale = random.below(5) as u8;
            let policies = ["largest_remainder", "report"];
            let residual = random.below(2) as usize;
            let mut declared = json!({
                "name": "share", "quantity": {"source": "q", "field": "amount"},
                "partition": ["key"], "via": "via", "scale": scale,
                "weight": {"op": "field", "source": "people", "field": "weight"},
                "residual": policies[residual],
            });
            if !random.one_in(4) {
                declared["null_weight"] = "zero".into();
            }
            if !random.one_in(4) {
                declared["unallocated"] = "report".into();
            }
            let allocation: Allocation = serde_json::from_value(declared).unwrap();
            let quantity = |partition: u64| {
                let sign = if random.one_in(3) { -1 } else { 1 };
                let digits = [3, 6, 15, 36][random.below(4) as usize];
                let amount = match random.one_in(8) {
                    true => Value::Null,
                    false => decimal(sign * random.digits(digits), scale),
                };
                let fields = [
                    ("key".to_owned(), decimal(partition.into(), 0)),
                    ("amount".to_owned(), amount),
                ];
                Row {
                    field_locations: None,
                    fields: fields.into_iter().collect(),
                    raw: Default::default(),
                    reference: reference(partition.to_string()),
                }
            };
            let quantities: Vec<Row> = (0..partitions).map(quantity).collect();
            let declared = Declared {
                output: &output,
                allocation: &allocation,
                quantities: &quantities,
                diagnostic_values: false,
                cancel: &cancel,
            };
            let columns = by_column(&members);
            let reference = |at: u32| members[at as usize].reference.clone();
            let found = columns.allocate(&declared, &reference);
            made[residual] += usize::from(found.is_ok());
            wide += usize::from(found.is_ok() && digits > 18);
            let exactly = columns.scaled_weights().map(|(weights, scale)| {
                let each = (0..count as u32).map(|member| weights.of(member));
                (Weights::Wide(each.collect()), scale)
            });
            let exactly = columns
                .check_weights(&declared, &reference)
                .and_then(|()| columns.share_out(&declared, &reference, exactly.unwrap()));
            let found = told(found, count);
            assert_eq!(found, told(exactly, count), "{seed}");
        }
        assert!(
            made.iter().all(|made| *made > 500) && wide > 100,
            "{made:?} {wide}"
        );
    }

    #[test]
    fn a_share_that_no_decimal_holds_names_its_recipient() {
        let output = json!({"id": "out", "anchor": "people", "columns": []});
        let output: Output = serde_json::from_value(output).unwrap();
        let allocation = json!({
            "name": "share", "quantity": {"source": "q", "field": "amount"},
            "partition": ["key"], "via": "via", "scale": 4,
            "weight": {"op": "field", "source": "people", "field": "weight"},
            "residual": "report",
        });
        let allocation: Allocation = serde_json::from_value(allocation).unwrap();
        let amount = ("amount".to_owned(), decimal(10i128.pow(36), 0));
        let quantities = [Row {
            field_locations: None,
            fields: [amount].into_iter().collect(),
            raw: Default::default(),
            reference: reference("q".into()),
        }];
        let declared = Declared {
            output: &output,
            allocation: &allocation,
            quantities: &quantities,
            diagnostic_values: false,
            cancel: &AtomicBool::new(false),
        };
        let member = |weight: i128| Member {
            reference: reference(weight.to_string()),
            identity: vec![decimal(weight, 0), decimal(0, 0)],
            recipient: true,
            weight: decimal(weight, 0),
            partition: Some(0),
            via: None,
        };
        let members = [member(1), member(1000)];
        let columns = by_column(&members);
        let error = columns
            .allocate(&declared, &|at| members[at as usize].reference.clone())
            .err()
            .expect("the second share has 40 digits");
        assert_eq!(error.code, "ARITHMETIC_OVERFLOW");
        assert_eq!(error.samples[0].location, "1000");
    }
}
