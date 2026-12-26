//! Make the table of a source from the parts that several threads read.
use super::{Done, GiveUp, Layout, Loads, Read, ReadOf, Reading};
use crate::adapters::{
    FileRead, SourceRead,
    bindings::{adapter_capabilities, declared_format},
    budgets::Used,
    leave_out::LEAVE_OUT,
    loading::Load,
    micros,
    values::projected_names,
};
use crate::columns::{
    Column, FilePlaces, FileReference, Filling, Part, Places, Steps, Table, apart,
};
use crate::held::{ColumnRows, HeldRows};
use crate::model::*;
use crate::parallel::Crew;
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
    pub(super) fn join(&'a self, crew: &Crew<'a>, read: Vec<Done>, done: &'a Loads) {
        let mut files = Vec::with_capacity(self.group.files.len());
        let mut of_source: Vec<Vec<Part>> = self.group.sources.iter().map(|_| vec![]).collect();
        for one in read {
            files.extend(one.files);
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
            // The position of the first record of each file.
            let mut rows = vec![0; files.len()];
            for part in places.iter().flatten() {
                rows[part.file] += part.rows as u32;
            }
            let starts = rows.into_iter().scan(0, |start, rows| {
                *start += rows;
                Some(*start - rows)
            });
            let starts: Arc<Vec<u32>> = Arc::new(starts.collect());
            let columns = columns.into_iter().enumerate();
            let columns = columns.map(|(field, parts)| Unjoined::Column(field, parts));
            let all = std::iter::once(Unjoined::Places(places)).chain(columns);
            let read = Arc::clone(&files);
            let join = move |one| match one {
                Unjoined::Places(parts) => {
                    let references = self.references(at, &read);
                    Joined::Places(Places::new(self.steps(at), references, parts))
                }
                Unjoined::Column(field, parts) => {
                    let cells = read.iter().zip(&*starts).filter_map(|(file, start)| {
                        let columns = &file.workbook.as_ref()?.columns;
                        Some((*start, columns[field].clone()))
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
                self.check(crew, at, Arc::new(table), files, done);
            });
        }
    }

    /// How the records of a source are located in its documents.
    fn steps(&self, at: usize) -> Steps {
        // The number of a record is that of its line, or of its row in the sheet.
        let (before, header) = match &self.group.layout {
            Layout::Csv(dialect) => ("record:".to_owned(), dialect.header_row as u64),
            // Each row has a number of its own, and each file says which sheet it is in.
            Layout::Sheet(_) => (String::new(), 0),
            Layout::Arrays => ("record:".to_owned(), 0),
            // Each record of a table has a number of its own.
            Layout::Tables => ("rowid:".to_owned(), 0),
            Layout::Json => return self.steps_of_documents(at),
        };
        Steps {
            before: vec![before],
            first: header + 1,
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

    /// What the run keeps of a source that is read and checked.
    pub(super) fn load(
        &self,
        at: usize,
        table: Arc<Table>,
        files: &[ReadOf],
        used: Used,
    ) -> Read<Load> {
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
        let read = SourceRead {
            adapter: binding.adapter,
            capabilities: adapter_capabilities(binding.adapter, document),
            binding: self.group.identities[at].to_string(),
            formats: declared_format(source, binding).map_err(|_| GiveUp)?,
            fingerprint: String::new(),
            bytes_read: reads.iter().map(|file| file.bytes_read).sum(),
            shared_read: self.reader.shared_with(source, binding, document),
            rows: table.len(),
            left_out: says.then(|| left_out.iter().sum()),
            files: if reads.len() > 1 { reads } else { Vec::new() },
            scanned_rows: None,
            placement: None,
            access_us,
            parse_us: wall - access_us,
            remote: (!objects.is_empty()).then(|| serde_json::json!({"objects": objects})),
        };
        Ok(Load {
            rows: HeldRows::Columns(ColumnRows::new(table)),
            read,
            late: files.iter().map(|file| file.fingerprint.clone()).collect(),
            used,
        })
    }
}
