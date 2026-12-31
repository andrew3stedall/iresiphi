//! Make the table of a source from the parts that several threads read, or say what is wrong
//! first with its files.
use super::pieces::Failure;
use super::takes::boxed;
use super::{Done, Layout, Outcomes, ReadOf, Reading, lock};
use crate::adapters::{
    FileRead, LabelsRead, SourceRead, TablesRead,
    bindings::{adapter_capabilities, check_supplied, declared_format, in_file},
    budgets::limit,
    leave_out::LEAVE_OUT,
    loading::{Load, Outcome},
    micros,
    pdf_settings::{PdfMode, pdf_settings},
    schemas::UnreadNames,
    tag_source,
    values::projected_names,
};
use crate::columns::{
    Column, FilePlaces, FileReference, Filling, NOWHERE, Part, Places, Steps, Table, apart,
};
use crate::held::{ColumnRows, HeldRows};
use crate::model::*;
use crate::parallel::Crew;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A column of a source, or where its records are, as the threads read it in parts.
enum Unjoined {
    Places(Vec<Vec<FilePlaces>>),
    Column(usize, Vec<Filling>),
}

enum Joined {
    Places(Places),
    Column(Column),
}

impl<'a, 'r> Reading<'a, 'r> {
    /// Make a table for each source from what the threads read.
    pub(super) fn join(&'a self, crew: &Crew<'a>, read: Vec<Done>, done: &'a Outcomes) {
        let mut files = Vec::with_capacity(self.group.files.len());
        let mut failures = BTreeMap::new();
        let mut of_source: Vec<Vec<Part>> = self.group.sources.iter().map(|_| vec![]).collect();
        for one in read {
            files.extend(one.files);
            failures = one.failures;
            for parts in one.parts {
                for (all, part) in of_source.iter_mut().zip(parts) {
                    all.push(part);
                }
            }
        }
        let files = Arc::new(files);
        for (at, parts) in of_source.into_iter().enumerate() {
            let files = Arc::clone(&files);
            let (columns, places) = apart(parts);
            let mut rows = vec![0; files.len()];
            for part in places.iter().flatten() {
                rows[part.file] += part.rows;
            }
            let failure = failures.remove(&at);
            let failure = failure.map(|failure| (files.len() - 1, failure));
            let mut failure = self.beyond_rows(at, &rows, failure);
            let count = rows.iter().sum::<usize>();
            let is_alone = count == 0 || count >= NOWHERE as usize;
            if let Some((_, failure)) = failure.take_if(|_| is_alone) {
                self.fail(at, None, (files.len() - 1, failure), &files, done);
                continue;
            }
            // The position of the first record of each file.
            let starts = rows.into_iter().scan(0, |start, rows| {
                *start += rows as u32;
                Some(*start - rows as u32)
            });
            let starts: Arc<Vec<u32>> = Arc::new(starts.collect());
            let absent = self.absent(at, count, &columns);
            let columns = columns.into_iter().enumerate();
            let columns = columns.map(|(field, parts)| Unjoined::Column(field, parts));
            let all = std::iter::once(Unjoined::Places(places)).chain(columns);
            let (read, firsts) = (Arc::clone(&files), Arc::clone(&starts));
            let join = move |one| match one {
                Unjoined::Places(parts) => {
                    let references = self.references(at, &read);
                    Joined::Places(Places::new(self.steps(at), references, parts))
                }
                Unjoined::Column(field, parts) => {
                    let cells = read.iter().zip(&*firsts).filter_map(|(file, start)| {
                        // Nothing is known of them in a workbook that cannot be read.
                        let columns = &file.workbook.as_ref()?.columns;
                        Some((*start, columns.get(field)?.clone()))
                    });
                    Joined::Column(Column::join(parts, cells.collect()))
                }
            };
            crew.each(all.collect(), join, move |crew, joined| {
                let (mut columns, mut places) = (Vec::with_capacity(joined.len()), None);
                for one in joined {
                    match one {
                        Joined::Places(of) => places = Some(of),
                        Joined::Column(column) => columns.push(column),
                    }
                }
                let places = places.expect("places are joined like a column");
                let names = projected_names(self.group.sources[at].0);
                let table = Table::new(names, columns, places.rows(), places);
                match failure {
                    Some((file, failure)) => {
                        let table = Some((&table, starts[file] as usize));
                        self.fail(at, table, (file, failure), &files, done);
                    }
                    None => self.check(crew, at, (Arc::new(table), absent), files, done),
                }
            });
        }
    }

