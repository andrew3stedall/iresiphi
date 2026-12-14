//! Read one source: find its bytes, decode its records into what the run keeps of
//! them, and check their identities.
use super::{
    SourceRead,
    bindings::{adapter_capabilities, binding_identity, check_text_settings, declared_format},
    budgets::{Meters, Used, decode_weight, limit},
    collector::{Collector, Keep},
    decode::{SPLIT_BYTES, Split, read_file},
    encodings::to_utf8,
    err,
    files::read_bytes,
    identities::check_identities,
    json::JsonRead,
    key_records::{Periods, key_fields, period_fields},
    leave_out::LEAVE_OUT,
    materialize::Retention,
    micros,
    ndjson::json_document,
    rows::RowSink,
    snapshots::{DocumentKey, JsonSnapshot, SqliteSnapshot, document_key},
    sqlite,
    store::Store,
    tag_source,
    targets::Eligible,
};
use crate::model::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, PoisonError};

/// One source's read: what the run keeps of it.
pub(super) struct Load {
    pub(super) rows: Vec<Row>,
    pub(super) read: SourceRead,
    pub(super) spill: Option<Store>,
    pub(super) eligible: BTreeMap<String, Eligible>,
    pub(super) periods: BTreeMap<(String, String), Periods>,
    pub(super) reference: SourceReference,
    pub(super) admission: Policy,
    /// The bytes a streamed anchor is read again from.
    pub(super) bytes: Arc<Vec<u8>>,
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
    pub(super) fallbacks: &'a BTreeMap<String, sqlite::Fallback>,
    pub(super) retention: &'a Retention,
    pub(super) cancel: &'a AtomicBool,
}

