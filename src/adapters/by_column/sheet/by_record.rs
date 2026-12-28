//! Read the sheet of a workbook through Calamine, one record after another. Calamine knows
//! every way to write a workbook, and says when one is broken. It holds all cells of a sheet
//! at once, and takes them from one thread.
use super::super::super::{
    budgets::limit,
    check_cancel, err,
    formats::Formats,
    leave_out::NotRecords,
    schemas::{missing_column, unread_headers},
    xlsx::{SheetTexts, cell_address, column_label, range_address, xlsx_reader_error},
    xlsx_package::xlsx_preflight,
    xlsx_place::Place,
    xlsx_settings::XlsxSettings,
};
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::pieces::{Failure, Progress};
use super::super::takes::{Take, boxed};
use super::super::{Checked, GiveUp, Read, Workbook};
use crate::columns::{DateSystem, FormulaTexts, Formulas, Part, SheetColumn};
use crate::model::*;
use crate::placement::column;
use calamine::{Cell, Data, Dimensions, Range, Xlsx};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Read the records of the workbook `bytes`, up to one after which nothing can be read. A
/// source may have `most` of them. Also gives what the workbook says beside them, as far as
/// it was read. Fails when the file cannot count anymore.
pub(in super::super) fn by_record(
    (source, binding): (&Source, &Binding),
    (settings, formats): (&XlsxSettings, &Formats),
    bytes: &[u8],
    (policy, cancel): (&Policy, &AtomicBool),
    most: usize,
    (file, progress): (usize, &Progress),
) -> Read<(Vec<Part>, Workbook, Option<Failure>)> {
    if !progress.needs((file, 0)) {
        return Err(GiveUp);
    }
    let fields = source.projection.fields.iter();
    let takes = fields.map(|(name, field)| Take::new(name, field, formats));
    let mut records = OneByOne::new(takes.collect(), (file, 0), progress);
    let mut workbook = Workbook::default();
    // The formulas of the cells that fields read.
    let mut found = Vec::new();
    let read = || -> Checked<bool> {
        let sheet = Sheet::open(
            (source, binding),
            settings,
            bytes,
            (policy, cancel),
            &mut workbook,
        );
        let sheet = sheet.map_err(boxed)?;
        for row in sheet.rows.clone() {
            check_cancel(cancel).map_err(boxed)?;
            if sheet.is_left_out(row) {
                records.leave_out();
                continue;
            }
            records.number(u64::from(row) + 1);
            records.record(After::None, |at, take| {
                let cell = sheet.cell(row, at, take.name, policy.limits.field_bytes);
                let (cell, formula) = cell.map_err(|error| Wrong::Rest(boxed(error)))?;
                found.extend(formula);
                let added = take.cell(cell, settings, sheet.system);
                added.map_err(wrong)
            })?;
            if !records.needs_more() {
                return Ok(false);
            }
            if records.usable() > most {
                break;
            }
        }
        Ok(true)
    };
    // Calamine takes for granted that some parts of a package are as they should be.
    let (stop, panic) = match catch_unwind(AssertUnwindSafe(read)) {
        Ok(Ok(true)) => (None, None),
        Ok(Ok(false)) => return Err(GiveUp),
        Ok(Err(error)) => (Some(error), None),
        Err(panic) => {
            let error = err("INVALID_XLSX", "the workbook cannot be read");
            (Some(boxed(error)), Some(panic))
        }
    };
    if !found.is_empty() {
        let texts = found.iter().map(|cell| cell.get_value().len());
        let held = texts.sum::<usize>() + size_of_val(&*found);
        let read = move || FormulaTexts::from_sparse(found);
        workbook.formulas = Some(Arc::new(Formulas::new(held, read)));
    }
    let (parts, failure) = records.finish(stop, panic);
    Ok((parts, workbook, failure))
}

/// What an error of a field means for the sheet. When a setting is missing that says how to
/// read a cell, that is wrong with the binding, and not with the record.
fn wrong(error: Box<Error>) -> Wrong {
    match error.code.as_str() {
        "INVALID_BINDING" | "XLSX_QUANTIZATION_REQUIRED" => Wrong::Rest(error),
        _ => Wrong::Value(error),
    }
}

