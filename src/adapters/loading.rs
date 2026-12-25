//! Read one source: find its bytes, decode its records into columns, and check their
//! identities.
use super::{
    FileRead, SourceRead,
    bindings::{adapter_capabilities, binding_identity, check_settings, declared_format, in_file},
    budgets::Used,
    column_rows::{ColumnCollector, RowSink, check_held},
    csv::read_csv,
    decode::{SPLIT_BYTES, Split},
    encodings::to_utf8,
    err,
    files::{Input, read_bytes_observed},
    formats::Formats,
    identities::check_identities,
    json::json_preflight,
    json_records,
    leave_out::LEAVE_OUT,
    micros,
    ndjson::{json_document, source_of_lines},
    snapshots::{DocumentKey, JsonSnapshot, SqliteSnapshot, document_key, document_keys},
    sqlite, tag_source,
    xlsx::read_xlsx,
};
use crate::fingerprints::Fingerprint;
use crate::held::{ColumnRows, HeldRows};
use crate::model::*;
use crate::placement::{ScanAt, scan_at};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// One source's read.
pub(super) struct Load {
    pub(super) rows: HeldRows,
    pub(super) read: SourceRead,
    /// The fingerprint of each file, when `read` was made without them.
    pub(super) late: Vec<Fingerprint>,
    /// What it takes of the budgets that all sources share.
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
}

/// What every file of one source is read with.
struct Reading<'a> {
    source: &'a Source,
    binding: &'a Binding,
    identity: Arc<str>,
    admission: &'a Policy,
}

/// What reading one file of a source found, besides its records.
struct OneRead {
    file: FileRead,
    /// Whether several sources read the file as one document.
    document: bool,
    access_us: u64,
    parse_us: u64,
    scanned: Option<Scanned>,
    object_version: Option<serde_json::Value>,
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

