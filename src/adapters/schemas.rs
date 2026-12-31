//! Compare bound files with what a recipe declares of them, without reading their
//! records.
use super::{
    bindings::{check_settings, in_file},
    budgets::limit,
    csv::CsvRecords,
    csv_settings::CsvDialect,
    encodings::to_utf8,
    err,
    files::read_bytes,
    formats::Formats,
    json::{JSON_PATH_HINT, json_preflight, json_root, raw_json_lookup},
    ndjson::{json_document, source_of_lines},
    snapshots::{document_key, nested_snapshots, open_databases},
    sqlite, tag_source,
    xlsx::xlsx_reader_error,
    xlsx_package::xlsx_preflight,
    xlsx_settings::{XlsxSettings, xlsx_settings},
};
use crate::model::*;
use calamine::Xlsx;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Bound validation's schema inspection (`data_checks = "none"`): open every bound
/// source under the read policy and check its structure against the declared
/// projection without decoding records. CSV: the header record. XLSX: package
/// safety preflight, the named sheet and its declared header row, read cell by cell
/// up to that row. JSON: the declared array pointer and required header pointers.
/// Record values, identities, relationships and intervals are data checks and are
/// left to `data_checks = "full"` and to every actual run.
pub fn inspect_schemas(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Result<usize> {
    inspect_schemas_with_cancel(recipe, bindings, policy, &AtomicBool::new(false))
}

/// [`inspect_schemas`] that stops with `CANCELLED` once `cancel` is set, checked
/// between source reads and while reading and preflighting source bytes.
pub fn inspect_schemas_with_cancel(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<usize> {
    super::bindings::check_absences(recipe, bindings)?;
    let expanded_bindings = super::cloud_store::expand_bindings(bindings, policy, cancel)?;
    let bindings = &expanded_bindings;
    let mut total = 0;
    let mut expanded = 0;
    let _plan = crate::placement::plan(recipe, bindings, policy)?;
    let none_read = Default::default();
    let databases = open_databases(recipe, bindings, policy, &none_read, &mut total, cancel)?;
    let json = nested_snapshots(
        recipe,
        bindings,
        policy,
        &none_read,
        &mut total,
        cancel,
        &super::files::CloudInputs::default(),
    )?;
    // Schema checks for different grains can borrow the same validated
    // root span. Keep errors in source order and check each projection.
    let mut roots = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter == Adapter::Snowflake {
            let subject = |e| tag_source(e, &source.id).with_check("source_schema");
            check_settings(binding).map_err(subject)?;
            #[cfg(feature = "snowflake")]
            {
                super::snowflake::inspect(source, binding, policy, cancel).map_err(subject)?;
                continue;
            }
            #[cfg(not(feature = "snowflake"))]
            return Err(subject(err(
                "UNSUPPORTED_CAPABILITY",
                "Snowflake requires the snowflake build feature",
            )));
        }
        if binding.adapter == Adapter::Pdf {
            let subject = |e| tag_source(e, &source.id).with_check("source_schema");
            check_settings(binding).map_err(subject)?;
            let mode = super::pdf_settings::pdf_settings(binding)
                .map_err(subject)?
                .mode;
            super::pdf_settings::word_columns(source, mode).map_err(subject)?;
            continue;
        }
        if binding.adapter == Adapter::Postgres {
            let subject = |e| tag_source(e, &source.id).with_check("source_schema");
            check_settings(binding).map_err(subject)?;
            super::postgres::inspect(source, binding, policy, cancel).map_err(subject)?;
            continue;
        }
        if binding.adapter == Adapter::Sqlite {
            sqlite::inspect(
                source,
                binding,
                &databases[binding.path.first().as_os_str().as_encoded_bytes()],
            )
            .map_err(|e| tag_source(e, &source.id).with_check("source_schema"))?;
            continue;
        }
        let subject = |e| tag_source(e, &source.id).with_check("source_schema");
        check_settings(binding).map_err(subject)?;
        let mut supplied = vec![false; source.projection.fields.len()];
        for (number, path) in (1..).zip(binding.path.iter()) {
            inspect_schema(
                source,
                binding,
                path,
                &mut supplied,
                policy,
                &mut total,
                &mut expanded,
                json.get_key_value(&document_key(binding, path))
                    .map(|(key, doc)| &*roots.entry(key).or_insert_with(|| json_root(doc))),
                cancel,
            )
            .map_err(|e| subject(in_file(e, &binding.path, number)))?;
        }
        if binding.adapter == Adapter::Json && source.projection.array.is_none() {
            super::bindings::check_supplied(source, binding, |i| supplied[i]).map_err(subject)?;
        }
    }
    Ok(recipe.sources.len())
}

/// Compare one source that is not a database with one of its files.
/// `shared` is the parsed root of a JSON document that several sources read.
fn inspect_schema(
    source: &Source,
    binding: &Binding,
    path: &SourceFile,
    supplied: &mut [bool],
    policy: &Policy,
    total: &mut usize,
    expanded: &mut usize,
    shared: Option<&Result<&serde_json::value::RawValue>>,
    cancel: &AtomicBool,
) -> Result<()> {
    Formats::from_binding(source, binding)?;
    let mut read = || read_bytes(path, policy, total, cancel);
    match binding.adapter {
        Adapter::Csv => {
            let dialect = CsvDialect::from_binding(binding)?;
            let text = to_utf8(binding, Arc::unwrap_or_clone(read()?), policy, cancel)?;
            inspect_csv(source, &text, &dialect, policy, cancel)
        }
        Adapter::Xlsx => {
            let settings = xlsx_settings(source, binding)?;
            let bytes = read()?;
            xlsx_preflight(&bytes, &policy.limits, expanded, cancel)?;
            inspect_xlsx(source, &bytes, &settings, policy)
        }
        Adapter::Json | Adapter::Ndjson => {
            let lines;
            let source = if binding.adapter == Adapter::Ndjson {
                lines = source_of_lines(source)?;
                &lines
            } else {
                source
            };
            source.projection.check_json_projection()?;
            if let Some(root) = shared {
                return inspect_json(source, root.clone()?, supplied);
            }
            let bytes = json_document(binding, read()?, cancel)?;
            json_preflight(&bytes, &policy.limits, cancel)?;
            inspect_json(source, json_root(&bytes)?, supplied)
        }
        Adapter::Arrow | Adapter::Parquet => {
            super::columnar::inspect_schema(source, binding, &read()?, &policy.limits, cancel)
        }
        Adapter::Pdf => unreachable!("what a PDF has is known without its file"),
        Adapter::Sqlite | Adapter::Postgres | Adapter::Snowflake => Err(err(
            "UNSUPPORTED_CAPABILITY",
            "a database table is compared through its connector",
        )),
    }
}

fn missing(what: &str, name: &str) -> Error {
    err(
        "INVALID_PROJECTION",
        format!("declared {what} {name} is not present in the source"),
    )
}

/// Most column names a missing-column diagnostic lists.
const CANDIDATES: usize = 10;

/// What to do when a declared column is not in the file.
const RENAMED_COLUMN_HINT: &str = "If the file now names the column differently, give the field that name as its path in the recipe, such as path=\"Rate\" in Python or {path: 'Rate'} in TypeScript, and save it. The recipe then has a new hash: a renamed column changes what the recipe reads, so a new binding alone cannot repair it. If the names are not on the first line, say which line they are on in the binding, such as header_row 4.";

/// A declared column that the header of a CSV or XLSX file does not name. The
/// columns that no field reads are the likely new names. They are counted in the
/// message and listed in `values` only where the policy allows diagnostic values,
/// because a header read from the wrong line holds record data.
pub(super) fn missing_column<'h>(
    what: &str,
    name: &str,
    path: &str,
    source: &Source,
    headers: impl IntoIterator<Item = &'h str>,
    policy: &Policy,
) -> Error {
    let unread: Vec<_> =
        unread_headers(Adapter::Csv, source, headers, std::iter::empty()).collect();
    let field = match name == path {
        true => String::new(),
        false => format!(" for field {name}"),
    };
    let mut message = format!(
        "declared {what} {path}{field} is not present in the source; the source has {} column{} that no field reads",
        unread.len(),
        if unread.len() == 1 { "" } else { "s" },
    );
    let mut hint = RENAMED_COLUMN_HINT.to_owned();
    if !unread.is_empty() {
        if policy.diagnostic_values {
            if unread.len() > CANDIDATES {
                message += &format!(", the first {CANDIDATES} listed");
            }
        } else {
            hint +=
                " Allow diagnostic_values in the policy to list the columns that no field reads.";
        }
    }
    err("INVALID_PROJECTION", message)
        .with_remediation(hint)
        .with_values(
            policy.diagnostic_values && !unread.is_empty(),
            unread
                .iter()
                .take(CANDIDATES)
                .map(|name| serde_json::Value::String((*name).to_owned()))
                .collect(),
        )
}

