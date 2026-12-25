//! Read one source: find its bytes, decode its records into what the run keeps of
//! them, and check their identities.
use super::{
    FileRead, SourceRead,
    bindings::{adapter_capabilities, binding_identity, check_settings, declared_format, in_file},
    budgets::{Meters, Used, decode_weight, file_sizes, limit, reads_a_file_each},
    check_cancel,
    collector::{Collector, Keep},
    decode::{Chunk, ChunkBuilder, SPLIT_BYTES, Split, read_file},
    encodings::to_utf8,
    err,
    files::{Input, read_bytes_observed},
    identities::check_identities,
    json::JsonRead,
    key_records::{PeriodKey, Periods, key_fields, period_fields, periods_of},
    leave_out::LEAVE_OUT,
    materialize::Retention,
    micros,
    ndjson::json_document,
    rows::RowSink,
    snapshots::{DocumentKey, JsonSnapshot, SqliteSnapshot, document_key, document_keys},
    sqlite,
    store::Store,
    streams::ReadFile,
    tag_source,
    targets::Eligible,
    values::ValueFailures,
};
use crate::fingerprints::Fingerprint;
use crate::held::HeldRows;
use crate::model::*;
use crate::placement::{ScanAt, scan_at};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, PoisonError};

/// One source's read: what the run keeps of it.
pub(super) struct Load {
    pub(super) rows: HeldRows,
    pub(super) read: SourceRead,
    /// The fingerprint of each file, when `read` was made without them.
    pub(super) late: Vec<Fingerprint>,
    pub(super) spill: Option<Store>,
    pub(super) eligible: BTreeMap<String, Eligible>,
    pub(super) periods: BTreeMap<PeriodKey, Periods>,
    pub(super) admission: Policy,
    /// What a streamed anchor is read again from.
    pub(super) files: Vec<ReadFile>,
    /// What the source-side checks of a SQLite source found, when they ran.
    pub(super) checked: Option<sqlite::Checked>,
    /// What a read made alone used of the aggregate budgets.
    pub(super) used: Used,
}

/// What reading any one source of a run needs.
pub(super) struct SourceReader<'a> {
    pub(super) recipe: &'a Recipe,
    pub(super) bindings: &'a Bindings,
    pub(super) policy: &'a Policy,
    pub(super) plan: &'a crate::placement::Plan,
    pub(super) snapshots: &'a BTreeMap<Vec<u8>, SqliteSnapshot>,
    pub(super) json: &'a BTreeMap<DocumentKey, JsonSnapshot>,
    /// What the source-side checks of each reduced group found, by source.
    pub(super) checked: &'a BTreeMap<String, sqlite::Checked>,
    pub(super) retention: &'a Retention,
    pub(super) cancel: &'a AtomicBool,
}

/// The bytes of one file of a source, and what opening them took.
struct Opened<'a> {
    object_version: Option<serde_json::Value>,
    /// The database the bytes were opened as, for a SQLite source.
    database: Option<&'a SqliteSnapshot>,
    /// The document the bytes belong to, when several sources read it.
    document: Option<&'a JsonSnapshot>,
    /// The bytes to decode, or none for a SQLite source: its snapshot holds them.
    file: Arc<Vec<u8>>,
    /// Bytes of the file itself.
    size: usize,
    fingerprint: String,
    access_us: u64,
}

impl Opened<'_> {
    fn bytes(&self) -> &[u8] {
        match self.database {
            Some(database) => &database.bytes[..],
            None => &self.file,
        }
    }

    /// Whether another source of the run reads the document for this one.
    fn read_by_another(&self, source: &Source) -> bool {
        self.document.is_some_and(|doc| doc.owner != source.id)
    }

    /// What reading the file found, except how many records it collected.
    fn into_read(
        self,
        source: &Source,
        binding: &Binding,
        reference: SourceReference,
        left_out: usize,
        parsing: std::time::Instant,
    ) -> OneRead {
        OneRead {
            file: FileRead {
                bytes_read: if self.read_by_another(source) {
                    0
                } else {
                    self.size
                },
                rows: 0,
                left_out: binding.settings.contains_key(LEAVE_OUT).then_some(left_out),
                fingerprint: self.fingerprint,
            },
            document: self.document.is_some(),
            access_us: self.access_us,
            parse_us: micros(parsing),
            scanned: None,
            object_version: self.object_version,
            again: ReadFile {
                bytes: self.file,
                reference,
            },
        }
    }
}

