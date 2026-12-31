//! What reading a source gives, what it needs, and how one is read from a database server.
use super::{
    SourceRead,
    bindings::{adapter_capabilities, binding_identity, check_settings, declared_format, in_file},
    budgets::{FileUse, Used, check_held},
    column_rows::ColumnCollector,
    err,
    files::CloudInputs,
    identities::check_identities,
    micros,
    snapshots::{document_keys, pdf_keys},
    tag_source,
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
    /// Only reported after every source has passed its existing read checks.
    pub(super) absent: Option<Error>,
    pub(super) rows: HeldRows,
    pub(super) read: SourceRead,
    /// The fingerprint of each file, when `read` was made without them.
    pub(super) late: Vec<Fingerprint>,
}

/// A source that was read while others were, as though it were the only one. What it takes of
/// the budgets that all sources share is counted once those before it are.
pub(super) struct Outcome {
    /// What each of its files takes, up to the first with something wrong in it.
    pub(super) files: Vec<FileUse>,
    /// The memory that the records of these files take.
    pub(super) held: usize,
    /// The records, or what is wrong.
    pub(super) load: Result<Load>,
    /// How a library that decodes files panicked, which counts instead.
    pub(super) panic: Option<Panic>,
}

/// What a panic was raised with.
pub(super) type Panic = Box<dyn std::any::Any + Send>;

impl Outcome {
    /// A source of which no file can be read.
    pub(super) fn failed(error: Error) -> Self {
        Self {
            files: Vec::new(),
            held: 0,
            load: Err(error),
            panic: None,
        }
    }

    /// Count the source after those in `used`, file by file.
    pub(super) fn counted(
        self,
        source: &Source,
        binding: &Binding,
        used: &mut Used,
        limits: &Limits,
    ) -> Result<Load> {
        let subject = |e: Error| tag_source(e, &source.id);
        for (number, file) in (1..).zip(self.files) {
            let counted = used.count(file, limits);
            counted.map_err(|e| subject(in_file(e, &binding.path, number)))?;
        }
        used.hold(self.held, limits).map_err(subject)?;
        if let Some(panic) = self.panic {
            std::panic::resume_unwind(panic);
        }
        self.load
    }
}

/// What reading any one source of a run needs.
pub(super) struct SourceReader<'a> {
    pub(super) recipe: &'a Recipe,
    pub(super) bindings: &'a Bindings,
    pub(super) policy: &'a Policy,
    pub(super) plan: &'a crate::placement::Plan,
    pub(super) cancel: &'a AtomicBool,
    pub(super) cloud: &'a CloudInputs,
}

/// How the keys of another source's records reduce the scan of this one.
struct KeyTransfer {
    pushed: crate::placement::Pushed,
    /// Why the keys were not sent, so that the source is scanned whole.
    fallback: bool,
    /// What was sent, for the manifest.
    sent: Option<serde_json::Value>,
}

/// What a server is asked for.
struct Reading<'a> {
    source: &'a Source,
    binding: &'a Binding,
    reference: &'a SourceReference,
    admission: &'a Policy,
}