/// Headers that neither the projection nor a binding's record filter uses.
pub(super) fn unread_headers<'h>(
    adapter: Adapter,
    source: &Source,
    headers: impl IntoIterator<Item = &'h str>,
    filter: impl IntoIterator<Item = &'h str>,
) -> impl Iterator<Item = &'h str> {
    let read: BTreeSet<String> = source
        .projection
        .fields
        .values()
        .map(|field| crate::placement::column(adapter, field).to_owned())
        .collect();
    let filter: BTreeSet<_> = filter.into_iter().collect();
    headers
        .into_iter()
        .filter(move |name| !read.contains(*name) && !filter.contains(name))
}

/// Limit memory held by files with many different JSON keys or very long headings.
/// Keep the same names whether one reader sees all of them or several merge their sets.
#[derive(Clone, Default)]
pub(super) struct UnreadNames {
    names: BTreeSet<String>,
    truncated: bool,
}

impl UnreadNames {
    pub(super) fn insert(&mut self, name: &str) {
        const MAX_NAMES: usize = 1024;
        const MAX_NAME_BYTES: usize = 256;
        if name.len() > MAX_NAME_BYTES {
            self.truncated = true;
        } else if self.names.len() < MAX_NAMES {
            if !self.names.contains(name) {
                self.names.insert(name.to_owned());
            }
        } else if !self.names.contains(name) {
            self.truncated = true;
            if self.names.last().is_some_and(|last| name < last.as_str()) {
                self.names.pop_last();
                self.names.insert(name.to_owned());
            }
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.truncated |= other.truncated;
        for name in &other.names {
            self.insert(name);
        }
    }

    pub(super) fn report(self, diagnostic_values: bool) -> super::UnreadColumns {
        super::UnreadColumns {
            count: self.names.len(),
            names: diagnostic_values.then(|| self.names.into_iter().collect()),
            truncated: self.truncated,
        }
    }
}

impl<'a> FromIterator<&'a str> for UnreadNames {
    fn from_iter<T: IntoIterator<Item = &'a str>>(iter: T) -> Self {
        let mut names = Self::default();
        for name in iter {
            names.insert(name);
        }
        names
    }
}

