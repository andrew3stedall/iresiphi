//! Read the records of a source again after the first read: every record of a
//! streamed anchor, or chosen records of a spilled source.
use super::{
    budgets::a_file_each,
    check_cancel,
    decode::{SPLIT_BYTES, Split, read_file},
    err,
    json::JsonRead,
    key_records::{PeriodKey, Periods},
    rows::{Batches, RowSink},
    snapshots::SqliteSnapshot,
    sqlite,
    store::{Store, read_exact_at, spill_error},
    tag_source,
    targets::{Eligible, Target},
};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// One file of a source, as the first read took it.
pub(super) struct ReadFile {
    /// What was decoded. None of it is kept unless the source is streamed, and a SQLite
    /// source reads its open snapshot.
    pub(super) bytes: Arc<Vec<u8>>,
    /// What the references of its records start from.
    pub(super) reference: SourceReference,
}

/// What a later read of one streamed anchor needs: its declarations, its files, the
/// admission and the placement that read used.
pub(super) struct Deferred {
    pub(super) source: Source,
    pub(super) binding: Binding,
    pub(super) files: Vec<ReadFile>,
    pub(super) admission: Policy,
    pub(super) pushed: Option<crate::placement::Pushed>,
    /// What the first read's source-side checks found, so that no later read runs them.
    pub(super) checked: Option<sqlite::Checked>,
    pub(super) rows: usize,
}

/// The records of one file, until those of the files before it are taken.
struct FileRows(Vec<Row>);
impl RowSink for FileRows {
    fn push(&mut self, row: Row) -> Result<()> {
        self.0.push(row);
        Ok(())
    }
}

impl Deferred {
    /// Decode each file on one of several threads, and push the records in file order.
    fn read_together(&self, cancel: &AtomicBool, batches: &mut Batches<'_>) -> Result<()> {
        let split = Split {
            policy: &self.admission,
            threads: 1,
            beside: false,
            prepare: None,
        };
        crate::parallel::ordered(
            crate::parallel::workers(),
            |file: &ReadFile| {
                let mut rows = FileRows(Vec::new());
                let read = read_file(
                    &self.source,
                    &self.binding,
                    &file.bytes,
                    &file.reference,
                    &self.admission,
                    JsonRead::Replay,
                    &mut 0,
                    cancel,
                    split,
                    &mut rows,
                );
                (rows.0, read)
            },
            |submit| self.files.iter().try_for_each(submit),
            |(rows, read)| {
                rows.into_iter().try_for_each(|row| batches.push(row))?;
                read.map(|_| ())
            },
        )
    }
}

/// What a run's first read leaves for later reads: streamed anchors, whose key
/// records the executor holds and whose records each output reads again from
/// here in batches; spilled relationship targets; and the period sets of
/// population period sources. Every read decodes the same bytes, so every read
/// sees the records the first read checked.
#[derive(Default)]
pub(crate) struct Streams {
    pub(super) sources: BTreeMap<String, Deferred>,
    /// Relationship targets over `limits.target_bytes`.
    pub(super) targets: BTreeMap<String, Target>,
    pub(super) snapshots: BTreeMap<Vec<u8>, SqliteSnapshot>,
    /// Period sets taken by the first read, by source and field.
    pub(super) periods: BTreeMap<PeriodKey, Periods>,
    /// Records of sources read only for periods, which are not kept.
    pub(super) period_records: usize,
    /// Eligible recipients of each population whose recipient source was read
    /// as a possible spill, by population.
    pub(super) eligible: BTreeMap<String, Eligible>,
}