/// The cells of a workbook that a source reads.
struct Sheet<'a> {
    cells: Range<Data>,
    /// The formula of each cell, when the workbook has any.
    formulas: Option<Range<String>>,
    /// The workbook asks to be calculated again when it is opened, so the results stored
    /// with its formulas are not established.
    recalculates: bool,
    system: DateSystem,
    left_out: NotRecords<'a>,
    /// The rows below the names of the columns, from zero.
    rows: std::ops::RangeInclusive<u32>,
    /// The column that each field reads.
    columns: Vec<u32>,
    /// First included record and field that would read a covered merged cell.
    covered: Option<(u32, usize, Dimensions)>,
    sheet_name: String,
}

impl<'a> Sheet<'a> {
    /// Check all of the workbook `bytes`, and find the cells that `settings` name. Notes in
    /// `workbook` what is known of it.
    fn open(
        (source, binding): (&Source, &Binding),
        settings: &'a XlsxSettings,
        bytes: &[u8],
        (policy, cancel): (&Policy, &AtomicBool),
        workbook: &mut Workbook,
    ) -> Result<Self> {
        let package = xlsx_preflight(bytes, &policy.limits, &mut workbook.expanded, cancel)?;
        let book = calamine::open_workbook_from_rs(Cursor::new(bytes));
        let mut book: Xlsx<_> = book.map_err(xlsx_reader_error)?;
        let place = settings.wanted.find(&mut book, bytes)?;
        workbook.sheet.clone_from(&place.sheet);
        // The date system of the workbook part that Calamine actually finds and reads.
        let system = match book.has_1904_epoch() {
            true => DateSystem::From1904,
            false => DateSystem::From1900,
        };
        check_cancel(cancel)?;
        let mut texts = SheetTexts::new(&policy.limits, cancel);
        let cells = texts.cells(&mut book, &place.sheet)?;
        check_cancel(cancel)?;
        let formulas = package
            .has_formulas
            .then(|| texts.formulas(&mut book, &place.sheet));
        let formulas = formulas.transpose()?;
        let (Some((_, end_column)), Some(end_row)) = (cells.end(), place.end_row(&cells)) else {
            return Err(err("INVALID_PROJECTION", "worksheet has no header"));
        };
        Formats::from_binding(source, binding)?;
        let names = names(&cells, &place, end_column)?;
        let left_out = settings
            .leave_out
            .locate(|name| names.get(name).map(|column| *column as usize))?;
        let columns = columns(source, &names, policy)?;
        let of_fields = source.projection.fields.keys().zip(&columns);
        let of_fields = of_fields.map(|(name, column)| SheetColumn {
            position: *column,
            label: column_label(&place.sheet, *column),
            system,
            quantization: serde_json::json!(settings.quantization.get(name)),
        });
        workbook.columns = of_fields.collect();
        workbook.unread_columns = unread_headers(
            Adapter::Xlsx,
            source,
            names.keys().map(String::as_str),
            settings.leave_out.columns(),
        )
        .into_iter()
        .collect();
        let mut sheet = Self {
            cells,
            formulas,
            recalculates: package.full_calc_on_load,
            system,
            left_out,
            rows: place.header_row.saturating_add(1)..=end_row,
            columns,
            covered: None,
            sheet_name: place.sheet,
        };
        if package.has_merges {
            let merges = book
                .merge_cells_by_sheet_name(&sheet.sheet_name)
                .map_err(xlsx_reader_error)?;
            sheet.find_covered(&merges, cancel)?;
        }
        Ok(sheet)
    }