/// Check that the header record names every declared column once.
fn inspect_csv(
    source: &Source,
    bytes: &[u8],
    dialect: &CsvDialect,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut reader = CsvRecords::new(bytes, dialect, policy.limits.field_bytes, cancel);
    let headers = reader.header()?;
    for (name, field) in &source.projection.fields {
        let path = field.path.strip_prefix('/').unwrap_or(&field.path);
        if !headers.iter().any(|h| h == path) {
            let names = headers.iter().map(|h| h.as_ref());
            return Err(missing_column(
                "CSV column",
                name,
                path,
                source,
                names,
                policy,
            ));
        }
    }
    dialect
        .leave_out
        .locate(|name| headers.iter().position(|h| h == name))?;
    Ok(())
}

/// Check that the header row of the declared cells names every declared column once.
/// Cells are read one by one, and none after that row.
fn inspect_xlsx(
    source: &Source,
    bytes: &[u8],
    settings: &XlsxSettings,
    policy: &Policy,
) -> Result<()> {
    let mut book: Xlsx<_> =
        calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(xlsx_reader_error)?;
    let place = settings.wanted.find(&mut book, bytes)?;
    let mut cells = book
        .worksheet_cells_reader(&place.sheet)
        .map_err(xlsx_reader_error)?;
    let mut headers = BTreeSet::new();
    let mut decoded = 0usize;
    while let Some(cell) = cells.next_cell().map_err(xlsx_reader_error)? {
        decoded += 1;
        limit(
            decoded <= policy.limits.worksheet_cells,
            "decoded worksheet cells",
        )?;
        let (row, column) = cell.get_position();
        if row > place.header_row {
            break;
        }
        let name = match cell.get_value() {
            _ if row < place.header_row || !place.has_column(column) => continue,
            calamine::DataRef::String(name) => name.clone(),
            calamine::DataRef::SharedString(name) => (*name).to_owned(),
            _ => continue,
        };
        if !headers.insert(name) {
            return Err(err("INVALID_XLSX", "duplicate worksheet header"));
        }
    }
    for (name, field) in &source.projection.fields {
        let header = field.path.strip_prefix('/').unwrap_or(&field.path);
        if !headers.contains(header) {
            let names = headers.iter().map(String::as_str);
            return Err(missing_column(
                "XLSX column",
                name,
                header,
                source,
                names,
                policy,
            ));
        }
    }
    settings
        .leave_out
        .locate(|name| headers.contains(name).then_some(0))?;
    Ok(())
}

