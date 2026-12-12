//! Collect a source that lookups reach: in memory while it is small, and on disk
//! with only its keys in memory once it is larger than `limits.target_bytes`.
use super::{
    batches::typed_batch,
    budgets::{charge, limit},
    err,
    key_records::{key_fields, key_record, with_populations},
    micros,
    rows::{Ready, RowSink},
    store::{SPILL_BUFFER_BYTES, Store, spill_directory, spill_file, spill_write_error},
    values::projected_names,
};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fields a relationship target over `limits.target_bytes` keeps of each
/// record (docs/spec/slice-7.md, phases 4 and 5): what a streamed anchor keeps
/// (identity and the keys of its own relationships, so a spilled detail can be
/// a parent), the fields relationships into it key on (`to_keys`, validity
/// interval, period date) and the fields a dotted key of a later relationship
/// reads from it, counting a population it gives recipients to as itself
/// (phase 7). Matching, cardinality, interval, identity and detail parent
/// checks read nothing else of it.
pub(crate) fn target_key_fields(recipe: &Recipe, source: &Source) -> crate::record::FieldNames {
    let mut names: BTreeSet<String> = key_fields(recipe, source).iter().cloned().collect();
    let ids = with_populations(recipe, &source.id);
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| ids.contains(&r.to.as_str()))
    {
        names.extend(rel.to_keys.iter().cloned());
        for rk in &rel.range_keys {
            names.insert(rk.lower.clone());
            names.insert(rk.upper.clone());
        }
        if let Some(v) = &rel.validity {
            names.insert(v.valid_from.clone());
            names.insert(v.valid_to.clone());
        }
        names.extend(rel.period.as_ref().map(|p| p.date.clone()));
    }
    for rel in &recipe.relationships {
        for key in rel
            .from_keys
            .iter()
            .chain(rel.range_keys.iter().map(|rk| &rk.value))
        {
            let (path, field) = crate::validation::key_path(recipe, &rel.from, key);
            if let Some(&dependency) = path.last() {
                if recipe
                    .relationships
                    .iter()
                    .any(|prior| prior.id == dependency && ids.contains(&prior.to.as_str()))
                {
                    names.insert(field.to_owned());
                }
            }
        }
    }
    std::sync::Arc::new(
        names
            .into_iter()
            .filter(|name| source.projection.fields.contains_key(name))
            .collect(),
    )
}

/// First read of a relationship target that may exceed `limits.target_bytes`
/// (docs/spec/slice-7.md, phases 4 and 5). Records are held as a held source's are
/// until their serialized bytes pass the budget. From then on every record,
/// including those already held, goes to the spill store (a temporary file,
/// or nothing when the SQLite snapshot is queried again), crosses the
/// typed-batch boundary in batches, and only its key record is kept.
/// `limits.retained_bytes` counts what is kept. A population's recipient
/// source evaluates the population's filter on every full record and keeps
/// the positions of the eligible ones (phase 7).
pub(super) struct TargetCollector<'a> {
    pub(super) policy: &'a Policy,
    pub(super) recipe: &'a Recipe,
    /// Populations that take their recipients from this source, and the
    /// positions of the records their filter keeps.
    pub(super) populations: Vec<(&'a Population, Eligible)>,
    /// Position of the next record.
    pub(super) position: usize,
    pub(super) fields: Vec<(String, Field)>,
    pub(super) keep: crate::record::FieldNames,
    pub(super) at_source: bool,
    /// Held records, or key records once spilling.
    pub(super) rows: Vec<Row>,
    pub(super) spilling: bool,
    pub(super) file: Option<std::io::BufWriter<File>>,
    /// Start of each written record, and the end of the last.
    pub(super) offsets: Vec<u64>,
    pub(super) buffer: Vec<u8>,
    pub(super) pending: Vec<Row>,
    pub(super) decoded_bytes: usize,
    pub(super) bytes: usize,
    pub(super) batch_bytes: usize,
    pub(super) conversion_us: u64,
    pub(super) meter: Option<&'a AtomicUsize>,
    /// The most `bytes` reached before spilling replaced the held records.
    pub(super) held_peak: usize,
    /// Whether workers convert this source's records.
    pub(super) converted: bool,
    /// Whether workers hand over each record's spill encoding and key record
    /// in place of the record. Records are then held in that encoding until
    /// spilling begins, and decoded again only if it never does.
    pub(super) encoded: bool,
    /// Spill encodings of the held records, one after another.
    pub(super) held: Vec<u8>,
    /// End of each held record in `held`, and its key record and that
    /// record's size.
    pub(super) held_ends: Vec<(usize, Row, usize)>,
    /// Field names of the held encodings, to decode them.
    pub(super) names: crate::record::FieldNames,
}

