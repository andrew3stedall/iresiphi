//! Allocation of a coarse quantity onto explicit population members. The
//! contract is in docs/spec/slice-2.md.
//!
//! Shares are exact: `quantity × weight ÷ sum(weights in partition)` over
//! arbitrary-precision integers, then quantized to the declared scale.
//!
//! `engine/by_column/allocations.rs` holds the recipients and divides machine integers where
//! every number fits. [`split`] does the rest, and what is said of the partitions is here.
use crate::columns::{NOWHERE, Nulls, Vector};
use crate::model::*;
use crate::names::names;
use num_bigint::BigInt;
use num_traits::{One, Signed, Zero};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Members processed between cancellation checks inside one allocation.
const CANCEL_STRIDE: usize = 1024;

fn check(cancel: &AtomicBool, index: usize) -> Result<()> {
    if index % CANCEL_STRIDE == 0 && cancel.load(Ordering::Acquire) {
        Err(Error::new("CANCELLED", Phase::Execution, "run cancelled"))
    } else {
        Ok(())
    }
}

pub(crate) fn ten(power: u32) -> BigInt {
    BigInt::from(10).pow(power)
}

/// Decimal text of `coefficient × 10^-scale`.
pub(crate) fn render(coefficient: &BigInt, scale: u8) -> String {
    let digits = coefficient.abs().to_string();
    let mut text = String::new();
    crate::scalar::write_decimal(&mut text, coefficient.is_negative(), &digits, scale)
        .expect("a String takes any text");
    text
}

/// A numeric value as an integer coefficient and its scale.
pub(crate) fn coefficient(value: &Value) -> Option<(BigInt, u8)> {
    match value {
        Value::Int64 { value } => value.parse::<i64>().ok().map(|v| (BigInt::from(v), 0)),
        Value::Decimal { value } => crate::scalar::Decimal::parse(value)
            .ok()
            .map(|d| (BigInt::from(d.coefficient), d.scale)),
        _ => None,
    }
}

/// What each recipient gets of `units`, the size of a quantity in units of the last place
/// of the result. The `weights` are not negative and their sum is positive. `rank[i]`
/// orders recipient `i` by ascending identity.
pub(crate) fn split(
    units: &BigInt,
    weights: &[BigInt],
    policy: ResidualPolicy,
    rank: &[usize],
    cancel: &AtomicBool,
) -> Result<Vec<BigInt>> {
    let total: BigInt = weights.iter().sum();
    let mut assigned = Vec::with_capacity(weights.len());
    match policy {
        ResidualPolicy::LargestRemainder => {
            let mut remainders = Vec::with_capacity(weights.len());
            for (i, w) in weights.iter().enumerate() {
                check(cancel, i)?;
                let n = units * w;
                assigned.push(&n / &total);
                remainders.push(n % &total);
            }
            let floor_sum: BigInt = assigned.iter().sum();
            let mut remaining = units - floor_sum;
            let mut order: Vec<usize> = (0..weights.len()).collect();
            order.sort_by(|&a, &b| {
                remainders[b]
                    .cmp(&remainders[a])
                    .then(rank[a].cmp(&rank[b]))
            });
            check(cancel, 0)?;
            for i in order {
                if !remaining.is_positive() {
                    break;
                }
                assigned[i] += 1;
                remaining -= 1;
            }
        }
        ResidualPolicy::Report => {
            let two = BigInt::from(2);
            for (i, w) in weights.iter().enumerate() {
                check(cancel, i)?;
                let n = units * w;
                let mut q = &n / &total;
                let twice = (n % &total) * &two;
                if twice > total || (twice == total && !(&q % &two).is_zero()) {
                    q += 1;
                }
                assigned.push(q);
            }
        }
    }
    Ok(assigned)
}

fn gcd(mut a: BigInt, mut b: BigInt) -> BigInt {
    while !b.is_zero() {
        let r = &a % &b;
        a = b;
        b = r;
    }
    a
}

