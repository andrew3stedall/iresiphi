//! Compare bound files with what a recipe declares of them, without reading their
//! records.
use super::{
    bindings::{check_settings, in_file},
    budgets::limit,
    csv::{CsvRecords, HEADER_HINT},
    csv_settings::CsvDialect,
    encodings::to_utf8,
    err,
    files::read_bytes,
    formats::Formats,
    json::{json_preflight, json_root, raw_json_lookup},
    ndjson::{json_document, source_of_lines},
    snapshots::{document_key, nested_snapshots, sqlite_snapshots},
    sqlite, tag_source,
    xlsx::xlsx_reader_error,
    xlsx_package::xlsx_preflight,
    xlsx_settings::{XlsxSettings, xlsx_settings},
};
use crate::model::*;
use calamine::{Reader, Xlsx};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;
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
    let mut total = 0;
    let mut expanded = 0;
    let plan = crate::placement::plan(recipe, bindings, policy)?;
    let snapshots = sqlite_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    let json = nested_snapshots(recipe, bindings, policy, &mut total, cancel)?;
    // Schema checks for different grains can borrow the same validated
    // root span. Keep errors in source order and check each projection.
    let mut roots = BTreeMap::new();
    for source in &recipe.sources {
        let binding = bindings
            .get(&source.id)
            .ok_or_else(|| err("MISSING_BINDING", format!("missing binding {}", source.id)))?;
        if binding.adapter == Adapter::Postgres {
            let subject = |e| tag_source(e, &source.id).with_check("source_schema");
            check_settings(binding).map_err(subject)?;
            #[cfg(target_os = "linux")]
            super::postgres::inspect(source, binding, policy, cancel).map_err(subject)?;
            #[cfg(not(target_os = "linux"))]
            return Err(subject(err(
                "UNSUPPORTED_CAPABILITY",
                "PostgreSQL requires Linux Unix sockets",
            )));
            continue;
        }
        if binding.adapter == Adapter::Sqlite {
            // A transfer target compares text at the source, like any pushed scan.
            let transfer_stage = plan
                .transfers
                .get(&source.id)
                .map(|t| t.pushed(Default::default()));
            sqlite::inspect(
                source,
                binding,
                &snapshots[binding.path.first().as_os_str().as_encoded_bytes()].conn(),
                if policy.placement == Placement::RequireSource {
                    plan.reductions
                        .keys()
                        .filter(|id| {
                            bindings
                                .get(*id)
                                .is_some_and(|b| crate::placement::colocated(binding, b))
                        })
                        .find_map(|id| plan.pushed.get(id))
                        .or_else(|| plan.pushed.get(&source.id))
                        .or(transfer_stage.as_ref())
                } else {
                    None
                },
            )
            .map_err(|e| tag_source(e, &source.id).with_check("source_schema"))?;
            continue;
        }
        let subject = |e| tag_source(e, &source.id).with_check("source_schema");
        check_settings(binding).map_err(subject)?;
        for (number, path) in (1..).zip(binding.path.iter()) {
            inspect_schema(
                source,
                binding,
                path,
                policy,
                &mut total,
                &mut expanded,
                json.get_key_value(&document_key(binding, path))
                    .map(|(key, doc)| &*roots.entry(key).or_insert_with(|| json_root(&doc.bytes))),
                cancel,
            )
            .map_err(|e| subject(in_file(e, &binding.path, number)))?;
        }
    }
    Ok(recipe.sources.len())
}