impl<'a> TargetCollector<'a> {
    pub(super) fn new(
        recipe: &'a Recipe,
        source: &Source,
        policy: &'a Policy,
        at_source: bool,
    ) -> Self {
        Self {
            policy,
            recipe,
            populations: recipe
                .populations
                .iter()
                .filter(|p| p.recipients == source.id)
                .map(|p| (p, Ok(Vec::new())))
                .collect(),
            position: 0,
            fields: source
                .projection
                .fields
                .iter()
                .map(|(n, f)| (n.clone(), f.clone()))
                .collect(),
            keep: target_key_fields(recipe, source),
            at_source,
            rows: Vec::new(),
            spilling: false,
            file: None,
            offsets: vec![0],
            buffer: Vec::new(),
            pending: Vec::new(),
            decoded_bytes: 0,
            bytes: 0,
            batch_bytes: 0,
            conversion_us: 0,
            meter: None,
            held_peak: 0,
            converted: false,
            encoded: false,
            held: Vec::new(),
            held_ends: Vec::new(),
            names: projected_names(source),
        }
    }
    /// The most `limits.retained_bytes` this collector counted.
    pub(super) fn peak(&self) -> usize {
        self.held_peak.max(self.bytes)
    }
    /// Switch to spilling: every record held so far is spilled in order.
    pub(super) fn begin(&mut self) -> Result<()> {
        self.spilling = true;
        if !self.at_source {
            self.file = Some(std::io::BufWriter::with_capacity(
                SPILL_BUFFER_BYTES,
                spill_file(self.policy)?,
            ));
        }
        self.held_peak = self.bytes;
        if let Some(meter) = self.meter {
            meter.fetch_sub(self.bytes, Ordering::Relaxed);
        }
        self.bytes = 0;
        for row in std::mem::take(&mut self.rows) {
            self.spill(Ready {
                converted: self.converted,
                ..Ready::only(row)
            })?;
        }
        let held = std::mem::take(&mut self.held);
        let mut start = 0;
        for (end, kept, size) in std::mem::take(&mut self.held_ends) {
            self.spill(Ready {
                row: None,
                size: None,
                kept: Some((kept, size)),
                text: Some(&held[start..end]),
                converted: true,
            })?;
            start = end;
        }
        Ok(())
    }
    pub(super) fn spill(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        let row = ready.row;
        if let Some(file) = &mut self.file {
            use std::io::Write;
            let text = match ready.text {
                Some(text) => text,
                None => {
                    self.buffer.clear();
                    crate::spill::encode(&mut self.buffer, row.as_ref().ok_or_else(lost)?);
                    &self.buffer
                }
            };
            file.write_all(text)
                .map_err(|e| spill_write_error(&e, &spill_directory(self.policy)))?;
            let end = self.offsets[self.offsets.len() - 1] + text.len() as u64;
            self.offsets.push(end);
        }
        let (kept, size) = match ready.kept {
            Some(kept) => kept,
            None => {
                let kept = key_record(row.as_ref().ok_or_else(lost)?, &self.keep);
                let size = crate::admission::row_json_size(&kept);
                (kept, size)
            }
        };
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
        )?;
        self.rows.push(kept);
        if !ready.converted {
            self.pending.push(row.ok_or_else(lost)?);
            if self.pending.len() >= self.policy.limits.batch_rows.max(1) {
                self.convert()?;
            }
        }
        Ok(())
    }
    pub(super) fn convert(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let converted = std::time::Instant::now();
        typed_batch(&self.fields, std::mem::take(&mut self.pending))?;
        self.conversion_us = self.conversion_us.saturating_add(micros(converted));
        Ok(())
    }
    /// The held records, or the key records and the spill store, the time
    /// spent converting (held records are converted by the caller), and the
    /// eligible recipients of each population.
    pub(super) fn finish(mut self) -> Result<Collected> {
        self.convert()?;
        let eligible = self
            .populations
            .into_iter()
            .map(|(p, eligible)| (p.id.clone(), eligible))
            .collect();
        if !self.spilling {
            let mut start = 0;
            for (end, kept, _) in std::mem::take(&mut self.held_ends) {
                let row = crate::spill::decode(
                    &self.held[start..end],
                    &self.names,
                    &kept.reference,
                    None,
                )
                .ok_or_else(|| err("INTERNAL_ERROR", "a held record did not decode"))?;
                self.rows.push(row);
                start = end;
            }
            return Ok((self.rows, 0, None, eligible));
        }
        let store = match self.file {
            Some(writer) => Store::File {
                file: writer
                    .into_inner()
                    .map_err(|e| spill_write_error(e.error(), &spill_directory(self.policy)))?,
                offsets: self.offsets,
            },
            None => Store::Snapshot,
        };
        Ok((self.rows, self.conversion_us, Some(store), eligible))
    }
}