    /// What is wrong first with source `at`, whose files have so many `rows`: that there are
    /// more than a source may have, or `failure`, which is that of the last file.
    fn beyond_rows(
        &self,
        at: usize,
        rows: &[usize],
        failure: Option<(usize, Failure)>,
    ) -> Option<(usize, Failure)> {
        let most = self.reader.row_limit(self.group.sources[at].0);
        // The position of a record has to fit in 32 bits, with one to spare for none.
        let (most, what) = match most <= NOWHERE as usize {
            true => (most, "source row count"),
            false => (NOWHERE as usize, "more than 4294967294 records"),
        };
        let mut all = 0;
        for (file, rows) in rows.iter().enumerate() {
            let failure = failure.as_ref().filter(|(failed, _)| *failed == file);
            all += failure.map_or(*rows, |(_, failure)| failure.usable);
            if let Err(error) = limit(all <= most, what) {
                return Some((file, Failure::of(boxed(error))));
            }
        }
        failure
    }

    /// Say what is wrong with a file of source `at`. `table` has the records up to that, and
    /// the position of the first one of the file.
    fn fail(
        &self,
        at: usize,
        table: Option<(&Table, usize)>,
        (file, failure): (usize, Failure),
        files: &[ReadOf],
        done: &Outcomes,
    ) {
        let (source, binding) = self.group.sources[at];
        let held = table.map_or(0, |(table, _)| table.held_bytes());
        if held > self.reader.policy.limits.retained_bytes {
            // With fewer threads, what is wrong may not have been reached for lack of room.
            lock(done).insert(source.id.clone(), self.without_room(source));
            return;
        }
        let error = match (failure.stop, table) {
            (Some(error), _) => *error,
            (None, Some((table, first))) => {
                let place = |row| table.places().reference(first + row);
                let failures = failure.failures.placed(place);
                let failed = failures.finish(self.reader.policy);
                failed.expect_err("something is wrong with the file")
            }
            (None, None) => unreachable!("a record that failed is in the table"),
        };
        let error = tag_source(in_file(error, &binding.path, file + 1), &source.id);
        let outcome = Outcome {
            files: self.uses(at, &files[..=file]),
            held,
            load: Err(error),
            panic: failure.panic,
        };
        lock(done).insert(source.id.clone(), outcome);
    }

    /// How the records of a source are located in its documents.
    fn steps(&self, at: usize) -> Steps {
        let is_signed = self.group.adapter == Adapter::Sqlite;
        // The number of a record is that of its line, or of its row in the sheet.
        let (before, header) = match &self.group.layout {
            Layout::Csv(dialect, _) => {
                let row = dialect.as_ref().map_or(0, |dialect| dialect.header_row);
                ("record:".to_owned(), row as u64)
            }
            // Each row has a number of its own, and each file says which sheet it is in.
            Layout::Sheet(_) => (String::new(), 0),
            Layout::Arrays => ("record:".to_owned(), 0),
            // Each record of a table has a number of its own.
            Layout::Tables => ("rowid:".to_owned(), 0),
            // Each page numbers its words, lines and blocks itself.
            Layout::Pdf => {
                // A binding that says something wrong has no records.
                let settings = pdf_settings(self.group.sources[at].1);
                let mode = settings.map_or(PdfMode::Words, |settings| settings.mode);
                let table = (mode == PdfMode::Table).then(|| " table:".to_owned());
                let page = std::iter::once("page:".to_owned());
                let before = page.chain(table).chain([mode.step().to_owned()]);
                return Steps {
                    before: before.collect(),
                    first: 1,
                    is_signed: false,
                };
            }
            Layout::Json(_) => return self.steps_of_documents(at),
        };
        Steps {
            before: vec![before],
            first: header + 1,
            is_signed,
        }
    }

    fn steps_of_documents(&self, at: usize) -> Steps {
        let projection = &self.group.projected[at].projection;
        let Some(array) = &projection.array else {
            return Steps::default();
        };
        let lines = self.group.adapter == Adapter::Ndjson;
        let first = match lines {
            true => "line:".to_owned(),
            false => format!("{array}/"),
        };
        let each = projection.each.iter().map(|step| format!("{}/", step.path));
        Steps {
            before: std::iter::once(first).chain(each).collect(),
            first: lines.into(),
            is_signed: false,
        }
    }

