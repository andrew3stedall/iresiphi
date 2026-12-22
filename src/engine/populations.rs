//! Explicit populations: every recipient in every period. Members are derived from
//! their recipient and period whenever they are read, and never stored.
use super::{check, lookups::Matches, progress::Progress, records::Records};
use crate::adapters::PeriodInterval;
use crate::admission::RunControl;
use crate::held::{HeldRows, HeldView, MemberRows};
use crate::model::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Members of one explicit population, derived rather than stored. Member `n`
/// is eligible recipient `n / P` in period `n mod P`, where `P` is the number
/// of periods: recipients in read order, periods in the population's order.
pub(super) struct Members {
    /// The population, which every member's reference names.
    pub(super) id: Arc<str>,
    pub(super) recipients: String,
    /// Positions of the eligible recipients in the recipient source.
    pub(super) eligible: Vec<usize>,
    pub(super) periods: Vec<String>,
    pub(super) intervals: Vec<PeriodInterval>,
    /// The period field each member adds to its recipient's fields.
    pub(super) field: String,
}

impl Members {
    pub(super) fn len(&self) -> usize {
        self.eligible.len() * self.periods.len()
    }
    /// Position of member `n`'s recipient in the recipient source.
    pub(super) fn recipient(&self, n: usize) -> usize {
        self.eligible[n / self.periods.len()]
    }
    /// Member `n`'s fields and reference, from its recipient's record: a held
    /// record, or a key record when the recipient source spilled.
    pub(super) fn key(&self, n: usize, recipient: &Row) -> Row {
        let period = &self.periods[n % self.periods.len()];
        let mut fields = recipient.fields.clone();
        fields.insert(
            self.field.clone(),
            Value::String {
                value: period.into(),
            },
        );
        Row {
            fields,
            reference: SourceReference {
                source: self.id.clone(),
                binding: recipient.reference.binding.clone(),
                fingerprint: recipient.reference.fingerprint.clone(),
                location: format!("{} {}={period}", recipient.reference.location, self.field),
            },
            raw: crate::record::FieldMap::new(),
        }
    }
    /// Member `n` with its original values (its recipient's reference and
    /// original values, and its period), from its recipient's full record.
    pub(super) fn build(&self, n: usize, recipient: &Row) -> Row {
        let mut member = self.key(n, recipient);
        member.raw = BTreeMap::from([
            (
                "recipient".to_string(),
                serde_json::json!(recipient.reference),
            ),
            (
                "recipient_original".to_string(),
                serde_json::json!(recipient.raw),
            ),
            (
                self.field.clone(),
                serde_json::json!(self.periods[n % self.periods.len()]),
            ),
        ])
        .into();
        member
    }
}

/// The members of every explicit population of a run, by population.
#[derive(Default)]
pub(super) struct Populations(pub(super) BTreeMap<String, Members>);

impl Populations {
    pub(super) fn get(&self, id: &str) -> Option<&Members> {
        self.0.get(id)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// The number of records of `id`, or of members when it is a population.
    pub(super) fn count(&self, sources: &BTreeMap<String, HeldRows>, id: &str) -> usize {
        match self.get(id) {
            Some(members) => members.len(),
            None => sources[id].len(),
        }
    }
    /// Every record of `id` as lookups and checks over all of them read it: a
    /// source's held rows, or a population's members derived on demand without a
    /// map per member.
    pub(super) fn every<'s>(
        &'s self,
        sources: &'s BTreeMap<String, HeldRows>,
        id: &str,
    ) -> HeldView<'s> {
        match self.get(id) {
            None => HeldView::Borrowed(&sources[id]),
            Some(members) => HeldView::Members(MemberRows {
                id: &members.id,
                recipients: &sources[&members.recipients],
                eligible: &members.eligible,
                periods: &members.periods,
                field: &members.field,
            }),
        }
    }
    /// Record `index` of `id`, as [`Populations::every`] gives it.
    pub(super) fn record<'s>(
        &self,
        sources: &'s BTreeMap<String, HeldRows>,
        id: &str,
        index: usize,
    ) -> Cow<'s, Row> {
        match self.get(id) {
            None => sources[id].at(index).row(),
            Some(members) => {
                let recipients = &sources[&members.recipients];
                let recipient = recipients.at(members.recipient(index)).row();
                Cow::Owned(members.key(index, &recipient))
            }
        }
    }
}

/// Whether recipient record `row` passes population `p`'s filter; false and
/// unknown leave it out.
pub(crate) fn recipient_eligible(recipe: &Recipe, p: &Population, row: &Row) -> Result<bool> {
    let Some(filter) = &p.filter else {
        return Ok(true);
    };
    Ok(matches!(
        crate::eval::eval(
            filter,
            recipe,
            &mut |source: &str, field: &str, path: &[String]| {
                if source != p.recipients || !path.is_empty() {
                    return Err(Error::new(
                        "INVALID_PATH",
                        Phase::Execution,
                        "a population filter reads recipient fields only",
                    ));
                }
                Ok(row.fields.get(field).cloned().unwrap_or(Value::Null))
            }
        )?,
        Value::Boolean { value: true }
    ))
}