    fn find_covered(&mut self, merges: &[Dimensions], cancel: &AtomicBool) -> Result<()> {
        for &merge in merges {
            check_cancel(cancel)?;
            let (top, left) = merge.start;
            let (bottom, right) = merge.end;
            let fields = || {
                self.columns
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(move |&(_, column)| (left..=right).contains(&column))
            };
            let Some((field, column)) = fields().next() else {
                continue;
            };
            let mut start = top.max(*self.rows.start());
            // The top-left cell owns the value. Other cells in the merge are covered.
            let top_field = if start == top && column == left {
                match fields().find(|&(_, column)| column != left) {
                    Some((other, _)) => other,
                    None => {
                        start = start.saturating_add(1);
                        field
                    }
                }
            } else {
                field
            };
            let end = bottom.min(*self.rows.end());
            let end = self.covered.as_ref().map_or(end, |&(row, ..)| end.min(row));
            for row in start..=end {
                check_cancel(cancel)?;
                if self.is_left_out(row) {
                    continue;
                }
                let field = if row == top { top_field } else { field };
                if self
                    .covered
                    .as_ref()
                    .is_none_or(|&(r, f, _)| (row, field) < (r, f))
                {
                    self.covered = Some((row, field, merge));
                }
                break;
            }
        }
        Ok(())
    }

    /// What the field `name` reads in a row: the cell of its column, whose text may have up to
    /// `longest` bytes, and its formula. Formulas are never evaluated, so the workbook must
    /// hold a result for it that can be relied on.
    fn cell(
        &self,
        row: u32,
        field: usize,
        name: &str,
        longest: usize,
    ) -> Result<(&Data, Option<Cell<String>>)> {
        let place = (row, self.columns[field]);
        if let Some((r, f, merge)) = &self.covered
            && (row, field) == (*r, *f)
        {
            return Err(err(
                "XLSX_MERGED_CELL",
                format!(
                    "field {name}: {}!{} is covered by merged range {}",
                    self.sheet_name,
                    cell_address(place),
                    range_address(merge)
                ),
            )
            .with_remediation(
                "Unmerge the range and enter the intended value in each record's cell.",
            ));
        }
        let cell = self.cells.get_value(place).unwrap_or(&Data::Empty);
        let formula = self.formula(place);
        if formula.is_some() && *cell == Data::Empty {
            return Err(err(
                "FORMULA_CACHE_MISSING",
                format!(
                    "field {name}: formula requires a stored cached value; formulas are not evaluated"
                ),
            ));
        }
        if formula.is_some() && self.recalculates {
            return Err(err(
                "FORMULA_CACHE_UNCERTAIN",
                "workbook requests recalculation on load, so stored formula results are not established",
            ));
        }
        if let Data::String(text) = cell {
            limit(text.len() <= longest, "XLSX field bytes")?;
        }
        let formula = formula.map(|formula| Cell::new(place, formula.clone()));
        Ok((cell, formula))
    }

    fn formula(&self, place: (u32, u32)) -> Option<&String> {
        let formula = self.formulas.as_ref()?.get_value(place)?;
        (!formula.is_empty()).then_some(formula)
    }

    /// Whether the binding says that a row is no record.
    fn is_left_out(&self, row: u32) -> bool {
        self.left_out.has(|column| {
            let place = (row, column as u32);
            // The result of a formula may be missing, and would then pass for a blank cell.
            if self.formula(place).is_some() {
                return None;
            }
            match self.cells.get_value(place) {
                Some(Data::String(text)) => Some(text),
                Some(Data::Empty) | None => Some(""),
                Some(_) => None,
            }
        })
    }
}

/// The position of each column by its name in the header row.
fn names(cells: &Range<Data>, place: &Place, end: u32) -> Result<BTreeMap<String, u32>> {
    let mut names = BTreeMap::new();
    for column in place.columns(end) {
        if let Some(Data::String(name)) = cells.get_value((place.header_row, column))
            && names.insert(name.clone(), column).is_some()
        {
            return Err(err("INVALID_XLSX", "duplicate worksheet header"));
        }
    }
    Ok(names)
}

/// Find the column of every field.
fn columns(source: &Source, names: &BTreeMap<String, u32>, policy: &Policy) -> Result<Vec<u32>> {
    let column = |(name, field): (&String, &Field)| {
        let header = column(Adapter::Xlsx, field);
        names.get(header).copied().ok_or_else(|| {
            let names = names.keys().map(String::as_str);
            missing_column("XLSX column", name, header, source, names, policy)
        })
    };
    source.projection.fields.iter().map(column).collect()
}
