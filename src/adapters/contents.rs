//! Say what a file holds before there is a recipe for it: the tables in it, their columns,
//! the types that read each column, and whether a proposed key is unique.
//!
//! The file is read as its binding says, by the readers that a run uses. Nothing is
//! decided for the caller. Where several formats fit, or a row looks like a total, the
//! report says so. Values are only in it where the policy allows `diagnostic_values`.
use super::{
    bindings::{check_settings, in_file},
    budgets::limit,
    check_cancel,
    cloud_auth::is_cloud_uri_str,
    contents_pages::{Pages, PdfLayout, PdfPages, Proposals, ProposedLabel},
    contents_table::{KeyColumn, Note, Table, TableContents, finish, rows},
    csv::{CsvRecords, is_left_out, text_of},
    csv_settings::CsvDialect,
    encodings::to_utf8,
    err,
    files::read_bytes,
    json::{DUPLICATE, Key, json_preflight, json_root},
    leave_out::LeaveOut,
    ndjson::json_document,
    readings::{Cell, Declared, PLACES, Stored},
    sqlite,
    xlsx::{SheetTexts, xlsx_reader_error},
    xlsx_package::xlsx_preflight,
    xlsx_place::{Place, RANGE, SHEET, Wanted, range_names, worksheets},
    xlsx_values::{excel_date, xlsx_observed},
};
use crate::model::*;
use calamine::{Data, Xlsx};
use serde::de::{self, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// What the file of a binding holds, or several files that are read as one source.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Contents {
    pub adapter: Adapter,
    pub files: usize,
    /// What the pages are. Only for PDF files, whose records are in the one table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<PdfPages>,
    /// Texts that can be labels with values, in the order of their first places. Only for PDF
    /// files that are read as documents, and only the first 1,000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<ProposedLabel>>,
    /// The bounding boxes of a PDF when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<PdfLayout>,
    pub tables: Vec<TableContents>,
}

/// What the file that `binding` names holds. A workbook or database without a `sheet` or
/// `table` in its settings is read whole. `key` names columns that may tell the rows of a
/// table apart, and can be empty.
///
/// In a JSON file a column of a surrounding record is named by its pointer from the
/// document with `*` for each element, as `/invoices/*/id`.
pub fn inspect(binding: &Binding, key: &[String], policy: &Policy) -> Result<Contents> {
    inspect_with_cancel(binding, key, policy, &AtomicBool::new(false))
}