/// The bytes of one source, and what opening them took.
struct Opened<'a> {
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
            Some(database) => &database.bytes,
            None => &self.file,
        }
    }

    /// Whether another source of the run reads the document for this one.
    fn read_by_another(&self, source: &Source) -> bool {
        self.document.is_some_and(|doc| doc.owner != source.id)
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

impl SourceReader<'_> {
    /// Read, check and collect `source`, counting on from `used`. `delivered`
    /// holds the records a transfer takes its keys from. With `meters`, other
    /// sources are being read at the same time.
    pub(super) fn load(
        &self,
        source: &Source,
        binding: &Binding,
        delivered: Option<&BTreeMap<String, Vec<Row>>>,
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
        check_text_settings(binding).map_err(subject)?;
        let transfer = self.transfer(source, delivered)?;
        let opened = self.open(source, binding, used, meters).map_err(subject)?;
        let parsing = std::time::Instant::now();
        let reference = SourceReference {
            source: source.id.as_str().into(),
            binding: binding_identity(binding)?.into(),
            fingerprint: opened.fingerprint.as_str().into(),
            location: String::new(),
        };
        let row_limit = self.row_limit(source);
        let mut admission = policy.clone();
        admission.limits.lookup_rows = row_limit;
        admission.limits.retained_bytes =
            policy.limits.retained_bytes.saturating_sub(used.retained);

        let keep = self.keep(source);
        let at_source = binding.adapter == Adapter::Sqlite && policy.placement != Placement::Local;
        let retained = meters.map(|m| &m.retained);
        let mut collector = Collector::new(keep, recipe, source, &admission, at_source, retained);
        let threads = decoding_threads(source, binding, &opened, meters);
        let prepare = meters.filter(|_| threads > 1).map(|meters| {
            let bytes = opened.bytes().len();
            collector.prepare(recipe, source, policy, at_source, bytes, meters)
        });
        let split = Split {
            policy,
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
            let scan = self.scan(
                source,
                binding,
                database,
                &reference,
                &admission,
                transfer,
                collector.sink(),
            );
            scanned = Some(scan.map_err(subject)?);
        } else {
            let json = match opened.document {
                Some(doc) => JsonRead::Shared {
                    max_rows: row_limit,
                    validate_all: doc.owner == source.id,
                    cuts: &doc.cuts,
                },
                None => JsonRead::Independent(&admission.limits),
            };
            left_out = read_file(
                source,
                binding,
                opened.bytes(),
                &reference,
                &admission,
                json,
                &mut used.expanded,
                cancel,
                split,
                collector.sink(),
            )
            .map_err(subject)?;
        }
        used.peak = used.retained.saturating_add(collector.peak());
        let (rows, spill, eligible) = collector.finish().map_err(subject)?;

        limit(rows.len() <= row_limit, "source row count").map_err(subject)?;
        // A source read only for its periods keeps none of its records.
        let counted = (keep != Keep::Periods).then_some(&mut used.retained);
        check_identities(source, &rows, policy, counted, meters.is_some(), cancel)?;
        let mut periods = BTreeMap::new();
        for field in period_fields(recipe, &source.id) {
            periods
                .entry((source.id.clone(), field.clone()))
                .or_insert_with(|| Periods::from_rows(&rows, field));
        }
        let document = opened.document.is_some();
        let read = SourceRead {
            adapter: binding.adapter,
            capabilities: adapter_capabilities(binding.adapter, document),
            binding: reference.binding.to_string(),
            formats: declared_format(source, binding).map_err(subject)?,
            fingerprint: reference.fingerprint.to_string(),
            bytes_read: if opened.read_by_another(source) {
                0
            } else {
                opened.size
            },
            shared_read: self.shared_with(source, binding, document),
            rows: scanned.as_ref().map_or(rows.len(), |scan| scan.total_rows),
            left_out: binding.settings.contains_key(LEAVE_OUT).then_some(left_out),
            scanned_rows: scanned
                .as_ref()
                .filter(|scan| scan.placement.is_some())
                .map(|_| rows.len()),
            placement: scanned.and_then(|scan| scan.placement),
            access_us: opened.access_us,
            parse_us: micros(parsing),
            streamed: (keep == Keep::Keys).then(|| describe_streamed(recipe, source, policy)),
            spilled: spill
                .as_ref()
                .map(|store| store.describe(recipe, source, rows.len(), policy)),
            periods: (keep == Keep::Periods).then(|| describe_periods(recipe, source, &periods)),
        };
        Ok(Load {
            rows,
            read,
            spill,
            eligible,
            periods,
            reference,
            admission,
            bytes: if keep == Keep::Keys {
                opened.file
            } else {
                Arc::default()
            },
            used: Used::default(),
        })
    }

    /// The keys that reduce the scan of `source`, when the plan transfers any. Too
    /// many of them are not sent: the source is then scanned whole, unless the policy
    /// requires the reduction.
    fn transfer(
        &self,
        source: &Source,
        delivered: Option<&BTreeMap<String, Vec<Row>>>,
    ) -> Result<Option<KeyTransfer>> {
        let Some(transfer) = self.plan.transfers.get(&source.id) else {
            return Ok(None);
        };
        let from = delivered.and_then(|d| d.get(&transfer.from));
        let from = from.ok_or_else(|| {
            let message = format!("missing binding {}", transfer.from);
            err("MISSING_BINDING", message)
        })?;
        let keys = transfer.keys(from).map_err(|e| tag_source(e, &source.id))?;
        let values = keys.len().saturating_mul(transfer.from_keys.len());
        let limits = &self.policy.limits;
        let allowed = limits
            .transfer_keys
            .min(crate::placement::TRANSFER_PARAMETERS);
        if values <= allowed {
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
            "the transfer {} would send {values} key values, above limits.transfer_keys ({allowed})",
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
                "Raise limits.transfer_keys, or use placement prefer_source or local, or transfers none; the policy is not overridden.",
            ));
        }
        Ok(Some(KeyTransfer {
            pushed: transfer.pushed(Default::default()),
            fallback: Some(sqlite::Fallback::Data(reason)),
            sent: None,
        }))
    }

    /// Read the file `source` is bound to, or find it among those that several
    /// sources read. The time it took counts for one source only.
    fn open(
        &self,
        source: &Source,
        binding: &Binding,
        used: &mut Used,
        meters: Option<&Meters>,
    ) -> Result<Opened<'_>> {
        let opening = std::time::Instant::now();
        let path = binding.path.as_os_str().as_encoded_bytes();
        let time_of = |owner: &str, us: u64| if owner == source.id { us } else { 0 };
        if binding.adapter == Adapter::Sqlite
            && let Some(database) = self.snapshots.get(path)
        {
            return Ok(Opened {
                database: Some(database),
                document: None,
                file: Arc::default(),
                size: database.bytes.len(),
                fingerprint: database.fingerprint.clone(),
                access_us: time_of(&database.owner, database.access_us),
            });
        }
        if let Some(doc) = self.json.get(&document_key(binding)) {
            let access_us = doc.access_us.saturating_add(micros(opening));
            return Ok(Opened {
                database: None,
                document: Some(doc),
                file: Arc::clone(&doc.bytes),
                size: doc.size,
                fingerprint: doc.fingerprint.clone(),
                access_us: time_of(&doc.owner, access_us),
            });
        }
        let meter = meters.map(|m| &m.input);
        let file = read_bytes(binding, self.policy, &mut used.input, meter, self.cancel)?;
        let fingerprint = crate::validation::hex(&Sha256::digest(&file));
        let size = file.len();
        let file = match binding.adapter {
            Adapter::Csv => to_utf8(binding, file, self.policy, self.cancel)?,
            _ => json_document(binding, file, self.cancel)?,
        };
        Ok(Opened {
            database: None,
            document: None,
            fingerprint,
            size,
            file: Arc::new(file),
            access_us: micros(opening),
        })
    }

    /// The most records `source` may have, which depends on what reads it.
    fn row_limit(&self, source: &Source) -> usize {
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
    pub(super) fn keep(&self, source: &Source) -> Keep {
        if self.retention.streamed.contains(&source.id) {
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
        let fallback = transfer.as_ref().and_then(|t| t.fallback.as_ref());
        let read = sqlite::read(
            source,
            binding,
            &database.conn(),
            reference,
            admission,
            self.cancel,
            pushed.or(self.plan.pushed.get(&source.id)),
            fallback.or(self.fallbacks.get(&source.id)),
            rows,
        )?;
        let mut placement = read.placement;
        if let Some(sent) = transfer.and_then(|t| t.sent)
            && let Some(placement) = &mut placement
            && placement["scan"] == "source"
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
    fn shared_with(&self, source: &Source, binding: &Binding, document: bool) -> Vec<String> {
        let same_file = |other: &Binding| {
            crate::placement::colocated(binding, other)
                || (document && document_key(other) == document_key(binding))
        };
        let others = self.recipe.sources.iter().filter(|s| s.id != source.id);
        others
            .filter(|s| self.bindings.get(&s.id).is_some_and(same_file))
            .map(|s| s.id.clone())
            .collect()
    }
}

/// How many threads decode `source`. Sources read at the same time share the workers
/// by how long each takes to decode; a small file takes one thread.
fn decoding_threads(
    source: &Source,
    binding: &Binding,
    opened: &Opened<'_>,
    meters: Option<&Meters>,
) -> usize {
    let bytes = opened.bytes().len();
    let Some(meters) = meters.filter(|_| bytes >= SPLIT_BYTES) else {
        return 1;
    };
    let workers = crate::parallel::workers();
    if opened.document.is_some_and(|doc| doc.owner == source.id) {
        return workers;
    }
    let share = decode_weight(binding, bytes as u64)
        .saturating_mul(workers as u64)
        .div_ceil(meters.decoding.max(1));
    (share as usize).max(2).min(workers)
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
    periods: &BTreeMap<(String, String), Periods>,
) -> serde_json::Value {
    let distinct: serde_json::Map<_, _> = period_fields(recipe, &source.id)
        .map(|field| {
            let found = &periods[&(source.id.clone(), field.clone())];
            (field.clone(), serde_json::json!(found.distinct.len()))
        })
        .collect();
    serde_json::json!({
        "distinct": distinct,
        "statement": "The source is read only for a population's periods. Every record was checked as a held source's would be; only the distinct periods are kept.",
    })
}