/// How the keys of another source's records reduce the scan of this one.
struct KeyTransfer {
    pushed: crate::placement::Pushed,
    /// Why the keys were not sent, so that the source is scanned whole.
    fallback: Option<sqlite::Fallback>,
    /// What was sent, for the manifest.
    sent: Option<serde_json::Value>,
}

/// What a source's own scan reported: the records it holds, and where a condition
/// on them was applied.
struct Scanned {
    total_rows: usize,
    placement: Option<serde_json::Value>,
    /// What the source-side checks found, when they ran.
    checked: Option<sqlite::Checked>,
}

/// What every file of one source is read with.
struct Reading<'a> {
    source: &'a Source,
    binding: &'a Binding,
    identity: Arc<str>,
    admission: &'a Policy,
    /// [`decode_weight`] of its files together.
    weight: u64,
    meters: Option<&'a Meters>,
}

/// What reading one file of a source found, besides the records it collected.
struct OneRead {
    file: FileRead,
    /// Whether several sources read the file as one document.
    document: bool,
    access_us: u64,
    parse_us: u64,
    scanned: Option<Scanned>,
    object_version: Option<serde_json::Value>,
    again: ReadFile,
}

impl Reading<'_> {
    /// What the references of the records of file `number` start from.
    fn reference(&self, opened: &Opened<'_>, number: usize) -> SourceReference {
        SourceReference {
            source: self.source.id.as_str().into(),
            binding: Arc::clone(&self.identity),
            fingerprint: opened.fingerprint.as_str().into(),
            location: SourceReference::start_in_file(&self.binding.path, number),
        }
    }

    /// The share of the workers that this source has while others are read.
    fn threads(&self) -> usize {
        let workers = crate::parallel::workers();
        let decoding = self.meters.map_or(1, |meters| meters.decoding.max(1));
        let share = self.weight.saturating_mul(workers as u64);
        (share.div_ceil(decoding) as usize).max(2).min(workers)
    }

    /// How many threads decode a file. Sources read at the same time share the workers
    /// by how long each takes to decode; a small file takes one thread. Files split this way
    /// are read one after another, so each has the share of all of them.
    fn decoding_threads(&self, opened: &Opened<'_>) -> usize {
        let large = opened.bytes().len() >= SPLIT_BYTES;
        if !large || self.meters.is_none() {
            return 1;
        }
        if opened
            .document
            .is_some_and(|doc| doc.owner == self.source.id)
        {
            return crate::parallel::workers();
        }
        self.threads()
    }
}

/// The fingerprint of a source from those of its files.
fn fingerprint_of(files: &[&str]) -> String {
    match files {
        [file] => (*file).to_owned(),
        files => crate::digest::sha256_hex(files.concat().as_bytes()),
    }
}

impl SourceRead {
    /// Say the fingerprint of each file, once it is known.
    pub(super) fn settle(&mut self, files: &[Fingerprint]) {
        let files: Vec<&str> = files.iter().map(|file| &**file.get()).collect();
        for (read, fingerprint) in self.files.iter_mut().zip(&files) {
            read.fingerprint = (*fingerprint).to_owned();
        }
        self.fingerprint = fingerprint_of(&files);
    }
}

