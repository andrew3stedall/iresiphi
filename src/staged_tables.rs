//! The tables of a bundle being written, with their shared byte budget: the half of a
//! staged bundle that does not depend on the platform.
//!
//! `sink.rs` and `sink_windows.rs` supply each table's file and the rename that
//! publishes its name. They own the staging directory and its cleanup.
use crate::{
    bundle::{
        BudgetWriter, fail, push_csv_text, push_csv_value, schema_columns, write_json_file,
        writer_error,
    },
    bundle_columnar::{BundleFormat, ColumnarWriter, TableSchema},
    cancel::Cancellation,
    model::{Result, Value},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// CSV tables take the text of complete lines.
enum TableWriter<'a> {
    Columnar(Box<ColumnarWriter<'a>>),
    Csv(Lines<'a>),
    Evidence(BufWriter<BudgetWriter<'a>>),
}

/// The lines of an output table count toward the byte limit so many bytes at a time.
const BLOCK_BYTES: usize = 8 * 1024;

/// The file of an output table in CSV. Only whole blocks of [`BLOCK_BYTES`] are written to
/// it, so that it makes no difference to the byte limit how many lines arrive together.
struct Lines<'a> {
    file: BudgetWriter<'a>,
    /// The start of the next block.
    waiting: Vec<u8>,
}

impl<'a> Lines<'a> {
    fn new(file: BudgetWriter<'a>) -> Self {
        let waiting = Vec::with_capacity(BLOCK_BYTES);
        Self { file, waiting }
    }

    fn push(&mut self, mut lines: &[u8]) -> Result<()> {
        // A block is written when something follows it.
        if self.waiting.len() + lines.len() > BLOCK_BYTES {
            let (first, rest) = lines.split_at(BLOCK_BYTES - self.waiting.len());
            self.waiting.extend_from_slice(first);
            self.flush()?;
            let blocks = rest.len().saturating_sub(1) / BLOCK_BYTES * BLOCK_BYTES;
            let (blocks, rest) = rest.split_at(blocks);
            self.write(blocks)?;
            lines = rest;
        }
        self.waiting.extend_from_slice(lines);
        Ok(())
    }

    /// Write what waits.
    fn flush(&mut self) -> Result<()> {
        let waiting = std::mem::take(&mut self.waiting);
        self.write(&waiting)?;
        self.waiting = waiting;
        self.waiting.clear();
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let written = self.file.write_all(bytes);
        written.map_err(|e| writer_error(e.to_string()))
    }
}

/// One staged table, with its column order and temporary filename.
struct TableFile<'a> {
    writer: TableWriter<'a>,
    columns: Vec<String>,
    filename: String,
}

/// Creates the staged file of the given name, and the staging directory before the first.
pub(crate) type NewFile<'f> = dyn FnMut(&str) -> Result<File> + 'f;

/// Every table begun so far, and what the bundle's files have used of its byte limit.
pub(crate) struct StagedTables<'a> {
    pub(crate) format: BundleFormat,
    tables: BTreeMap<String, TableFile<'a>>,
    total: Arc<AtomicUsize>,
    pending_evidence: Arc<AtomicUsize>,
    limit: usize,
    cancel: &'a dyn Cancellation,
}

impl<'a> StagedTables<'a> {
    /// No tables yet, in CSV unless `format` is changed before the first begins.
    pub(crate) fn new(limit: usize, cancel: &'a dyn Cancellation) -> Self {
        Self {
            format: BundleFormat::Csv,
            tables: BTreeMap::new(),
            total: Arc::new(AtomicUsize::new(0)),
            pending_evidence: Arc::new(AtomicUsize::new(0)),
            limit,
            cancel,
        }
    }
    /// Bytes written to the bundle's files so far.
    pub(crate) fn bytes(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }
    /// Close every table's file, so that cleanup can remove it.
    pub(crate) fn clear(&mut self) {
        self.tables.clear();
    }
    /// Whether `table` has begun.
    pub(crate) fn has(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }
    /// Begin `table` with its header row; it is part of the bundle even if no row
    /// follows. Beginning a table again does nothing.
    pub(crate) fn begin(
        &mut self,
        table: &str,
        schema: &serde_json::Value,
        new_file: &mut NewFile<'_>,
    ) -> Result<()> {
        if self.has(table) {
            return Ok(());
        }
        let columns = schema_columns(schema, table)?;
        if self.format != BundleFormat::Csv {
            let schema = TableSchema::new(&schema[table]["columns"])?;
            let (filename, budget) = self.table_file(false, new_file)?;
            let writer = ColumnarWriter::new(self.format, budget, schema)?;
            self.tables.insert(
                table.into(),
                TableFile {
                    writer: TableWriter::Columnar(Box::new(writer)),
                    columns,
                    filename,
                },
            );
            return Ok(());
        }
        let (filename, budget) = self.table_file(false, new_file)?;
        let mut writer = Lines::new(budget);
        let mut header = Vec::new();
        push_line(&mut header, &columns, |to, name| {
            push_csv_text(to, name.as_bytes());
        });
        writer.push(&header)?;
        self.tables.insert(
            table.to_owned(),
            TableFile {
                writer: TableWriter::Csv(writer),
                columns,
                filename,
            },
        );
        Ok(())
    }