/// Field name under which a target record carries its derived period. It cannot
/// collide with a projected field: projection names never contain U+001F.
pub(super) const DERIVED_PERIOD: &str = "\u{1f}period";

/// Derive each target record's period from its recorded business-local date.
pub(super) fn derived_periods(
    rows: &HeldView<'_>,
    period: &PeriodMatch,
    intervals: &[PeriodInterval],
    cancel: &AtomicBool,
) -> Result<Vec<Value>> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            if index % 1024 == 0 {
                check(cancel)?;
            }
            Ok(match row.value(&period.date) {
                ValueRef::Date(date) => {
                    let key = if period.calendar == Calendar::Custom {
                        let upper =
                            intervals.partition_point(|interval| interval.start.as_str() <= date);
                        upper.checked_sub(1).and_then(|index| {
                            let interval = &intervals[index];
                            (date < interval.end.as_str()).then(|| interval.key.clone())
                        })
                    } else {
                        period.calendar.key_of_date(date)
                    };
                    key.map_or(Value::Null, |value| Value::String { value })
                }
                _ => Value::Null,
            })
        })
        .collect()
}

/// The populations of a run, and what the manifest says about each.
pub(super) struct Materialized {
    pub(super) populations: Populations,
    pub(super) info: BTreeMap<String, serde_json::Value>,
    /// Serialized bytes of the source records held. Allocation entries and the rows
    /// kept for later outputs count on top of them.
    pub(super) retained: usize,
}

/// Work out every population's members: the recipient records that pass its filter,
/// in each of its periods. Members are counted against `limits.anchor_rows` before
/// any is read, and each batch then derives the ones it reads.
pub(super) fn materialize_populations(
    recipe: &Recipe,
    sources: &BTreeMap<String, HeldRows>,
    streams: &crate::adapters::Streams,
    policy: &Policy,
    cancel: &RunControl<'_>,
    progress: &mut Progress,
) -> Result<Materialized> {
    let mut info = BTreeMap::new();
    let mut populations = Populations::default();
    let mut total = 0usize;
    let retained = retained_bytes(recipe, sources, cancel)?;
    for p in recipe.populations_by_id() {
        check(cancel)?;
        let recipients = &sources[&p.recipients];
        let eligible = eligible_recipients(recipe, p, recipients, streams)?;
        let (periods, period_source, intervals) = periods(p, streams)?;
        let members = count_members(p, eligible.len(), periods.len(), policy)?;
        total += members;
        let subject = format!("population:{}", p.id);
        info.insert(
            p.id.clone(),
            serde_json::json!({
                "population": subject,
                "recipients_source": format!("source:{}", p.recipients),
                "recipient_records": recipients.len(),
                "recipient_filter": p.filter.is_some(),
                "recipients": eligible.len(),
                "period_field": p.period.field,
                "periods": periods,
                "period_source": period_source,
                "members": members,
                "limit": {"name": "anchor_rows", "value": policy.limits.anchor_rows,
                    "counted": "before any member is read"},
                "derived": {
                    "stored": false,
                    "statement": "Members are derived, not stored: member n is eligible recipient n / P in period n mod P, where P is the number of periods, recipients in read order and periods in the order listed here. Each batch of lines or allocation entries builds the members it reads from their recipients' records. Members add nothing to limits.retained_bytes.",
                },
                "inference": "none: the declared recipients crossed with the declared periods",
            }),
        );
        if p.period.calendar != Calendar::Month {
            info.get_mut(&p.id).expect("population was just described")["calendar"] =
                serde_json::json!(p.period.calendar);
        }
        populations.0.insert(
            p.id.clone(),
            Members {
                id: p.id.as_str().into(),
                recipients: p.recipients.clone(),
                eligible,
                periods,
                intervals,
                field: p.period.field.clone(),
            },
        );
        progress.nodes.push(subject);
    }
    if !recipe.populations.is_empty() {
        progress.pass(
            "population.members",
            format!(
                "full: {total} members across {} populations, each population counted against limits.anchor_rows before any member is read; members are derived from their recipient and period, never stored, and no member is inferred from activity",
                recipe.populations.len(),
            ),
        );
    }
    Ok(Materialized {
        populations,
        info,
        retained,
    })
}

/// What the source records held count toward `limits.retained_bytes`, measured only
/// for a recipe that goes on to retain allocation entries or the rows of an output.
fn retained_bytes(
    recipe: &Recipe,
    sources: &BTreeMap<String, HeldRows>,
    cancel: &AtomicBool,
) -> Result<usize> {
    let reads_rows = |o: &Output| recipe.output(&o.anchor).is_some();
    let retains = |o: &Output| !o.allocations.is_empty() || reads_rows(o);
    let mut retained = 0usize;
    if recipe.outputs.iter().any(retains) {
        for (index, row) in sources.values().flat_map(HeldRows::iter).enumerate() {
            if index % 1024 == 0 {
                check(cancel)?;
            }
            retained = retained.saturating_add(row.retained_size());
        }
    }
    Ok(retained)
}