/// Check that the document has the declared array and the fields read beside it. A
/// field of each record is data, which is not read here.
fn inspect_json(
    source: &Source,
    root: &serde_json::value::RawValue,
    supplied: &mut [bool],
) -> Result<()> {
    let projection = &source.projection;
    if let Some(array) = &projection.array {
        let found = raw_json_lookup(root, array, false)?;
        if !found.is_some_and(|v| v.get().trim_start().starts_with('[')) {
            return Err(missing("JSON array", array));
        }
    }
    // Without an array the document is the one record, so a field that is not a
    // header is checked with the words a run uses for a record's field.
    let whole_document = projection.array.is_none();
    if whole_document {
        for (flag, field) in supplied.iter_mut().zip(projection.fields.values()) {
            if field.nullable && !*flag {
                *flag = raw_json_lookup(root, &field.path, true)?.is_some();
            }
        }
    }
    let checked = projection
        .fields
        .iter()
        .filter(|(_, f)| (f.header || whole_document) && !f.nullable);
    for (name, field) in checked {
        match raw_json_lookup(root, &field.path, false)? {
            None if field.header => {
                return Err(missing("JSON field", &field.path).with_remediation(JSON_PATH_HINT));
            }
            None => {
                return Err(err(
                    "NULL_REQUIRED",
                    format!(
                        "field {name}: the record has nothing at {}, and the field is not nullable",
                        field.path
                    ),
                )
                .with_remediation(JSON_PATH_HINT)
                .with_loosening("Declare the field nullable."));
            }
            Some(v) if v.get().trim() == "null" => {
                return Err(err(
                    "NULL_REQUIRED",
                    format!(
                        "field {name}: the value at {} is null, and the field is not nullable",
                        field.path
                    ),
                )
                .with_remediation("Supply the value in the file.")
                .with_loosening("Declare the field nullable."));
            }
            Some(_) => {}
        }
    }
    Ok(())
}