/// What reading a source from a server found, besides its records.
struct OneRead {
    bytes_read: usize,
    fingerprint: String,
    /// How many records the source holds, and where a condition on them was applied, when that
    /// was asked for.
    scanned: Option<(usize, serde_json::Value)>,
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
    /// Read and check `source`, which a database server has, counting on from `used`.
    /// `delivered` holds the records a transfer takes its keys from.
    pub(super) fn load(
        &self,
        source: &Source,
        binding: &Binding,
        delivered: &BTreeMap<String, HeldRows>,
        used: &mut Used,
    ) -> Result<Load> {
        let SourceReader { policy, cancel, .. } = *self;
        let subject = |e: Error| tag_source(e, &source.id);
        check_settings(binding).map_err(subject)?;
        let transfer = self.transfer(source, delivered)?;
        let mut admission = policy.clone();
        admission.limits.lookup_rows = self.row_limit(source);
        admission.limits.retained_bytes =
            policy.limits.retained_bytes.saturating_sub(used.retained);
        let mut collector = ColumnCollector::new(source, &admission.limits);
        let identity = binding_identity(binding)?;
        let reading = Reading {
            source,
            binding,
            // The fingerprint is known once all records are read.
            reference: &SourceReference {
                source: source.id.as_str().into(),
                binding: identity.as_str().into(),
                fingerprint: "0".repeat(64).into(),
                location: String::new(),
            },
            admission: &admission,
        };
        let started = std::time::Instant::now();
        let read = match binding.adapter {
            Adapter::Postgres => self.read_postgres(&reading, transfer, used, &mut collector),
            Adapter::Snowflake => self.read_snowflake(&reading, used, &mut collector),
            _ => unreachable!("files are read by column"),
        };
        let read = read.map_err(subject)?;
        let access_us = micros(started);
        let finishing = std::time::Instant::now();
        let table = collector.finish().map_err(subject)?;
        let rows = HeldRows::Columns(ColumnRows::new(Arc::new(table)));
        check_identities(source, &rows, policy, cancel)?;
        let retained = rows.retained_bytes();
        check_held(retained, admission.limits.retained_bytes).map_err(subject)?;
        used.retained += retained;
        let (total, placement) = read.scanned.unzip();
        let read = SourceRead {
            adapter: binding.adapter,
            capabilities: adapter_capabilities(binding.adapter, false),
            binding: identity,
            formats: declared_format(source, binding).map_err(subject)?,
            fingerprint: read.fingerprint,
            bytes_read: read.bytes_read,
            shared_read: self.shared_with(source, binding, false),
            rows: total.unwrap_or(rows.len()),
            unread_columns: None,
            tables: None,
            labels: None,
            left_out: None,
            files: Vec::new(),
            scanned_rows: placement.is_some().then_some(rows.len()),
            placement,
            access_us,
            parse_us: micros(finishing),
            remote: None,
        };
        Ok(Load {
            absent: None,
            rows,
            read,
            late: Vec::new(),
        })
    }

    fn read_postgres(
        &self,
        reading: &Reading<'_>,
        transfer: Option<KeyTransfer>,
        used: &mut Used,
        collector: &mut ColumnCollector<'_>,
    ) -> Result<OneRead> {
        let pushed_from_transfer = transfer.as_ref().filter(|t| !t.fallback).map(|t| &t.pushed);
        let pushed = pushed_from_transfer.or_else(|| self.plan.pushed.get(&reading.source.id));
        let pg = super::postgres::read(
            reading.source,
            reading.binding,
            reading.reference,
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
        Ok(OneRead {
            bytes_read: pg.bytes_read,
            fingerprint: pg.fingerprint,
            scanned: placement.map(|placement| (pg.total_rows, placement)),
        })
    }

    #[cfg(feature = "snowflake")]
    fn read_snowflake(
        &self,
        reading: &Reading<'_>,
        used: &mut Used,
        collector: &mut ColumnCollector<'_>,
    ) -> Result<OneRead> {
        let (fingerprint, bytes_read) = super::snowflake::read(
            reading.source,
            reading.binding,
            reading.reference,
            reading.admission,
            used,
            self.cancel,
            collector,
        )?;
        Ok(OneRead {
            bytes_read,
            fingerprint,
            scanned: None,
        })
    }

    #[cfg(not(feature = "snowflake"))]
    fn read_snowflake(
        &self,
        _: &Reading<'_>,
        _: &mut Used,
        _: &mut ColumnCollector<'_>,
    ) -> Result<OneRead> {
        Err(err(
            "UNSUPPORTED_CAPABILITY",
            "Snowflake requires the snowflake build feature",
        ))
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
                fallback: false,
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
            fallback: true,
            sent: None,
        }))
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

    /// The other sources of the run that read the same file as `source`.
    pub(super) fn shared_with(
        &self,
        source: &Source,
        binding: &Binding,
        document: bool,
    ) -> Vec<String> {
        let own: Vec<_> = document_keys(binding).collect();
        let same_sqlite = |other: &Binding| {
            binding.adapter == Adapter::Sqlite
                && other.adapter == Adapter::Sqlite
                && binding.path.first().as_os_str() == other.path.first().as_os_str()
        };
        let pdfs = match binding.adapter {
            Adapter::Pdf => pdf_keys(binding),
            _ => Vec::new(),
        };
        let same_pdf = |other: &Binding| {
            let of_pdf = !pdfs.is_empty() && other.adapter == Adapter::Pdf;
            of_pdf && pdf_keys(other).iter().any(|key| pdfs.contains(key))
        };
        let same_file = |other: &Binding| {
            same_sqlite(other)
                || same_pdf(other)
                || (document && document_keys(other).any(|key| own.contains(&key)))
        };
        let others = self.recipe.sources.iter().filter(|s| s.id != source.id);
        others
            .filter(|s| self.bindings.get(&s.id).is_some_and(same_file))
            .map(|s| s.id.clone())
            .collect()
    }
}