/// [`inspect`] that stops with `CANCELLED` once `cancel` is set.
pub fn inspect_with_cancel(
    binding: &Binding,
    key: &[String],
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Contents> {
    inspect_with_layout(binding, key, policy, cancel, false)
}

/// Inspect a binding and optionally include the bounding boxes on its selected PDF pages.
pub fn inspect_with_layout(
    binding: &Binding,
    key: &[String],
    policy: &Policy,
    cancel: &AtomicBool,
    layout: bool,
) -> Result<Contents> {
    #[cfg(not(feature = "pdf"))]
    let _ = layout;
    let expanded = super::cloud_store::expand_binding(binding, policy, cancel)?;
    let binding = &expanded;
    check_settings(binding)?;
    if binding.adapter == Adapter::Snowflake {
        #[cfg(feature = "snowflake")]
        return snowflake_contents(binding, key, policy, cancel);
        #[cfg(not(feature = "snowflake"))]
        return Err(err(
            "UNSUPPORTED_CAPABILITY",
            "Snowflake requires the snowflake build feature",
        ));
    }
    let mut inspection = Inspection {
        binding,
        key,
        policy,
        cancel,
        declared: Declared::from_binding(binding)?,
        tables: Vec::new(),
        levels: HashMap::new(),
        file: 0,
        start: String::new(),
        pages: Pages::default(),
        labels: None,
        #[cfg(feature = "pdf")]
        layout: if layout && binding.adapter == Adapter::Pdf {
            let units = super::pdf_settings::pdf_settings(binding)?.units;
            Some(PdfLayout {
                units: units.as_str(),
                pages: Vec::new(),
            })
        } else {
            None
        },
    };
    if binding.adapter == Adapter::Postgres {
        inspection.file = 1;
        inspection.start = String::new();
        inspection.postgres()?;
        let tables = finish(inspection.tables, 1)?;
        if !key.is_empty() && tables.iter().all(|table| table.key.is_none()) {
            return Err(no_key(key, &tables));
        }
        return Ok(Contents {
            adapter: binding.adapter,
            files: 1,
            pages: None,
            labels: None,
            layout: None,
            tables,
        });
    }
    let (mut total, mut expanded) = (0, 0);
    for (number, path) in (1..).zip(binding.path.iter()) {
        inspection.file = number;
        inspection.start = SourceReference::start_in_file(&binding.path, number);
        let mut read = || read_bytes(path, policy, &mut total, cancel);
        let bytes = match (binding.adapter, path.path()) {
            (Adapter::Sqlite, Some(path)) if !path.to_str().is_some_and(is_cloud_uri_str) => {
                sqlite::read_settled(path, &policy.allowed_read_roots, read)
            }
            _ => read(),
        };
        bytes
            .and_then(|bytes| match binding.adapter {
                Adapter::Csv => inspection.csv(bytes),
                Adapter::Json | Adapter::Ndjson => inspection.json(bytes),
                Adapter::Xlsx => inspection.xlsx(&bytes, &mut expanded),
                Adapter::Sqlite => inspection.sqlite(bytes),
                Adapter::Pdf => inspection.pdf(bytes),
                Adapter::Postgres | Adapter::Snowflake => {
                    unreachable!("such bindings are handled before reading local files")
                }
                Adapter::Arrow | Adapter::Parquet => inspection.columnar(&bytes),
            })
            .map_err(|e| in_file(e, &binding.path, number))?;
    }
    inspection.missing_arrays();
    if binding.adapter == Adapter::Pdf && inspection.tables.is_empty() {
        let at = inspection.table(Vec::new(), TableContents::default())?;
        inspection.tables[at].note(no_pdf_table());
    }
    let pages = (binding.adapter == Adapter::Pdf).then(|| {
        let (pages, notes) = std::mem::take(&mut inspection.pages).finish();
        inspection.tables[0].found.notes.extend(notes);
        pages
    });
    let labels = inspection.labels.take().map(|labels| {
        let (labels, notes) = labels.finish(policy.diagnostic_values);
        inspection.tables[0].found.notes.extend(notes);
        labels
    });
    let files = binding.path.count();
    let tables = finish(inspection.tables, files)?;
    if !key.is_empty() && tables.iter().all(|table| table.key.is_none()) {
        return Err(no_key(key, &tables));
    }
    Ok(Contents {
        adapter: binding.adapter,
        files,
        pages,
        labels,
        #[cfg(feature = "pdf")]
        layout: inspection.layout,
        #[cfg(not(feature = "pdf"))]
        layout: None,
        tables,
    })
}

fn no_pdf_table() -> Note {
    Note {
            code: "NO_TABLE",
            message: "there is no table in what is read that is divided as the binding says".into(),
            remediation: "With the strategy lines, a table needs both level and upright lines between its cells. Set vertical_strategy and horizontal_strategy to text for one that has only space between them.".into(),
            places: Vec::new(),
    }
}

#[cfg(feature = "pdf")]
fn document_refused(error: Error) -> Note {
    Note {
        code: "DOCUMENT_REFUSED",
        message: format!("{}. A run refuses it", error.message),
        remediation: error.remediation.unwrap_or_default(),
        places: Vec::new(),
    }
}

/// The error for a key that no table has.
fn no_key(key: &[String], tables: &[TableContents]) -> Error {
    let names = |table: &TableContents| -> Vec<String> {
        table.columns.iter().map(|c| c.name.clone()).collect()
    };
    let error = match tables {
        [table] => {
            let known = names(table);
            let known: Vec<_> = known.iter().map(String::as_str).collect();
            let unknown = key.iter().find(|name| !known.contains(&name.as_str()));
            let unknown = unknown.unwrap_or(&key[0]);
            err(
                "UNKNOWN_COLUMN",
                format!(
                    "the key names {unknown}, which is not a column of the file; {}",
                    crate::validation::known_names(unknown, &known)
                ),
            )
        }
        _ => err(
            "UNKNOWN_COLUMN",
            format!(
                "no table of the file has every column of the key {}",
                key.join(", ")
            ),
        ),
    };
    error.with_remediation(
        "Name the columns of a key as the report does. In nested JSON, name a column of a surrounding record from the top of the document, such as \"/invoices/*/id\".",
    )
}

#[cfg(feature = "snowflake")]
fn snowflake_contents(
    binding: &Binding,
    key: &[String],
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Contents> {
    use super::{contents_table::ColumnContents, readings::Reading};
    use firn::SnowflakeType;

    let schema = super::snowflake::inspect_contents(binding, policy, cancel)?;
    let columns = schema
        .into_iter()
        .map(|column| {
            let types: &[Type] = match column.type_ {
                SnowflakeType::Boolean => &[Type::Boolean],
                SnowflakeType::Text => &[Type::String],
                SnowflakeType::Date => &[Type::Date],
                SnowflakeType::Fixed
                    if column.scale == Some(0)
                        && column.precision.is_some_and(|precision| precision <= 18) =>
                {
                    &[Type::Int64, Type::Decimal]
                }
                SnowflakeType::Fixed => &[Type::Decimal],
                _ => &[],
            };
            ColumnContents {
                name: column.name,
                reads_as: types
                    .iter()
                    .map(|data_type| Reading {
                        data_type: data_type.clone(),
                        settings: BTreeMap::new(),
                    })
                    .collect(),
                nearly: None,
                stored: BTreeMap::new(),
                blank: 0,
                distinct: 0,
                samples: None,
            }
        })
        .collect::<Vec<_>>();
    let tables = vec![TableContents {
        table: binding.settings["table"].as_str().map(str::to_owned),
        columns,
        notes: vec![Note {
            code: "SCHEMA_ONLY",
            message: "Snowflake inspection describes the table schema without scanning rows."
                .into(),
            remediation: String::new(),
            places: Vec::new(),
        }],
        ..TableContents::default()
    }];
    if key
        .iter()
        .any(|name| tables[0].columns.iter().all(|column| &column.name != name))
    {
        return Err(no_key(key, &tables));
    }
    Ok(Contents {
        adapter: binding.adapter,
        files: 1,
        pages: None,
        labels: None,
        layout: None,
        tables,
    })
}

/// The most tables of a report, so that a document with an array for each record cannot take all
/// memory.
const TABLES: usize = 1000;

/// What has been found of the files so far.
struct Inspection<'a> {
    binding: &'a Binding,
    key: &'a [String],
    policy: &'a Policy,
    cancel: &'a AtomicBool,
    declared: Declared,
    tables: Vec<Table>,
    /// The position in `tables` of each sheet, and of each JSON level by its arrays.
    levels: HashMap<Vec<String>, usize>,
    /// The file being read, counted from 1, and how a place in it starts.
    file: usize,
    start: String,
    pages: Pages,
    labels: Option<Proposals>,
    #[cfg(feature = "pdf")]
    layout: Option<PdfLayout>,
}

impl Inspection<'_> {
    /// The position of the table that `level` names, which `found` describes when new.
    fn table(&mut self, level: Vec<String>, found: TableContents) -> Result<usize> {
        if let Some(at) = self.levels.get(&level) {
            return Ok(*at);
        }
        let key = self
            .key
            .iter()
            .map(|name| vec![KeyColumn::Own(name.clone())]);
        let key = key.collect();
        self.add(level, found, key)
    }

    fn add(
        &mut self,
        level: Vec<String>,
        found: TableContents,
        key: Vec<Vec<KeyColumn>>,
    ) -> Result<usize> {
        let at = self.tables.len();
        limit(at < TABLES, "tables of a file")?;
        self.levels.insert(level, at);
        let adapter = self.binding.adapter;
        let table = Table::new(found, adapter, self.policy, self.key, key);
        self.tables.push(table);
        Ok(at)
    }

    /// Add a note on this file to the table at `at`, for the first few files that need it.
    fn note(&mut self, at: usize, mut note: Note) {
        let notes = &mut self.tables[at].found.notes;
        if notes.iter().filter(|other| other.code == note.code).count() < PLACES {
            let count = self.binding.path.count();
            if count > 1 {
                let file = format!("file {} of {count}: ", self.file);
                note.message.insert_str(0, &file);
            }
            notes.push(note);
        }
    }

    /// Add a table's column names. A name that is blank or repeated has no column of its
    /// own, so its place is None.
    fn columns<'n>(
        &mut self,
        at: usize,
        names: impl Iterator<Item = Option<&'n str>>,
    ) -> Result<Vec<Option<usize>>> {
        let mut seen = HashSet::new();
        let (mut columns, mut repeated) = (Vec::new(), 0);
        for name in names {
            columns.push(match name {
                Some(name) if seen.insert(name) => {
                    Some(self.tables[at].column(name, self.file, &self.declared)?)
                }
                Some(_) => {
                    repeated += 1;
                    None
                }
                None => None,
            });
        }
        if repeated > 0 {
            self.note(at, Note {
                code: "DUPLICATE_HEADER",
                message: match repeated {
                    1 => "a column name is the same as an earlier one".into(),
                    _ => format!("{repeated} column names are the same as an earlier one"),
                },
                remediation: "A run needs each name once. If these are not the column names, say which line they are on in the binding, such as header_row 4."
                    .into(),
                places: Vec::new(),
            });
        }
        Ok(columns)
    }

    #[cfg(not(feature = "pdf"))]
    fn pdf(&mut self, _: Arc<Vec<u8>>) -> Result<()> {
        unreachable!("the settings of a PDF are refused in this build")
    }

    #[cfg(feature = "pdf")]
    fn pdf(&mut self, bytes: Arc<Vec<u8>>) -> Result<()> {
        let settings = super::pdf_settings::pdf_settings(self.binding)?;
        match settings.mode {
            super::pdf_settings::PdfMode::Table => return self.pdf_tables(bytes, &settings),
            super::pdf_settings::PdfMode::Document => {
                return self.pdf_documents(bytes, &settings);
            }
            _ => {}
        }
        let at = self.table(Vec::new(), TableContents::default())?;
        // Also a file without a page has them.
        let (names, columns): (Vec<_>, Vec<_>) = settings.mode.columns().unzip();
        let places = self.columns(at, names.into_iter().map(Some))?;
        let limits = &self.policy.limits;
        // The recipe decides later which of these holds for the source.
        let most = limits.anchor_rows.max(limits.component_rows);
        let most = most.max(limits.lookup_rows);
        let bytes = bytes::Bytes::from(Arc::unwrap_or_clone(bytes));
        let (table, pages, layout) = (&mut self.tables[at], &mut self.pages, &mut self.layout);
        let has_values = self.policy.diagnostic_values;
        let (file, start) = (self.file, &self.start);
        super::by_column::look_at_pdf(bytes, file - 1, &settings, limits, self.cancel, |page| {
            let group = page.group();
            let number = group.first;
            page.layout(layout.as_mut(), has_values, limits, self.cancel)?;
            pages.add(group, &|| format!("{start}page:{number}"));
            page.records(&columns, |record, values| {
                limit(table.found.rows < most, "source row count")?;
                let cells = places.iter().zip(values).filter_map(|(place, text)| {
                    let stored = Stored::Text;
                    let cell = text.as_deref().map(|text| Cell { stored, text });
                    Some(((*place)?, cell))
                });
                let step = settings.mode.step();
                let place = || format!("{start}page:{number}{step}{record}");
                table.row(&cells.collect::<Vec<_>>(), &|_, _| None, &place);
                Ok(())
            })
        })
    }

    /// Report the documents of a PDF with the labels that the binding says something of, and
    /// propose others.
    #[cfg(feature = "pdf")]
    fn pdf_documents(
        &mut self,
        bytes: Arc<Vec<u8>>,
        settings: &super::pdf_settings::PdfSettings,
    ) -> Result<()> {
        use super::by_column::DocumentsSeen;
        let (limits, cancel) = (&self.policy.limits, self.cancel);
        let has_values = self.policy.diagnostic_values;
        let most = limits.anchor_rows.max(limits.component_rows);
        let most = most.max(limits.lookup_rows);
        let bytes = bytes::Bytes::from(Arc::unwrap_or_clone(bytes));
        let (file, start) = (self.file, self.start.clone());
        let at = self.table(Vec::new(), TableContents::default())?;
        let mut documents = DocumentsSeen::new(settings, file - 1, limits, cancel);
        let places = settings.mode.columns().map(|(name, _)| name);
        let names: Vec<_> = places.chain(documents.names()).map(Some).collect();
        let columns = self.columns(at, names.into_iter())?;
        let add = |inspection: &mut Self, seen| -> Result<()> {
            let (first, values): (usize, Vec<Option<String>>) = match seen {
                None => return Ok(()),
                Some(Ok(document)) => document,
                Some(Err(error)) => {
                    inspection.note(at, document_refused(error));
                    return Ok(());
                }
            };
            let table = &mut inspection.tables[at];
            limit(table.found.rows < most, "source row count")?;
            let cells = columns.iter().zip(&values).filter_map(|(column, text)| {
                let stored = Stored::Text;
                let cell = text.as_deref().map(|text| Cell { stored, text });
                Some(((*column)?, cell))
            });
            let place = || format!("{start}page:{} document:1", first + 1);
            table.row(&cells.collect::<Vec<_>>(), &|_, _| None, &place);
            Ok(())
        };
        super::by_column::look_at_pdf(bytes, file - 1, settings, limits, cancel, |page| {
            let group = page.group();
            let number = group.first;
            self.pages.add(group, &|| format!("{start}page:{number}"));
            if !settings.reads_page(number - 1) {
                return Ok(());
            }
            let proposals = self.labels.get_or_insert_default();
            let mut layout = page.layout(self.layout.as_mut(), has_values, limits, cancel)?;
            page.propose(has_values, proposals, limits, cancel, layout.as_deref_mut())?;
            let seen = documents.page(&page, layout)?;
            add(self, seen)
        })?;
        self.labels.get_or_insert_default();
        let last = documents.end()?;
        add(self, last)
    }

    /// Report the tables of a PDF, those with the same column names as one.
    #[cfg(feature = "pdf")]
    fn pdf_tables(
        &mut self,
        bytes: Arc<Vec<u8>>,
        settings: &super::pdf_settings::PdfSettings,
    ) -> Result<()> {
        use super::by_column::RowSeen;
        /// How many places of tables are listed.
        const DRAWN: usize = 1000;
        let (policy, cancel) = (self.policy, self.cancel);
        let limits = &policy.limits;
        let most = limits.anchor_rows.max(limits.component_rows);
        let most = most.max(limits.lookup_rows);
        let bytes = bytes::Bytes::from(Arc::unwrap_or_clone(bytes));
        let (file, start) = (self.file, self.start.clone());
        let own: Vec<_> = settings.mode.columns().map(|(name, _)| name).collect();
        let mut unlisted = 0;
        let mut refused = None;
        let mut report_layout = self.layout.take();
        let mut label_layout = report_layout
            .as_ref()
            .filter(|_| settings.documents.is_some())
            .map(|_| super::by_column::DocumentsSeen::new(settings, file - 1, limits, cancel));
        super::by_column::look_at_pdf(bytes, file - 1, settings, limits, cancel, |page| {
            let group = page.group();
            let number = group.first;
            self.pages.add(group, &|| format!("{start}page:{number}"));
            let mut layout = page.layout(
                report_layout.as_mut(),
                policy.diagnostic_values,
                limits,
                cancel,
            )?;
            if let (Some(labels), Some(layout)) = (&mut label_layout, layout.as_deref_mut()) {
                if let Some(Err(error)) = labels.page(&page, Some(layout))? {
                    refused = Some(error);
                }
                if labels.starts_another(&page) {
                    page.start_document();
                }
            }
            page.tables(limits, cancel, |seen| {
                if let Some(layout) = layout.as_deref_mut() {
                    seen.layout(layout, policy.diagnostic_values, cancel)?;
                }
                let names = seen.names();
                let level: Vec<_> = names
                    .iter()
                    .cloned()
                    .map(Option::unwrap_or_default)
                    .collect();
                if !self.levels.contains_key(&level) && self.tables.len() == TABLES {
                    unlisted += 1;
                    return Ok(());
                }
                let at = self.table(level, TableContents::default())?;
                let drawn = &mut self.tables[at].found.drawn;
                match drawn.len() < DRAWN {
                    true => drawn.push(seen.drawn()),
                    false => unlisted += 1,
                }
                let all = own.iter().map(|name| Some(*name));
                let columns = all.chain(names.iter().map(Option::as_deref));
                let columns = self.columns(at, columns)?;
                let is_said = self
                    .binding
                    .settings
                    .contains_key(super::leave_out::LEAVE_OUT);
                let table = &mut self.tables[at];
                let left_out = is_said.then(|| table.found.left_out.get_or_insert(0));
                let mut left_out = left_out.copied();
                let on_page = format!("{start}page:{number} table:{}", seen.number());
                // A table that goes on over several pages has the numbers of its first one.
                let (page, own) = seen.origin();
                let numbers = [file, page, own].map(|each| each.to_string());
                let notes = seen.rows(|row, seen| {
                    let (own, texts) = match seen {
                        RowSeen::Record(own, texts) => (own, texts),
                        RowSeen::LeftOut => {
                            left_out = left_out.map(|count| count + 1);
                            return Ok(());
                        }
                    };
                    limit(table.found.rows < most, "source row count")?;
                    let own = own.to_string();
                    let places = numbers.iter().chain([&own]).map(|text| Some(text.as_str()));
                    let cells = columns.iter().zip(places.chain(texts));
                    let cells = cells.filter_map(|(column, text)| {
                        let stored = Stored::Text;
                        Some(((*column)?, text.map(|text| Cell { stored, text })))
                    });
                    let cells: Vec<_> = cells.collect();
                    let place = || format!("{on_page} row:{row}");
                    table.row(&cells, &|_, _| None, &place);
                    table.watch_for_total(&cells, &place);
                    Ok(())
                })?;
                table.found.left_out = left_out;
                for (mut note, row) in notes {
                    let place = format!("{on_page} row:{}", row + 1);
                    let notes = &mut self.tables[at].found.notes;
                    match notes.iter_mut().find(|other| other.code == note.code) {
                        Some(other) if other.places.len() < PLACES => other.places.push(place),
                        Some(_) => {}
                        None => {
                            note.places.push(place);
                            notes.push(note);
                        }
                    }
                }
                Ok(())
            })
        })?;
        self.layout = report_layout;
        if let Some(labels) = &mut label_layout
            && let Some(Err(error)) = labels.end()?
        {
            refused = Some(error);
        }
        if let Some(error) = refused {
            let at = if self.tables.is_empty() {
                // Keep the normal no-table report so both reasons are visible.
                let at = self.table(Vec::new(), TableContents::default())?;
                self.note(at, no_pdf_table());
                at
            } else {
                0
            };
            self.note(at, document_refused(error));
        }
        if unlisted > 0 {
            self.note(0, Note {
                code: "TABLES_NOT_LISTED",
                message: format!("{unlisted} more tables are not listed"),
                remediation: "Look at some of the pages with pages, or at one table of each with table_index.".into(),
                places: Vec::new(),
            });
        }
        use super::label_settings::{LABELS, STARTS_AT};
        let has = |key: &str| self.binding.settings.contains_key(key);
        if !self.tables.is_empty() && self.layout.is_none() && (has(LABELS) || has(STARTS_AT)) {
            self.note(0, Note {
                code: "LABELS_NOT_SHOWN",
                message: "the labels that the binding names are not looked at here".into(),
                remediation: "Give inspect a binding with mode document to see the labels and their values.".into(),
                places: Vec::new(),
            });
        }
        Ok(())
    }

    fn csv(&mut self, bytes: Arc<Vec<u8>>) -> Result<()> {
        let dialect = CsvDialect::from_binding(self.binding)?;
        let text = to_utf8(
            self.binding,
            Arc::unwrap_or_clone(bytes),
            self.policy,
            self.cancel,
        )?;
        // Without its mark, so that a place in the text is one that a reader starts from.
        let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&text);
        let field_bytes = self.policy.limits.field_bytes;
        let reader = |from: usize| {
            let mut reader = CsvRecords::new(text, &dialect, field_bytes, self.cancel);
            reader.pos = from;
            reader
        };
        let mut records = reader(0);
        let headers = records.header_record()?;
        let width = headers.len();
        let at = self.table(Vec::new(), TableContents::default())?;
        let columns = self.columns(at, headers.iter().map(|h| Some(h.as_ref())))?;
        let left_out = dialect
            .leave_out
            .locate(|name| headers.iter().position(|h| h == name))?;
        let mut uneven = Uneven::default();
        let mut number = dialect.header_row;
        while let Some(record) = records.next_record()? {
            check_cancel(self.cancel)?;
            number += 1;
            if is_left_out(&left_out, &record, width) {
                continue;
            }
            let place = || format!("{}record:{number}", self.start);
            *uneven.widths.entry(record.len()).or_default() += 1;
            if record.len() != width {
                uneven.saw(record.len() == 1 && record[0].is_empty(), &place);
                continue;
            }
            let missing = |cell: &str| cell.is_empty() || dialect.nulls.iter().any(|n| n == cell);
            let cells: Vec<_> = columns
                .iter()
                .zip(&record)
                .filter_map(|(column, cell)| {
                    let text = text_of(cell);
                    let stored = Stored::Text;
                    Some((
                        (*column)?,
                        (!missing(cell)).then_some(Cell { stored, text }),
                    ))
                })
                .collect();
            let table = &mut self.tables[at];
            table.row(&cells, &|_, _| None, &place);
            table.watch_for_total(&cells, &place);
        }
        let left_out = left_out.found();
        let table = &mut self.tables[at];
        if self
            .binding
            .settings
            .contains_key(super::leave_out::LEAVE_OUT)
        {
            *table.found.left_out.get_or_insert(0) += left_out;
        }
        // One column of text that has another separator in it was not split.
        let other = [";", "\t", "|", ","].into_iter().find(|other| {
            width == 1 && other.as_bytes() != [dialect.delimiter] && headers[0].contains(*other)
        });
        if let Some(other) = other {
            self.note(
                at,
                Note {
                    code: "ONE_COLUMN",
                    message: format!("the column names are read as one, and hold {other:?}"),
                    remediation: format!(
                        "If that separates the columns, say so in the binding: delimiter {other:?}."
                    ),
                    places: Vec::new(),
                },
            );
        } else if let Some(line) = uneven.header_line(&headers, text, reader) {
            self.note(at, header_may_be(line, dialect.header_row, "line"));
        }
        for note in uneven.notes(width, &headers[0]) {
            self.note(at, note);
        }
        Ok(())
    }

    fn xlsx(&mut self, bytes: &[u8], expanded: &mut usize) -> Result<()> {
        let wanted = Wanted::from_binding(self.binding)?;
        let limits = &self.policy.limits;
        let preflight = xlsx_preflight(bytes, limits, expanded, self.cancel)?;
        let mut book: Xlsx<_> =
            calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(xlsx_reader_error)?;
        // One of each file of a source, whatever its sheet is called there.
        let mut places = Vec::new();
        let mut ranges = Vec::new();
        if wanted.is_open() {
            let whole = |name| Place::whole(name, wanted.header_row());
            places.extend(worksheets(&book).into_iter().map(whole));
            ranges = range_names(&mut book, bytes)?;
        } else {
            places.push(wanted.find(&mut book, bytes)?);
        }
        let epoch1904 = book.has_1904_epoch();
        for place in places {
            check_cancel(self.cancel)?;
            let name = place.sheet.clone();
            let mut texts = SheetTexts::new(limits, self.cancel);
            let cells = texts.cells(&mut book, &name)?;
            let formulas = match preflight.has_formulas {
                true => Some(texts.formulas(&mut book, &name)?),
                false => None,
            };
            let found = TableContents {
                sheet: Some(name.clone()),
                ranges: ranges
                    .iter()
                    .filter(|(sheet, _)| *sheet == name)
                    .map(|(_, range)| range.clone())
                    .collect(),
                ..TableContents::default()
            };
            let level = match wanted.is_open() {
                true => vec![name],
                false => Vec::new(),
            };
            let at = self.table(level, found)?;
            self.sheet(at, &place, &cells, formulas.as_ref(), epoch1904)?;
            if preflight.has_merges {
                let merged = book
                    .merge_cells_by_sheet_name(&place.sheet)
                    .map_err(xlsx_reader_error)?;
                let mut ranges = merged
                    .iter()
                    .filter(|area| {
                        area.end.0 > place.header_row
                            && area.start.0 <= place.last_row
                            && place.columns(area.end.1).end() >= &area.start.1
                            && !place.columns(area.end.1).is_empty()
                    })
                    .peekable();
                if ranges.peek().is_some() {
                    self.note(at, Note {
                        code: "MERGED_CELLS",
                        message: "Merged ranges reach below the heading row. Excel stores the value in the top-left cell of each range.".into(),
                        remediation: "Unmerge ranges and enter the intended value in each cell before reading the covered cells as records.".into(),
                        places: ranges.take(PLACES).map(|area| format!("{}!{}", place.sheet, super::xlsx::range_address(area))).collect(),
                    });
                }
            }
            if preflight.full_calc_on_load && formulas.is_some_and(|f| !f.is_empty()) {
                self.note(at, Note {
                    code: "FORMULA_CACHE_UNCERTAIN",
                    message: "the workbook asks to be recalculated when it is opened, so a run does not rely on the results of its formulas".into(),
                    remediation: "Open the workbook in Excel, save it, and read it again.".into(),
                    places: Vec::new(),
                });
            }
        }
        Ok(())
    }

    /// Read the cells at `place`.
    fn sheet(
        &mut self,
        at: usize,
        place: &Place,
        range: &calamine::Range<Data>,
        formulas: Option<&calamine::Range<String>>,
        epoch1904: bool,
    ) -> Result<()> {
        // A sheet with nothing in it.
        let (Some((_, end_col)), Some(end_row)) = (range.end(), place.end_row(range)) else {
            return Ok(());
        };
        let (name, header_row) = (place.sheet.as_str(), place.header_row);
        let first = *place.columns(end_col).start();
        let text = |row: u32, col: u32| match range.get_value((row, col)) {
            Some(Data::String(text)) => Some(text.as_str()),
            _ => None,
        };
        let names: Vec<_> = place
            .columns(end_col)
            .map(|col| text(header_row, col))
            .collect();
        let columns = self.columns(at, names.iter().copied())?;
        let leave_out = LeaveOut::from_binding(self.binding)?;
        // With every sheet read, a rule about the columns of one is not about the others.
        let one =
            self.binding.settings.contains_key(SHEET) || self.binding.settings.contains_key(RANGE);
        let has = |column: &str| names.contains(&Some(column));
        let left_out = match one || leave_out.columns().all(has) {
            true => Some(
                leave_out.locate(|column| names.iter().position(|name| *name == Some(column)))?,
            ),
            false => None,
        };
        let has_formula = |row: u32, col: u32| {
            let formula = formulas.and_then(|formulas| formulas.get_value((row, col)));
            formula.is_some_and(|formula| !formula.is_empty())
        };
        for row in header_row.saturating_add(1)..=end_row {
            check_cancel(self.cancel)?;
            let plain = |col: usize| match range.get_value((row, first + col as u32)) {
                _ if has_formula(row, first + col as u32) => None,
                Some(Data::String(text)) => Some(text.as_str()),
                None | Some(Data::Empty) => Some(""),
                Some(_) => None,
            };
            if left_out
                .as_ref()
                .is_some_and(|left_out| left_out.has(plain))
            {
                continue;
            }
            let texts: Vec<_> = place
                .columns(end_col)
                .map(|col| {
                    let data = range.get_value((row, col)).unwrap_or(&Data::Empty);
                    let no_result = matches!(data, Data::Empty) && has_formula(row, col);
                    match no_result {
                        true => Some((Stored::NoResult, Cow::Borrowed(""))),
                        false => sheet_cell(data, epoch1904),
                    }
                })
                .collect();
            let cells: Vec<_> = columns
                .iter()
                .zip(&texts)
                .filter_map(|(column, cell)| {
                    let cell = cell.as_ref().map(|(stored, text)| Cell {
                        stored: *stored,
                        text,
                    });
                    Some(((*column)?, cell))
                })
                .collect();
            let place = || format!("{}{name}!{}", self.start, row + 1);
            let table = &mut self.tables[at];
            table.row(&cells, &|_, _| None, &place);
            table.watch_for_total(&cells, &place);
        }
        let table = &mut self.tables[at];
        if let Some(left_out) = left_out
            && self
                .binding
                .settings
                .contains_key(super::leave_out::LEAVE_OUT)
        {
            *table.found.left_out.get_or_insert(0) += left_out.found();
        }
        // A heading is one cell above a wider table. Below it are the names.
        // How many names a row has, and how many it can have from the first of them on.
        let filled = |row: u32| {
            let mut columns = place.columns(end_col);
            columns.find(|col| text(row, *col).is_some())?;
            let more = columns.clone().filter(|col| text(row, *col).is_some());
            Some((more.count() + 1, columns.count() + 1))
        };
        let width = filled(header_row).map_or(0, |(width, _)| width);
        let wider = (header_row + 1..=end_row.min(header_row.saturating_add(HEADER_SEARCH)))
            .find(|row| filled(*row).is_some_and(|(width, all)| width > 1 && width == all));
        if width < 2
            && let Some(row) = wider
        {
            self.note(
                at,
                header_may_be(
                    (row - place.top) as usize + 1,
                    (header_row - place.top) as usize + 1,
                    "row",
                ),
            );
        }
        Ok(())
    }

    fn columnar(&mut self, bytes: &[u8]) -> Result<()> {
        use super::columnar::{format_column, open, stored};
        let limits = &self.policy.limits;
        let adapter = self.binding.adapter;
        let (schema, batches) = open(self.binding, bytes, None, false, limits, self.cancel)?;
        let at = self.table(Vec::new(), TableContents::default())?;
        let positions =
            self.columns(at, schema.fields().iter().map(|f| Some(f.name().as_str())))?;
        let table = &mut self.tables[at];
        let mut number = 0;
        for batch in batches {
            check_cancel(self.cancel)?;
            let batch = batch?;
            limit(
                batch.get_array_memory_size() <= limits.engine_bytes,
                "decoded columnar batch bytes",
            )?;
            let columns = batch
                .columns()
                .iter()
                .map(|array| {
                    let kind = stored(array.data_type());
                    let formatter = match kind {
                        Stored::Other | Stored::Blob | Stored::Real => None,
                        _ => Some(format_column(array.as_ref(), adapter)?),
                    };
                    Ok((kind, formatter, array.logical_nulls()))
                })
                .collect::<Result<Vec<_>>>()?;
            for row in 0..batch.num_rows() {
                check_cancel(self.cancel)?;
                number += 1;
                limit(number <= limits.lookup_rows, "source row count")?;
                let texts = columns
                    .iter()
                    .map(|(_, formatter, nulls)| {
                        if nulls.as_ref().is_some_and(|nulls| nulls.is_null(row)) {
                            return Ok(None);
                        }
                        let text = formatter.as_ref().map_or_else(
                            || Ok(String::new()),
                            |f| {
                                f.value(row)
                                    .try_to_string()
                                    .map_err(|_| super::columnar::invalid(adapter))
                            },
                        )?;
                        limit(text.len() <= limits.field_bytes, "columnar field bytes")?;
                        Ok(Some(text))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let cells = positions
                    .iter()
                    .zip(&columns)
                    .zip(&texts)
                    .filter_map(|((position, (stored, _, _)), text)| {
                        Some((
                            (*position)?,
                            text.as_deref().map(|text| Cell {
                                stored: *stored,
                                text,
                            }),
                        ))
                    })
                    .collect::<Vec<_>>();
                table.row(&cells, &|_, _| None, &|| {
                    format!("{}record:{number}", self.start)
                });
            }
        }
        Ok(())
    }

    fn sqlite(&mut self, image: Arc<Vec<u8>>) -> Result<()> {
        let conn = sqlite::open(&Arc::unwrap_or_clone(image).into(), &self.policy.limits)?;
        let wanted = self.binding.settings.get("table");
        let names = match wanted {
            None => sqlite::table_names(&conn)?,
            Some(name) => vec![
                name.as_str()
                    .ok_or_else(|| err("INVALID_BINDING", "a SQLite table must be a name"))?
                    .to_owned(),
            ],
        };
        for name in names {
            let columns = sqlite::column_names(&conn, &name)?;
            let found = TableContents {
                table: Some(name.clone()),
                ..TableContents::default()
            };
            let at = self.table(vec![name.clone()], found)?;
            let positions = self.columns(at, columns.iter().map(|name| Some(name.as_str())))?;
            let positions: Vec<_> = positions.into_iter().flatten().collect();
            let table = &mut self.tables[at];
            let limits = &self.policy.limits;
            sqlite::each_record(
                &conn,
                &name,
                &columns,
                limits,
                self.cancel,
                |rowid, cells| {
                    let cells: Vec<_> = positions
                        .iter()
                        .zip(cells)
                        .map(|(at, cell)| {
                            let cell = cell.as_ref().map(|(stored, text)| Cell {
                                stored: *stored,
                                text,
                            });
                            (*at, cell)
                        })
                        .collect();
                    table.row(&cells, &|_, _| None, &|| format!("rowid:{rowid}"));
                },
            )?;
        }
        Ok(())
    }

    fn postgres(&mut self) -> Result<()> {
        let inspected = super::postgres::inspect_contents(self.binding, self.policy, self.cancel)?;
        for pg_table in inspected {
            let found = TableContents {
                table: Some(pg_table.name.clone()),
                ..TableContents::default()
            };
            let at = self.table(vec![pg_table.name], found)?;
            let positions = self.columns(
                at,
                pg_table.columns.iter().map(|(name, _)| Some(name.as_str())),
            )?;
            let positions: Vec<_> = positions.into_iter().flatten().collect();
            let table = &mut self.tables[at];
            for (index, row) in pg_table.rows.iter().enumerate() {
                let row_num = index + 1;
                let cells: Vec<_> = positions
                    .iter()
                    .zip(pg_table.columns.iter())
                    .zip(row.iter())
                    .map(|((pos, (_, stored)), cell)| {
                        let cell = cell.as_deref().map(|text| Cell {
                            stored: *stored,
                            text,
                        });
                        (*pos, cell)
                    })
                    .collect();
                table.row(&cells, &|_, _| None, &|| format!("record:{row_num}"));
            }
        }
        Ok(())
    }

    fn json(&mut self, bytes: Arc<Vec<u8>>) -> Result<()> {
        let by_line = self.binding.adapter == Adapter::Ndjson;
        let bytes = json_document(self.binding, bytes, self.cancel)?;
        json_preflight(&bytes, &self.policy.limits, self.cancel)?;
        let root = json_root(&bytes)?;
        let place = self.start.clone();
        let mut above = Vec::new();
        if kind(root) == b'[' {
            self.elements(Vec::new(), "", root, &place, by_line, &mut above)
        } else {
            self.record(&[], root, &place, &mut above)
        }
    }

    /// Read the records of an array that is at `pointer` from an element of the last of
    /// `arrays`.
    fn elements<'r>(
        &mut self,
        arrays: Vec<String>,
        pointer: &str,
        array: &'r RawValue,
        place: &str,
        by_line: bool,
        above: &mut Vec<Above<'r>>,
    ) -> Result<()> {
        let mut arrays = arrays;
        arrays.push(pointer.to_owned());
        // So that an array without records is in the report as well.
        self.level(&arrays, above)?;
        let records: Vec<&RawValue> =
            serde_json::from_str(array.get()).map_err(|e| err("INVALID_JSON", e.to_string()))?;
        for (index, record) in records.into_iter().enumerate() {
            let place = match by_line {
                true => format!("{place}line:{}", index + 1),
                false => format!("{place}{pointer}/{index}"),
            };
            self.record(&arrays, record, &place, above)?;
        }
        Ok(())
    }

    /// The position of the table for the records of `arrays`, below the records `above`.
    fn level(&mut self, arrays: &[String], above: &[Above<'_>]) -> Result<usize> {
        if let Some(at) = self.levels.get(arrays) {
            return Ok(*at);
        }
        // How the pointer of a column starts when it is written from the document down.
        let start = |arrays: &[String]| -> String {
            arrays.iter().flat_map(|array| [array, "/*"]).collect()
        };
        let own_start = start(arrays);
        let key = self.key.iter().map(|name| {
            let name = match name.is_empty() || name.starts_with('/') {
                true => name.clone(),
                false => format!("/{}", escaped(name)),
            };
            let mut places = vec![KeyColumn::Own(name.clone())];
            if let Some(own) = name.strip_prefix(&own_start) {
                places.push(KeyColumn::Own(own.to_owned()));
            } else {
                // The closest record that the pointer goes through is the one it ends in.
                let outer = above.iter().enumerate().rev().find_map(|(at, above)| {
                    let name = name.strip_prefix(&start(&above.arrays))?;
                    Some(KeyColumn::Outer(at, name.to_owned()))
                });
                places.extend(outer);
            }
            places
        });
        let key = key.collect();
        let found = TableContents {
            arrays: Some(arrays.to_vec()),
            ..TableContents::default()
        };
        let at = self.add(arrays.to_vec(), found, key)?;
        self.tables[at].outer = above.iter().map(|above| above.table).collect();
        Ok(at)
    }

    /// Read one record, and the records in the arrays it has.
    fn record<'r>(
        &mut self,
        arrays: &[String],
        value: &'r RawValue,
        place: &str,
        above: &mut Vec<Above<'r>>,
    ) -> Result<()> {
        check_cancel(self.cancel)?;
        let at = self.level(arrays, above)?;
        let mut leaves = Leaves::default();
        leaves.gather(String::new(), value)?;
        let mut cells = Vec::with_capacity(leaves.values.len());
        for (pointer, value) in &leaves.values {
            let column = self.tables[at].column(pointer, self.file, &self.declared)?;
            let cell = value.as_ref().map(|(stored, text)| Cell {
                stored: *stored,
                text,
            });
            cells.push((column, cell));
        }
        let outer = |table: usize, name: &str| {
            let found = above[table]
                .values
                .iter()
                .find(|(pointer, _)| pointer == name)?;
            let (stored, text) = found.1.as_ref()?;
            Some(Cell {
                stored: *stored,
                text: text.as_ref(),
            })
        };
        self.tables[at].row(&cells, &outer, &|| place.to_owned());
        drop(cells);
        if leaves.arrays.is_empty() {
            return Ok(());
        }
        above.push(Above {
            table: at,
            arrays: arrays.to_vec(),
            values: leaves.values,
        });
        for (pointer, array) in leaves.arrays {
            self.elements(arrays.to_vec(), &pointer, array, place, false, above)?;
            let array = [arrays, &[pointer]].concat();
            let at = self.levels[&array];
            self.tables[at].parents += 1;
        }
        above.pop();
        Ok(())
    }

    /// Note the records without an array that others beside them have.
    fn missing_arrays(&mut self) {
        for at in 0..self.tables.len() {
            let Some(outer) = self.tables[at].outer.last() else {
                continue;
            };
            let outer = &self.tables[*outer];
            let missing = outer.found.rows - self.tables[at].parents;
            // A document that is one record has its arrays or is another kind of file.
            if missing > 0 {
                let pointer = self.tables[at].found.arrays.as_ref();
                let pointer = pointer.and_then(|arrays| arrays.last()).cloned();
                self.tables[at].note(Note {
                    code: "MISSING_ARRAY",
                    message: format!(
                        "{} of the level above have no array at {}",
                        rows(missing),
                        pointer.unwrap_or_default()
                    ),
                    remediation: "A run refuses a record without the array that the recipe reads. Write an empty array in the file."
                        .into(),
                    places: Vec::new(),
                });
            }
        }
    }
}

