//! Evaluate marginal charges from matched schedule rows, using wide decimals
//! until the final rounding and recording each charged band.
use super::{check, line::Line, lookups::Outcome, status::RowStatus};
use crate::{
    model::*,
    scalar::{Decimal, div_round},
};
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

pub(super) struct Band {
    pub(super) lower: Option<Decimal>,
    pub(super) upper: Option<Decimal>,
    pub(super) rate: Decimal,
}

impl Line<'_, '_> {
    pub(super) fn graduated(&mut self, values: &mut BTreeMap<String, Value>) -> Result<()> {
        let plan = self.plan;
        let input = plan.inputs;
        let anchor = self.records.row(&plan.output.anchor, self.index);
        for tier in &plan.output.graduated {
            let relationship = input
                .records
                .recipe
                .relationship(&tier.relationship)
                .expect("validated tier relationship");
            let candidates = &input.matches.candidates[&tier.relationship][self.index];
            let quantity = anchor.fields.get(&tier.quantity).unwrap_or(&Value::Null);
            let is_whole = matches!(quantity, Value::Int64 { .. });
            let quantity = (decimal(quantity), is_whole);
            let schedule = candidates.iter().map(|&position| {
                check(input.cancel)?;
                let row = self.records.row(&relationship.to, position as usize);
                let number = |field: &str| decimal(row.fields.get(field).unwrap_or(&Value::Null));
                Ok(number(&tier.rate).map(|rate| Band {
                    lower: number(&tier.lower),
                    upper: number(&tier.upper),
                    rate,
                }))
            });
            let (value, evidence) = match calculate(tier, quantity, schedule, true)? {
                Ok((charge, bands)) => (
                    Value::Decimal {
                        value: charge.to_string().into(),
                    },
                    json!({"bounds":tier.bounds,"charged":charge.to_string(),"bands":bands}),
                ),
                Err((status, reason)) => {
                    self.reasons
                        .push(Outcome::new(relationship, status, Some(reason.into())));
                    (Value::Null, json!({"bounds":tier.bounds,"problem":reason}))
                }
            };
            values.insert(tier.name.clone(), value);
            self.tier_evidence.insert(tier.name.clone(), evidence);
        }
        Ok(())
    }
}

fn decimal(value: &Value) -> Option<Decimal> {
    match value {
        Value::Decimal { value } => Decimal::parse(value).ok(),
        Value::Int64 { value } => value.parse::<i64>().ok().map(Decimal::from),
        _ => None,
    }
}

/// What was charged, with each band that was, or why nothing can be.
type Charge = std::result::Result<(Decimal, Vec<Json>), (RowStatus, &'static str)>;

/// The charge for a quantity, which may be a whole number of units, under a schedule of
/// `bands`. The bands that were charged are described when `explain`.
pub(super) fn calculate(
    tier: &GraduatedColumn,
    (quantity, discrete): (Option<Decimal>, bool),
    bands: impl Iterator<Item = Result<Option<Band>>>,
    explain: bool,
) -> Result<Charge> {
    let Some(quantity) = quantity else {
        return Ok(Err((RowStatus::Unmatched, "quantity is null")));
    };
    if quantity.coefficient < 0 {
        return Ok(Err((RowStatus::Unmatched, "quantity is negative")));
    }
    let mut schedule = Vec::new();
    let mut scale = quantity.scale;
    let mut rate_scale = 0;
    for band in bands {
        let Some(mut band) = band? else {
            return Ok(Err((RowStatus::Ambiguous, "schedule has a missing rate")));
        };
        for bound in [&mut band.lower, &mut band.upper].into_iter().flatten() {
            if discrete {
                let integral = bound
                    .quantize(0, crate::scalar::Rounding::TowardZero)
                    .expect("rounding down cannot overflow");
                if integral.cmp_value(*bound) != std::cmp::Ordering::Equal {
                    return Ok(Err((
                        RowStatus::Ambiguous,
                        "integer quantities require integral band bounds",
                    )));
                }
                *bound = integral;
            }
            scale = scale.max(bound.scale);
        }
        rate_scale = rate_scale.max(band.rate.scale);
        schedule.push(band);
    }
    let power = |scale| BigInt::from(10u8).pow(u32::from(scale));
    let align =
        |value: Decimal, scale| BigInt::from(value.coefficient) * power(scale - value.scale);
    let origin = BigInt::from(u8::from(discrete));
    let end = align(quantity, scale) + &origin;
    let lower_exclusive = discrete
        && matches!(
            tier.bounds,
            RangeBounds::UpperInclusive | RangeBounds::Exclusive
        );
    let upper_inclusive = discrete
        && matches!(
            tier.bounds,
            RangeBounds::UpperInclusive | RangeBounds::Inclusive
        );
    let mut bounds: Vec<_> = schedule
        .into_iter()
        .map(|band| {
            let start = band.lower.map_or_else(
                || origin.clone(),
                |lower| {
                    (align(lower, scale) + BigInt::from(u8::from(lower_exclusive)))
                        .max(origin.clone())
                },
            );
            let stop = band
                .upper
                .map(|upper| align(upper, scale) + BigInt::from(u8::from(upper_inclusive)));
            (start, stop, band)
        })
        .collect();
    bounds.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut cursor = Some(origin);
    let mut numerator = BigInt::zero();
    let mut charged = Vec::new();
    for (start, stop, band) in bounds {
        if stop.as_ref().is_some_and(|stop| stop <= &start) {
            return Ok(Err((
                RowStatus::Ambiguous,
                "schedule has an empty or reversed band",
            )));
        }
        match cursor {
            Some(ref expected) if &start == expected => {}
            Some(ref expected) if &start > expected => {
                return Ok(Err((RowStatus::Unmatched, "schedule has a gap")));
            }
            _ => {
                return Ok(Err((
                    RowStatus::Ambiguous,
                    "schedule has overlapping bands",
                )));
            }
        }
        if start < end {
            let through = stop.as_ref().map_or(&end, |stop| stop.min(&end));
            let units = through - &start;
            let amount = &units * BigInt::from(band.rate.coefficient);
            numerator += &amount * power(rate_scale - band.rate.scale);
            if explain {
                charged.push(json!({
                    "lower":band.lower.map(|bound| bound.to_string()),
                    "upper":band.upper.map(|bound| bound.to_string()),
                    "rate":band.rate.to_string(),
                    "quantity":exact_text(&units, scale),
                    "amount":exact_text(&amount, scale + band.rate.scale),
                }));
            }
        }
        cursor = stop;
    }
    if cursor.as_ref().is_some_and(|covered| covered < &end) {
        return Ok(Err((RowStatus::Unmatched, "quantity exceeds the schedule")));
    }
    let intermediate_scale = scale + rate_scale;
    let rounded = if tier.scale >= intermediate_scale {
        numerator * power(tier.scale - intermediate_scale)
    } else {
        div_round(
            &numerator,
            &power(intermediate_scale - tier.scale),
            tier.rounding,
        )
    };
    let charge = Decimal::from_big(rounded, tier.scale)
        .map_err(|error| Error::new("ARITHMETIC_OVERFLOW", Phase::Execution, error.to_string()))?;
    Ok(Ok((charge, charged)))
}

fn exact_text(coefficient: &BigInt, scale: u8) -> String {
    let digits = coefficient.abs().to_string();
    if scale == 0 {
        return coefficient.to_string();
    }
    let scale = usize::from(scale);
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let sign = if coefficient.is_negative() { "-" } else { "" };
    format!("{sign}{whole}.{fraction}")
}