    /// The same for a database, whose fingerprint is known once all of them are read.
    fn unread(&self) -> SourceReference {
        SourceReference {
            source: self.source.id.as_str().into(),
            binding: Arc::clone(&self.identity),
            fingerprint: "0".repeat(64).into(),
            location: String::new(),
        }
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
    /// Read and check `source` on up to `threads` threads, counting on from `used`.
    /// `delivered` holds the records a transfer takes its keys from.
    pub(super) fn load(
        &self,
        source: &Source,
        binding: &Binding,
        delivered: &BTreeMap<String, HeldRows>,
        used: &mut Used,
        threads: usize,
    ) -> Result<Load> {
        let SourceReader { policy, cancel, .. } = *self;
        let subject = |e: Error| tag_source(e, &source.id);
        check_settings(binding).map_err(subject)?;
        let mut transfer = self.transfer(source, delivered)?;
        let mut admission = policy.clone();
        admission.limits.lookup_rows = self.row_limit(source);
        admission.limits.retained_bytes =
            policy.limits.retained_bytes.saturating_sub(used.retained);
        let mut collector = ColumnCollector::new(source, &admission.limits);
        let reading = Reading {
            source,
            binding,
            identity: binding_identity(binding)?.into(),
            admission: &admission,
        };
        let mut reads = Vec::with_capacity(binding.path.count());
        for (number, path) in (1..).zip(binding.path.iter()) {
            let of_file = (number, path);
            let read = self.read_one(
                &reading,
                of_file,
                &mut transfer,
                used,
                &mut collector,
                threads,
            );
            reads.push(read.map_err(|e| subject(in_file(e, &binding.path, number)))?);
        }
        let finishing = std::time::Instant::now();
        let table = collector.finish().map_err(subject)?;
        let rows = HeldRows::Columns(ColumnRows::new(Arc::new(table)));
        check_identities(source, &rows, policy, cancel)?;
        let retained = rows.retained_bytes();
        check_held(retained, admission.limits.retained_bytes).map_err(subject)?;
        used.retained += retained;
        let document = reads.iter().any(|read| read.document);
        let sum = |of: fn(&OneRead) -> u64| reads.iter().map(of).sum::<u64>();
        let (access_us, parse_us) = (sum(|read| read.access_us), sum(|read| read.parse_us));
        let scanned = reads.iter_mut().find_map(|read| read.scanned.take());
        let objects: Vec<_> = reads.iter().enumerate().filter_map(|(index, read)| {
            read.object_version.as_ref().map(|version| {
                serde_json::json!({"file": index + 1, "etag": version["etag"], "version": version["version"]})
            })
        }).collect();
        let remote = (!objects.is_empty()).then(|| serde_json::json!({"objects": objects}));
        let files: Vec<_> = reads.into_iter().map(|read| read.file).collect();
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
            remote,
        };
        Ok(Load {
            rows,
            read,
            late: Vec::new(),
            used: *used,
        })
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
            admission: policy,
            ..
        } = *reading;
        let (bytes, cancel) = (opened.bytes(), self.cancel);
        match binding.adapter {
            Adapter::Json | Adapter::Ndjson => {
                let by_line = binding.adapter == Adapter::Ndjson;
                let source = match by_line {
                    true => &source_of_lines(source)?,
                    false => source,
                };
                source.projection.check_json_projection()?;
                let formats = Formats::from_binding(source, binding)?;
                let scan = json_records::Scan {
                    max_rows: policy.limits.lookup_rows,
                    // The source that owns the document checks all of it.
                    skip_unselected: opened.read_by_another(source),
                    by_line,
                };
                json_records::decode(
                    source, &formats, bytes, reference, cancel, scan, split, rows,
                )?;
                Ok(0)
            }
            Adapter::Csv => read_csv(
                source, binding, bytes, reference, policy, cancel, split, rows,
            ),
            Adapter::Xlsx => read_xlsx(
                source,
                binding,
                bytes,
                reference,
                policy,
                &mut used.expanded,
                cancel,
                split,
                rows,
            ),
            _ => {
                super::columnar::read(source, binding, bytes, reference, policy, cancel, rows)?;
                Ok(0)
            }
        }
    }

    /// Read one file of a source into `collector`, after the files before it.
    fn read_one(
        &self,
        reading: &Reading<'_>,
        (number, path): (usize, &SourceFile),
        transfer: &mut Option<KeyTransfer>,
        used: &mut Used,
        collector: &mut ColumnCollector<'_>,
        threads: usize,
    ) -> Result<OneRead> {
        let Reading {
            source,
            binding,
            admission,
            ..
        } = *reading;
        if binding.adapter == Adapter::Postgres {
            return self.read_postgres(reading, transfer.take(), used, collector);
        }
        if binding.adapter == Adapter::Snowflake {
            #[cfg(feature = "snowflake")]
            return self.read_snowflake(reading, used, collector);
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
        let opened = self.open(source, binding, path, used)?;
        let parsing = std::time::Instant::now();
        let reference = reading.reference(&opened, number);
        let before = collector.count();
        let mut scanned = None;
        let mut left_out = 0;
        if let Some(database) = opened.database {
            let transfer = transfer.take();
            let of_source = (source, binding);
            scanned = Some(self.scan(
                of_source, database, &reference, admission, transfer, collector,
            )?);
        } else {
            let split = Split {
                policy: self.policy,
                threads: match opened.file.len() < SPLIT_BYTES {
                    true => 1,
                    false => threads,
                },
            };
            left_out = self.decode(reading, &opened, &reference, split, used, collector)?;
        }
        let mut read = opened.into_read(source, binding, left_out, parsing);
        read.file.rows = collector.count() - before;
        read.scanned = scanned;
        Ok(read)
    }

    fn read_postgres(
        &self,
        reading: &Reading<'_>,
        transfer: Option<KeyTransfer>,
        used: &mut Used,
        collector: &mut ColumnCollector<'_>,
    ) -> Result<OneRead> {
        let reference = reading.unread();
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
            collector,
        )?;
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
        });
        Ok(OneRead {
            file: FileRead {
                bytes_read: pg.bytes_read,
                rows: collector.count(),
                left_out: None,
                fingerprint: pg.fingerprint,
            },
            document: false,
            access_us: micros(start),
            parse_us: 0,
            scanned,
            object_version: None,
        })
    }

    #[cfg(feature = "snowflake")]
    fn read_snowflake(
        &self,
        reading: &Reading<'_>,
        used: &mut Used,
        collector: &mut ColumnCollector<'_>,
    ) -> Result<OneRead> {
        let reference = reading.unread();
        let start = std::time::Instant::now();
        let (fingerprint, bytes_read) = super::snowflake::read(
            reading.source,
            reading.binding,
            &reference,
            reading.admission,
            used,
            self.cancel,
            collector,
        )?;
        Ok(OneRead {
            file: FileRead {
                bytes_read,
                rows: collector.count(),
                left_out: None,
                fingerprint,
            },
            document: false,
            access_us: micros(start),
            parse_us: 0,
            scanned: None,
            object_version: None,
        })
    }

    /// The keys that reduce the scan of `source`, when the plan transfers any. Too
    /// many of them are not sent: the source is then scanned whole, unless the policy
    /// requires the reduction.
    fn transfer(
        &self,
        source: &Source,
        delivered: &BTreeMap<String, HeldRows>,
    ) -> Result<Option<KeyTransfer>> {
        let Some(transfer) = self.plan.transfers.get(&source.id) else {
            return Ok(None);
        };
        let from = delivered.get(&transfer.from).ok_or_else(|| {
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
        let Input {
            bytes: file,
            fingerprint,
            object_version,
        } = read_bytes_observed(path, self.policy, &mut used.input, self.cancel)?;
        let size = file.len();
        let file = match binding.adapter {
            Adapter::Csv => {
                // The file was read for this source alone, so nothing else holds its bytes.
                let file = Arc::unwrap_or_clone(file);
                Arc::new(to_utf8(binding, file, self.policy, self.cancel)?)
            }
            Adapter::Json | Adapter::Ndjson => {
                let file = json_document(binding, file, self.cancel)?;
                json_preflight(&file, &self.policy.limits, self.cancel)?;
                file
            }
            _ => file,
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

    /// Query the records of a SQLite source.
    fn scan(
        &self,
        (source, binding): (&Source, &Binding),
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
