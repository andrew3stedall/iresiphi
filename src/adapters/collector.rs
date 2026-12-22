//! What the run keeps of a source's records, and the sink that keeps it.
use super::{
    budgets::Meters,
    key_records::{KeyCollector, key_fields},
    rows::{Prepare, RowCollector, RowSink},
    targets::{Collected, TargetCollector, target_key_fields},
};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// What the run keeps of a source's records.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Keep {
    /// Every record, in memory.
    Records,
    /// The keys of each record. The source anchors outputs, and each output reads
    /// its records again.
    Keys,
    /// Every record, or only its keys once the records outgrow
    /// `limits.target_bytes`. They are then read back from a temporary file, or from
    /// the SQLite snapshot when the policy allows work at the source.
    RecordsOrKeys,
    /// The distinct periods a population takes from the source. Every record is still
    /// checked, so the keys are kept until then.
    Periods,
}

/// The sink of one read.
pub(super) enum Collector<'a> {
    Records(RowCollector<'a>),
    Keys(KeyCollector<'a>),
    RecordsOrKeys(TargetCollector<'a>),
}

impl<'a> Collector<'a> {
    /// `retained` counts what the sources read at the same time hold.
    pub(super) fn new(
        keep: Keep,
        recipe: &'a Recipe,
        source: &Source,
        admission: &'a Policy,
        at_source: bool,
        retained: Option<&'a AtomicUsize>,
    ) -> Self {
        match keep {
            Keep::Records => Self::Records(RowCollector {
                meter: retained,
                ..RowCollector::new(admission)
            }),
            Keep::Keys | Keep::Periods => Self::Keys(KeyCollector {
                meter: retained,
                ..KeyCollector::new(recipe, source, admission)
            }),
            Keep::RecordsOrKeys => Self::RecordsOrKeys(TargetCollector {
                meter: retained,
                ..TargetCollector::new(recipe, source, admission, at_source)
            }),
        }
    }

    /// How many records it has taken.
    pub(super) fn count(&self) -> usize {
        match self {
            Self::Records(rows) => rows.rows.len(),
            Self::Keys(keys) => keys.keys.table.len(),
            Self::RecordsOrKeys(target) => target.position,
        }
    }

    /// The share of this collector's work that the threads decoding a file of `bytes`
    /// bytes do for it.
    pub(super) fn prepare<'m>(
        &mut self,
        recipe: &Recipe,
        source: &Source,
        policy: &Policy,
        at_source: bool,
        bytes: usize,
        meters: &'m Meters,
    ) -> Prepare<'m> {
        // A file this large is likely to outgrow the limit once decoded.
        let spills =
            matches!(self, Self::RecordsOrKeys(_)) && bytes > policy.limits.target_bytes / 16;
        let keys = matches!(self, Self::Keys(_));
        if let Self::RecordsOrKeys(target) = self {
            // Records stay encoded for the files that follow, and those held decoded before
            // the switch are encoded at the switch, so that all keep their order.
            target.encoded |= spills && !at_source;
        }
        Prepare {
            keep: if keys {
                Some(key_fields(recipe, source))
            } else {
                spills.then(|| target_key_fields(recipe, source))
            },
            text: spills && !at_source,
            takes_rows: AtomicBool::new(true),
            held: &meters.retained,
            max: policy.limits.retained_bytes,
        }
    }

    pub(super) fn sink(&mut self) -> &mut dyn RowSink {
        match self {
            Self::Records(rows) => rows,
            Self::Keys(keys) => keys,
            Self::RecordsOrKeys(target) => target,
        }
    }

    /// The most bytes it held at once.
    pub(super) fn peak(&self) -> usize {
        match self {
            Self::Records(rows) => rows.bytes,
            Self::Keys(keys) => keys.bytes,
            Self::RecordsOrKeys(target) => target.peak(),
        }
    }

    pub(super) fn finish(self) -> Result<Collected> {
        match self {
            Self::Records(rows) => Ok((HeldRows::Whole(rows.rows), None, BTreeMap::new())),
            Self::Keys(keys) => Ok((HeldRows::Keys(keys.keys.table), None, BTreeMap::new())),
            Self::RecordsOrKeys(target) => target.finish(),
        }
    }
}
