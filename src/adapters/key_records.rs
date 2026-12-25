//! Keep only the keys of a source's records: for an anchor that is read again for
//! each output, and for a source that gives a population its periods.
use super::{
    budgets::{charge, limit},
    err,
    rows::{Ready, RowSink},
};
use crate::held::{HeldRows, KeyTable, key_size};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicUsize;

/// Source `id` and the populations that take their recipients from it. A member
/// carries its recipient's fields, so the recipient source keeps the fields
/// that relationships from or to such a population key on.
pub(super) fn with_populations<'r>(recipe: &'r Recipe, id: &'r str) -> Vec<&'r str> {
    std::iter::once(id)
        .chain(
            recipe
                .populations
                .iter()
                .filter(|p| p.recipients == id)
                .map(|p| p.id.as_str()),
        )
        .collect()
}

/// Fields a streamed anchor keeps of each record: its identity, the fields its
/// relationships key on, including those of the populations it gives recipients
/// to, and the fields a population takes its periods from. Lookups, transfers,
/// identity checks, detail parents and period sets read nothing else of an
/// anchor record.
pub(crate) fn key_fields(recipe: &Recipe, source: &Source) -> crate::record::FieldNames {
    let mut names: BTreeSet<&str> = source.identity.iter().map(String::as_str).collect();
    names.extend(
        source
            .unique
            .iter()
            .flat_map(|u| &u.keys)
            .map(String::as_str),
    );
    let ids = with_populations(recipe, &source.id);
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| ids.contains(&r.from.as_str()))
    {
        let reads = crate::validation::relationship_reads(recipe, rel).into_iter();
        names.extend(reads.filter(|(path, _)| path.is_empty()).map(|(_, f)| f));
        names.extend(rel.validity.as_ref().map(|v| v.date.as_str()));
        names.extend(rel.period.as_ref().map(|p| p.key.as_str()));
    }
    for (field, _, bounds) in period_fields(recipe, &source.id) {
        names.insert(field.as_str());
        if let Some(bounds) = bounds {
            names.extend([bounds.start.as_str(), bounds.end.as_str()]);
        }
    }
    std::sync::Arc::new(
        names
            .into_iter()
            .filter(|name| source.projection.fields.contains_key(*name))
            .map(str::to_owned)
            .collect(),
    )
}

/// The key record a worker made of a record it decoded.
pub(super) struct Kept<'a> {
    /// What [`crate::spill::encode_key`] gives for it.
    pub(super) encoded: &'a [u8],
    /// The reference of a record of the same file.
    pub(super) file: &'a SourceReference,
}

/// Collects the key records of a source.
pub(super) struct KeyRows {
    pub(super) table: KeyTable,
    buffer: Vec<u8>,
}

impl KeyRows {
    pub(super) fn new(keep: crate::record::FieldNames) -> Self {
        Self {
            table: KeyTable::new(keep),
            buffer: Vec::new(),
        }
    }

    /// Add the key record of `row`, unless a worker made it already, and give what it
    /// counts toward `limits.retained_bytes`.
    pub(super) fn push(&mut self, row: Option<&Row>, kept: Option<Kept<'_>>) -> Result<usize> {
        if let Some(kept) = kept {
            self.table.push(kept.encoded, kept.file)?;
            return Ok(key_size(kept.encoded));
        }
        let row = row.ok_or_else(|| err("INTERNAL_ERROR", "a decoded record was not kept"))?;
        self.buffer.clear();
        crate::spill::encode_key(&mut self.buffer, row, self.table.names());
        self.table.push(&self.buffer, &row.reference)?;
        Ok(key_size(&self.buffer))
    }
}

/// Fields of source `id` that populations take their periods from.
pub(super) fn period_fields<'r>(
    recipe: &'r Recipe,
    id: &str,
) -> impl Iterator<Item = (&'r String, Calendar, Option<&'r PeriodBoundaries>)> {
    recipe.populations.iter().filter_map(move |p| {
        let from = p.period.from.as_ref()?;
        (from.source == id).then_some((
            &from.field,
            p.period.calendar,
            p.period.boundaries.as_ref(),
        ))
    })
}

pub(super) type PeriodKey = (String, String, Calendar, Option<PeriodBoundaries>);

/// The periods that populations take from the records of source `id`.
pub(super) fn periods_of(
    recipe: &Recipe,
    id: &str,
    rows: &HeldRows,
) -> BTreeMap<PeriodKey, Periods> {
    let mut periods = BTreeMap::new();
    for (field, calendar, bounds) in period_fields(recipe, id) {
        periods
            .entry((id.to_owned(), field.clone(), calendar, bounds.cloned()))
            .or_insert_with(|| Periods::from_rows(rows, field, calendar, bounds));
    }
    periods
}

#[derive(Debug, Clone)]
pub(crate) struct PeriodInterval {
    pub(crate) start: smol_str::SmolStr,
    pub(crate) end: smol_str::SmolStr,
    pub(crate) key: smol_str::SmolStr,
}

/// The period set one field of a source gives a population: its distinct
/// calendar months, and the records whose value is not one, counted with capped
/// samples.
#[derive(Debug, Default)]
pub(crate) struct Periods {
    pub(crate) distinct: BTreeSet<String>,
    pub(crate) intervals: Vec<PeriodInterval>,
    pub(crate) overlaps: bool,
    pub(crate) invalid: usize,
    pub(crate) samples: Vec<SourceReference>,
}

impl Periods {
    pub(super) fn from_rows(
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

/// First read of a streamed anchor. Every record is admitted as a held record
/// would be; then only its key fields and its reference are kept. `limits.retained_bytes` counts what is kept.
pub(super) struct KeyCollector<'a> {
    pub(super) meter: Option<&'a AtomicUsize>,
    pub(super) policy: &'a Policy,
    pub(super) keys: KeyRows,
    pub(super) bytes: usize,
    pub(super) batch_bytes: usize,
}

impl<'a> KeyCollector<'a> {
    pub(super) fn new(recipe: &Recipe, source: &Source, policy: &'a Policy) -> Self {
        Self {
            meter: None,
            policy,
            keys: KeyRows::new(key_fields(recipe, source)),
            bytes: 0,
            batch_bytes: 0,
        }
    }
}

impl RowSink for KeyCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    fn takes_rows(&self) -> bool {
        false
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        let row = ready.row;
        limit(
            self.keys.table.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(row.as_ref().ok_or_else(lost)?),
        };
        if self.keys.table.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        let size = self.keys.push(row.as_ref(), ready.kept)?;
        self.bytes = self.bytes.saturating_add(size);
        limit(
            self.bytes <= self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )?;
        charge(
            self.meter,
            size,
            self.policy.limits.retained_bytes,
            "retained source materialization bytes",
        )
    }
}
