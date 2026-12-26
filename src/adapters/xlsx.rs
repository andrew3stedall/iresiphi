//! Read the cells of a workbook's sheet as records.
use super::{
    budgets::limit,
    check_cancel,
    column_rows::RowSink,
    decode::{Decoded, Refused, Shared, decode_records},
    err,
    formats::{Format, Formats},
    values::value_from_text,
    xlsx_package::{xlsx_preflight, xlsx_xml_error},
    xlsx_settings::{XlsxSettings, xlsx_settings},
    xlsx_values::{cell_value, xlsx_observed},
};
use crate::model::*;
use calamine::{Data, Reader, Xlsx};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io::Cursor;
use std::sync::atomic::AtomicBool;

/// Decode the rows below the header of the sheet a binding names. Returns how many were
/// left out.
pub(super) fn read_xlsx(
    source: &Source,
    binding: &Binding,
    bytes: &[u8],
    reference: &SourceReference,
    policy: &Policy,
    expanded: &mut usize,
    cancel: &AtomicBool,
    rows: &mut dyn RowSink,
) -> Result<usize> {
    let settings = xlsx_settings(source, binding)?;
    let name = settings.sheet.as_str();
    let preflight = xlsx_preflight(bytes, &policy.limits, expanded, cancel)?;
    let mut book: Xlsx<_> =
        calamine::open_workbook_from_rs(Cursor::new(bytes)).map_err(xlsx_reader_error)?;
    if !book.sheet_names().iter().any(|sheet| sheet == name) {
        return Err(err(
            "INVALID_BINDING",
            format!("declared XLSX sheet {name} does not exist"),
        ));
    }
    // The date system of the workbook part calamine actually designates and reads.
    let epoch1904 = book.has_1904_epoch();
    check_cancel(cancel)?;
    let cells = book.worksheet_range(name).map_err(xlsx_reader_error)?;
    check_cancel(cancel)?;
    let formulas = if preflight.has_formulas {
        Some(book.worksheet_formula(name).map_err(xlsx_reader_error)?)
    } else {
        None
    };
    let Some((end_row, end_col)) = cells.end() else {
        return Err(err("INVALID_PROJECTION", "worksheet has no header"));
    };
    let formats = Formats::from_binding(source, binding)?;
    let headers = headers(&cells, &settings, end_col)?;
    let left_out = settings
        .leave_out
        .locate(|name| headers.get(name).map(|col| *col as usize))?;
    let sheet = Sheet {
        columns: columns(source, &headers, &settings, &formats, policy)?,
        row_label: format!("{name}!"),
        settings: &settings,
        cells,
        formulas,
        recalculates: preflight.full_calc_on_load,
        epoch1904,
        field_bytes: policy.limits.field_bytes,
    };
    let shared = Shared::new(source, reference);
    let first = settings.header_row.saturating_add(1);
    decode_records(policy, Refused::End, rows, |emit| {
        for row in first..=end_row {
            check_cancel(cancel)?;
            if left_out.has(|column| sheet.plain_text(row, column as u32)) {
                continue;
            }
            emit(sheet.record(&shared, row))?;
        }
        Ok(())
    })?;
    Ok(left_out.found())
}

/// The address of the cells of a column, up to the number of their row.
pub(super) fn column_label(sheet: &str, index: u32) -> String {
    format!("{sheet}!{}", column_letters(index))
}

/// A projected field and the sheet column it is read from.
struct Column<'a> {
    name: &'a String,
    field: &'a Field,
    /// How its text cells are written.
    format: Format<'a>,
    index: u32,
    /// Its cells' addresses up to the row number.
    label: String,
}

/// The position of each column by its name in the header row.
fn headers(
    cells: &calamine::Range<Data>,
    settings: &XlsxSettings,
    end_col: u32,
) -> Result<BTreeMap<String, u32>> {
    let mut headers = BTreeMap::new();
    for col in 0..=end_col {
        if let Some(Data::String(name)) = cells.get_value((settings.header_row, col))
            && headers.insert(name.clone(), col).is_some()
        {
            return Err(err("INVALID_XLSX", "duplicate worksheet header"));
        }
    }
    Ok(headers)
}

/// Find the column of every projected field.
fn columns<'a>(
    source: &'a Source,
    headers: &BTreeMap<String, u32>,
    settings: &XlsxSettings,
    formats: &'a Formats,
    policy: &Policy,
) -> Result<Vec<Column<'a>>> {
    let column = |(name, field): (&'a String, &'a Field)| {
        let header = field.path.strip_prefix('/').unwrap_or(&field.path);
        let index = *headers.get(header).ok_or_else(|| {
            let names = headers.keys().map(String::as_str);
            super::schemas::missing_column("XLSX column", name, header, source, names, policy)
        })?;
        let label = column_label(&settings.sheet, index);
        Ok(Column {
            name,
            field,
            format: formats.of(name),
            index,
            label,
        })
    };
    source.projection.fields.iter().map(column).collect()
}