impl Streams {
    /// The eligible recipients of population `id`, when its recipient
    /// source's first read evaluated the population's filter.
    pub(crate) fn eligible(&self, id: &str) -> Option<&Eligible> {
        self.eligible.get(id)
    }
    /// The period set field `field` of source `source` gave its first read.
    pub(crate) fn periods(
        &self,
        source: &str,
        field: &str,
        calendar: Calendar,
        boundaries: Option<&PeriodBoundaries>,
    ) -> Option<&Periods> {
        self.periods.get(&(
            source.to_owned(),
            field.to_owned(),
            calendar,
            boundaries.cloned(),
        ))
    }
    /// Records read only for periods; the executor holds none of them.
    pub(crate) fn period_records(&self) -> usize {
        self.period_records
    }
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.sources.contains_key(id)
    }
    /// Whether a later read queries an open SQLite snapshot again.
    pub(super) fn reads_snapshots(&self) -> bool {
        self.sources
            .values()
            .any(|d| d.binding.adapter == Adapter::Sqlite)
            || self
                .targets
                .values()
                .any(|t| matches!(t.store, Store::Snapshot))
    }
    /// Whether any source of this run was spilled.
    pub(crate) fn spills(&self) -> bool {
        !self.targets.is_empty()
    }
    /// Whether source `id` was spilled; the executor holds its key records.
    pub(crate) fn spilled(&self, id: &str) -> bool {
        self.targets.contains_key(id)
    }
    /// Select calculations' fields for a temporary file. Snapshot reads use
    /// the source adapter's projection.
    pub(crate) fn spill_projection(
        &self,
        id: &str,
        needed: impl FnMut(&str) -> bool,
    ) -> Option<crate::spill::Projection> {
        let target = self.targets.get(id)?;
        matches!(&target.store, Store::File { .. })
            .then(|| crate::spill::Projection::new(&target.names, needed))
    }
    /// The records of spilled target `id` at `positions` (ascending, distinct).
    /// `keys` are its key records. A projected file read omits originals.
    pub(crate) fn fetch(
        &self,
        id: &str,
        keys: &HeldRows,
        positions: &[usize],
        projection: Option<&crate::spill::Projection>,
        cancel: &AtomicBool,
    ) -> Result<Vec<Row>> {
        let target = self
            .targets
            .get(id)
            .ok_or_else(|| err("INVALID_SOURCE", format!("{id} is not spilled")))?;
        let Some(&first) = positions.first() else {
            return Ok(Vec::new());
        };
        let changed = |what: String| {
            err(
                "SOURCE_CHANGED",
                format!("a record of {id} read again {what}"),
            )
            .with_subject(format!("source:{id}"))
        };
        let rows = match &target.store {
            Store::File { file, offsets } => {
                // Reads at an offset: workers share the file.
                let mut rows = Vec::with_capacity(positions.len());
                let mut buffer = Vec::new();
                let mut file_of = keys.at(first).file();
                let mut shared = file_of.own_file();
                let mut i = 0;
                // A batch often reaches alternating records. Reading through
                // small gaps saves a separate file read for each record.
                const MAX_GAP: u64 = 4096;
                const MAX_READ: u64 = 1 << 20;
                while i < positions.len() {
                    check_cancel(cancel)?;
                    let start = offsets[positions[i]];
                    let mut end = i + 1;
                    while end < positions.len()
                        && offsets[positions[end]] - offsets[positions[end - 1] + 1] <= MAX_GAP
                        && offsets[positions[end] + 1] - start <= MAX_READ
                    {
                        end += 1;
                    }
                    let last = positions[end - 1];
                    buffer.resize((offsets[last + 1] - start) as usize, 0);
                    read_exact_at(file, &mut buffer, start).map_err(spill_error)?;
                    for &position in &positions[i..end] {
                        let record_file = keys.at(position).file();
                        if !std::ptr::eq(record_file, file_of) {
                            file_of = record_file;
                            shared = file_of.own_file();
                        }
                        let span = (offsets[position] - start) as usize
                            ..(offsets[position + 1] - start) as usize;
                        let row =
                            crate::spill::decode(&buffer[span], &target.names, &shared, projection)
                                .ok_or_else(|| changed("has an invalid record format".into()))?;
                        rows.push(row);
                    }
                    i = end;
                }
                rows
            }
            Store::Snapshot => {
                let rowids = positions
                    .iter()
                    .map(|&p| {
                        keys.at(p)
                            .location()
                            .strip_prefix("rowid:")
                            .and_then(|n| n.parse::<i64>().ok())
                            .ok_or_else(|| changed("has no rowid".into()))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let snapshot = self
                    .snapshots
                    .get(target.binding.path.first().as_os_str().as_encoded_bytes())
                    .ok_or_else(|| err("SOURCE_ACCESS", "SQLite snapshot is not open"))?;
                sqlite::fetch(
                    &target.source,
                    &target.binding,
                    &snapshot.conn(),
                    keys.at(first).file(),
                    &target.admission,
                    cancel,
                    &rowids,
                )
                .map_err(|e| tag_source(e, id))?
            }
        };
        for (row, &p) in rows.iter().zip(positions) {
            let expected = keys.at(p).location();
            if row.reference.location != expected {
                return Err(changed(format!(
                    "is at {}, not {expected}",
                    row.reference.location
                )));
            }
        }
        Ok(rows)
    }
    /// Decode streamed anchor `id` again and hand its records to `each` in
    /// batches of at most `size`. Errors from `each` are returned unchanged.
    pub(crate) fn read(
        &self,
        id: &str,
        size: usize,
        cancel: &AtomicBool,
        each: &mut dyn FnMut(usize, Vec<Row>) -> Result<()>,
    ) -> Result<()> {
        let deferred = self
            .sources
            .get(id)
            .ok_or_else(|| err("INVALID_SOURCE", format!("{id} is not streamed")))?;
        let mut batches = Batches {
            rows: Vec::with_capacity(size.max(1)),
            size: size.max(1),
            first: 0,
            each,
        };
        let (source, binding, policy) = (&deferred.source, &deferred.binding, &deferred.admission);
        // A later read never charges the workbook expansion budget again.
        let mut expanded = 0;
        let mut read_again = |file: &ReadFile| {
            // Its records are decoded in order on this thread, beside the workers
            // building output lines.
            let alongside = file.bytes.len() >= SPLIT_BYTES && crate::parallel::workers() > 1;
            let split = Split {
                policy,
                threads: if alongside && binding.adapter.reads_json() {
                    2
                } else {
                    1
                },
                beside: alongside,
                prepare: None,
            };
            if binding.adapter == Adapter::Sqlite {
                let snapshot = self
                    .snapshots
                    .get(binding.path.first().as_os_str().as_encoded_bytes())
                    .ok_or_else(|| err("SOURCE_ACCESS", "SQLite snapshot is not open"))?;
                // Batches query targets in this file, and another output may
                // read this anchor, while this read is still under way: it has
                // a connection of its own on the same bytes, and holds no lock.
                let own = sqlite::open(&snapshot.bytes)?;
                sqlite::read(
                    source,
                    binding,
                    &own,
                    &file.reference,
                    policy,
                    cancel,
                    deferred.pushed.as_ref(),
                    deferred.checked.as_ref(),
                    &mut batches,
                )
                .map(|_| ())
            } else {
                read_file(
                    source,
                    binding,
                    &file.bytes,
                    &file.reference,
                    policy,
                    JsonRead::Replay,
                    &mut expanded,
                    cancel,
                    split,
                    &mut batches,
                )
                .map(|_| ())
            }
        };
        let sizes = deferred.files.iter().map(|file| file.bytes.len() as u64);
        let read = if a_file_each(binding.adapter, deferred.files.len(), sizes) {
            deferred.read_together(cancel, &mut batches)
        } else {
            deferred.files.iter().try_for_each(&mut read_again)
        };
        read.and_then(|()| batches.flush()).map_err(|e| {
            // Cancellation noticed by the reader is the run's cancellation.
            if e.code == "CANCELLED" {
                Error::new("CANCELLED", Phase::Execution, "run cancelled")
            } else {
                e
            }
        })?;
        if batches.first != deferred.rows {
            return Err(err(
                "SOURCE_CHANGED",
                format!(
                    "a later read of {id} decoded {} records, the first read {}",
                    batches.first, deferred.rows
                ),
            )
            .with_subject(format!("source:{id}")));
        }
        Ok(())
    }
}

/// A spilled record read again must be the record the first read stored. A
/// source changed on disk is never seen, so these tests damage the run's own
/// store to reach the guard.
#[cfg(all(test, unix))]
mod tests {
    use super::super::{Retention, materialize::Kept, read_for_run};
    use super::*;
    use std::{collections::BTreeSet, fs::File, os::unix::fs::FileExt};

    const ORDERS: &str = "order_no,cust\nO1,C1\nO2,C2\nO3,C3\n";

    const CUSTOMERS: &str = "CustNo,SalesArea\nC1,North\nC2,South\nC3,East\n";

    /// Orders reach customers through a to-one relationship; customers spill.
    fn spilled_customers(
        adapter: Adapter,
        placement: Placement,
    ) -> (tempfile::TempDir, HeldRows, Streams) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("orders.csv"), ORDERS).unwrap();
        let customers = if adapter == Adapter::Sqlite {
            let path = root.join("crm.db");
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT);
                     INSERT INTO customers VALUES ('C1','North'),('C2','South'),('C3','East');",
                )
                .unwrap();
            path
        } else {
            let path = root.join("customers.csv");
            std::fs::write(&path, CUSTOMERS).unwrap();
            path
        };
        let column = |p: &str| serde_json::json!({"path":p,"data_type":{"kind":"string"}});
        let recipe: Recipe = serde_json::from_value(serde_json::json!({
            "format_version":"0.1", "name":"orders",
            "sources":[
                {"id":"orders","identity":["order_no"],"grain":["order_no"],"projection":{"fields":{
                    "order_no":column("order_no"),"cust":column("cust")}}},
                {"id":"customers","identity":["CustNo"],"grain":["CustNo"],"projection":{"fields":{
                    "CustNo":column("CustNo"),"SalesArea":column("SalesArea")}}}],
            "relationships":[{"id":"customer","from":"orders","to":"customers",
                "from_keys":["cust"],"to_keys":["CustNo"],"cardinality":"many_to_one"}],
            "outputs":[{"id":"orders_out","anchor":"orders","columns":[
                {"name":"area","expr":{"op":"field","source":"customers","field":"SalesArea","path":["customer"]}}
            ]}]
        }))
        .unwrap();
        let mut bindings = Bindings::new();
        bindings.insert(
            "orders".into(),
            Binding {
                path: root.join("orders.csv").into(),
                adapter: Adapter::Csv,
                settings: BTreeMap::new(),
            },
        );
        bindings.insert(
            "customers".into(),
            Binding {
                path: customers.into(),
                adapter,
                settings: if adapter == Adapter::Sqlite {
                    BTreeMap::from([("table".into(), serde_json::json!("customers"))])
                } else {
                    BTreeMap::new()
                },
            },
        );
        let mut policy = Policy {
            allowed_read_roots: vec![root.clone()],
            allowed_output_roots: vec![root],
            limits: Limits::default(),
            diagnostic_values: false,
            placement,
            transfers: Transfers::None,
            evidence: Evidence::Full,
            spill_directory: None,
            ..Policy::default()
        };
        policy.limits.target_bytes = 0;
        let Kept {
            mut rows, streams, ..
        } = read_for_run(
            &recipe,
            &bindings,
            &policy,
            &AtomicBool::new(false),
            &Retention {
                spillable: BTreeSet::from(["customers".to_string()]),
                ..Retention::default()
            },
        )
        .unwrap();
        assert!(streams.spilled("customers"));
        let keys = rows.remove("customers").unwrap();
        assert_eq!(keys.len(), 3);
        (dir, keys, streams)
    }

    fn file_store(streams: &mut Streams) -> (&File, &mut Vec<u64>) {
        match &mut streams.targets.get_mut("customers").unwrap().store {
            Store::File { file, offsets } => (file, offsets),
            Store::Snapshot => panic!("customers was not spilled to a file"),
        }
    }

    fn assert_changed(result: Result<Vec<Row>>) {
        match result {
            Err(error) => {
                assert_eq!(error.code, "SOURCE_CHANGED", "{}", error.message);
                assert_eq!(error.subject.as_deref(), Some("source:customers"));
            }
            Ok(rows) => panic!("a changed record was read again: {rows:?}"),
        }
    }

    #[test]
    fn an_undamaged_spilled_record_reads_again() {
        let (_dir, keys, streams) = spilled_customers(Adapter::Csv, Placement::Local);
        let rows = streams
            .fetch("customers", &keys, &[0, 2], None, &AtomicBool::new(false))
            .unwrap();
        let locations: Vec<_> = rows.iter().map(|r| r.reference.location.clone()).collect();
        assert_eq!(locations, [0, 2].map(|k| keys.at(k).location()));
    }

    #[test]
    fn a_spilled_record_that_no_longer_decodes_is_a_changed_source() {
        let (_dir, keys, mut streams) = spilled_customers(Adapter::Csv, Placement::Local);
        let (file, offsets) = file_store(&mut streams);
        let start = offsets[1];
        file.write_all_at(b"\xff\xff\xff", start).unwrap();
        assert_changed(streams.fetch("customers", &keys, &[1], None, &AtomicBool::new(false)));
    }

    #[test]
    fn a_spilled_record_decode_error_does_not_echo_the_value() {
        let (_dir, keys, mut streams) = spilled_customers(Adapter::Csv, Placement::Local);
        let (file, offsets) = file_store(&mut streams);
        file.write_all_at(br#""SECRET-SPILL""#, offsets[1]).unwrap();
        let error = streams
            .fetch("customers", &keys, &[1], None, &AtomicBool::new(false))
            .unwrap_err();
        assert_eq!(error.code, "SOURCE_CHANGED");
        assert!(error.message.contains("invalid record format"));
        assert!(!error.message.contains("SECRET-SPILL"));
    }

    #[test]
    fn a_spilled_record_at_another_position_is_a_changed_source() {
        let (_dir, keys, mut streams) = spilled_customers(Adapter::Csv, Placement::Local);
        let (_, offsets) = file_store(&mut streams);
        // Record 0's span now holds record 1, which decodes but is elsewhere.
        offsets.remove(0);
        let projection = streams.spill_projection("customers", |_| false).unwrap();
        for projection in [None, Some(&projection)] {
            assert_changed(streams.fetch(
                "customers",
                &keys,
                &[0],
                projection,
                &AtomicBool::new(false),
            ));
        }
    }

    #[test]
    fn a_snapshot_record_no_longer_found_is_a_changed_source() {
        let (dir, keys, mut streams) = spilled_customers(Adapter::Sqlite, Placement::PreferSource);
        assert!(matches!(
            streams.targets["customers"].store,
            Store::Snapshot
        ));
        let smaller = dir.path().join("smaller.db");
        rusqlite::Connection::open(&smaller)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT);
                 INSERT INTO customers VALUES ('C1','North');",
            )
            .unwrap();
        let bytes = std::fs::read(&smaller).unwrap().into();
        for snapshot in streams.snapshots.values_mut() {
            snapshot.conn = sqlite::open(&bytes).unwrap().into();
        }
        assert_changed(streams.fetch("customers", &keys, &[1, 2], None, &AtomicBool::new(false)));
    }
}