/// How many lines after the header row to search for the column names.
const HEADER_SEARCH: u32 = 30;

fn header_may_be(found: usize, header_row: usize, what: &str) -> Note {
    Note {
        code: "HEADER_ROW",
        message: format!(
            "the column names are taken from {what} {header_row}, and may be on {what} {found}"
        ),
        remediation: format!("If they are, say so in the binding: header_row {found}."),
        places: Vec::new(),
    }
}

/// The records of a CSV file that do not have a cell for each column.
#[derive(Default)]
struct Uneven {
    /// How many records have each number of cells.
    widths: BTreeMap<usize, usize>,
    blank: (usize, Vec<String>),
    others: (usize, Vec<String>),
}

impl Uneven {
    fn saw(&mut self, blank: bool, place: &dyn Fn() -> String) {
        let (count, places) = match blank {
            true => &mut self.blank,
            false => &mut self.others,
        };
        *count += 1;
        if places.len() < PLACES {
            places.push(place());
        }
    }

    /// The first line that could name the columns, when the header row could not: it has
    /// as many cells as most records, each with a name of its own.
    fn header_line<'t>(
        &self,
        headers: &[Cow<'_, str>],
        text: &'t [u8],
        reader: impl Fn(usize) -> CsvRecords<'t>,
    ) -> Option<usize> {
        let (usual, _) = self.widths.iter().max_by_key(|(_, count)| **count)?;
        let names_all = |cells: &[Cow<'_, str>]| {
            let names = cells
                .iter()
                .filter(|cell| cell.contains(char::is_alphabetic));
            cells.len() == *usual && names.collect::<HashSet<_>>().len() == *usual
        };
        if *usual < 2 || names_all(headers) {
            return None;
        }
        let ends = text.iter().enumerate().filter(|(_, b)| **b == b'\n');
        let starts = std::iter::once(0).chain(ends.map(|(at, _)| at + 1));
        let mut lines = (1..).zip(starts).take(HEADER_SEARCH as usize);
        let found = lines.find(|(_, start)| {
            let record = reader(*start).next_record();
            record.is_ok_and(|record| record.is_some_and(|record| names_all(&record)))
        });
        found.map(|(line, _)| line)
    }

