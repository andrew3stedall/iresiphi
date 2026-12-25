//! Read the cells of a workbook's sheet as records.
use super::{
    budgets::limit,
    check_cancel,
    decode::{Decoded, DecodedRow, Shared, Split, decode_records, runs},
    err,
    formats::{Format, Formats},
    rows::RowSink,
    values::value_from_text,
    xlsx_inline,
    xlsx_package::{xlsx_preflight, xlsx_xml_error},
    xlsx_settings::{XlsxSettings, xlsx_settings},
    xlsx_values::{cell_value, xlsx_observed},
};
use crate::model::*;
use calamine::{Data, Reader, Xlsx};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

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
    split: Split<'_>,
    rows: &mut dyn RowSink,
) -> Result<usize> {
    let settings = xlsx_settings(source, binding)?;
    let name = settings.sheet.as_str();
    let preflight = xlsx_preflight(bytes, &policy.limits, expanded, cancel, Some(name))?;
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
    let (cells, formulas) = if preflight.has_formulas {
        let (range, formulas) = xlsx_cells(&mut book, bytes, name, cancel, split.beside)?;
        (Cells::Range(range), Some(formulas))
    } else if let Some(inline) = preflight.inline_sheet {
        (Cells::Inline(inline), None)
    } else {
        let range = book.worksheet_range(name).map_err(xlsx_reader_error)?;
        check_cancel(cancel)?;
        (Cells::Range(range), None)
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
    let count = (end_row as usize + 1).saturating_sub(settings.header_row as usize + 1);
    decode_records(
        split,
        |submit| runs(count).try_for_each(submit),
        |mut run, emit| {
            let shared = shared.copy();
            run.try_for_each(|n| {
                check_cancel(cancel)?;
                let row = first + n as u32;
                if left_out.has(|column| sheet.plain_text(row, column as u32)) {
                    return Ok(());
                }
                emit(sheet.record(&shared, row, sheet.encodes(row, split)))
            })
        },
        cancel,
        rows,
    )?;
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
    /// Its cells' addresses up to the row number, and that text's size as a JSON
    /// string.
    label: String,
    label_size: u128,
}

/// The position of each column by its name in the header row.
fn headers(cells: &Cells, settings: &XlsxSettings, end_col: u32) -> Result<BTreeMap<String, u32>> {
    let mut headers = BTreeMap::new();
    for col in 0..=end_col {
        if let Cell::Text(name) = cells.get(settings.header_row, col)
            && headers.insert(name.to_owned(), col).is_some()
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
            label_size: crate::admission::string_size(&label),
            label,
        })
    };
    source.projection.fields.iter().map(column).collect()
}