/// The exact share `units × weight ÷ (total × 10^scale)` as decimal text when it
/// terminates within 38 digits; otherwise `None` and the reason.
pub(crate) fn exact_share(
    units: &BigInt,
    weight: &BigInt,
    total: &BigInt,
    scale: u8,
) -> (Option<String>, ShareStatus) {
    let numerator = units * weight;
    if numerator.is_zero() {
        return (Some("0".into()), ShareStatus::Terminates);
    }
    let denominator = total * ten(u32::from(scale));
    let g = gcd(numerator.abs(), denominator.clone());
    let numerator = numerator / &g;
    let mut rest = denominator / &g;
    let (mut twos, mut fives) = (0u32, 0u32);
    let (two, five) = (BigInt::from(2), BigInt::from(5));
    while (&rest % &two).is_zero() {
        rest /= &two;
        twos += 1;
    }
    while (&rest % &five).is_zero() {
        rest /= &five;
        fives += 1;
    }
    if !rest.is_one() {
        return (None, ShareStatus::NonTerminating);
    }
    let places = twos.max(fives);
    let denominator = two.pow(twos) * five.pow(fives);
    let digits = numerator * ten(places) / denominator;
    if places > 38 || digits.abs().to_string().len() > 38 {
        return (None, ShareStatus::TooLong);
    }
    (Some(render(&digits, places as u8)), ShareStatus::Terminates)
}

names! {
    /// How exactly evidence can write a share before it is rounded.
    pub(crate) enum ShareStatus {
        Terminates = "terminates",
        NonTerminating = "non_terminating",
        TooLong = "exceeds_38_digits",
    }
}
names! {
    /// What an allocation did with one member of the population.
    enum MemberStatus {
        Allocated = "allocated",
        /// The recipient filter left it out.
        NotRecipient = "not_recipient",
        MissingQuantity = "missing_quantity",
        /// Its partition has a quantity, and no weight to divide it by.
        Unallocated = "unallocated",
    }
}

/// What one member receives. Evidence is built on demand so unrecorded members
/// do not hold JSON objects or compute exact shares.
pub(crate) struct Assignment {
    pub value: Value,
    /// Reason the row is unresolved (a recipient whose partition has no quantity).
    pub unresolved: Option<String>,
    pub recipient: bool,
    partition: Option<u32>,
    weight: Value,
}

/// What every member receives, held by column.
pub(crate) struct Assignments {
    pub(crate) values: Vector,
    /// The weight of each recipient.
    pub(crate) weights: Vector,
    /// Which members are no recipients. None when all of them are.
    pub(crate) left_out: Nulls,
    /// The partition of each member, or [`NOWHERE`].
    pub(crate) partitions: Arc<Vec<u32>>,
    /// The recipients without a quantity, in order, and why each is unresolved.
    pub(crate) unresolved: Vec<(u32, Arc<str>)>,
}

struct PartitionInfo {
    partition: Json,
    /// What became of its recipients.
    recipients: MemberStatus,
    /// The units shared out, and the sum of the weights they were divided by.
    allocated: Option<(BigInt, BigInt)>,
}

/// What an allocation did with a member that is in `partition`, whose own is `None` when
/// there is no quantity for it.
fn status_of(info: &[PartitionInfo], recipient: bool, partition: Option<usize>) -> MemberStatus {
    match partition {
        _ if !recipient => MemberStatus::NotRecipient,
        None => MemberStatus::MissingQuantity,
        Some(partition) => info[partition].recipients,
    }
}

pub(crate) struct Outcome {
    pub(crate) members: Assignments,
    pub partitions: Vec<Json>,
    pub summary: Json,
    pub warnings: Vec<Error>,
    partition_info: Vec<PartitionInfo>,
    scale: u8,
    weight_scale: u8,
}

impl Outcome {
    /// What member `index` receives.
    pub(crate) fn member(&self, index: usize) -> Assignment {
        let all = &self.members;
        let unresolved = &all.unresolved;
        let reason = unresolved.binary_search_by_key(&index, |(at, _)| *at as usize);
        let partition = all.partitions[index];
        Assignment {
            value: all.values.cell(index).to_value(),
            unresolved: reason.ok().map(|at| unresolved[at].1.to_string()),
            recipient: self.is_recipient(index),
            partition: (partition != NOWHERE).then_some(partition),
            weight: all.weights.cell(index).to_value(),
        }
    }

    /// The amount of every member.
    pub(crate) fn values(&self) -> Vector {
        self.members.values.clone()
    }

    pub(crate) fn is_recipient(&self, index: usize) -> bool {
        !self.members.left_out.as_ref().is_some_and(|out| out[index])
    }

    /// The recipients without a quantity, whose rows are unresolved.
    pub(crate) fn unresolved(&self) -> impl Iterator<Item = usize> {
        self.members.unresolved.iter().map(|(at, _)| *at as usize)
    }

