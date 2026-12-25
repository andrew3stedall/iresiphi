//! The periods that a population takes from the records of a source.
use crate::held::HeldRows;
use crate::model::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub(super) struct PeriodInterval {
    pub(super) start: smol_str::SmolStr,
    pub(super) end: smol_str::SmolStr,
    pub(super) key: smol_str::SmolStr,
}

/// The period set one field of a source gives a population: its distinct
/// calendar months, and the records whose value is not one, counted with capped
/// samples.
#[derive(Debug, Default)]
pub(super) struct Periods {
    pub(super) distinct: BTreeSet<String>,
    pub(super) intervals: Vec<PeriodInterval>,
    pub(super) overlaps: bool,
    pub(super) invalid: usize,
    pub(super) samples: Vec<SourceReference>,
}

impl Periods {
    pub(super) fn of(
        rows: &HeldRows,
        field: &str,
        calendar: Calendar,
        boundaries: Option<&PeriodBoundaries>,
    ) -> Self {
        let mut periods = Self::default();
        for row in rows.iter() {
            if let ValueRef::String(value) = row.value(field)
                && calendar.valid_key(value)
            {
                match boundaries {
                    None => {
                        if !periods.distinct.contains(value) {
                            periods.distinct.insert(value.to_owned());
                        }
                        continue;
                    }
                    Some(bounds) => {
                        if let (ValueRef::Date(start), ValueRef::Date(end)) =
                            (row.value(&bounds.start), row.value(&bounds.end))
                            && start < end
                            && periods.distinct.insert(value.to_owned())
                        {
                            periods.intervals.push(PeriodInterval {
                                start: start.into(),
                                end: end.into(),
                                key: value.into(),
                            });
                            continue;
                        }
                    }
                }
            }
            periods.invalid += 1;
            if periods.samples.len() < Error::SAMPLE_CAP {
                periods.samples.push(row.reference());
            }
        }
        periods
            .intervals
            .sort_unstable_by(|a, b| a.start.cmp(&b.start));
        periods.overlaps = periods
            .intervals
            .windows(2)
            .any(|pair| pair[0].end > pair[1].start);
        periods
    }
}