impl SourceReader<'_> {
    /// Read, check and collect `source`, counting on from `used`. `delivered`
    /// holds the records a transfer takes its keys from. With `meters`, other
    /// sources are being read at the same time.
    pub(super) fn load(
        &self,
        source: &Source,
        binding: &Binding,
        delivered: Option<&BTreeMap<String, HeldRows>>,
        used: &mut Used,
        meters: Option<&Meters>,
    ) -> Result<Load> {
        let SourceReader {
            recipe,
            policy,
            cancel,
            ..
        } = *self;
        let subject = |e: Error| tag_source(e, &source.id);
        check_settings(binding).map_err(subject)?;
        let mut transfer = self.transfer(source, delivered)?;
        let row_limit = self.row_limit(source);
        let mut admission = policy.clone();
        admission.limits.lookup_rows = row_limit;
        admission.limits.retained_bytes =
            policy.limits.retained_bytes.saturating_sub(used.retained);

        let keep = self.keep(source, binding);
        let retained = meters.map(|m| &m.retained);
        let at_source = self.at_source(binding);
        let mut collector = Collector::new(keep, recipe, source, &admission, at_source, retained);
        let reading = Reading {
            source,
            binding,
            identity: binding_identity(binding)?.into(),
            admission: &admission,
            weight: meters.map_or(0, |_| decode_weight(binding)),
            meters,
        };
        let mut reads = Vec::with_capacity(binding.path.count());
        if let Some(meters) = meters.filter(|_| reads_a_file_each(binding)) {
            reads = self
                .read_together(&reading, meters, used, &mut collector)
                .map_err(subject)?;
        } else {
            for (number, path) in (1..).zip(binding.path.iter()) {
                let read =
                    self.read_one(&reading, number, path, &mut transfer, used, &mut collector);
                let mut read = read.map_err(|e| subject(in_file(e, &binding.path, number)))?;
                if keep != Keep::Keys {
                    read.again.bytes = Arc::default();
                }
                reads.push(read);
            }
        }
        let finishing = std::time::Instant::now();
        used.peak = used.retained.saturating_add(collector.peak());
        let (rows, spill, eligible) = collector.finish().map_err(subject)?;

        limit(rows.len() <= row_limit, "source row count").map_err(subject)?;
        // A source read only for its periods keeps none of its records.
        let counted = (keep != Keep::Periods).then_some(&mut used.retained);
        check_identities(source, &rows, policy, counted, meters.is_some(), cancel)?;
        let periods = periods_of(recipe, &source.id, &rows);
        let document = reads.iter().any(|read| read.document);
        let sum = |of: fn(&OneRead) -> u64| reads.iter().map(of).sum::<u64>();
        let (access_us, parse_us) = (sum(|read| read.access_us), sum(|read| read.parse_us));
        let mut scanned = reads.iter_mut().find_map(|read| read.scanned.take());
        let checked = scanned.as_mut().and_then(|scan| scan.checked.take());
        let objects: Vec<_> = reads.iter().enumerate().filter_map(|(index, read)| {
            read.object_version.as_ref().map(|version| {
                serde_json::json!({"file": index + 1, "etag": version["etag"], "version": version["version"]})
            })
        }).collect();
        let remote = (!objects.is_empty()).then(|| serde_json::json!({"objects": objects}));
        let (files, again): (Vec<_>, Vec<_>) = reads
            .into_iter()
            .map(|read| (read.file, read.again))
            .unzip();
        let read = SourceRead {
            adapter: binding.adapter,
            capabilities: adapter_capabilities(binding.adapter, document),
            binding: reading.identity.to_string(),
            formats: declared_format(source, binding).map_err(subject)?,
            fingerprint: {
                let files = files.iter().map(|file| &*file.fingerprint);
                fingerprint_of(&files.collect::<Vec<_>>())
            },
            bytes_read: files.iter().map(|file| file.bytes_read).sum(),
            shared_read: self.shared_with(source, binding, document),
            rows: scanned.as_ref().map_or(rows.len(), |scan| scan.total_rows),
            left_out: files.iter().map(|file| file.left_out).sum(),
            files: if files.len() > 1 { files } else { Vec::new() },
            scanned_rows: scanned
                .as_ref()
                .filter(|scan| scan.placement.is_some())
                .map(|_| rows.len()),
            placement: scanned.and_then(|scan| scan.placement),
            access_us,
            parse_us: parse_us.saturating_add(micros(finishing)),
            streamed: (keep == Keep::Keys).then(|| describe_streamed(recipe, source, policy)),
            spilled: spill
                .as_ref()
                .map(|store| store.describe(recipe, source, rows.len(), policy)),
            by_column: None,
            periods: (keep == Keep::Periods).then(|| describe_periods(recipe, source, &periods)),
            remote,
        };
        Ok(Load {
            rows,
            read,
            late: Vec::new(),
            spill,
            eligible,
            periods,
            files: again,
            checked,
            admission,
            used: Used::default(),
        })
    }

    /// Read the files of a source into `collector`, each on one of several threads. Their
    /// records and errors come in the order of the files. Only a read made as though the
    /// source were the only one does this: the limits are then checked as files finish, and
    /// a read that fails is made again in order.
    fn read_together(
        &self,
        reading: &Reading<'_>,
        meters: &Meters,
        used: &mut Used,
        collector: &mut Collector<'_>,
    ) -> Result<Vec<OneRead>> {
        let Reading {
            source, binding, ..
        } = *reading;
        let started = std::time::Instant::now();
        let bytes = usize::try_from(file_sizes(binding).sum::<u64>()).unwrap_or(usize::MAX);
        let at_source = self.at_source(binding);
        let prepare = collector.prepare(self.recipe, source, self.policy, at_source, bytes, meters);
        prepare.follow(collector.sink());
        let keeps_bytes = self.keep(source, binding) == Keep::Keys;
        let read = |(number, path): (usize, &SourceFile)| {
            let mut alone = Used::default();
            let opened = self.open(source, binding, path, &mut alone, Some(meters))?;
            let parsing = std::time::Instant::now();
            let reference = reading.reference(&opened, number);
            let split = Split {
                policy: self.policy,
                threads: 1,
                beside: false,
                prepare: None,
            };
            let mut chunk = ChunkBuilder::new(Some(&prepare));
            let decoded = self.decode(reading, &opened, &reference, split, &mut alone, &mut chunk);
            let (left_out, ended) = match decoded {
                Ok(left_out) => (left_out, Ok(())),
                Err(error) => (0, Err(error)),
            };
            let mut read = opened.into_read(source, binding, reference, left_out, parsing);
            if !keeps_bytes {
                read.again.bytes = Arc::default();
            }
            Ok((read, chunk.finish(ended), alone))
        };
        let mut failures = ValueFailures::default();
        let mut reads = Vec::with_capacity(binding.path.count());
        let mut number = 0;
        // Every worker, not the share of this source: the others may finish long before it.
        crate::parallel::ordered(
            crate::parallel::workers(),
            read,
            |submit| (1..).zip(binding.path.iter()).try_for_each(submit),
            |done: Result<(OneRead, Chunk<'_>, Used)>| {
                check_cancel(self.cancel)?;
                number += 1;
                let collect = || {
                    let (mut read, chunk, alone) = done?;
                    used.input = used.input.saturating_add(alone.input);
                    let before = collector.count();
                    chunk.collect(Some(&prepare), collector.sink(), &mut failures)?;
                    read.file.rows = collector.count() - before;
                    reads.push(read);
                    Ok(())
                };
                collect().map_err(|e| in_file(e, &binding.path, number))
            },
        )?;
        failures.finish(self.policy)?;
        // Threads timed their files at the same time: share out the time that passed.
        let wall = u128::from(micros(started));
        let times = reads
            .iter()
            .flat_map(|read| [read.access_us, read.parse_us]);
        let summed: u128 = times.map(u128::from).sum();
        if summed > wall {
            for read in &mut reads {
                for us in [&mut read.access_us, &mut read.parse_us] {
                    *us = (u128::from(*us) * wall / summed) as u64;
                }
            }
        }
        Ok(reads)
    }

    /// Decode the records of an opened file into `rows`, and give how many were left out.
    fn decode(
        &self,
        reading: &Reading<'_>,
        opened: &Opened<'_>,
        reference: &SourceReference,
        split: Split<'_>,
        used: &mut Used,
        rows: &mut dyn RowSink,
    ) -> Result<usize> {
        let Reading {
            source,
            binding,
            admission,
            ..
        } = *reading;
        let json = match opened.document {
            Some(doc) => JsonRead::Shared {
                max_rows: admission.limits.lookup_rows,
                validate_all: doc.owner == source.id,
                cuts: &doc.cuts,
            },
            None => JsonRead::Independent(&admission.limits),
        };
        read_file(
            source,
            binding,
            opened.bytes(),
            reference,
            admission,
            json,
            &mut used.expanded,
            self.cancel,
            split,
            rows,
        )
    }

    /// Read one file of a source into `collector`, after the files before it.
    fn read_one(
        &self,
        reading: &Reading<'_>,
        number: usize,
        path: &SourceFile,
        transfer: &mut Option<KeyTransfer>,
        used: &mut Used,
        collector: &mut Collector<'_>,
    ) -> Result<OneRead> {
        let Reading {
            source,
            binding,
            admission,
            meters,
            ..
        } = *reading;
        if binding.adapter == Adapter::Postgres {
            return self.read_postgres(reading, transfer.take(), used, collector);
        }
        if binding.adapter == Adapter::Snowflake {
            #[cfg(feature = "snowflake")]
            return self.read_database(reading, used, collector, super::snowflake::read);
            #[cfg(not(feature = "snowflake"))]
            return Err(err(
                "UNSUPPORTED_CAPABILITY",
                "Snowflake requires the snowflake build feature",
            ));
        }
        if matches!(
            binding.adapter,
            Adapter::AzureSql | Adapter::Mssql | Adapter::Onelake
        ) {
            return Err(err(
                "UNSUPPORTED_CAPABILITY",
                format!("{} connector is not yet wired", binding.adapter),
            ));
        }
        let opened = self.open(source, binding, path, used, meters)?;
        let parsing = std::time::Instant::now();
        let reference = reading.reference(&opened, number);
        let before = collector.count();
        let threads = reading.decoding_threads(&opened);
        let prepare = meters.filter(|_| threads > 1).map(|meters| {
            let bytes = opened.bytes().len();
            let at_source = self.at_source(binding);
            collector.prepare(self.recipe, source, self.policy, at_source, bytes, meters)
        });
        let split = Split {
            policy: self.policy,
            threads,
            beside: threads > 1,
            prepare: prepare.as_ref(),
        };
        // Workbook expansion is bounded across the sources read at once by
        // reading one workbook at a time.
        let _workbook = meters
            .filter(|_| binding.adapter == Adapter::Xlsx)
            .map(|m| m.workbook.lock().unwrap_or_else(PoisonError::into_inner));
        let mut scanned = None;
        let mut left_out = 0;
        if let Some(database) = opened.database {
            scanned = Some(self.scan(
                source,
                binding,
                database,
                &reference,
                admission,
                transfer.take(),
                collector.sink(),
            )?);
        } else {
            left_out = self.decode(reading, &opened, &reference, split, used, collector.sink())?;
        }
        let mut read = opened.into_read(source, binding, reference, left_out, parsing);
        read.file.rows = collector.count() - before;
        read.scanned = scanned;
        Ok(read)
    }

    fn read_postgres(
        &self,
        reading: &Reading<'_>,
        transfer: Option<KeyTransfer>,
        used: &mut Used,
        collector: &mut Collector<'_>,
    ) -> Result<OneRead> {
        let mut reference = SourceReference {
            source: reading.source.id.as_str().into(),
            binding: Arc::clone(&reading.identity),
            fingerprint: "0".repeat(64).into(),
            location: String::new(),
        };
        let pushed_from_transfer = transfer
            .as_ref()
            .filter(|t| t.fallback.is_none())
            .map(|t| &t.pushed);
        let pushed = pushed_from_transfer.or_else(|| self.plan.pushed.get(&reading.source.id));
        let start = std::time::Instant::now();
        let pg = super::postgres::read(
            reading.source,
            reading.binding,
            &reference,
            reading.admission,
            used,
            self.cancel,
            pushed,
        )?;
        reference.fingerprint = pg.fingerprint.as_str().into();
        let count = pg.rows.len();
        for row in pg.rows {
            super::check_cancel(self.cancel)?;
            collector.sink().push(row)?;
        }
        let mut placement = pg.placement;
        if let Some(sent) = transfer.and_then(|t| t.sent)
            && let Some(placement) = &mut placement
            && scan_at(placement) == Some(ScanAt::Source)
        {
            placement["reduction"] = serde_json::json!("transferred_keys");
            placement["transfer"] = sent;
        }
        let scanned = placement.map(|p| Scanned {
            total_rows: pg.total_rows,
            placement: Some(p),
            checked: None,
        });
        Ok(OneRead {
            file: FileRead {
                bytes_read: pg.bytes_read,
                rows: count,
                left_out: None,
                fingerprint: pg.fingerprint,
            },
            document: false,
            access_us: micros(start),
            parse_us: 0,
            scanned,
            object_version: None,
            again: ReadFile {
                bytes: Arc::default(),
                reference,
            },
        })
    }

    #[cfg(feature = "snowflake")]
    fn read_database(
        &self,
        reading: &Reading<'_>,
        used: &mut Used,
        collector: &mut Collector<'_>,
        read: impl FnOnce(
            &Source,
            &Binding,
            &SourceReference,
            &Policy,
            &mut Used,
            &AtomicBool,
        ) -> Result<(Vec<Row>, String, usize)>,
    ) -> Result<OneRead> {
        let mut reference = SourceReference {
            source: reading.source.id.as_str().into(),
            binding: Arc::clone(&reading.identity),
            fingerprint: "0".repeat(64).into(),
            location: String::new(),
        };
        let start = std::time::Instant::now();
        let (rows, fingerprint, bytes_read) = read(
            reading.source,
            reading.binding,
            &reference,
            reading.admission,
            used,
            self.cancel,
        )?;
        reference.fingerprint = fingerprint.as_str().into();
        let count = rows.len();
        for row in rows {
            super::check_cancel(self.cancel)?;
            collector.sink().push(row)?;
        }
        Ok(OneRead {
            file: FileRead {
                bytes_read,
                rows: count,
                left_out: None,
                fingerprint,
            },
            document: false,
            access_us: micros(start),
            parse_us: 0,
            scanned: None,
            object_version: None,
            again: ReadFile {
                bytes: Arc::default(),
                reference,
            },
        })
    }

    /// Whether records can be queried again from the database of a SQLite source.
    fn at_source(&self, binding: &Binding) -> bool {
        binding.adapter == Adapter::Sqlite && self.policy.placement != Placement::Local
    }

    /// The keys that reduce the scan of `source`, when the plan transfers any. Too
    /// many of them are not sent: the source is then scanned whole, unless the policy
    /// requires the reduction.
    fn transfer(
        &self,
        source: &Source,
        delivered: Option<&BTreeMap<String, HeldRows>>,
    ) -> Result<Option<KeyTransfer>> {
        let Some(transfer) = self.plan.transfers.get(&source.id) else {
            return Ok(None);
        };
        let from = delivered.and_then(|d| d.get(&transfer.from));
        let from = from.ok_or_else(|| {
            let message = format!("missing binding {}", transfer.from);
            err("MISSING_BINDING", message)
        })?;
        let limits = &self.policy.limits;
        let allowed = limits
            .transfer_keys
            .min(crate::placement::TRANSFER_PARAMETERS);
        let keys = transfer
            .keys(from, allowed, self.cancel)
            .map_err(|e| tag_source(e, &source.id))?;
        if let Some(keys) = keys {
            let values = keys.len().saturating_mul(transfer.from_keys.len());
            return Ok(Some(KeyTransfer {
                sent: Some(serde_json::json!({
                    "id": transfer.id,
                    "from": format!("source:{}", transfer.from),
                    "keys": keys.len(),
                    "key_values": values,
                    "mechanism": "bound query parameters on the in-memory snapshot; nothing was written or staged",
                })),
                pushed: transfer.pushed(keys),
                fallback: None,
            }));
        }
        let reason = format!(
            "the transfer {} would send more than limits.transfer_keys ({allowed}) key values",
            transfer.id
        );
        if self.policy.placement == Placement::RequireSource {
            return Err(Error::new(
                "PLACEMENT_INFEASIBLE",
                Phase::Source,
                format!(
                    "policy placement require_source cannot be met for {}: {reason}",
                    transfer.stage
                ),
            )
            .with_subject(transfer.stage.clone())
            .with_remediation(
                "Use placement prefer_source or local, or transfers none; the policy is not overridden.",
            )
            .with_loosening("Raise limits.transfer_keys explicitly."));
        }
        Ok(Some(KeyTransfer {
            pushed: transfer.pushed(Default::default()),
            fallback: Some(sqlite::Fallback::Data(reason)),
            sent: None,
        }))
    }

    /// Read a file `source` is bound to, or find it among those that several
    /// sources read. The time it took counts for one source only.
    fn open(
        &self,
        source: &Source,
        binding: &Binding,
        path: &SourceFile,
        used: &mut Used,
        meters: Option<&Meters>,
    ) -> Result<Opened<'_>> {
        let opening = std::time::Instant::now();
        let time_of = |owner: &str, us: u64| if owner == source.id { us } else { 0 };
        if binding.adapter == Adapter::Sqlite
            && let Some(database) = self
                .snapshots
                .get(path.name().as_os_str().as_encoded_bytes())
        {
            return Ok(Opened {
                object_version: None,
                database: Some(database),
                document: None,
                file: Arc::default(),
                size: database.bytes.len(),
                fingerprint: database.fingerprint.clone(),
                access_us: time_of(&database.owner, database.access_us),
            });
        }
        if let Some(doc) = self.json.get(&document_key(binding, path)) {
            let access_us = doc.access_us.saturating_add(micros(opening));
            return Ok(Opened {
                object_version: doc.object_version.clone(),
                database: None,
                document: Some(doc),
                file: Arc::clone(&doc.bytes),
                size: doc.size,
                fingerprint: doc.fingerprint.clone(),
                access_us: time_of(&doc.owner, access_us),
            });
        }
        let meter = meters.map(|m| &m.input);
        let Input {
            bytes: file,
            fingerprint,
            object_version,
        } = read_bytes_observed(path, self.policy, &mut used.input, meter, self.cancel)?;
        let size = file.len();
        let file = match binding.adapter {
            Adapter::Csv => {
                // The file was read for this source alone, so nothing else holds its bytes.
                let file = Arc::unwrap_or_clone(file);
                Arc::new(to_utf8(binding, file, self.policy, self.cancel)?)
            }
            _ => json_document(binding, file, self.cancel)?,
        };
        Ok(Opened {
            object_version,
            database: None,
            document: None,
            fingerprint,
            size,
            file,
            access_us: micros(opening),
        })
    }

    /// The most records `source` may have, which depends on what reads it.
    pub(super) fn row_limit(&self, source: &Source) -> usize {
        let limits = &self.policy.limits;
        let mut outputs = self.recipe.outputs.iter();
        let mut relationships = self.recipe.relationships.iter();
        if outputs.any(|o| o.anchor == source.id && !o.detail) {
            limits.anchor_rows
        } else if relationships
            .any(|r| r.to == source.id && r.cardinality == Cardinality::OneToMany)
        {
            limits.component_rows
        } else {
            limits.lookup_rows
        }
    }

    /// What the run keeps of the records of `source`.
    pub(super) fn keep(&self, source: &Source, binding: &Binding) -> Keep {
        if binding.adapter.is_remote_database() || binding.adapter == Adapter::Onelake {
            Keep::Records
        } else if self.retention.streamed.contains(&source.id) {
            Keep::Keys
        } else if self.retention.spillable.contains(&source.id) {
            Keep::RecordsOrKeys
        } else if self.retention.periods_only.contains(&source.id) {
            Keep::Periods
        } else {
            Keep::Records
        }
    }

    /// Query the records of a SQLite source.
    fn scan(
        &self,
        source: &Source,
        binding: &Binding,
        database: &SqliteSnapshot,
        reference: &SourceReference,
        admission: &Policy,
        transfer: Option<KeyTransfer>,
        rows: &mut dyn RowSink,
    ) -> Result<Scanned> {
        let pushed = transfer.as_ref().map(|t| &t.pushed);
        let fallback = transfer.as_ref().and_then(|t| t.fallback.clone());
        let fallback = fallback.map(sqlite::Checked::Fallback);
        let read = sqlite::read(
            source,
            binding,
            &database.conn(),
            reference,
            admission,
            self.cancel,
            pushed.or(self.plan.pushed.get(&source.id)),
            fallback.as_ref().or(self.checked.get(&source.id)),
            rows,
        )?;
        let mut placement = read.placement;
        if let Some(sent) = transfer.and_then(|t| t.sent)
            && let Some(placement) = &mut placement
            && scan_at(placement) == Some(ScanAt::Source)
        {
            placement["reduction"] = serde_json::json!("transferred_keys");
            placement["transfer"] = sent;
        }
        Ok(Scanned {
            total_rows: read.total_rows,
            placement,
            checked: read.checked,
        })
    }

    /// The other sources of the run that read the same file as `source`.
    pub(super) fn shared_with(
        &self,
        source: &Source,
        binding: &Binding,
        document: bool,
    ) -> Vec<String> {
        let own: Vec<_> = document_keys(binding).collect();
        let same_file = |other: &Binding| {
            crate::placement::colocated(binding, other)
                || (document && document_keys(other).any(|key| own.contains(&key)))
        };
        let others = self.recipe.sources.iter().filter(|s| s.id != source.id);
        others
            .filter(|s| self.bindings.get(&s.id).is_some_and(same_file))
            .map(|s| s.id.clone())
            .collect()
    }
}

fn describe_streamed(recipe: &Recipe, source: &Source, policy: &Policy) -> serde_json::Value {
    let outputs = recipe.outputs.iter().filter(|o| o.anchor == source.id);
    serde_json::json!({
        "kept_fields": key_fields(recipe, source).to_vec(),
        "reads": 1 + outputs.count(),
        "batch_rows": policy.limits.batch_rows.max(1),
        "statement": "Only the identity and relationship key fields of each record and its reference are held; each output anchored here decodes the same bytes again in batches.",
    })
}

fn describe_periods(
    recipe: &Recipe,
    source: &Source,
    periods: &BTreeMap<PeriodKey, Periods>,
) -> serde_json::Value {
    let distinct: serde_json::Map<_, _> = period_fields(recipe, &source.id)
        .map(|(field, calendar, bounds)| {
            let found = &periods[&(source.id.clone(), field.clone(), calendar, bounds.cloned())];
            (field.clone(), serde_json::json!(found.distinct.len()))
        })
        .collect();
    serde_json::json!({
        "distinct": distinct,
        "statement": "The source is read only for a population's periods. Every record was checked as a held source's would be; only the distinct periods are kept.",
    })
}