/// Positions of the recipients that pass the population's filter.
fn eligible_recipients(
    recipe: &Recipe,
    p: &Population,
    recipients: &HeldRows,
    streams: &crate::adapters::Streams,
) -> Result<Vec<usize>> {
    // A source that may spill holds key records only, so its first read evaluated
    // the filter on every full record.
    if let Some(found) = streams.eligible(&p.id) {
        return found.clone();
    }
    let mut eligible = vec![];
    for (position, row) in recipients.whole().iter().enumerate() {
        if recipient_eligible(recipe, p, row)? {
            eligible.push(position);
        }
    }
    Ok(eligible)
}

/// The population's periods, and where they come from.
fn periods(
    p: &Population,
    streams: &crate::adapters::Streams,
) -> Result<(Vec<String>, String, Vec<PeriodInterval>)> {
    if let Some(values) = &p.period.values {
        return Ok((values.clone(), "listed".to_string(), Vec::new()));
    }
    let Some(from) = &p.period.from else {
        return Err(Error::new(
            "INVALID_POPULATION",
            Phase::Execution,
            format!("population {} declares no period set", p.id),
        ));
    };
    let found = streams
        .periods(
            &from.source,
            &from.field,
            p.period.calendar,
            p.period.boundaries.as_ref(),
        )
        .expect("every period source's first read took its periods");
    if found.invalid > 0 {
        return Err(Error::new(
            "INVALID_PERIOD",
            Phase::Data,
            format!(
                "{} {} records hold a {} that is not a valid {}; the period set of population {} is never guessed",
                found.invalid,
                from.source,
                from.field,
                p.period.calendar.key_description(),
                p.id
            ),
        )
        .with_subject(format!("source:{}", from.source))
        .with_check("population.periods")
        .with_affected(found.invalid, &found.samples));
    }
    if found.overlaps {
        return Err(Error::new(
            "INVALID_PERIOD",
            Phase::Data,
            format!("custom periods overlap for population {}", p.id),
        )
        .with_subject(format!("source:{}", from.source))
        .with_check("population.periods"));
    }
    Ok((
        found.distinct.iter().cloned().collect(),
        format!("source:{}/field:{}", from.source, from.field),
        found.intervals.clone(),
    ))
}

fn count_members(
    p: &Population,
    recipients: usize,
    periods: usize,
    policy: &Policy,
) -> Result<usize> {
    let limit = policy.limits.anchor_rows;
    let members = recipients.checked_mul(periods);
    members.filter(|n| *n <= limit).ok_or_else(|| {
        Error::new(
            "RESOURCE_LIMIT",
            Phase::Execution,
            format!(
                "population {} has {recipients} recipients × {periods} periods = {} members, more than limits.anchor_rows ({limit}); counted before any member was read",
                p.id,
                recipients.saturating_mul(periods),
            ),
        )
        .with_subject(format!("population:{}", p.id))
        .with_check("budget")
    })
}

/// Coverage of each activity relationship of a population output: matched and
/// unmatched finer records (unmatched ones never widen the population) and the
/// rule applied to members without records.
pub(super) fn population_activity(
    records: Records<'_>,
    output: &Output,
    matches: &Matches,
) -> serde_json::Value {
    let recipe = records.recipe;
    let mut activity = serde_json::Map::new();
    for rel in crate::validation::activity(recipe, output) {
        let details = records.every(&rel.to);
        let mut attached = vec![false; details.len()];
        for child in matches.candidates[&rel.id].positions() {
            attached[child] = true;
        }
        let unmatched: Vec<usize> = attached
            .iter()
            .enumerate()
            .filter(|(_, a)| !**a)
            .map(|(i, _)| i)
            .collect();
        let empty = matches.candidates[&rel.id]
            .iter()
            .filter(|m| m.is_empty())
            .count();
        let (rule, statement) = crate::validation::completeness_rule(output, rel);
        activity.insert(
            rel.id.clone(),
            serde_json::json!({
                "relationship": format!("relationship:{}", rel.id),
                "source": format!("source:{}", rel.to),
                "period": rel.period.as_ref().map(|pm| serde_json::json!({"key": pm.key, "date": pm.date, "derive": pm.calendar.derivation()})),
                "records": details.len(),
                "matched_records": details.len() - unmatched.len(),
                "unmatched_records": unmatched.len(),
                "unmatched_samples": unmatched.iter().take(Error::SAMPLE_CAP).map(|&i| details.at(i).reference()).collect::<Vec<_>>(),
                "unmatched_samples_truncated": unmatched.len() > Error::SAMPLE_CAP,
                "empty_members": empty,
                "empty_member_rule": rule,
                "statement": statement,
            }),
        );
    }
    activity.into()
}
