//! What the readers of workbooks share: how columns are named, what an error of Calamine
//! says, and taking the cells of a sheet within the limits.
use super::{budgets::check_held, check_cancel, err, xlsx_package::xlsx_xml_error};
use crate::model::{Error, Limits, Result};
use calamine::{Cell, Data, DataRef, Range, Xlsx, XlsxCellReader, XlsxError};
use std::io::{Read, Seek};
use std::sync::atomic::AtomicBool;

/// The address of the cells of a column, up to the number of their row.
pub(super) fn column_label(sheet: &str, index: u32) -> String {
    format!("{sheet}!{}", column_letters(index))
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

pub(super) fn cell_address((row, column): (u32, u32)) -> String {
    format!("{}{}", column_letters(column), u64::from(row) + 1)
}

pub(super) fn range_address(area: &calamine::Dimensions) -> String {
    format!("{}:{}", cell_address(area.start), cell_address(area.end))
}

/// Takes the cells of one sheet from Calamine. Many cells can share one text or formula, and
/// each gets a copy, so a small file can ask for any amount of memory. The copies are counted
/// as they are made.
pub(super) struct SheetTexts<'a> {
    limits: &'a Limits,
    cancel: &'a AtomicBool,
    /// The bytes of the copies.
    held: usize,
}

impl<'a> SheetTexts<'a> {
    pub(super) fn new(limits: &'a Limits, cancel: &'a AtomicBool) -> Self {
        let held = 0;
        Self {
            limits,
            cancel,
            held,
        }
    }

    fn hold(&mut self, bytes: usize) -> Result<()> {
        self.held = self.held.saturating_add(bytes);
        check_held(self.held, self.limits.retained_bytes)
    }

    /// What `Xlsx::worksheet_range` gives.
    pub(super) fn cells<S: Read + Seek>(
        &mut self,
        book: &mut Xlsx<S>,
        sheet: &str,
    ) -> Result<Range<Data>> {
        let Some(mut reader) = cells_reader(book, sheet)? else {
            return Ok(Range::default());
        };
        let mut cells = Vec::new();
        while let Some(cell) = reader.next_cell().map_err(xlsx_reader_error)? {
            check_cancel(self.cancel)?;
            let value = match cell.get_value() {
                DataRef::Empty => continue,
                DataRef::SharedString(text) => {
                    self.hold(text.len())?;
                    Data::String((*text).to_owned())
                }
                value => value.clone().into(),
            };
            cells.push(Cell::new(cell.get_position(), value));
        }
        Ok(Range::from_sparse(cells))
    }

    /// What `Xlsx::worksheet_formula` gives.
    pub(super) fn formulas<S: Read + Seek>(
        &mut self,
        book: &mut Xlsx<S>,
        sheet: &str,
    ) -> Result<Range<String>> {
        let Some(mut reader) = cells_reader(book, sheet)? else {
            return Ok(Range::default());
        };
        let mut formulas = Vec::new();
        while let Some(cell) = reader.next_formula().map_err(xlsx_reader_error)? {
            check_cancel(self.cancel)?;
            if !cell.get_value().is_empty() {
                self.hold(cell.get_value().len())?;
                formulas.push(cell);
            }
        }
        Ok(Range::from_sparse(formulas))
    }
}

/// None for a sheet that has no cells, such as a chart.
fn cells_reader<'b, S: Read + Seek>(
    book: &'b mut Xlsx<S>,
    sheet: &str,
) -> Result<Option<XlsxCellReader<'b, S>>> {
    match book.worksheet_cells_reader(sheet) {
        Ok(reader) => Ok(Some(reader)),
        Err(XlsxError::NotAWorksheet(_)) => Ok(None),
        Err(error) => Err(xlsx_reader_error(error)),
    }
}

pub(super) fn xlsx_reader_error(error: XlsxError) -> Error {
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