    /// Allocation evidence for member `index`, matching the partition record
    /// and computing its exact share only when evidence is recorded.
    pub(crate) fn evidence(&self, index: usize) -> Json {
        let m = self.member(index);
        let partition = m.partition.map(|p| p as usize);
        let status = status_of(&self.partition_info, m.recipient, partition);
        let info = partition.map(|p| &self.partition_info[p]);
        let share = (status == MemberStatus::Allocated).then(|| {
            let (units, weight_sum) = info
                .and_then(|p| p.allocated.as_ref())
                .expect("allocated member has partition totals");
            let weight = match &m.weight {
                Value::Null => BigInt::zero(),
                other => {
                    let (w, w_scale) = coefficient(other).expect("validated numeric weight");
                    w * ten(u32::from(self.weight_scale - w_scale))
                }
            };
            exact_share(units, &weight, weight_sum, self.scale)
        });
        let (share_text, share_status) = match &share {
            Some((text, status)) => (json!(text), json!(status)),
            None => (Json::Null, Json::Null),
        };
        json!({
            "status": status,
            "recipient": m.recipient,
            "partition": info.map(|p| &p.partition),
            "weight": if m.recipient { crate::adapters::plain_value(&m.weight) } else { Json::Null },
            "weight_rule": if m.recipient && m.weight == Value::Null { "declared_zero" } else { "declared" },
            "exact_share": share_text,
            "exact_share_terminates": share.as_ref().map(|(text, _)| text.is_some()),
            "exact_share_status": share_status,
            "assigned": crate::adapters::plain_value(&m.value),
        })
    }
}

/// The order of two identities, by their values one after another.
pub(crate) fn compare_identity(a: &[Value], b: &[Value]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = crate::eval::compare(x, y)
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                serde_json::to_string(x)
                    .unwrap_or_default()
                    .cmp(&serde_json::to_string(y).unwrap_or_default())
            });
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn plain(row: &Row, keys: &[String]) -> Json {
    Json::Object(
        keys.iter()
            .map(|k| {
                (
                    k.clone(),
                    crate::adapters::plain_value(row.fields.get(k).unwrap_or(&Value::Null)),
                )
            })
            .collect(),
    )
}

/// The error for a partition whose assigned sum plus residual is not its quantity.
/// The amounts come from the data, so they go in the error's values, which the
/// policy must allow, and never in its message.
fn conservation_error(
    name: &str,
    sum: &BigInt,
    residual: &BigInt,
    units: &BigInt,
    scale: u8,
    diagnostic_values: bool,
) -> Error {
    Error::new(
        "ALLOCATION_CONSERVATION",
        Phase::Allocation,
        format!(
            "allocation {name} does not conserve its quantity in one partition: the assigned sum plus the residual differs from the quantity"
        ),
    )
    .with_check("allocation.conservation")
    .with_values(
        diagnostic_values,
        vec![json!({
            "assigned": render(sum, scale),
            "residual": render(residual, scale),
            "quantity": render(units, scale),
        })],
    )
}

/// The reference to a member of the population.
pub(crate) type Reference<'a> = &'a dyn Fn(u32) -> SourceReference;

/// An allocation with what calculating it reads.
pub(crate) struct Declared<'a> {
    pub(crate) output: &'a Output,
    pub(crate) allocation: &'a Allocation,
    /// The records of the quantity source, each one partition.
    pub(crate) quantities: &'a [Row],
    pub(crate) diagnostic_values: bool,
    pub(crate) cancel: &'a AtomicBool,
}

/// The recipients of an allocation, in the form that the engine holds them.
pub(crate) trait Recipients {
    /// How many recipients `partition` has, and the sum of their weights at the largest
    /// scale of any.
    fn of(&self, partition: usize) -> (usize, BigInt);

    /// Share `units` out over the recipients of `partition`, whose weights are not all
    /// zero. Gives the sum of what they get, and the residual.
    fn share(&mut self, partition: usize, units: &BigInt) -> Result<(BigInt, BigInt)>;
}

/// What sharing out every quantity came to.
pub(crate) struct Shared {
    records: Vec<Json>,
    info: Vec<PartitionInfo>,
    source_total: BigInt,
    assigned_total: BigInt,
    residual_total: BigInt,
    weight_scale: u8,
}