/// What a [`TargetCollector`] leaves: held or key records, conversion time,
/// the spill store, and the eligible recipients of each population by id.
pub(super) type Collected = (Vec<Row>, u64, Option<Store>, BTreeMap<String, Eligible>);

/// Positions of the recipient records a population's filter keeps, in read
/// order, or the error its first failing evaluation raised.
pub(crate) type Eligible = std::result::Result<Vec<usize>, Error>;

impl RowSink for TargetCollector<'_> {
    fn push(&mut self, row: Row) -> Result<()> {
        self.push_ready(Ready::only(row))
    }
    /// Spilled records are read again from the spill; only a population's
    /// filter still needs them whole.
    fn takes_rows(&self) -> bool {
        (!self.spilling && !self.encoded) || !self.populations.is_empty()
    }
    fn push_ready(&mut self, ready: Ready<'_>) -> Result<()> {
        let lost = || err("INTERNAL_ERROR", "a decoded record was not kept");
        limit(
            self.rows.len() + self.held_ends.len() < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        let position = self.position;
        self.position += 1;
        self.converted |= ready.converted;
        for (population, eligible) in &mut self.populations {
            if let Ok(positions) = eligible {
                let row = ready.row.as_ref().ok_or_else(lost)?;
                match crate::engine::recipient_eligible(self.recipe, *population, row) {
                    Ok(true) => positions.push(position),
                    Ok(false) => {}
                    Err(e) => *eligible = Err(e),
                }
            }
        }
        let size = match ready.size {
            Some(size) => size,
            None => crate::admission::row_json_size(ready.row.as_ref().ok_or_else(lost)?),
        };
        if self.rows.len() % self.policy.limits.batch_rows.max(1) == 0 {
            self.batch_bytes = 0;
        }
        self.batch_bytes = self.batch_bytes.saturating_add(size);
        limit(
            self.batch_bytes <= self.policy.limits.batch_bytes,
            "decoded batch bytes",
        )?;
        self.decoded_bytes = self.decoded_bytes.saturating_add(size);
        if !self.spilling && self.decoded_bytes > self.policy.limits.target_bytes {
            self.begin()?;
        }
        if self.spilling {
            return self.spill(ready);
        }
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
        )?;
        if !self.encoded {
            self.rows.push(ready.row.ok_or_else(lost)?);
            return Ok(());
        }
        // Held in the spill encoding, in order with the records before it.
        let kept = match (ready.text, ready.kept, ready.row) {
            (Some(text), Some(kept), _) if ready.converted => {
                self.held.extend_from_slice(text);
                kept
            }
            (_, kept, row) => {
                let row = row.ok_or_else(lost)?;
                crate::spill::encode(&mut self.held, &row);
                let kept = kept.unwrap_or_else(|| {
                    let kept = key_record(&row, &self.keep);
                    let size = crate::admission::row_json_size(&kept);
                    (kept, size)
                });
                if !ready.converted {
                    self.pending.push(row);
                    if self.pending.len() >= self.policy.limits.batch_rows.max(1) {
                        self.convert()?;
                    }
                }
                kept
            }
        };
        self.held_ends.push((self.held.len(), kept.0, kept.1));
        Ok(())
    }
}

/// A spilled relationship target of one run (docs/spec/slice-7.md, phases 4
/// and 5).
pub(super) struct Target {
    pub(super) names: crate::record::FieldNames,
    pub(super) source: Source,
    pub(super) binding: Binding,
    pub(super) reference: SourceReference,
    pub(super) admission: Policy,
    pub(super) store: Store,
}