    fn notes(self, width: usize, first_column: &str) -> Vec<Note> {
        let blank_rule = serde_json::json!({ first_column: "" });
        let mut notes = Vec::new();
        let (count, places) = self.blank;
        if count > 0 {
            notes.push(Note {
                code: "BLANK_LINE",
                message: match count {
                    1 => "1 blank line is not counted".into(),
                    _ => format!("{count} blank lines are not counted"),
                },
                remediation: format!("A run refuses a blank line. To leave them out, say so in the binding: leave_out {blank_rule}."),
                places,
            });
        }
        let (count, places) = self.others;
        if count > 0 {
            notes.push(Note {
                code: "UNEVEN_ROW",
                message: format!(
                    "there are {width} column names, and {} with another number of cells, not counted here",
                    rows(count)
                ),
                remediation: "A run refuses them. Correct the file, or say in the binding which line has the column names, with header_row, or which rows to leave out, with leave_out.".into(),
                places,
            });
        }
        notes
    }
}

/// How a workbook cell is stored and what it says. None for an empty one. A date is given
/// as a run reads it, or by its number when it is not a whole day.
fn sheet_cell(data: &Data, epoch1904: bool) -> Option<(Stored, Cow<'_, str>)> {
    let (_, observed) = match data {
        Data::Empty => return None,
        Data::String(text) => return Some((Stored::Text, Cow::Borrowed(text))),
        data => xlsx_observed(data),
    };
    let stored = match data {
        Data::Int(_) | Data::Float(_) => Stored::Number,
        Data::Bool(_) => Stored::Boolean,
        Data::DateTime(serial) if !serial.is_duration() => {
            let date = match excel_date("", serial.as_f64(), epoch1904) {
                Ok(Value::Date { value }) => value.to_string(),
                _ => observed,
            };
            return Some((Stored::Date, date.into()));
        }
        Data::DateTimeIso(_) => Stored::Date,
        Data::Error(_) => Stored::Error,
        _ => Stored::Other,
    };
    Some((stored, observed.into()))
}