impl Shared {
    /// Whether a recipient of `partition`, if it has one, has no quantity.
    pub(crate) fn is_missing(&self, partition: Option<usize>) -> bool {
        status_of(&self.info, true, partition) == MemberStatus::MissingQuantity
    }
}

impl Declared<'_> {
    fn subject(&self) -> String {
        format!(
            "output:{}/allocation:{}",
            self.output.id, self.allocation.name
        )
    }

    /// An error about `count` records, `of` which some are named.
    fn fail<R: std::borrow::Borrow<SourceReference>>(
        &self,
        (code, check): (&str, &str),
        message: String,
        (count, of): (usize, impl IntoIterator<Item = R>),
    ) -> Error {
        Error::new(code, Phase::Allocation, message)
            .with_subject(self.subject())
            .with_check(check)
            .with_affected(count, of)
    }

    /// The error for the recipients whose weight is less than zero.
    pub(crate) fn negative_weights(&self, of: &[u32], reference: Reference<'_>) -> Error {
        let message = format!(
            "{} recipients of allocation {} have a negative weight; weights must be zero or positive",
            of.len(),
            self.allocation.name
        );
        let samples = of.iter().map(|&member| reference(member));
        let code = ("ALLOCATION_NEGATIVE_WEIGHT", "allocation.weights");
        self.fail(code, message, (of.len(), samples))
    }

    /// The error for the recipients without a weight, when that does not mean zero.
    pub(crate) fn null_weights(&self, of: &[u32], reference: Reference<'_>) -> Error {
        let message = format!(
            "{} recipients of allocation {} have a null weight; declare null_weight \"zero\" to treat them as weight 0",
            of.len(),
            self.allocation.name
        );
        let samples = of.iter().map(|&member| reference(member));
        let code = ("ALLOCATION_NULL_WEIGHT", "allocation.weights");
        self.fail(code, message, (of.len(), samples))
    }

    /// The error for weights that are no numbers.
    pub(crate) fn not_numeric(&self) -> Error {
        Error::new("TYPE_MISMATCH", Phase::Allocation, "weight must be numeric")
            .with_subject(self.subject())
    }

    /// The error for a recipient that would get more than a decimal can hold.
    pub(crate) fn too_large(&self, recipient: SourceReference) -> Error {
        Error::new(
            "ARITHMETIC_OVERFLOW",
            Phase::Allocation,
            format!(
                "an amount assigned by allocation {} exceeds decimal precision {}",
                self.allocation.name,
                crate::scalar::MAX_PRECISION
            ),
        )
        .with_subject(self.subject())
        .with_affected(1, [recipient])
    }

    /// Why a recipient is unresolved. `via` says why it has no partition.
    pub(crate) fn unresolved(&self, via: Option<&str>) -> String {
        let Allocation { name, quantity, .. } = self.allocation;
        let missing = format!(
            "{name} unmatched: no source quantity in {}",
            quantity.source
        );
        match via {
            Some(via) => format!("{missing} ({via})"),
            None => format!("{missing} ({} is null)", quantity.field),
        }
    }

    /// Share the quantity of each partition out over `recipients`, whose largest weight
    /// scale is `weight_scale`.
    pub(crate) fn share(
        &self,
        weight_scale: u8,
        recipients: &mut impl Recipients,
    ) -> Result<Shared> {
        let Self {
            output, allocation, ..
        } = self;
        let scale = allocation.scale;
        let mut shared = Shared {
            records: Vec::with_capacity(self.quantities.len()),
            info: Vec::with_capacity(self.quantities.len()),
            source_total: BigInt::zero(),
            assigned_total: BigInt::zero(),
            residual_total: BigInt::zero(),
            weight_scale,
        };
        let (mut zero_weight, mut no_recipients) = (vec![], vec![]);
        for (p, row) in self.quantities.iter().enumerate() {
            check(self.cancel, 0)?;
            let (count, weight_sum) = recipients.of(p);
            let partition = plain(row, &allocation.partition);
            let mut record = json!({
                "output": output.id,
                "allocation": allocation.name,
                "partition": partition.clone(),
                "quantity_reference": row.reference,
                "recipient_count": count,
                "weight_sum": render(&weight_sum, weight_scale),
                "policy": allocation.residual,
            });
            let quantity = row.fields.get(&allocation.quantity.field);
            let Some((quantity, quantity_scale)) = quantity.and_then(coefficient) else {
                record["quantity"] = Json::Null;
                record["assigned_sum"] = Json::Null;
                record["residual"] = Json::Null;
                record["status"] = json!("no_quantity");
                record["conserved"] = Json::Null;
                shared.records.push(record);
                shared.info.push(PartitionInfo {
                    partition,
                    recipients: MemberStatus::MissingQuantity,
                    allocated: None,
                });
                continue;
            };
            let units = if scale >= quantity_scale {
                quantity * ten(u32::from(scale - quantity_scale))
            } else {
                let divisor = ten(u32::from(quantity_scale - scale));
                if !(&quantity % &divisor).is_zero() {
                    return Err(self.fail(
                        ("INVALID_ALLOCATION", "allocation.conservation"),
                        format!(
                            "allocation {} result scale {scale} is below quantity scale {quantity_scale}; assigned amounts could not conserve the quantity",
                            allocation.name
                        ),
                        (1, [&row.reference]),
                    ));
                }
                quantity / divisor
            };
            shared.source_total += &units;
            record["quantity"] = json!(render(&units, scale));
            if count == 0 || weight_sum.is_zero() {
                let (of, reason) = match count {
                    0 => (&mut no_recipients, "no_recipients"),
                    _ => (&mut zero_weight, "zero_weight"),
                };
                of.push(&row.reference);
                shared.residual_total += &units;
                record["assigned_sum"] = json!(render(&BigInt::zero(), scale));
                record["residual"] = json!(render(&units, scale));
                record["status"] = json!("unallocated");
                record["reason"] = json!(reason);
                record["conserved"] = json!(true);
                shared.records.push(record);
                shared.info.push(PartitionInfo {
                    partition,
                    recipients: MemberStatus::Unallocated,
                    allocated: None,
                });
                continue;
            }
            let (sum, residual) = recipients.share(p, &units)?;
            // Conservation: assigned sum plus residual equals the quantity exactly.
            let conserved = &sum + &residual == units
                && (allocation.residual == ResidualPolicy::Report || residual.is_zero());
            if !conserved {
                return Err(conservation_error(
                    &allocation.name,
                    &sum,
                    &residual,
                    &units,
                    scale,
                    self.diagnostic_values,
                )
                .with_subject(self.subject())
                .with_affected(1, [&row.reference]));
            }
            shared.assigned_total += &sum;
            shared.residual_total += &residual;
            record["assigned_sum"] = json!(render(&sum, scale));
            record["residual"] = json!(render(&residual, scale));
            record["status"] = json!("allocated");
            record["conserved"] = json!(true);
            shared.records.push(record);
            shared.info.push(PartitionInfo {
                partition,
                recipients: MemberStatus::Allocated,
                allocated: Some((units, weight_sum)),
            });
        }
        for (code, references, what) in [
            (
                "ALLOCATION_NO_RECIPIENTS",
                no_recipients,
                "have no recipients",
            ),
            (
                "ALLOCATION_ZERO_WEIGHT",
                zero_weight,
                "have weights that sum to zero",
            ),
        ] {
            if !references.is_empty() && allocation.unallocated != Some(Unallocated::Report) {
                return Err(self.fail(
                    (code, "allocation.partitions"),
                    format!(
                        "{} partitions of allocation {} {what}; declare unallocated \"report\" to report their quantity as residual",
                        references.len(),
                        allocation.name
                    ),
                    (references.len(), references),
                ));
            }
        }
        Ok(shared)
    }

    /// The outcome of what was `shared` out. `members` is what each of them got, `count`
    /// how many of them are recipients, and `missing` how many of those have no quantity,
    /// with the references of the first.
    pub(crate) fn outcome(
        &self,
        shared: Shared,
        members: Assignments,
        count: usize,
        (missing, samples): (usize, Vec<SourceReference>),
    ) -> Result<Outcome> {
        let allocation = self.allocation;
        let scale = allocation.scale;
        let Shared {
            records: partitions,
            info: partition_info,
            source_total,
            assigned_total,
            residual_total,
            weight_scale,
        } = shared;
        let mut warnings = vec![];
        if missing > 0 {
            warnings.push(
                Error::new(
                    "ALLOCATION_MISSING_QUANTITY",
                    Phase::Allocation,
                    format!(
                        "{missing} recipients of allocation {} have no source quantity; each keeps a null allocation and is unresolved, never zero",
                        allocation.name
                    ),
                )
                .warning()
                .with_subject(self.subject())
                .with_check("allocation.coverage")
                .with_affected(missing, samples),
            );
        }
        let summary = json!({
            "quantity": format!("source:{}/field:{}", allocation.quantity.source, allocation.quantity.field),
            "partition": allocation.partition,
            "via": format!("relationship:{}", allocation.via),
            "policy": allocation.residual,
            "scale": scale,
            "null_weight": allocation.null_weight.unwrap_or(NullWeight::Error),
            "unallocated": allocation.unallocated.unwrap_or(Unallocated::Error),
            "recipient_filter": allocation.recipient_filter.is_some(),
            "recipients": count,
            "missing_quantity_recipients": missing,
            "source_total": render(&source_total, scale),
            "assigned_total": render(&assigned_total, scale),
            "residual_total": render(&residual_total, scale),
            "conserved": &assigned_total + &residual_total == source_total,
            "check": {
                "id": "allocation.conservation",
                "status": "passed",
                "partitions": partitions.len(),
                "statement": "For every partition, assigned sum plus reported residual equals the source quantity exactly.",
            },
            "partitions": partitions.iter().map(|p| {
                let mut p = p.clone();
                if let Some(map) = p.as_object_mut() {
                    map.remove("output");
                    map.remove("allocation");
                    map.remove("quantity_reference");
                }
                p
            }).collect::<Vec<_>>(),
        });
        if [&source_total, &assigned_total, &residual_total]
            .iter()
            .any(|t| t.abs() >= ten(38))
        {
            return Err(Error::new(
                "ARITHMETIC_OVERFLOW",
                Phase::Allocation,
                format!(
                    "totals of allocation {} exceed decimal precision 38",
                    allocation.name
                ),
            )
            .with_subject(self.subject()));
        }
        Ok(Outcome {
            members,
            partitions,
            summary,
            warnings,
            partition_info,
            scale,
            weight_scale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::{Building, Cell};
    use crate::scalar::Decimal;

    fn weights(n: usize) -> (Vec<BigInt>, Vec<usize>) {
        ((1..=n).map(BigInt::from).collect(), (0..n).collect())
    }

    #[test]
    fn a_split_stops_when_cancellation_is_requested() {
        let (w, rank) = weights(3);
        for policy in [ResidualPolicy::LargestRemainder, ResidualPolicy::Report] {
            let error = split(
                &BigInt::from(100),
                &w,
                policy,
                &rank,
                &AtomicBool::new(true),
            )
            .expect_err("a cancelled split returns no shares");
            assert_eq!(error.code, "CANCELLED");
        }
    }

    #[test]
    fn a_split_without_cancellation_conserves_its_quantity() {
        let (w, rank) = weights(CANCEL_STRIDE * 2 + 5);
        let units = BigInt::from(1_000_003);
        let result = split(
            &units,
            &w,
            ResidualPolicy::LargestRemainder,
            &rank,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.iter().sum::<BigInt>(), units);
    }

    #[test]
    fn a_conservation_error_shows_amounts_only_when_the_policy_allows_values() {
        let amounts = json!({"assigned": "9.99", "residual": "0.00", "quantity": "10.00"});
        for (diagnostic_values, values) in [(false, None), (true, Some(vec![amounts]))] {
            let error = conservation_error(
                "share",
                &BigInt::from(999),
                &BigInt::zero(),
                &BigInt::from(1000),
                2,
                diagnostic_values,
            );
            assert_eq!(error.code, "ALLOCATION_CONSERVATION");
            assert_eq!(error.check.as_deref(), Some("allocation.conservation"));
            assert_eq!(
                error.message,
                "allocation share does not conserve its quantity in one partition: the assigned sum plus the residual differs from the quantity"
            );
            for amount in ["9.99", "0.00", "10.00"] {
                assert!(!error.message.contains(amount), "{amount}");
            }
            assert_eq!(error.values, values);
        }
    }

    #[test]
    fn outcome_evidence_is_built_on_demand_for_every_member_status() {
        let output: Output = serde_json::from_value(json!({
            "id": "out",
            "anchor": "pop",
            "columns": []
        }))
        .unwrap();
        let allocation: Allocation = serde_json::from_value(json!({
            "name": "alloc",
            "quantity": { "source": "targets", "field": "Goal" },
            "partition": ["Territory"],
            "via": "via_target",
            "weight": { "op": "field", "source": "pop", "field": "Share" },
            "scale": 2,
            "residual": "largest_remainder",
            "null_weight": "zero"
        }))
        .unwrap();
        let target = |territory: &str, goal: Option<&str>| Row {
            field_locations: None,
            fields: [
                (
                    "Territory".to_string(),
                    Value::String {
                        value: territory.into(),
                    },
                ),
                (
                    "Goal".to_string(),
                    goal.map_or(Value::Null, |g| Value::Decimal { value: g.into() }),
                ),
            ]
            .into_iter()
            .collect(),
            raw: Default::default(),
            reference: SourceReference {
                source: "targets".into(),
                binding: "b".into(),
                fingerprint: "f".into(),
                location: territory.into(),
            },
        };
        let values = |all: &[Option<(i128, u8)>]| {
            let mut building = Building::default();
            for value in all {
                let value = value.map(|(coefficient, scale)| Decimal { coefficient, scale });
                let cell = value.map_or(Cell::Null, Cell::Decimal);
                building.push(cell).unwrap();
            }
            Vector::of(Arc::new(building.finish()))
        };
        let quantities = vec![target("East", Some("100")), target("West", None)];
        let declared = Declared {
            output: &output,
            allocation: &allocation,
            quantities: &quantities,
            diagnostic_values: false,
            cancel: &AtomicBool::new(false),
        };
        /// Two partitions of three recipients and one, that get what they are said to.
        struct Said;
        impl Recipients for Said {
            fn of(&self, partition: usize) -> (usize, BigInt) {
                [(3, 30.into()), (1, 10.into())][partition].clone()
            }
            fn share(&mut self, _: usize, units: &BigInt) -> Result<(BigInt, BigInt)> {
                Ok((units.clone(), BigInt::zero()))
            }
        }
        let shared = declared.share(1, &mut Said).unwrap();
        let members = Assignments {
            values: values(&[
                Some((3333, 2)),
                Some((6667, 2)),
                Some((0, 2)),
                None,
                None,
                None,
            ]),
            weights: values(&[
                Some((1, 0)),
                Some((20, 1)),
                None,
                None,
                Some((1, 0)),
                Some((1, 0)),
            ]),
            left_out: Some(vec![false, false, false, true, false, false]),
            partitions: Arc::new(vec![0, 0, 0, 0, 1, NOWHERE]),
            unresolved: vec![(4, "no goal".into()), (5, "no target".into())],
        };
        let outcome = declared.outcome(shared, members, 5, (2, vec![])).unwrap();

        let e0 = outcome.evidence(0);
        assert_eq!(e0["status"], "allocated");
        assert_eq!(e0["recipient"], true);
        assert_eq!(e0["partition"], json!({ "Territory": "East" }));
        assert_eq!(e0["weight"], "1");
        assert_eq!(e0["weight_rule"], "declared");
        assert_eq!(e0["exact_share"], Json::Null);
        assert_eq!(e0["exact_share_terminates"], false);
        assert_eq!(e0["exact_share_status"], "non_terminating");
        assert_eq!(e0["assigned"], "33.33");

        let e2 = outcome.evidence(2);
        assert_eq!(e2["status"], "allocated");
        assert_eq!(e2["weight"], Json::Null);
        assert_eq!(e2["weight_rule"], "declared_zero");
        assert_eq!(e2["exact_share"], "0");
        assert_eq!(e2["exact_share_terminates"], true);
        assert_eq!(e2["exact_share_status"], "terminates");
        assert_eq!(e2["assigned"], "0.00");

        let e3 = outcome.evidence(3);
        assert_eq!(e3["status"], "not_recipient");
        assert_eq!(e3["recipient"], false);
        assert_eq!(e3["partition"], json!({ "Territory": "East" }));
        assert_eq!(e3["weight"], Json::Null);
        assert_eq!(e3["weight_rule"], "declared");
        assert_eq!(e3["exact_share"], Json::Null);
        assert_eq!(e3["exact_share_terminates"], Json::Null);
        assert_eq!(e3["exact_share_status"], Json::Null);
        assert_eq!(e3["assigned"], Json::Null);

        let e4 = outcome.evidence(4);
        assert_eq!(e4["status"], "missing_quantity");
        assert_eq!(e4["partition"], json!({ "Territory": "West" }));
        assert_eq!(e4["exact_share"], Json::Null);

        let e5 = outcome.evidence(5);
        assert_eq!(e5["status"], "missing_quantity");
        assert_eq!(e5["partition"], Json::Null);
        assert_eq!(e5["assigned"], Json::Null);
    }
}
