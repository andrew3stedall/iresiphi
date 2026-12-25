//! Where a run's rows go as they are produced.
//!
//! A memory run keeps them ([`Retained`]); a bundle run writes them to its staging
//! directory and keeps nothing ([`Bundled`]). [`Results`] sits in front of either and
//! counts what passes: rows per table, evidence records per kind, and the exact
//! serialized size the memory result has, so budgets and the manifest are the same
//! whichever destination a run has.
use crate::names::names;
use crate::{
    admission::serialized_size,
    engine::Table,
    model::{Error, Phase, Policy, Result, Value},
    sink::Staged,
};
use serde_json::json;
use std::{collections::BTreeMap, ops::Range, sync::Arc};

names! {
    /// The evidence tables, in the order of the memory result's evidence fields. A caller
    /// asks for this evidence by its word.
    pub(crate) enum Record {
        Primary = "primary",
        Candidate = "candidate",
        Detail = "detail",
        Allocation = "allocation",
        Duplicate = "duplicate",
    }
}
impl Record {
    pub(crate) const COUNT: usize = Self::ALL.len();
    pub(crate) fn table(self) -> &'static str {
        match self {
            Record::Primary => "_evidence",
            Record::Candidate => "_candidate_evidence",
            Record::Detail => "_detail_evidence",
            Record::Allocation => "_allocation_evidence",
            Record::Duplicate => "_duplicate_evidence",
        }
    }
    /// Its place in an array of [`Record::COUNT`] items.
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// A destination for output rows and evidence records.
pub(crate) trait Rows {
    /// Whether rows are kept in memory, and so count against `limits.retained_bytes`.
    fn retains(&self) -> bool;
    /// Output production begins. A bundle creates its staging here.
    fn start(&mut self) -> Result<()>;
    /// An output table begins; it exists even if no row follows.
    fn begin(&mut self, table: &str) -> Result<()>;
    fn row(&mut self, table: &str, row: BTreeMap<String, Value>) -> Result<()>;
    fn record(&mut self, kind: Record, record: serde_json::Value) -> Result<()>;
    /// The columns of a begun table whose rows this destination also takes as
    /// text ([`Encoder`]); `None` when it keeps values.
    fn columns(&self, _table: &str) -> Option<Vec<String>> {
        None
    }
    /// Bytes of text that certainly fit within the destination's budget.
    fn room(&self) -> usize {
        0
    }
    /// Rows as the text of whole lines, with the columns of [`Rows::columns`].
    fn lines(&mut self, _table: &str, _lines: &[u8]) -> Result<()> {
        Err(Error::new(
            "INTERNAL_ERROR",
            Phase::Execution,
            "this destination keeps values",
        ))
    }
    /// Charge the CSV bytes of one evidence row against the destination budget
    /// before the chunk containing it is written.
    fn charge_evidence_bytes(&mut self, _bytes: usize) -> Result<()> {
        Err(Error::new(
            "INTERNAL_ERROR",
            Phase::Execution,
            "this destination keeps values",
        ))
    }
    /// Evidence rows already quoted as CSV and charged against the budget.
    fn evidence_rows(&mut self, _kind: Record, _row: &[u8]) -> Result<()> {
        Err(Error::new(
            "INTERNAL_ERROR",
            Phase::Execution,
            "this destination keeps values",
        ))
    }
}

/// Rows kept in memory for the caller: what `collect()` and `ExecutionContext::run`
/// return.
#[derive(Default)]
pub(crate) struct Retained {
    pub(crate) tables: BTreeMap<String, Table>,
    pub(crate) records: [Vec<serde_json::Value>; Record::COUNT],
}
impl Rows for Retained {
    fn retains(&self) -> bool {
        true
    }
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn begin(&mut self, table: &str) -> Result<()> {
        self.tables.entry(table.to_owned()).or_default();
        Ok(())
    }
    fn row(&mut self, table: &str, row: BTreeMap<String, Value>) -> Result<()> {
        self.tables.entry(table.to_owned()).or_default().push(row);
        Ok(())
    }
    fn record(&mut self, kind: Record, record: serde_json::Value) -> Result<()> {
        self.records[kind.index()].push(record);
        Ok(())
    }
}

/// The schema of an evidence table: one JSON record per row.
pub(crate) fn record_schema() -> serde_json::Value {
    json!({"columns":[{"name":"record_json","type":{"kind":"string"}}]})
}