/// A worksheet, and how to read records from its rows.
struct Sheet<'a> {
    settings: &'a XlsxSettings,
    cells: calamine::Range<Data>,
    /// The formula of each cell, when the workbook has any.
    formulas: Option<calamine::Range<String>>,
    /// The workbook asks to be recalculated when it is opened, so the results stored
    /// with its formulas are not established.
    recalculates: bool,
    epoch1904: bool,
    columns: Vec<Column<'a>>,
    /// The address of a whole row, up to its number.
    row_label: String,
    field_bytes: usize,
}

impl Sheet<'_> {
    /// The record of row `row_index`.
    fn record(&self, shared: &Shared, row_index: u32) -> Decoded {
        let mut row = shared.blank();
        push_address(&mut row.reference.location, &self.row_label, row_index);
        match self.fill(&mut row, row_index) {
            Ok(()) => Ok(row),
            Err(error) => Err(Box::new((error, row.reference))),
        }
    }

    /// Read every column of row `row_index` into `row`, with what each cell held.
    fn fill(&self, row: &mut Row, row_index: u32) -> Result<()> {
        for column in &self.columns {
            let Column {
                name,
                field,
                format,
                ..
            } = *column;
            let cell = self
                .cells
                .get_value((row_index, column.index))
                .unwrap_or(&Data::Empty);
            let formula = self.formula(row_index, column, cell)?;
            let (value, conversion) = match cell {
                Data::String(text) => {
                    limit(text.len() <= self.field_bytes, "XLSX field bytes")?;
                    (value_from_text(Some(text), name, field, format)?, None)
                }
                data => cell_value((name, field), data, format, self.settings, self.epoch1904)?,
            };
            row.fields.insert_borrowed(name, value);
            let (kind, observed) = xlsx_observed(cell);
            use serde_json::Value as Json;
            let address = address(&column.label, row_index);
            let formula = formula.map_or(Json::Null, |s| Json::String(s.clone()));
            let quantization = self.settings.quantization.get(name.as_str());
            let original = serde_json::Map::from_iter([
                ("cell".into(), Json::String(address)),
                ("cell_type".into(), Json::from(kind)),
                ("observed".into(), Json::String(observed)),
                ("formula".into(), formula),
                ("quantization".into(), serde_json::json!(quantization)),
                (
                    "conversion".into(),
                    conversion.map_or(Json::Null, Json::from),
                ),
                ("date_system".into(), Json::from(self.date_system())),
            ]);
            row.raw.insert_borrowed(name, Json::Object(original));
        }
        Ok(())
    }

    /// The formula of a cell, if it has one. Formulas are never evaluated, so the
    /// workbook must hold a result for it that can be relied on.
    fn formula(&self, row_index: u32, column: &Column<'_>, cell: &Data) -> Result<Option<&String>> {
        let formula = self.formula_text(row_index, column.index);
        if formula.is_some() {
            if matches!(cell, Data::Empty) {
                return Err(err(
                    "FORMULA_CACHE_MISSING",
                    format!(
                        "field {}: formula requires a stored cached value; formulas are not evaluated",
                        column.name
                    ),
                ));
            }
            if self.recalculates {
                return Err(err(
                    "FORMULA_CACHE_UNCERTAIN",
                    "workbook requests recalculation on load, so stored formula results are not established",
                ));
            }
        }
        Ok(formula)
    }

    fn formula_text(&self, row_index: u32, col: u32) -> Option<&String> {
        let formulas = self.formulas.as_ref()?;
        let formula = formulas.get_value((row_index, col))?;
        (!formula.is_empty()).then_some(formula)
    }

    /// The text of a cell, which is empty for one that holds nothing. None for a cell with
    /// another kind of value, or with a formula: its stored result may be missing, and
    /// would then pass for a blank cell.
    fn plain_text(&self, row_index: u32, col: u32) -> Option<&str> {
        if self.formula_text(row_index, col).is_some() {
            return None;
        }
        match self.cells.get_value((row_index, col)) {
            Some(Data::String(text)) => Some(text),
            Some(Data::Empty) | None => Some(""),
            Some(_) => None,
        }
    }

    fn date_system(&self) -> &'static str {
        if self.epoch1904 { "1904" } else { "1900" }
    }
}

/// `label` followed by the one-based number of row `row_index`.
fn address(label: &str, row_index: u32) -> String {
    let mut text = String::new();
    push_address(&mut text, label, row_index);
    text
}

fn push_address(text: &mut String, label: &str, row_index: u32) {
    text.reserve(label.len() + 10);
    text.push_str(label);
    let _ = write!(text, "{}", row_index + 1);
}

/// Letters of the zero-based column, as in `AB`.
pub(super) fn column_letters(mut col: u32) -> String {
    let mut label = String::new();
    loop {
        label.insert(0, (b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    label
}

pub(super) fn xlsx_reader_error(error: calamine::XlsxError) -> Error {
    use calamine::XlsxError;
    match error {
        XlsxError::CellError(_) => err("INVALID_XLSX", "unsupported cell error value"),
        XlsxError::Unrecognized {
            typ: "boolean cell value",
            ..
        } => err("INVALID_XLSX", "unrecognized boolean cell value"),
        XlsxError::Xml(error) => xlsx_xml_error(error),
        _ => err("INVALID_XLSX", error.to_string()),
    }
}