/// A JSON record that surrounds the one being read.
struct Above<'r> {
    table: usize,
    arrays: Vec<String>,
    values: Vec<(String, Option<(Stored, Cow<'r, str>)>)>,
}

/// The single values of one JSON record by their pointers, and its arrays.
#[derive(Default)]
struct Leaves<'r> {
    values: Vec<(String, Option<(Stored, Cow<'r, str>)>)>,
    arrays: Vec<(String, &'r RawValue)>,
}

impl<'r> Leaves<'r> {
    fn gather(&mut self, pointer: String, value: &'r RawValue) -> Result<()> {
        let text = value.get().trim();
        let found = match kind(value) {
            b'{' => {
                let Members(members) = serde_json::from_str(text).map_err(|e| {
                    let code = match e.to_string().contains(DUPLICATE) {
                        true => "DUPLICATE_JSON_KEY",
                        false => "INVALID_JSON",
                    };
                    err(code, e.to_string())
                })?;
                for (key, value) in members {
                    self.gather(format!("{pointer}/{}", escaped(&key)), value)?;
                }
                return Ok(());
            }
            b'[' => {
                self.arrays.push((pointer, value));
                return Ok(());
            }
            b'n' => None,
            b'"' => {
                let Key(text) =
                    serde_json::from_str(text).map_err(|e| err("INVALID_JSON", e.to_string()))?;
                Some((Stored::Text, text))
            }
            b't' | b'f' => Some((Stored::Boolean, text.into())),
            _ => Some((Stored::Number, text.into())),
        };
        self.values.push((pointer, found));
        Ok(())
    }
}

/// The first byte of a JSON value, which says what kind it is.
fn kind(value: &RawValue) -> u8 {
    value
        .get()
        .trim_start()
        .as_bytes()
        .first()
        .copied()
        .unwrap_or(b'n')
}

/// `key` as a token of a JSON pointer.
fn escaped(key: &str) -> Cow<'_, str> {
    match key.contains(['~', '/']) {
        true => key.replace('~', "~0").replace('/', "~1").into(),
        false => key.into(),
    }
}

/// The members of a JSON object in the order they are written, each key once.
struct Members<'r>(Vec<(Cow<'r, str>, &'r RawValue)>);

impl<'de: 'r, 'r> de::Deserialize<'de> for Members<'r> {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<(Cow<'de, str>, &'de RawValue)>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                let mut seen = HashSet::new();
                while let Some(Key(key)) = map.next_key::<Key<'de>>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom(DUPLICATE));
                    }
                    members.push((key, map.next_value()?));
                }
                Ok(members)
            }
        }
        d.deserialize_map(V).map(Members)
    }
}