/// Rows written straight to a bundle's staging directory and not kept.
pub(crate) struct Bundled<'a> {
    pub(crate) staged: Staged<'a>,
    schema: serde_json::Value,
}
impl<'a> Bundled<'a> {
    pub(crate) fn new(staged: Staged<'a>, schema: serde_json::Value) -> Self {
        Self { staged, schema }
    }
}
impl Rows for Bundled<'_> {
    fn retains(&self) -> bool {
        false
    }
    fn start(&mut self) -> Result<()> {
        self.staged.start()?;
        // Primary, candidate and detail evidence tables are always in a bundle;
        // allocation and duplicate evidence only when a record exists.
        for kind in [Record::Primary, Record::Candidate, Record::Detail] {
            self.staged.begin_evidence(kind.table())?;
        }
        Ok(())
    }
    fn begin(&mut self, table: &str) -> Result<()> {
        self.staged.begin(table, &self.schema)
    }
    fn row(&mut self, table: &str, row: BTreeMap<String, Value>) -> Result<()> {
        self.staged.tables.row(table, &row)
    }
    fn record(&mut self, kind: Record, record: serde_json::Value) -> Result<()> {
        if self.staged.tables.format != crate::sink::BundleFormat::Csv {
            self.staged.begin_evidence(kind.table())?;
            let value = serde_json::to_string(&record).map_err(encoding_error)?;
            return self.staged.tables.row(
                kind.table(),
                &BTreeMap::from([(
                    "record_json".into(),
                    Value::String {
                        value: value.into(),
                    },
                )]),
            );
        }
        let mut row = Vec::new();
        crate::evidence::write_csv_record(&mut row, &record).map_err(encoding_error)?;
        self.staged.begin_evidence(kind.table())?;
        self.charge_evidence_bytes(row.len())?;
        self.evidence_rows(kind, &row)
    }
    fn columns(&self, table: &str) -> Option<Vec<String>> {
        self.staged.tables.columns(table).map(<[String]>::to_vec)
    }
    fn room(&self) -> usize {
        self.staged.tables.room()
    }
    fn lines(&mut self, table: &str, lines: &[u8]) -> Result<()> {
        self.staged.tables.lines(table, lines)
    }
    fn charge_evidence_bytes(&mut self, bytes: usize) -> Result<()> {
        self.staged.tables.charge_evidence_bytes(bytes)
    }
    fn evidence_rows(&mut self, kind: Record, rows: &[u8]) -> Result<()> {
        self.staged.tables.evidence_rows(kind.table(), rows)
    }
}

/// One row or record ready for its destination, with its serialized size.
pub(crate) enum Encoded {
    Row {
        bytes: usize,
        values: BTreeMap<String, Value>,
    },
    /// A line at this place in the encoder's text.
    RowText { bytes: usize, line: Range<usize> },
    Record {
        kind: Record,
        bytes: usize,
        record: serde_json::Value,
    },
    EvidenceRow {
        kind: Record,
        bytes: usize,
        csv_bytes: usize,
    },
}

impl Encoded {
    /// Its serialized size, which counts toward `limits.output_bytes`.
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Row { bytes, .. }
            | Self::RowText { bytes, .. }
            | Self::Record { bytes, .. }
            | Self::EvidenceRow { bytes, .. } => *bytes,
        }
    }

    /// The bytes of its line in an evidence file.
    pub(crate) fn csv_bytes(&self) -> usize {
        match self {
            Self::EvidenceRow { csv_bytes, .. } => *csv_bytes,
            _ => 0,
        }
    }
}

/// Rows of an output that follow each other, as the text of their lines.
#[derive(Default)]
pub(crate) struct Block {
    pub(crate) rows: usize,
    /// Their serialized size together.
    pub(crate) bytes: usize,
    pub(crate) text: Vec<u8>,
}

/// Serializes the rows and records of one chunk of lines away from the
/// destination, so a worker does all of a line's work but the writing. For a
/// bundle, output lines share one buffer and each evidence table has its own.
pub(crate) struct Encoder {
    /// Columns of the output table when rows and records are encoded as text.
    columns: Option<Arc<[String]>>,
    text: Vec<u8>,
    evidence: [Vec<u8>; Record::COUNT],
}
pub(crate) fn encoding_error(e: serde_json::Error) -> Error {
    Error::new("INTERNAL_ERROR", Phase::Execution, e.to_string())
}

pub(crate) fn size(value: &impl serde::Serialize) -> Result<usize> {
    serialized_size(value).map_err(encoding_error)
}
impl Encoder {
    pub(crate) fn new(columns: Option<Arc<[String]>>) -> Self {
        Self {
            columns,
            text: Vec::new(),
            evidence: Default::default(),
        }
    }
    pub(crate) fn row(&mut self, values: BTreeMap<String, Value>) -> Result<Encoded> {
        let bytes = crate::admission::result_row_size(&values);
        // A row that does not match its columns is passed on as values, for
        // the destination to refuse it.
        let Some(columns) = self.columns.as_deref().filter(|columns| {
            values.len() == columns.len() && columns.iter().all(|c| values.contains_key(c))
        }) else {
            return Ok(Encoded::Row { bytes, values });
        };
        let columns = columns.iter().map(|column| &values[column]);
        Ok(Self::encode_line(&mut self.text, bytes, columns))
    }

