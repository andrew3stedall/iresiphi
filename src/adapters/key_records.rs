//! Keep only the keys of a source's records: for an anchor that is read again for
//! each output, and for a source that gives a population its periods.
use super::{
    budgets::{charge, limit},
    err,
    rows::{Ready, RowSink},
};
use crate::held::{HeldRows, KeyTable};
use crate::model::*;
use std::collections::BTreeSet;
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
    names.extend(period_fields(recipe, &source.id).map(String::as_str));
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
    /// Its serialized size, which `limits.retained_bytes` counts.
    pub(super) size: usize,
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

    /// Add the key record of `row`, unless a worker made it already, and give its
    /// serialized size.
    pub(super) fn push(&mut self, row: Option<&Row>, kept: Option<Kept<'_>>) -> Result<usize> {
        if let Some(kept) = kept {
            self.table.push(kept.encoded, kept.file)?;
            return Ok(kept.size);
        }
        let row = row.ok_or_else(|| err("INTERNAL_ERROR", "a decoded record was not kept"))?;
        self.buffer.clear();
        let size = crate::spill::encode_key(&mut self.buffer, row, self.table.names());
        self.table.push(&self.buffer, &row.reference)?;
        Ok(size)
    }
}

/// Fields of source `id` that populations take their periods from.
pub(super) fn period_fields<'r>(recipe: &'r Recipe, id: &str) -> impl Iterator<Item = &'r String> {
    recipe
        .populations
        .iter()
        .filter_map(|p| p.period.from.as_ref())
        .filter(move |from| from.source == id)
        .map(|from| &from.field)
}

/// The period set one field of a source gives a population: its distinct
/// calendar months, and the records whose value is not one, counted with capped
/// samples.
#[derive(Debug, Default)]
pub(crate) struct Periods {
    pub(crate) distinct: BTreeSet<String>,
    pub(crate) invalid: usize,
    pub(crate) samples: Vec<SourceReference>,
}

impl Periods {
    pub(super) fn from_rows(rows: &HeldRows, field: &str) -> Self {
        let mut periods = Self::default();
        for row in rows.iter() {
            match row.value(field) {
                ValueRef::String(value) if crate::validation::calendar_month(value) => {
                    if !periods.distinct.contains(value) {
                        periods.distinct.insert(value.to_string());
                    }
                }
                _ => {
                    periods.invalid += 1;
                    if periods.samples.len() < Error::SAMPLE_CAP {
                        periods.samples.push(row.reference());
                    }
                }
            }
        }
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