    fn table_file(
        &mut self,
        evidence: bool,
        new_file: &mut NewFile<'_>,
    ) -> Result<(String, BudgetWriter<'a>)> {
        let filename = format!("part-{}.{}", self.tables.len(), self.format.extension());
        let file = new_file(&filename)?;
        Ok((filename, self.budget(file, evidence)))
    }

    /// `file`, counted against the byte budget that every file of the bundle shares.
    fn budget(&self, file: File, evidence: bool) -> BudgetWriter<'a> {
        BudgetWriter {
            file,
            total: self.total.clone(),
            pending_evidence: self.pending_evidence.clone(),
            limit: self.limit,
            cancel: self.cancel.flag(),
            evidence,
        }
    }

    pub(crate) fn begin_evidence(&mut self, table: &str, new_file: &mut NewFile<'_>) -> Result<()> {
        if self.has(table) {
            return Ok(());
        }
        if self.format != BundleFormat::Csv {
            return self.begin(
                table,
                &serde_json::json!({(table): crate::results::record_schema()}),
                new_file,
            );
        }
        const HEADER: &[u8] = b"record_json\n";
        let (filename, budget) = self.table_file(true, new_file)?;
        self.charge_evidence_bytes(HEADER.len())?;
        let mut writer = BufWriter::with_capacity(128 * 1024, budget);
        writer
            .write_all(HEADER)
            .map_err(|e| writer_error(e.to_string()))?;
        self.tables.insert(
            table.to_owned(),
            TableFile {
                writer: TableWriter::Evidence(writer),
                columns: vec!["record_json".into()],
                filename,
            },
        );
        Ok(())
    }

    /// Charge each evidence row in line order, even when several rows will
    /// share a write. Chunk size cannot change when the byte limit is checked.
    pub(crate) fn charge_evidence_bytes(&self, bytes: usize) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        if bytes
            > self
                .limit
                .saturating_sub(self.total.load(Ordering::Relaxed))
                .saturating_sub(self.pending_evidence.load(Ordering::Relaxed))
        {
            return Err(writer_error("RESOURCE_LIMIT".into()));
        }
        self.pending_evidence.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }

    /// Append complete, already quoted single-cell CSV rows that were charged
    /// to the output budget when the caller accepted them.
    pub(crate) fn evidence_rows(&mut self, table: &str, rows: &[u8]) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Evidence(writer)) =
            self.tables.get_mut(table).map(|file| &mut file.writer)
        else {
            return Err(fail(
                "INVALID_SCHEMA",
                format!("evidence table {table} has not begun"),
            ));
        };
        writer
            .write_all(rows)
            .map_err(|e| writer_error(e.to_string()))
    }

    /// The columns of a table that has begun.
    pub(crate) fn columns(&self, table: &str) -> Option<&[String]> {
        self.tables.get(table).and_then(|file| match file.writer {
            TableWriter::Csv(_) => Some(file.columns.as_slice()),
            _ => None,
        })
    }
    /// Bytes that the tables can certainly still take. Those that wait in a buffer do not
    /// count toward the limit yet.
    pub(crate) fn room(&self) -> usize {
        self.limit
            .saturating_sub(self.total.load(Ordering::Relaxed))
            .saturating_sub(self.pending_evidence.load(Ordering::Relaxed))
            .saturating_sub(self.tables.len() * BLOCK_BYTES)
    }
    /// Append rows, already the text of whole CSV lines, to a begun table.
    pub(crate) fn lines(&mut self, table: &str, lines: &[u8]) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let Some(TableWriter::Csv(writer)) =
            self.tables.get_mut(table).map(|file| &mut file.writer)
        else {
            return Err(fail(
                "INVALID_SCHEMA",
                format!("CSV table {table} has not begun"),
            ));
        };
        writer.push(lines)
    }
    /// Append one row to a table that has begun.
    pub(crate) fn row(&mut self, table: &str, row: &BTreeMap<String, Value>) -> Result<()> {
        if self.cancel.flag().load(Ordering::Acquire) {
            return Err(fail("CANCELLED", "cancelled writing CSV"));
        }
        let file = self
            .tables
            .get_mut(table)
            .ok_or_else(|| fail("INVALID_SCHEMA", format!("table {table} has not begun")))?;
        if row.len() != file.columns.len()
            || file.columns.iter().any(|column| !row.contains_key(column))
        {
            return Err(fail(
                "INVALID_SCHEMA",
                "output row does not match declared columns",
            ));
        }
        if let TableWriter::Columnar(writer) = &mut file.writer {
            return writer.row(&file.columns, row);
        }
        let TableWriter::Csv(writer) = &mut file.writer else {
            return Err(fail("INVALID_SCHEMA", "expected a CSV output table"));
        };
        let mut line = Vec::new();
        push_line(&mut line, &file.columns, |to, column| {
            push_csv_value(to, &row[column]);
        });
        writer.push(&line)
    }
    /// Write one of the bundle's JSON files, within the same byte budget.
    pub(crate) fn write_json(&self, file: File, value: &impl serde::Serialize) -> Result<()> {
        write_json_file(self.budget(file, false), value)
    }
    /// Flush each table and `rename` it from its temporary name to its published one.
    /// Returns the published name of each table.
    pub(crate) fn finish(
        &mut self,
        rename: &mut dyn FnMut(&str, &str) -> Result<()>,
    ) -> Result<BTreeMap<String, String>> {
        // Files are named by table order, as a bundle written all at once names them.
        let mut locations = BTreeMap::new();
        for (index, (table, file)) in std::mem::take(&mut self.tables).into_iter().enumerate() {
            match file.writer {
                TableWriter::Columnar(writer) => writer.finish(),
                TableWriter::Csv(mut writer) => writer.flush(),
                TableWriter::Evidence(mut writer) => {
                    writer.flush().map_err(|e| writer_error(e.to_string()))
                }
            }?;
            let published = format!("table-{index}.{}", self.format.extension());
            rename(&file.filename, &published)?;
            locations.insert(table, published);
        }
        Ok(locations)
    }
    /// What `schema.json` holds: the type `schema`, and how and where each table is written.
    pub(crate) fn companion(
        &self,
        schema: &serde_json::Value,
        locations: &BTreeMap<String, String>,
    ) -> serde_json::Value {
        if self.format == BundleFormat::Csv {
            serde_json::json!({"tables":schema,"csv":{"encoding":"UTF-8","delimiter":",","quoting":"RFC4180","record_ending":"LF","header_rows":1,"null":"\\N","non_null_backslash_prefix":"double first backslash","files":locations}})
        } else {
            serde_json::json!({"tables":schema,"columnar":{"format":self.format,"files":locations}})
        }
    }
}