    /// The executor proved that declaration order matches the bundle schema.
    pub(crate) fn ordered_row(&mut self, values: &[std::borrow::Cow<'_, Value>]) -> Encoded {
        let columns = self.columns.as_deref().expect("bundle columns");
        debug_assert_eq!(columns.len(), values.len());
        let fields = values.iter().map(|v| v.as_ref());
        let bytes =
            crate::admission::typed_map_size(columns.len(), columns.iter().zip(fields.clone()));
        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        Self::encode_line(&mut self.text, bytes, fields)
    }
    fn encode_line<'a>(
        text: &mut Vec<u8>,
        bytes: usize,
        values: impl Iterator<Item = &'a Value>,
    ) -> Encoded {
        let start = text.len();
        crate::staged_tables::push_line(text, values, crate::sink::push_csv_value);
        let line = start..text.len();
        Encoded::RowText { bytes, line }
    }
    pub(crate) fn record(
        &mut self,
        kind: Record,
        record: &impl serde::Serialize,
    ) -> Result<Encoded> {
        if self.columns.is_none() {
            let record = serde_json::to_value(record).map_err(encoding_error)?;
            return Ok(Encoded::Record {
                kind,
                bytes: size(&record)?,
                record,
            });
        }
        let output = &mut self.evidence[kind.index()];
        let start = output.len();
        let bytes = crate::evidence::write_csv_record(output, record).map_err(encoding_error)?;
        Ok(Encoded::EvidenceRow {
            kind,
            bytes,
            csv_bytes: output.len() - start,
        })
    }
}

/// Count and size of the items of one JSON array.
#[derive(Default, Clone, Copy)]
struct Items {
    count: usize,
    bytes: usize,
}
impl Items {
    /// Serialized size of the array: brackets, items and separating commas.
    fn array(self) -> usize {
        2 + self.bytes + self.count.saturating_sub(1)
    }
}

/// The front of a [`Rows`] destination: forwards every row and record and counts
/// them, failing the run as soon as a declared bound is exceeded.
pub(crate) struct Results<'r> {
    rows: &'r mut dyn Rows,
    tables: BTreeMap<String, Items>,
    records: [Items; Record::COUNT],
    /// Serialized bytes of every item so far; the exact total adds only structure.
    items: usize,
    limit: usize,
    candidate_pairs: usize,
}
impl<'r> Results<'r> {
    pub(crate) fn new(rows: &'r mut dyn Rows, policy: &Policy) -> Self {
        let limit = if rows.retains() {
            policy.limits.output_bytes.min(policy.limits.retained_bytes)
        } else {
            policy.limits.output_bytes
        };
        Self {
            rows,
            tables: BTreeMap::new(),
            records: [Items::default(); Record::COUNT],
            items: 0,
            limit,
            candidate_pairs: policy.limits.candidate_pairs,
        }
    }
    pub(crate) fn start(&mut self) -> Result<()> {
        self.rows.start()
    }
    pub(crate) fn begin(&mut self, table: &str) -> Result<()> {
        self.tables.entry(table.to_owned()).or_default();
        self.rows.begin(table)
    }
    fn add(&mut self, bytes: usize) -> Result<()> {
        self.items += bytes;
        self.room_for(0)
    }
    /// Fail if `bytes` more of rows or records would exceed the budget, so that a large
    /// record can stop before it is whole.
    pub(crate) fn room_for(&self, bytes: usize) -> Result<()> {
        if self.items.saturating_add(bytes) > self.limit {
            return Err(self.over(format!("more than {}", self.limit)));
        }
        Ok(())
    }
    fn over(&self, bytes: String) -> Error {
        // The memory result is retained only if it fits; this is a delivery budget.
        let mut error = crate::engine::evidence_budget(format!(
            "result and evidence tables ({bytes} bytes) exceed the output/retained byte budget"
        ));
        error.phase = Phase::Delivery;
        error
    }
    /// The columns rows of `table` are encoded for, if the destination takes text.
    pub(crate) fn columns(&self, table: &str) -> Option<Vec<String>> {
        self.rows.columns(table)
    }
    fn count_rows(&mut self, table: &str, count: usize, bytes: usize) -> Result<()> {
        self.add(bytes)?;
        match self.tables.get_mut(table) {
            Some(items) => {
                items.count += count;
                items.bytes += bytes;
            }
            None => {
                self.tables.insert(table.to_owned(), Items { count, bytes });
            }
        }
        Ok(())
    }
    /// Whether rows of `bytes` that take `text` bytes in their file, and the evidence of
    /// `items`, are certainly within every limit on the size of the results. It then makes
    /// no difference which of them is counted first.
    pub(crate) fn has_room(&self, bytes: usize, text: usize, items: &[Encoded]) -> bool {
        let bytes = items
            .iter()
            .map(Encoded::bytes)
            .fold(bytes, usize::saturating_add);
        let text = items
            .iter()
            .map(Encoded::csv_bytes)
            .fold(text, usize::saturating_add);
        self.items.saturating_add(bytes) <= self.limit && (text == 0 || text <= self.rows.room())
    }
    /// Write rows that a worker made into the text of their lines.
    pub(crate) fn block(&mut self, table: &str, block: &Block) -> Result<()> {
        self.count_rows(table, block.rows, block.bytes)?;
        self.rows.lines(table, &block.text)
    }
    /// Write rows that a worker made for a destination that keeps their values.
    pub(crate) fn values(&mut self, table: &str, rows: Vec<Encoded>) -> Result<()> {
        let encoder = Encoder::new(None);
        rows.into_iter()
            .try_for_each(|row| self.encoded(table, row, &encoder))
    }
    pub(crate) fn record(&mut self, kind: Record, record: serde_json::Value) -> Result<()> {
        self.count_record(kind, size(&record)?)?;
        self.rows.record(kind, record)
    }
    /// Count each item in line order and pass it to the destination. Bundle
    /// evidence rows are written together after every item in the chunk passes.
    pub(crate) fn encoded_chunk(
        &mut self,
        table: &str,
        items: impl IntoIterator<Item = Result<Encoded>>,
        encoder: &Encoder,
    ) -> Result<()> {
        for item in items {
            self.encoded(table, item?, encoder)?;
        }
        for &kind in Record::ALL {
            let rows = &encoder.evidence[kind.index()];
            if !rows.is_empty() {
                self.rows.evidence_rows(kind, rows)?;
            }
        }
        Ok(())
    }

