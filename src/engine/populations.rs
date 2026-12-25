//! Explicit populations: every recipient in every period. Members are derived from
//! their recipient and period whenever they are read, and never stored.
use super::{
    calculated_keys::{KeyValues, list_bytes, text_bytes},
    check,
    lookups::Matches,
    progress::Progress,
    records::Records,
};
use crate::adapters::PeriodInterval;
use crate::admission::RunControl;
use crate::columns::{Building, Cell, NOWHERE, Vector};
use crate::held::{HeldRows, HeldView, MemberPlaces, MemberRows};
use crate::model::*;
use smol_str::SmolStr;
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
    pub(super) places: MemberPlaces,
}

impl Members {
    pub(super) fn len(&self) -> usize {
        self.eligible.len() * self.periods.len()
    }
    /// Whether the location of a member says where that of its recipient ends, so that two
    /// members have the same one only when their recipients do. Periods are distinct.
    pub(super) fn periods_end_locations(&self) -> bool {
        self.periods.iter().all(|period| !period.contains('='))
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
                places: &members.places,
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

/// Whether the recipient whose fields `value_of` gives passes population `p`'s filter; false
/// and unknown leave it out.
pub(crate) fn recipient_eligible(
    recipe: &Recipe,
    p: &Population,
    value_of: impl Fn(&str) -> Value,
) -> Result<bool> {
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
                Ok(value_of(field))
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
) -> Result<KeyValues> {
    let period_of = |date: &str| {
        if period.calendar != Calendar::Custom {
            return period.calendar.key_of_date(date);
        }
        let upper = intervals.partition_point(|interval| interval.start.as_str() <= date);
        let interval = &intervals[upper.checked_sub(1)?];
        (date < interval.end.as_str()).then(|| interval.key.clone())
    };
    let dates = rows.vector(&period.date);
    if let Some(periods) = dates.and_then(|dates| by_day(&dates, rows.len(), period_of)) {
        return Ok(periods);
    }
    let periods = rows.iter().enumerate().map(|(index, row)| {
        if index % 1024 == 0 {
            check(cancel)?;
        }
        let period = match row.value(&period.date) {
            ValueRef::Date(date) => period_of(date),
            _ => None,
        };
        Ok(period.map_or(Value::Null, |value| Value::String { value }))
    });
    Ok(KeyValues::Each(periods.collect::<Result<_>>()?))
}

/// The period of each of the first `rows` of `dates`, asking `period_of` once for each day.
/// None when they are no dates, or so far apart that few of the days between them are used.
fn by_day(
    dates: &Vector,
    rows: usize,
    period_of: impl Fn(&str) -> Option<SmolStr>,
) -> Option<KeyValues> {
    const UNKNOWN: u32 = NOWHERE - 1;
    let days = dates.dates(rows)?;
    let nulls = dates.nulls(rows);
    let words = days.iter().enumerate().map(|(row, day)| {
        let missing = nulls.as_ref().is_some_and(|nulls| nulls[row]);
        (!missing).then(|| day.word())
    });
    let (least, most) = words
        .clone()
        .flatten()
        .fold((u32::MAX, 0), |(least, most), word| {
            (least.min(word), most.max(word))
        });
    let between = most.checked_sub(least).map_or(0, |days| days as usize + 1);
    if between > rows.saturating_mul(4).max(1 << 13) || rows >= UNKNOWN as usize {
        return None;
    }
    // Where the period of each day stands in `periods`.
    let mut places = vec![UNKNOWN; between];
    let mut periods = Building::default();
    let mut known: BTreeMap<SmolStr, u32> = BTreeMap::new();
    let mut texts = Vec::new();
    let mut held = 0;
    let mut each = Vec::with_capacity(rows);
    for (word, day) in words.zip(days.iter()) {
        let Some(word) = word else {
            each.push(NOWHERE);
            continue;
        };
        let place = &mut places[(word - least) as usize];
        if *place == UNKNOWN {
            let day = day.text();
            let period = period_of(std::str::from_utf8(&day).expect("a date is ASCII"));
            *place = match period {
                None => NOWHERE,
                Some(period) => match known.get(&period) {
                    Some(&place) => place,
                    None => {
                        periods.push(Cell::String(&period))?;
                        texts.push(text_bytes(&period));
                        let place = known.len() as u32;
                        known.insert(period, place);
                        place
                    }
                },
            };
        }
        if *place != NOWHERE {
            held += texts[*place as usize];
        }
        each.push(*place);
    }
    // The room of a list that was filled one value after another.
    let capacity = if rows == 0 {
        0
    } else {
        rows.next_power_of_two().max(4)
    };
    let periods = Vector::through(Arc::new(periods.finish()), Arc::new(each));
    Some(KeyValues::Columns(periods, list_bytes(capacity, held)))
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
                places: MemberPlaces::default(),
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
        for source in sources.values() {
            check(cancel)?;
            retained = retained.saturating_add(source.retained_bytes());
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
    if p.filter.is_none() {
        return Ok((0..recipients.len()).collect());
    }
    let mut eligible = vec![];
    for (position, row) in recipients.iter().enumerate() {
        if recipient_eligible(recipe, p, |field| row.value(field).to_value())? {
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
        let unmatched = &matches.missed_detail[&rel.id];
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
                "unmatched_samples": unmatched.iter().take(Error::SAMPLE_CAP).map(|&i| details.at(i as usize).reference()).collect::<Vec<_>>(),
                "unmatched_samples_truncated": unmatched.len() > Error::SAMPLE_CAP,
                "empty_members": empty,
                "empty_member_rule": rule,
                "statement": statement,
            }),
        );
    }
    activity.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::{FilePlaces, Places, Steps, Table};
    use crate::held::ColumnRows;

    /// Records with the dates `on`, held by column and as rows.
    fn dated(dates: &[Option<&str>]) -> [HeldRows; 2] {
        let mut building = Building::default();
        for date in dates {
            let value = date.map_or(Value::Null, |date| Value::Date { value: date.into() });
            building.push(Cell::of(&value).unwrap()).unwrap();
        }
        let reference = SourceReference {
            source: "s".into(),
            binding: "s".into(),
            fingerprint: "f".into(),
            location: String::new(),
        };
        let read = FilePlaces {
            file: 0,
            rows: dates.len(),
            elements: dates.len() as u32,
            ..FilePlaces::default()
        };
        let steps = Steps {
            before: vec!["/".into()],
            first: 0,
        };
        let places = Places::new(steps, vec![reference], vec![vec![read]]);
        let names = Arc::new(vec!["on".to_owned()]);
        let table = Table::new(names, vec![building.finish()], dates.len(), places);
        let rows = (0..dates.len()).map(|at| table.row(at)).collect();
        let columns = HeldRows::Columns(ColumnRows::new(Arc::new(table), 0));
        [columns, HeldRows::Whole(rows)]
    }

    #[test]
    fn periods_by_day_are_those_of_each_record() {
        let long = "a period whose name is longer than a short text";
        let interval = |start: &str, end: &str, key: &str| PeriodInterval {
            start: start.into(),
            end: end.into(),
            key: key.into(),
        };
        let intervals = [
            interval("2024-01-01", "2024-02-01", "first"),
            interval("2024-02-01", "2024-02-20", long),
            interval("2024-03-01", "2025-01-01", "rest"),
        ];
        let many: Vec<String> = (0..700)
            .map(|n| format!("2024-{:02}-{:02}", n * 7 % 12 + 1, n * 5 % 28 + 1))
            .collect();
        let many: Vec<_> = many.iter().map(|date| Some(date.as_str())).collect();
        let lists: [&[Option<&str>]; 5] = [
            &[],
            &[None, None],
            &[
                Some("2024-02-19"),
                None,
                Some("2024-02-20"),
                Some("0001-01-01"),
            ],
            &[Some("2023-12-31"), Some("2024-01-01"), Some("2025-01-01")],
            &many,
        ];
        let calendars = [
            Calendar::Month,
            Calendar::Quarter,
            Calendar::Day,
            Calendar::Week {
                start: Weekday::Wednesday,
            },
            Calendar::Custom,
        ];
        let cancel = AtomicBool::new(false);
        let mut by_column = 0;
        for (dates, calendar) in lists.iter().flat_map(|dates| calendars.map(|c| (dates, c))) {
            let period = PeriodMatch {
                key: "month".into(),
                date: "on".into(),
                calendar,
            };
            let [columns, rows] = dated(dates);
            let of = |rows: &HeldRows| {
                derived_periods(&HeldView::Borrowed(rows), &period, &intervals, &cancel).unwrap()
            };
            let (found, expected) = (of(&columns), of(&rows));
            assert!(matches!(expected, KeyValues::Each(_)));
            by_column += usize::from(matches!(found, KeyValues::Columns(..)));
            for record in 0..dates.len() {
                assert_eq!(found.value(record), expected.value(record));
            }
            assert_eq!(found.bytes(), expected.bytes(), "{dates:?} {calendar:?}");
        }
        // Not the dates of two years that are two thousand apart, nor those without any.
        assert_eq!(by_column, 10);
    }
}