/// Append one CSV line, with a field for each of `columns` that `push` adds.
pub(crate) fn push_line<T>(
    to: &mut Vec<u8>,
    columns: impl IntoIterator<Item = T>,
    mut push: impl FnMut(&mut Vec<u8>, T),
) {
    for (nth, column) in columns.into_iter().enumerate() {
        if nth > 0 {
            to.push(b',');
        }
        push(to, column);
    }
    to.push(b'\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};
    use std::sync::{Barrier, atomic::AtomicBool};

    #[test]
    fn lines_count_the_same_however_many_arrive_together() {
        let text: Vec<u8> = (0..40_000u32).map(|nth| (nth % 251) as u8).collect();
        for together in [1, 7, 100, 8191, 8192, 8193, 16_384, 20_000, 40_000] {
            let cancel = AtomicBool::new(false);
            let tables = StagedTables::new(text.len(), &cancel);
            let mut file = tempfile::tempfile().unwrap();
            let mut lines = Lines::new(tables.budget(file.try_clone().unwrap(), false));
            let mut pushed = 0;
            for part in text.chunks(together) {
                lines.push(part).unwrap();
                pushed += part.len();
                // The last block waits until something follows it.
                let counted = (pushed - 1) / BLOCK_BYTES * BLOCK_BYTES;
                assert_eq!(tables.bytes(), counted, "{together}");
            }
            lines.flush().unwrap();
            assert_eq!(tables.bytes(), text.len());
            file.rewind().unwrap();
            let mut written = Vec::new();
            file.read_to_end(&mut written).unwrap();
            assert!(written == text, "{together}");
            // Nothing more fits.
            lines.push(b"x").unwrap();
            assert_eq!(lines.flush().unwrap_err().code, "RESOURCE_LIMIT");
        }
    }

    #[test]
    fn evidence_charged_from_two_threads_is_all_counted() {
        const CHARGES: usize = 200_000;
        let pending = Arc::new(AtomicUsize::new(0));
        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            for bytes in [3, 5] {
                let (pending, start) = (pending.clone(), &start);
                scope.spawn(move || {
                    // A caller's cancellation may stay on one thread, so each thread
                    // has its own tables over the shared count.
                    let cancel = AtomicBool::new(false);
                    let mut tables = StagedTables::new(usize::MAX, &cancel);
                    tables.pending_evidence = pending;
                    start.wait();
                    for _ in 0..CHARGES {
                        tables.charge_evidence_bytes(bytes).unwrap();
                    }
                });
            }
        });
        assert_eq!(pending.load(Ordering::Relaxed), 1_600_000);
    }
}