    fn encoded(&mut self, table: &str, item: Encoded, encoder: &Encoder) -> Result<()> {
        match item {
            Encoded::Row { bytes, values } => {
                self.count_rows(table, 1, bytes)?;
                self.rows.row(table, values)
            }
            Encoded::RowText { bytes, line } => {
                self.count_rows(table, 1, bytes)?;
                self.rows.lines(table, &encoder.text[line])
            }
            Encoded::Record {
                kind,
                bytes,
                record,
            } => {
                self.count_record(kind, bytes)?;
                self.rows.record(kind, record)
            }
            Encoded::EvidenceRow {
                kind,
                bytes,
                csv_bytes,
            } => {
                self.count_record(kind, bytes)?;
                self.rows.charge_evidence_bytes(csv_bytes)
            }
        }
    }

    fn count_record(&mut self, kind: Record, bytes: usize) -> Result<()> {
        self.add(bytes)?;
        let items = &mut self.records[kind.index()];
        items.count += 1;
        items.bytes += bytes;
        let pairs = self.count(Record::Candidate) + self.count(Record::Detail);
        if pairs > self.candidate_pairs {
            return Err(crate::engine::evidence_budget(format!(
                "{pairs} candidate and detail evidence records exceed limits.candidate_pairs ({})",
                self.candidate_pairs
            )));
        }
        Ok(())
    }
    /// The limit on the serialized bytes of every item, and those so far.
    pub(crate) fn budget(&self) -> (usize, usize) {
        (self.limit, self.items)
    }
    pub(crate) fn count(&self, kind: Record) -> usize {
        self.records[kind.index()].count
    }
    pub(crate) fn rows_in(&self, table: &str) -> usize {
        self.tables.get(table).map_or(0, |items| items.count)
    }
    /// Exact serialized size of the memory result: the tables and the primary,
    /// candidate and detail evidence as one JSON array, plus allocation and
    /// duplicate evidence when there is any.
    pub(crate) fn bytes(&self) -> usize {
        let tables = 2
            + self.tables.len().saturating_sub(1)
            + self
                .tables
                .iter()
                .map(|(name, items)| {
                    serialized_size(name).unwrap_or(name.len() + 2) + 1 + items.array()
                })
                .sum::<usize>();
        let mut bytes = 2
            + 3
            + tables
            + Record::ALL[..3]
                .iter()
                .map(|kind| self.records[kind.index()].array())
                .sum::<usize>();
        for kind in [Record::Allocation, Record::Duplicate] {
            let records = self.records[kind.index()];
            if records.count > 0 {
                bytes += records.array();
            }
        }
        bytes
    }
    /// The exact size, once every row has passed; fails if it exceeds the budget.
    pub(crate) fn finish(&self) -> Result<usize> {
        let bytes = self.bytes();
        if bytes > self.limit {
            return Err(self.over(bytes.to_string()));
        }
        Ok(bytes)
    }
}