/// A worksheet, and how to read records from its rows.
struct Sheet<'a> {
    settings: &'a XlsxSettings,
    cells: Cells,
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
    /// The record of row `row_index`. With `encode` it is also encoded for the spill
    /// file straight from the cells, and leaves out what it says about each cell.
    fn record(&self, shared: &Shared, row_index: u32, encode: bool) -> Decoded {
        let mut row = shared.blank();
        push_address(&mut row.reference.location, &self.row_label, row_index);
        match self.fill(&mut row, row_index, encode) {
            Ok(()) => {
                let spill = encode.then(|| self.encode(&row, row_index));
                Ok(DecodedRow { row, spill })
            }
            Err(error) => Err(Box::new((error, row.reference))),
        }
    }

    /// Whether a worker can encode row `row_index` from its cells: only a spill file
    /// still needs the record, and every cell is plain text.
    fn encodes(&self, row_index: u32, split: Split<'_>) -> bool {
        let text =
            |column: &Column| matches!(self.cells.get(row_index, column.index), Cell::Text(_));
        split.threads > 1
            && split
                .prepare
                .is_some_and(|prepare| prepare.text && !prepare.takes_rows.load(Ordering::Relaxed))
            && self.formulas.is_none()
            && self.settings.quantization.is_empty()
            && self.columns.iter().all(text)
    }

    /// The spilled form of a record whose cells are all text, and its size.
    fn encode(&self, row: &Row, row_index: u32) -> (Vec<u8>, usize) {
        let cells = self.columns.iter().map(|column| {
            let Cell::Text(text) = self.cells.get(row_index, column.index) else {
                unreachable!("every projected cell is text");
            };
            (column.label.as_str(), column.label_size, text)
        });
        crate::spill::encode_xlsx_text(row, self.date_system(), row_index + 1, cells)
    }

    /// Read every column of row `row_index` into `row`, with what each cell held
    /// unless `values_only`.
    fn fill(&self, row: &mut Row, row_index: u32, values_only: bool) -> Result<()> {
        for column in &self.columns {
            let Column {
                name,
                field,
                format,
                ..
            } = *column;
            let cell = self.cells.get(row_index, column.index);
            let formula = self.formula(row_index, column, cell)?;
            let (value, conversion) = match cell {
                Cell::Text(text) => {
                    limit(text.len() <= self.field_bytes, "XLSX field bytes")?;
                    (value_from_text(Some(text), name, field, format)?, None)
                }
                Cell::Data(data) => {
                    cell_value((name, field), data, format, self.settings, self.epoch1904)?
                }
            };
            row.fields.insert_borrowed(name, value);
            if values_only {
                continue;
            }
            let (kind, observed) = match cell {
                Cell::Text(text) => ("string", text.to_owned()),
                Cell::Data(data) => xlsx_observed(data),
            };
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
    fn formula(
        &self,
        row_index: u32,
        column: &Column<'_>,
        cell: Cell<'_>,
    ) -> Result<Option<&String>> {
        let formula = self.formula_text(row_index, column.index);
        if formula.is_some() {
            if matches!(cell, Cell::Data(Data::Empty)) {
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
        match self.cells.get(row_index, col) {
            Cell::Text(text) => Some(text),
            Cell::Data(Data::Empty) => Some(""),
            Cell::Data(_) => None,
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
    push_number(text, row_index + 1);
}

/// The cells of the declared worksheet: calamine's range, or a dense sheet
/// of plain text read in place.
pub(super) enum Cells {
    Range(calamine::Range<Data>),
    Inline(xlsx_inline::InlineSheet),
}

/// One cell of [`Cells`]. Text cells of either kind are [`Cell::Text`].
#[derive(Clone, Copy)]
pub(super) enum Cell<'a> {
    Text(&'a str),
    Data(&'a Data),
}

impl Cells {
    pub(super) fn end(&self) -> Option<(u32, u32)> {
        match self {
            Cells::Range(range) => range.end(),
            Cells::Inline(sheet) => Some(sheet.end()),
        }
    }
    pub(super) fn get(&self, row: u32, col: u32) -> Cell<'_> {
        match self {
            Cells::Range(range) => match range.get_value((row, col)) {
                Some(Data::String(text)) => Cell::Text(text),
                Some(data) => Cell::Data(data),
                None => Cell::Data(&Data::Empty),
            },
            Cells::Inline(sheet) => sheet
                .text(row, col)
                .map_or(Cell::Data(&Data::Empty), Cell::Text),
        }
    }
}

/// Append the decimal digits of `n`.
fn push_number(text: &mut String, n: u32) {
    let mut digits = [0u8; 10];
    text.push_str(crate::spill::decimal_digits(n, &mut digits));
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

/// The cells and formulas of `sheet`. With `beside` the formulas are taken from
/// a reader of their own at the same time; the cells' error still reports first.
fn xlsx_cells(
    book: &mut Xlsx<Cursor<&[u8]>>,
    bytes: &[u8],
    sheet: &str,
    cancel: &AtomicBool,
    beside: bool,
) -> Result<(calamine::Range<Data>, calamine::Range<String>)> {
    std::thread::scope(|scope| {
        let ahead = beside
            .then(|| {
                crate::parallel::spawn(scope, move || {
                    let mut book: Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(bytes))
                        .map_err(xlsx_reader_error)?;
                    book.worksheet_formula(sheet).map_err(xlsx_reader_error)
                })
            })
            .flatten();
        let range = book.worksheet_range(sheet).map_err(xlsx_reader_error);
        let formulas = ahead.map(|thread| match thread.join() {
            Ok(formulas) => formulas,
            Err(panic) => std::panic::resume_unwind(panic),
        });
        let range = range?;
        check_cancel(cancel)?;
        let formulas = match formulas {
            Some(formulas) => formulas?,
            None => book.worksheet_formula(sheet).map_err(xlsx_reader_error)?,
        };
        Ok((range, formulas))
    })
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