/// Compare one source that is not read through a SQLite snapshot with one of its files.
/// `shared` is the parsed root of a JSON document that several sources read.
fn inspect_schema(
    source: &Source,
    binding: &Binding,
    path: &Path,
    policy: &Policy,
    total: &mut usize,
    expanded: &mut usize,
    shared: Option<&Result<&serde_json::value::RawValue>>,
    cancel: &AtomicBool,
) -> Result<()> {
    Formats::from_binding(source, binding)?;
    let mut read = || read_bytes(path, policy, total, None, cancel);
    match binding.adapter {
        Adapter::Csv => {
            let dialect = CsvDialect::from_binding(binding)?;
            let text = to_utf8(binding, read()?, policy, cancel)?;
            inspect_csv(source, &text, &dialect, policy, cancel)
        }
        Adapter::Xlsx => {
            let settings = xlsx_settings(source, binding)?;
            let bytes = read()?;
            xlsx_preflight(&bytes, &policy.limits, expanded, cancel, None)?;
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
                return inspect_json(source, root.clone()?);
            }
            let bytes = json_document(binding, read()?, cancel)?;
            json_preflight(&bytes, &policy.limits, cancel)?;
            inspect_json(source, json_root(&bytes)?)
        }
        Adapter::Arrow | Adapter::Parquet => {
            super::columnar::inspect_schema(source, binding, &read()?, &policy.limits, cancel)
        }
        Adapter::Sqlite | Adapter::Postgres => Err(err(
            "UNSUPPORTED_CAPABILITY",
            "a database table is compared through its database",
        )),
    }
}

fn missing(what: &str, name: &str) -> Error {
    err(
        "INVALID_PROJECTION",
        format!("declared {what} {name} is not present in the source"),
    )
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
    for field in source.projection.fields.values() {
        let path = field.path.strip_prefix('/').unwrap_or(&field.path);
        if !headers.iter().any(|h| h == path) {
            return Err(missing("CSV column", path).with_remediation(HEADER_HINT));
        }
    }
    dialect
        .leave_out
        .locate(|name| headers.iter().position(|h| h == name))?;
    Ok(())
}

/// Check that the header row of the declared sheet names every declared column once.
/// Cells are read one by one, and none after that row.
fn inspect_xlsx(
    source: &Source,
    bytes: &[u8],
    settings: &XlsxSettings,
    policy: &Policy,
) -> Result<()> {
    let mut book: Xlsx<_> =
        calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(xlsx_reader_error)?;
    if !book.sheet_names().iter().any(|n| *n == settings.sheet) {
        return Err(err(
            "INVALID_BINDING",
            format!("declared XLSX sheet {} does not exist", settings.sheet),
        ));
    }
    let mut cells = book
        .worksheet_cells_reader(&settings.sheet)
        .map_err(xlsx_reader_error)?;
    let mut headers = BTreeSet::new();
    let mut decoded = 0usize;
    while let Some(cell) = cells.next_cell().map_err(xlsx_reader_error)? {
        decoded += 1;
        limit(
            decoded <= policy.limits.worksheet_cells,
            "decoded worksheet cells",
        )?;
        let (row, _) = cell.get_position();
        if row > settings.header_row {
            break;
        }
        let name = match cell.get_value() {
            _ if row < settings.header_row => continue,
            calamine::DataRef::String(name) => name.clone(),
            calamine::DataRef::SharedString(name) => (*name).to_owned(),
            _ => continue,
        };
        if !headers.insert(name) {
            return Err(err("INVALID_XLSX", "duplicate worksheet header"));
        }
    }
    for field in source.projection.fields.values() {
        let header = field.path.strip_prefix('/').unwrap_or(&field.path);
        if !headers.contains(header) {
            return Err(missing("XLSX column", header));
        }
    }
    settings
        .leave_out
        .locate(|name| headers.contains(name).then_some(0))?;
    Ok(())
}

/// Check that the document has the declared array and the fields read beside it. A
/// field of each record is data, which is not read here.
fn inspect_json(source: &Source, root: &serde_json::value::RawValue) -> Result<()> {
    let projection = &source.projection;
    if let Some(array) = &projection.array {
        let found = raw_json_lookup(root, array)?;
        if !found.is_some_and(|v| v.get().trim_start().starts_with('[')) {
            return Err(missing("JSON array", array));
        }
    }
    let whole_document = projection.array.is_none();
    let mut fields = projection.fields.values();
    while let Some(field) = fields.find(|f| (f.header || whole_document) && !f.nullable) {
        let found = raw_json_lookup(root, &field.path)?;
        if found.is_none_or(|v| v.get().trim() == "null") {
            return Err(missing("JSON field", &field.path));
        }
    }
    Ok(())
}
