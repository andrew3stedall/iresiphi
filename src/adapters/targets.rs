//! Collect a source that lookups reach: in memory while it is small, and on disk
//! with only its keys in memory once it is larger than `limits.target_bytes`.
use super::{
    budgets::{charge, limit},
    decode::CHUNK_ROWS,
    err,
    key_records::{KeyRows, key_fields, with_populations},
    rows::{Ready, RowSink},
    store::{SPILL_BUFFER_BYTES, Store, spill_directory, spill_file, spill_write_error},
    values::projected_names,
};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fields a relationship target over `limits.target_bytes` keeps of each
/// record: what a streamed anchor keeps (identity and the keys of its own
/// relationships, so a spilled detail can be a parent), the fields
/// relationships into it key on (`to_keys`, validity interval, period date) and
/// the fields a dotted key of a later relationship reads from it, counting a
/// population it gives recipients to as itself. Matching, cardinality,
/// interval, identity and detail parent checks read nothing else of it.
pub(crate) fn target_key_fields(recipe: &Recipe, source: &Source) -> crate::record::FieldNames {
    let mut names: BTreeSet<String> = key_fields(recipe, source).iter().cloned().collect();
    let ids = with_populations(recipe, &source.id);
    for rel in recipe
        .relationships
        .iter()
        .filter(|r| ids.contains(&r.to.as_str()))
    {
        for key in &rel.to_keys {
            let reads = crate::validation::key_reads(recipe, &rel.to, key).into_iter();
            names.extend(reads.map(|(_, field)| field.to_owned()));
        }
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
        for (path, field) in crate::validation::relationship_reads(recipe, rel) {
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

/// First read of a relationship target that may exceed `limits.target_bytes`.
/// Records are held as a held source's are until their serialized bytes pass
/// the budget. From then on every record, including those already held, goes to
/// the spill store (a temporary file, or nothing when the SQLite snapshot is
/// queried again), and only its key record is kept. `limits.retained_bytes` counts what is kept. A
/// population's recipient source evaluates the population's filter on every
/// full record and keeps the positions of the eligible ones.
pub(super) struct TargetCollector<'a> {
    pub(super) policy: &'a Policy,
    pub(super) recipe: &'a Recipe,
    /// Populations that take their recipients from this source, and the
    /// positions of the records their filter keeps.
    pub(super) populations: Vec<(&'a Population, Eligible)>,
    /// Position of the next record.
    pub(super) position: usize,
    pub(super) at_source: bool,
    /// The records held decoded until spilling begins. Empty while records are held
    /// encoded, so that all the held records are in one form, in read order.
    pub(super) rows: Vec<Row>,
    /// The key records of the spilled records, and of those in `held`.
    pub(super) keys: KeyRows,
    pub(super) spilling: bool,
    pub(super) file: Option<std::io::BufWriter<File>>,
    /// Start of each written record, and the end of the last.
    pub(super) offsets: Vec<u64>,
    pub(super) buffer: Vec<u8>,
    pub(super) decoded_bytes: usize,
    pub(super) bytes: usize,
    pub(super) batch_bytes: usize,
    pub(super) meter: Option<&'a AtomicUsize>,
    /// The most `bytes` reached before spilling replaced the held records.
    pub(super) held_peak: usize,
    /// Whether workers hand over each record's spill encoding and key record
    /// in place of the record. Records are then held in that encoding until
    /// spilling begins, and decoded again only if it never does.
    pub(super) encoded: bool,
    /// Spill encodings of the held records, one after another.
    pub(super) held: Vec<u8>,
    /// End of each held record in `held`.
    pub(super) held_ends: Vec<usize>,
    /// What the key records of the held records count once spilling begins.
    pub(super) held_keys_bytes: usize,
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
            at_source,
            rows: Vec::new(),
            keys: KeyRows::new(target_key_fields(recipe, source)),
            spilling: false,
            file: None,
            offsets: vec![0],
            buffer: Vec::new(),
            decoded_bytes: 0,
            bytes: 0,
            batch_bytes: 0,
            meter: None,
            held_peak: 0,
            encoded: false,
            held: Vec::new(),
            held_ends: Vec::new(),
            held_keys_bytes: 0,
            names: projected_names(source),
        }
    }
    /// The most `limits.retained_bytes` this collector counted.
    pub(super) fn peak(&self) -> usize {
        self.held_peak.max(self.bytes)
    }
    /// Encode the records held decoded, as those that follow them are held. Their key
    /// records then come before those of the records that follow. Their bytes were
    /// counted when they arrived.
    fn encode_rows(&mut self) -> Result<()> {
        for row in std::mem::take(&mut self.rows) {
            crate::spill::encode(&mut self.held, &row);
            self.held_ends.push(self.held.len());
            self.held_keys_bytes += self.keys.push(Some(&row), None)?;
        }
        Ok(())
    }
    /// Switch to spilling: every record held so far is spilled in order.
    pub(super) fn begin(&mut self) -> Result<()> {
        debug_assert!(self.rows.is_empty() || self.held_ends.is_empty());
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
            self.spill(Ready::only(row))?;
        }
        let held = std::mem::take(&mut self.held);
        let mut start = 0;
        for end in std::mem::take(&mut self.held_ends) {
            self.write(&held[start..end])?;
            start = end;
        }
        self.count_keys(self.held_keys_bytes)
    }
    /// Write the next record to the spill file.
    fn write(&mut self, text: &[u8]) -> Result<()> {
        use std::io::Write;
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        file.write_all(text)
            .map_err(|e| spill_write_error(&e, &spill_directory(self.policy)))?;
        let end = self.offsets[self.offsets.len() - 1] + text.len() as u64;
        self.offsets.push(end);
        Ok(())
    }
    /// Count key records of `size` bytes against the limit.
    fn count_keys(&mut self, size: usize) -> Result<()> {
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
    fn spill(&mut self, ready: Ready<'_>) -> Result<()> {
        match ready.text {
            Some(text) => self.write(text)?,
            None if self.file.is_some() => {
                let row = ready.row.as_ref();
                let row =
                    row.ok_or_else(|| err("INTERNAL_ERROR", "a decoded record was not kept"))?;
                let mut buffer = std::mem::take(&mut self.buffer);
                buffer.clear();
                crate::spill::encode(&mut buffer, row);
                self.write(&buffer)?;
                self.buffer = buffer;
            }
            None => {}
        }
        let size = self.keys.push(ready.row.as_ref(), ready.kept)?;
        self.count_keys(size)
    }
    /// The held records, or the key records and the spill store, and the
    /// eligible recipients of each population.
    pub(super) fn finish(mut self) -> Result<Collected> {
        let eligible = self
            .populations
            .into_iter()
            .map(|(p, eligible)| (p.id.clone(), eligible))
            .collect();
        if !self.spilling {
            debug_assert!(self.rows.is_empty() || self.held_ends.is_empty());
            let mut start = 0;
            let keys = HeldRows::Keys(self.keys.table);
            let mut shared: Option<(&SourceReference, SourceReference)> = None;
            for (i, (kept, end)) in keys.iter().zip(self.held_ends).enumerate() {
                let file = kept.file();
                let (_, shared) = match shared.take() {
                    Some(same) if i % CHUNK_ROWS != 0 && std::ptr::eq(same.0, file) => {
                        shared.insert(same)
                    }
                    _ => shared.insert((file, file.own_file())),
                };
                let row = crate::spill::decode(&self.held[start..end], &self.names, shared, None)
                    .ok_or_else(|| err("INTERNAL_ERROR", "a held record did not decode"))?;
                self.rows.push(row);
                start = end;
            }
            return Ok((HeldRows::Whole(self.rows), None, eligible));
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
        Ok((HeldRows::Keys(self.keys.table), Some(store), eligible))
    }
}

/// What a [`TargetCollector`] leaves: held or key records, the spill store, and
/// the eligible recipients of each population by id.
pub(super) type Collected = (HeldRows, Option<Store>, BTreeMap<String, Eligible>);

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
            self.position < self.policy.limits.lookup_rows,
            "source row count",
        )?;
        if self.encoded && !self.spilling && !self.rows.is_empty() {
            self.encode_rows()?;
        }
        let position = self.position;
        self.position += 1;
        for (population, eligible) in &mut self.populations {
            if let Ok(positions) = eligible {
                let row = ready.row.as_ref().ok_or_else(lost)?;
                let value_of = |field: &str| row.fields.get(field).cloned().unwrap_or(Value::Null);
                match crate::engine::recipient_eligible(self.recipe, population, value_of) {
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
        if position % self.policy.limits.batch_rows.max(1) == 0 {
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
        match ready.text {
            Some(text) => self.held.extend_from_slice(text),
            None => crate::spill::encode(&mut self.held, ready.row.as_ref().ok_or_else(lost)?),
        }
        self.held_ends.push(self.held.len());
        self.held_keys_bytes += self.keys.push(ready.row.as_ref(), ready.kept)?;
        Ok(())
    }
}

/// A spilled relationship target of one run.
pub(super) struct Target {
    pub(super) names: crate::record::FieldNames,
    pub(super) source: Source,
    pub(super) binding: Binding,
    pub(super) admission: Policy,
    pub(super) store: Store,
}

#[cfg(test)]
mod tests {
    use super::super::{key_records::Kept, values::blank_row};
    use super::*;
    use std::io::{Read, Seek};

    /// Records held decoded before the collector switched to encodings are spilled in
    /// the order of their key records.
    #[test]
    fn records_held_before_the_switch_to_encodings_keep_their_order() {
        let recipe: Recipe = serde_json::from_value(serde_json::json!({
            "format_version": "0.1", "name": "rates", "relationships": [], "outputs": [],
            "sources": [{"id": "rates", "identity": ["item"], "grain": ["item"],
                "projection": {"fields": {
                    "item": {"path": "item", "data_type": {"kind": "string"}}}}}]}))
        .unwrap();
        let policy = Policy::default();
        let mut target = TargetCollector::new(&recipe, &recipe.sources[0], &policy, false);
        let names = target.names.clone();
        let file = SourceReference {
            source: "rates".into(),
            binding: "b".into(),
            fingerprint: "f".into(),
            location: String::new(),
        };
        let places = ["file:1 a", "file:1 b", "file:2 a", "file:2 b", "file:2 c"];
        let record = |place: &str| {
            let mut row = blank_row(&names, &file);
            row.reference.location = place.into();
            let value = Value::String {
                value: place.into(),
            };
            row.fields.insert("item".into(), value);
            row.raw.insert("item".into(), place.into());
            row
        };
        for place in &places[..2] {
            target.push(record(place)).unwrap();
        }
        target.encoded = true;
        for place in &places[2..] {
            let row = record(place);
            let (mut text, mut key) = (Vec::new(), Vec::new());
            crate::spill::encode(&mut text, &row);
            crate::spill::encode_key(&mut key, &row, target.keys.table.names());
            let ready = Ready {
                row: None,
                size: Some(crate::admission::row_json_size(&row)),
                kept: Some(Kept {
                    encoded: &key,
                    file: &file,
                }),
                text: Some(&text),
            };
            target.push_ready(ready).unwrap();
        }
        target.begin().unwrap();

        let (keys, store, _) = target.finish().unwrap();
        let Some(Store::File {
            file: mut spill,
            offsets,
        }) = store
        else {
            panic!("the records are in a spill file");
        };
        let mut bytes = Vec::new();
        spill.rewind().unwrap();
        spill.read_to_end(&mut bytes).unwrap();
        let spilled: Vec<_> = (offsets.windows(2))
            .map(|at| &bytes[at[0] as usize..at[1] as usize])
            .map(|text| crate::spill::decode(text, &names, &file, None).unwrap())
            .map(|row| row.reference.location)
            .collect();
        let kept: Vec<_> = keys.iter().map(|key| key.location().to_owned()).collect();
        assert_eq!(spilled, places);
        assert_eq!(kept, places);
    }
}