    /// What the references of the records of each file start from.
    fn references(&self, at: usize, files: &[ReadOf]) -> Vec<FileReference> {
        let (source, binding) = self.group.sources[at];
        let id: Arc<str> = source.id.as_str().into();
        let unknown: Arc<str> = "".into();
        let references = (1..).zip(files).map(|(number, file)| {
            let mut location = SourceReference::start_in_file(&binding.path, number);
            if let Some(workbook) = &file.workbook {
                location += &format!("{}!", workbook.sheet);
            }
            let reference = SourceReference {
                source: Arc::clone(&id),
                binding: Arc::clone(&self.group.identities[at]),
                fingerprint: Arc::clone(&unknown),
                location,
            };
            let formulas = file.workbook.as_ref();
            let formulas = formulas.and_then(|workbook| workbook.formulas.clone());
            FileReference::new(reference, &file.fingerprint).with_formulas(formulas)
        });
        references.collect()
    }

    /// The first nullable field that none of the `count` records of JSON source `at` had.
    fn absent(&self, at: usize, count: usize, columns: &[Vec<Filling>]) -> Option<Error> {
        let (source, binding) = self.group.sources[at];
        if count == 0 || !self.group.adapter.reads_json() {
            return None;
        }
        let supplied = |field: usize| columns[field].iter().any(|filling| filling.supplied);
        check_supplied(source, binding, supplied).err()
    }

    /// What the run keeps of a source that is read and checked.
    pub(super) fn load(
        &self,
        at: usize,
        (table, absent): (Arc<Table>, Option<Error>),
        files: &[ReadOf],
    ) -> Result<Load> {
        let (source, binding) = self.group.sources[at];
        let mut rows = vec![0; files.len()];
        table.places().count_files(&mut rows);
        let says = binding.settings.contains_key(LEAVE_OUT);
        let left_out = table.places().left_out();
        let reads = files.iter().zip(rows).zip(left_out);
        let reads = reads.map(|((file, rows), left_out)| FileRead {
            fingerprint: String::new(),
            bytes_read: file.size,
            rows,
            left_out: says.then_some(*left_out),
        });
        let mut reads: Vec<_> = reads.collect();
        let document = self.group.shares_document();
        for (read, owner) in reads.iter_mut().zip(&self.group.owners) {
            if document && owner.is_some_and(|owner| owner != source.id) {
                read.bytes_read = 0;
            }
        }
        // Threads timed their files at the same time: share out the time that passed. The
        // sources of a group had their files read at once, so only one of them says so.
        let access: u64 = files.iter().map(|file| file.access_us).sum();
        let parse: u64 = files.iter().map(|file| file.parse_us).sum();
        let wall = micros(self.started);
        let access_us = match at {
            0 => {
                (u128::from(wall) * u128::from(access) / u128::from((access + parse).max(1))) as u64
            }
            _ => 0,
        };
        let objects: Vec<_> = (1..).zip(files).filter_map(|(number, file)| {
            file.object_version.as_ref().map(|version| {
                serde_json::json!({"file": number, "etag": version["etag"], "version": version["version"]})
            })
        }).collect();
        let mut columns = files
            .iter()
            .filter_map(|file| {
                file.workbook
                    .as_ref()
                    .map(|workbook| &workbook.unread_columns)
                    .or_else(|| file.unread_columns.get(at))
            })
            .peekable();
        let unread_columns = columns.peek().is_some().then(|| {
            let mut names = UnreadNames::default();
            for columns in columns {
                names.merge(columns);
            }
            names.report(self.reader.policy.diagnostic_values)
        });
        let read = SourceRead {
            adapter: binding.adapter,
            capabilities: adapter_capabilities(binding.adapter, document),
            binding: self.group.identities[at].to_string(),
            formats: declared_format(source, binding).map_err(|e| tag_source(e, &source.id))?,
            fingerprint: String::new(),
            bytes_read: reads.iter().map(|file| file.bytes_read).sum(),
            shared_read: self.reader.shared_with(source, binding, document),
            rows: files[0].counts.get(at).copied().unwrap_or(table.len()),
            unread_columns,
            tables: files
                .iter()
                .filter_map(|file| file.tables)
                .reduce(TablesRead::and),
            labels: files
                .iter()
                .filter_map(|file| file.labels.clone())
                .reduce(LabelsRead::and),
            left_out: says.then(|| left_out.iter().sum()),
            files: if reads.len() > 1 { reads } else { Vec::new() },
            scanned_rows: None,
            placement: None,
            access_us,
            parse_us: wall - access_us,
            remote: (!objects.is_empty()).then(|| serde_json::json!({"objects": objects})),
        };
        Ok(Load {
            absent,
            rows: HeldRows::Columns(ColumnRows::new(table)),
            read,
            late: files.iter().map(|file| file.fingerprint.clone()).collect(),
        })
    }
}
