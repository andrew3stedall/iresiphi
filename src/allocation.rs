//! Allocation of a coarse quantity onto explicit population members. The
//! contract is in docs/spec/slice-2.md.
//!
//! Shares are exact: `quantity × weight ÷ sum(weights in partition)` over
//! arbitrary-precision integers, then quantized to the declared scale.
use crate::model::*;
use crate::names::names;
use num_bigint::BigInt;
use num_traits::{One, Signed, Zero};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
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

fn ten(power: u32) -> BigInt {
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

/// Assigned coefficients at the result scale and the residual, both in units of
/// the last place.
pub(crate) struct Split {
    pub assigned: Vec<BigInt>,
    pub residual: BigInt,
}

/// Split `units` (the quantity at the result scale) by non-negative `weights`
/// whose sum is positive. `rank[i]` orders recipient `i` by ascending identity.
pub(crate) fn split(
    units: &BigInt,
    weights: &[BigInt],
    policy: ResidualPolicy,
    rank: &[usize],
    cancel: &AtomicBool,
) -> Result<Split> {
    let total: BigInt = weights.iter().sum();
    let negative = units.is_negative();
    let magnitude = units.abs();
    let mut assigned = Vec::with_capacity(weights.len());
    match policy {
        ResidualPolicy::LargestRemainder => {
            let mut remainders = Vec::with_capacity(weights.len());
            for (i, w) in weights.iter().enumerate() {
                check(cancel, i)?;
                let n = &magnitude * w;
                assigned.push(&n / &total);
                remainders.push(n % &total);
            }
            let floor_sum: BigInt = assigned.iter().sum();
            let mut remaining = &magnitude - floor_sum;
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
                let n = &magnitude * w;
                let mut q = &n / &total;
                let twice = (n % &total) * &two;
                if twice > total || (twice == total && !(&q % &two).is_zero()) {
                    q += 1;
                }
                assigned.push(q);
            }
        }
    }
    if negative {
        for a in &mut assigned {
            *a = -&*a;
        }
    }
    let sum: BigInt = assigned.iter().sum();
    Ok(Split {
        residual: units - sum,
        assigned,
    })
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

/// One member of the population as the allocation sees it.
pub(crate) struct Member {
    pub reference: SourceReference,
    /// Identity values, for ascending tie-breaks.
    pub identity: Vec<Value>,
    pub recipient: bool,
    pub weight: Value,
    /// Index of the quantity record the via relationship matched.
    pub partition: Option<usize>,
    /// Why there is no partition: the via relationship's status and reason.
    pub via: Option<String>,
}

/// What one member receives. Evidence is built on demand so unrecorded members
/// do not hold JSON objects or compute exact shares.
pub(crate) struct Assignment {
    pub value: Value,
    /// Reason the row is unresolved (a recipient whose partition has no quantity).
    pub unresolved: Option<String>,
    pub recipient: bool,
    status: MemberStatus,
    partition: Option<u32>,
    weight: Value,
}

struct PartitionInfo {
    partition: Json,
    allocated: Option<(BigInt, BigInt)>,
}

pub(crate) struct Outcome {
    pub members: Vec<Assignment>,
    pub partitions: Vec<Json>,
    pub summary: Json,
    pub warnings: Vec<Error>,
    partition_info: Vec<PartitionInfo>,
    scale: u8,
    weight_scale: u8,
}

impl Outcome {
    /// Allocation evidence for member `index`, matching the partition record
    /// and computing its exact share only when evidence is recorded.
    pub(crate) fn evidence(&self, index: usize) -> Json {
        let m = &self.members[index];
        let info = m.partition.map(|p| &self.partition_info[p as usize]);
        let share = (m.status == MemberStatus::Allocated).then(|| {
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
            "status": m.status,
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

fn compare_identity(a: &[Value], b: &[Value]) -> std::cmp::Ordering {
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

/// Allocate `allocation` of `output` over `members`. `quantities` are the
/// records of the quantity source, each one partition.
pub(crate) fn allocate(
    output: &Output,
    allocation: &Allocation,
    quantities: &[Row],
    members: &[Member],
    diagnostic_values: bool,
    cancel: &AtomicBool,
) -> Result<Outcome> {
    let subject = format!("output:{}/allocation:{}", output.id, allocation.name);
    let fail = |code: &str, check: &str, message: String, affected: Vec<&SourceReference>| {
        Error::new(code, Phase::Allocation, message)
            .with_subject(subject.clone())
            .with_check(check)
            .with_affected(affected.len(), affected)
    };
    let scale = allocation.scale;
    let null_zero = allocation.null_weight == Some(NullWeight::Zero);
    let report_unallocated = allocation.unallocated == Some(Unallocated::Report);

    // Weights: negative is always an error; null is an error unless declared zero.
    let mut weights: Vec<Option<(BigInt, u8)>> = Vec::with_capacity(members.len());
    let (mut negative, mut null) = (vec![], vec![]);
    for (i, m) in members.iter().enumerate() {
        check(cancel, i)?;
        if !m.recipient {
            weights.push(None);
            continue;
        }
        let weight = match &m.weight {
            Value::Null => {
                null.push(&m.reference);
                Some((BigInt::zero(), 0))
            }
            other => {
                let w = coefficient(other).ok_or_else(|| {
                    Error::new("TYPE_MISMATCH", Phase::Allocation, "weight must be numeric")
                        .with_subject(subject.clone())
                })?;
                if w.0.is_negative() {
                    negative.push(&m.reference);
                }
                Some(w)
            }
        };
        weights.push(weight);
    }
    if !negative.is_empty() {
        return Err(fail(
            "ALLOCATION_NEGATIVE_WEIGHT",
            "allocation.weights",
            format!(
                "{} recipients of allocation {} have a negative weight; weights must be zero or positive",
                negative.len(),
                allocation.name
            ),
            negative,
        ));
    }
    if !null.is_empty() && !null_zero {
        return Err(fail(
            "ALLOCATION_NULL_WEIGHT",
            "allocation.weights",
            format!(
                "{} recipients of allocation {} have a null weight; declare null_weight \"zero\" to treat them as weight 0",
                null.len(),
                allocation.name
            ),
            null,
        ));
    }
    let weight_scale = weights.iter().flatten().map(|w| w.1).max().unwrap_or(0);
    let scaled = |w: &(BigInt, u8)| &w.0 * ten(u32::from(weight_scale - w.1));

    // Recipients of each partition, in member order.
    let mut by_partition: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, m) in members.iter().enumerate() {
        if let (true, Some(p)) = (m.recipient, m.partition) {
            by_partition.entry(p).or_default().push(i);
        }
    }
    let mut assigned: Vec<Option<BigInt>> = vec![None; members.len()];
    let mut member_status: Vec<MemberStatus> = members
        .iter()
        .map(|m| {
            if m.recipient {
                MemberStatus::Allocated
            } else {
                MemberStatus::NotRecipient
            }
        })
        .collect();
    let mut partitions = vec![];
    let mut partition_info = Vec::with_capacity(quantities.len());
    let (mut zero_weight, mut no_recipients) = (vec![], vec![]);
    let (mut source_total, mut assigned_total, mut residual_total) =
        (BigInt::zero(), BigInt::zero(), BigInt::zero());
    for (p, row) in quantities.iter().enumerate() {
        check(cancel, 0)?;
        let recipients = by_partition.get(&p).cloned().unwrap_or_default();
        let weight_sum: BigInt = recipients
            .iter()
            .filter_map(|&i| weights[i].as_ref().map(scaled))
            .sum();
        let partition_json = plain(row, &allocation.partition);
        let mut record = json!({
            "output": output.id,
            "allocation": allocation.name,
            "partition": partition_json.clone(),
            "quantity_reference": row.reference,
            "recipient_count": recipients.len(),
            "weight_sum": render(&weight_sum, weight_scale),
            "policy": allocation.residual,
        });
        let quantity = row
            .fields
            .get(&allocation.quantity.field)
            .and_then(coefficient);
        let Some((q, q_scale)) = quantity else {
            for &i in &recipients {
                member_status[i] = MemberStatus::MissingQuantity;
            }
            record["quantity"] = Json::Null;
            record["assigned_sum"] = Json::Null;
            record["residual"] = Json::Null;
            record["status"] = json!("no_quantity");
            record["conserved"] = Json::Null;
            partitions.push(record);
            partition_info.push(PartitionInfo {
                partition: partition_json,
                allocated: None,
            });
            continue;
        };
        let units = if scale >= q_scale {
            q * ten(u32::from(scale - q_scale))
        } else {
            let divisor = ten(u32::from(q_scale - scale));
            if !(&q % &divisor).is_zero() {
                return Err(fail(
                    "INVALID_ALLOCATION",
                    "allocation.conservation",
                    format!(
                        "allocation {} result scale {scale} is below quantity scale {q_scale}; assigned amounts could not conserve the quantity",
                        allocation.name
                    ),
                    vec![&row.reference],
                ));
            }
            q / divisor
        };
        source_total += &units;
        record["quantity"] = json!(render(&units, scale));
        if recipients.is_empty() || weight_sum.is_zero() {
            if recipients.is_empty() {
                no_recipients.push(&row.reference);
            } else {
                zero_weight.push(&row.reference);
            }
            for &i in &recipients {
                member_status[i] = MemberStatus::Unallocated;
            }
            residual_total += &units;
            record["assigned_sum"] = json!(render(&BigInt::zero(), scale));
            record["residual"] = json!(render(&units, scale));
            record["status"] = json!("unallocated");
            record["reason"] = json!(if recipients.is_empty() {
                "no_recipients"
            } else {
                "zero_weight"
            });
            record["conserved"] = json!(true);
            partitions.push(record);
            partition_info.push(PartitionInfo {
                partition: partition_json,
                allocated: None,
            });
            continue;
        }
        let partition_weights: Vec<BigInt> = recipients
            .iter()
            .map(|&i| weights[i].as_ref().map(scaled).unwrap_or_default())
            .collect();
        let mut by_identity: Vec<usize> = (0..recipients.len()).collect();
        by_identity.sort_by(|&a, &b| {
            compare_identity(
                &members[recipients[a]].identity,
                &members[recipients[b]].identity,
            )
        });
        let mut rank = vec![0; recipients.len()];
        for (position, &i) in by_identity.iter().enumerate() {
            rank[i] = position;
        }
        let result = split(
            &units,
            &partition_weights,
            allocation.residual,
            &rank,
            cancel,
        )?;
        let sum: BigInt = result.assigned.iter().sum();
        // Conservation: assigned sum plus residual equals the quantity exactly.
        let conserved = &sum + &result.residual == units
            && (allocation.residual == ResidualPolicy::Report || result.residual.is_zero());
        if !conserved {
            return Err(conservation_error(
                &allocation.name,
                &sum,
                &result.residual,
                &units,
                scale,
                diagnostic_values,
            )
            .with_subject(subject.clone())
            .with_affected(1, [&row.reference]));
        }
        let limit = ten(u32::from(crate::scalar::MAX_PRECISION));
        for (k, &i) in recipients.iter().enumerate() {
            check(cancel, k)?;
            if result.assigned[k].abs() >= limit {
                return Err(Error::new(
                    "ARITHMETIC_OVERFLOW",
                    Phase::Allocation,
                    format!(
                        "an amount assigned by allocation {} exceeds decimal precision {}",
                        allocation.name,
                        crate::scalar::MAX_PRECISION
                    ),
                )
                .with_subject(subject.clone())
                .with_affected(1, [&members[i].reference]));
            }
            assigned[i] = Some(result.assigned[k].clone());
        }
        assigned_total += &sum;
        residual_total += &result.residual;
        record["assigned_sum"] = json!(render(&sum, scale));
        record["residual"] = json!(render(&result.residual, scale));
        record["status"] = json!("allocated");
        record["conserved"] = json!(true);
        partitions.push(record);
        partition_info.push(PartitionInfo {
            partition: partition_json,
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
        if !references.is_empty() && !report_unallocated {
            return Err(fail(
                code,
                "allocation.partitions",
                format!(
                    "{} partitions of allocation {} {what}; declare unallocated \"report\" to report their quantity as residual",
                    references.len(),
                    allocation.name
                ),
                references,
            ));
        }
    }
    // Recipients without a partition (the via lookup did not match) have no quantity.
    for (i, m) in members.iter().enumerate() {
        if m.recipient && m.partition.is_none() {
            member_status[i] = MemberStatus::MissingQuantity;
        }
    }
    let missing: Vec<&SourceReference> = members
        .iter()
        .zip(&member_status)
        .filter(|(_, s)| **s == MemberStatus::MissingQuantity)
        .map(|(m, _)| &m.reference)
        .collect();
    let mut warnings = vec![];
    if !missing.is_empty() {
        warnings.push(
            Error::new(
                "ALLOCATION_MISSING_QUANTITY",
                Phase::Allocation,
                format!(
                    "{} recipients of allocation {} have no source quantity; each keeps a null allocation and is unresolved, never zero",
                    missing.len(),
                    allocation.name
                ),
            )
            .warning()
            .with_subject(subject.clone())
            .with_check("allocation.coverage")
            .with_affected(missing.len(), missing),
        );
    }
    let assignments = members
        .iter()
        .enumerate()
        .map(|(i, m)| {
            check(cancel, i)?;
            let status = member_status[i];
            let value = assigned[i]
                .as_ref()
                .map(|c| Value::Decimal {
                    value: render(c, scale).into(),
                })
                .unwrap_or(Value::Null);
            let unresolved = (status == MemberStatus::MissingQuantity).then(|| {
                format!(
                    "{} unmatched: no source quantity in {} ({})",
                    allocation.name,
                    allocation.quantity.source,
                    m.via
                        .clone()
                        .unwrap_or_else(|| format!("{} is null", allocation.quantity.field))
                )
            });
            Ok(Assignment {
                value,
                unresolved,
                status,
                recipient: m.recipient,
                partition: m
                    .partition
                    .map(|p| u32::try_from(p).expect("partition index fits in u32")),
                weight: if m.recipient {
                    m.weight.clone()
                } else {
                    Value::Null
                },
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let summary = json!({
        "quantity": format!("source:{}/field:{}", allocation.quantity.source, allocation.quantity.field),
        "partition": allocation.partition,
        "via": format!("relationship:{}", allocation.via),
        "policy": allocation.residual,
        "scale": scale,
        "null_weight": allocation.null_weight.unwrap_or(NullWeight::Error),
        "unallocated": allocation.unallocated.unwrap_or(Unallocated::Error),
        "recipient_filter": allocation.recipient_filter.is_some(),
        "recipients": members.iter().filter(|m| m.recipient).count(),
        "missing_quantity_recipients": member_status.iter().filter(|s| **s == MemberStatus::MissingQuantity).count(),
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
        .with_subject(subject));
    }
    Ok(Outcome {
        members: assignments,
        partitions,
        summary,
        warnings,
        partition_info,
        scale,
        weight_scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            .err()
            .expect("a cancelled split returns no shares");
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
        assert!(result.residual.is_zero());
        assert_eq!(result.assigned.iter().sum::<BigInt>(), units);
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
        let member = |id: &str, recipient: bool, weight: Value, partition: Option<usize>| Member {
            reference: SourceReference {
                source: "pop".into(),
                binding: "b".into(),
                fingerprint: "f".into(),
                location: id.into(),
            },
            identity: vec![Value::String { value: id.into() }],
            recipient,
            weight,
            partition,
            via: partition.is_none().then(|| "via_target unmatched".into()),
        };
        let quantities = vec![target("East", Some("100")), target("West", None)];
        let members = vec![
            member("m1", true, Value::Int64 { value: "1".into() }, Some(0)),
            member(
                "m2",
                true,
                Value::Decimal {
                    value: "2.0".into(),
                },
                Some(0),
            ),
            member("m3", true, Value::Null, Some(0)),
            member("m4", false, Value::Int64 { value: "9".into() }, Some(0)),
            member("m5", true, Value::Int64 { value: "1".into() }, Some(1)),
            member("m6", true, Value::Int64 { value: "1".into() }, None),
        ];
        let outcome = allocate(
            &output,
            &allocation,
            &quantities,
            &members,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();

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
