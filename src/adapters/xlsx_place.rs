//! Which cells of a workbook a binding reads: a sheet by its name or position, or a named
//! range or table, and where the names of the columns are in it.
use super::{err, xlsx::xlsx_reader_error};
use crate::model::*;
use crate::validation::known_names;
use calamine::{Reader, SheetType, Xlsx};
use std::io::{Cursor, Read, Seek};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(super) const SHEET: &str = "sheet";
pub(super) const RANGE: &str = "range";
pub(super) const XLSX_HEADER_ROW: &str = "header_row";

/// The most rows and columns that a sheet can have.
const ROWS: u32 = 1 << 20;
const COLUMNS: u32 = 1 << 14;

/// How a binding names a sheet.
enum SheetIs {
    Named(String),
    /// Its position among the worksheets, counted from one.
    At(usize),
}

/// What a binding says of the cells to read, before the workbook is opened.
pub(super) struct Wanted {
    sheet: Option<SheetIs>,
    range: Option<String>,
    /// The row with the names of the columns, from zero, in the range or else in the sheet.
    header_row: u32,
}

/// The cells of one workbook that are read. Rows and columns count from zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) sheet: String,
    /// Where the range starts.
    pub(super) top: u32,
    /// The row of the sheet that has the names of the columns.
    pub(super) header_row: u32,
    /// The last row and column, which a whole sheet has no bound for.
    pub(super) last_row: u32,
    first_column: u32,
    last_column: u32,
}

impl Place {
    /// All of a sheet from its header row on.
    pub(super) fn whole(sheet: String, header_row: u32) -> Self {
        Self {
            sheet,
            top: 0,
            header_row,
            last_row: u32::MAX,
            first_column: 0,
            last_column: u32::MAX,
        }
    }

    #[inline(always)]
    pub(super) fn has_column(&self, column: u32) -> bool {
        self.first_column <= column && column <= self.last_column
    }

    /// Its columns in a sheet whose last one is `end`.
    pub(super) fn columns(&self, end: u32) -> std::ops::RangeInclusive<u32> {
        self.first_column..=self.last_column.min(end)
    }

    /// The last row that has a value. A range can go on below its records, and what a sheet
    /// has beside a range does not count.
    pub(super) fn end_row(&self, cells: &calamine::Range<calamine::Data>) -> Option<u32> {
        let (end_row, end_column) = cells.end()?;
        if (self.first_column, self.last_column, self.last_row) == (0, u32::MAX, u32::MAX) {
            return Some(end_row);
        }
        let end = end_row.min(self.last_row);
        let has_value = |row: &u32| {
            self.columns(end_column).any(|column| {
                let cell = cells.get_value((*row, column));
                cell.is_some_and(|cell| *cell != calamine::Data::Empty)
            })
        };
        // Without a record, the row with the names is the last.
        let found = (self.header_row..=end).rev().find(has_value);
        Some(found.unwrap_or(self.header_row))
    }
}

impl Wanted {
    pub(super) fn from_binding(binding: &Binding) -> Result<Self> {
        let sheet = match binding.settings.get(SHEET) {
            None => None,
            Some(serde_json::Value::String(name)) => Some(SheetIs::Named(name.clone())),
            Some(value) => {
                let at = value.as_u64().and_then(|at| usize::try_from(at).ok());
                let at = at.filter(|at| *at > 0).ok_or_else(|| {
                    invalid("XLSX sheet must be a name, or a position counted from 1".into())
                        .with_remediation("The first worksheet is 1, as rows count from 1 too.")
                })?;
                Some(SheetIs::At(at))
            }
        };
        let range = match binding.settings.get(RANGE) {
            None => None,
            Some(value) => {
                let name = value.as_str().filter(|name| !name.is_empty());
                let name = name.ok_or_else(|| {
                    invalid("XLSX range must be the name of a named range or table".into())
                })?;
                Some(name.to_owned())
            }
        };
        let header_row = match binding.settings.get(XLSX_HEADER_ROW) {
            None => 1,
            Some(row) => row
                .as_u64()
                .and_then(|row| u32::try_from(row).ok())
                .filter(|row| *row > 0)
                .ok_or_else(|| invalid("header_row out of range".into()))?,
        };
        Ok(Self {
            sheet,
            range,
            header_row: header_row - 1,
        })
    }

    /// Whether it says neither a sheet nor a range.
    pub(super) fn is_open(&self) -> bool {
        self.sheet.is_none() && self.range.is_none()
    }

    pub(super) fn header_row(&self) -> u32 {
        self.header_row
    }

    /// Find the cells in `book`, whose package is `bytes`.
    pub(super) fn find<R: Read + Seek>(&self, book: &mut Xlsx<R>, bytes: &[u8]) -> Result<Place> {
        let sheet = match &self.sheet {
            None => None,
            Some(sheet) => Some(sheet.find(book)?),
        };
        let Some(range) = &self.range else {
            let sheet = sheet.ok_or_else(|| invalid("XLSX sheet or range must be named".into()))?;
            return Ok(Place::whole(sheet, self.header_row));
        };
        let blocks = blocks(book, bytes)?;
        let on_sheet = |block: &&Block| match (&sheet, &block.cells) {
            (Some(sheet), Some(cells)) => cells.sheet == *sheet,
            _ => true,
        };
        let mut found = blocks.iter().filter(|block| block.name == *range);
        let Some(first) = found.clone().find(on_sheet) else {
            let on = sheet.as_ref();
            let on = on.map_or(String::new(), |sheet| format!(" on sheet {sheet}"));
            let known = blocks.iter().filter(on_sheet).filter(|b| b.is_listed());
            let known: Vec<_> = known.map(|block| block.name.as_str()).collect();
            return Err(invalid(format!(
                "the workbook has no named range or table {range}{on}; {}",
                match known.is_empty() {
                    true => "it has none".to_owned(),
                    false => known_names(range, &known),
                }
            )));
        };
        if found.any(|block| on_sheet(&block) && block.cells != first.cells) {
            return Err(
                invalid(format!("the workbook has several ranges named {range}")).with_remediation(
                    "Name the sheet too. A sheet can have a range of its own by a name.",
                ),
            );
        }
        let cells = first.cells.as_ref().ok_or_else(|| {
            invalid(format!("{range} is not the name of one block of cells")).with_remediation(
                "Iresiphi evaluates no formulas, so the range has to name its cells, such as Sheet1!$B$4:$F$90.",
            )
        })?;
        if !first.has_header {
            return Err(
                invalid(format!("the table {range} has no header row")).with_remediation(
                    "Turn on the header row of the table in Excel, or name the sheet and its header_row.",
                ),
            );
        }
        let header_row = cells.top.saturating_add(self.header_row);
        if header_row > cells.last_row {
            return Err(invalid(format!(
                "header_row {} is below the last row of {range}",
                self.header_row + 1
            ))
            .with_remediation("With a range, header_row counts from its first row."));
        }
        Ok(Place {
            header_row,
            ..cells.clone()
        })
    }
}

impl SheetIs {
    fn find<R: Read + Seek>(&self, book: &Xlsx<R>) -> Result<String> {
        let sheets = worksheets(book);
        match self {
            // One that has no cells is found too, and then has no header.
            Self::Named(name) if book.sheet_names().contains(name) => Ok(name.clone()),
            Self::Named(name) => {
                let known: Vec<_> = sheets.iter().map(String::as_str).collect();
                Err(invalid(format!(
                    "declared XLSX sheet {name} does not exist; {}",
                    known_names(name, &known)
                )))
            }
            Self::At(at) => sheets.get(at - 1).cloned().ok_or_else(|| {
                let count = sheets.len();
                invalid(format!(
                    "declared XLSX sheet {at} does not exist; the workbook has {count}"
                ))
            }),
        }
    }
}

/// The sheets that have cells, in the order of the workbook. A chart can have a sheet of
/// its own, which is not one of them.
pub(super) fn worksheets<R: Read + Seek>(book: &Xlsx<R>) -> Vec<String> {
    let sheets = book.sheets_metadata().iter();
    let sheets = sheets.filter(|sheet| sheet.typ == SheetType::WorkSheet);
    sheets.map(|sheet| sheet.name.clone()).collect()
}

/// The names that a binding can give as a range, each with its sheet.
pub(super) fn range_names<R: Read + Seek>(
    book: &mut Xlsx<R>,
    bytes: &[u8],
) -> Result<Vec<(String, String)>> {
    let blocks = blocks(book, bytes)?.into_iter();
    let blocks = blocks.filter(|block| block.is_listed() && block.has_header);
    let names = blocks.filter_map(|block| Some((block.cells?.sheet, block.name)));
    Ok(names.collect())
}

/// Something in a workbook that has a name.
struct Block {
    name: String,
    /// None when it is not one block of cells of the workbook, such as a formula.
    cells: Option<Place>,
    has_header: bool,
}

impl Block {
    /// Whether a person gave it its name. Excel names print areas and filters itself.
    fn is_listed(&self) -> bool {
        self.cells.is_some() && !self.name.starts_with("_xlnm.")
    }
}

/// All named ranges and tables.
fn blocks<R: Read + Seek>(book: &mut Xlsx<R>, bytes: &[u8]) -> Result<Vec<Block>> {
    let sheets = worksheets(book);
    let names = book.defined_names().iter();
    let mut blocks: Vec<Block> = names
        .map(|(name, refers_to)| Block {
            name: name.clone(),
            cells: cells_of(refers_to).filter(|cells| sheets.contains(&cells.sheet)),
            has_header: true,
        })
        .collect();
    let tables = tables(bytes)?;
    if tables.is_empty() {
        return Ok(blocks);
    }
    // Calamine follows the relationships from a sheet to its tables, but takes for granted
    // that a package is put together as it should be.
    let loaded = catch_unwind(AssertUnwindSafe(|| book.load_tables()));
    loaded
        .map_err(|_| err("INVALID_XLSX", "the tables of the workbook cannot be read"))?
        .map_err(xlsx_reader_error)?;
    for sheet in sheets {
        for name in book.table_names_in_sheet(&sheet) {
            for table in tables.iter().filter(|table| table.name == *name) {
                let place = block_of(&table.range, sheet.clone());
                let mut place = place.ok_or_else(|| {
                    err(
                        "INVALID_XLSX",
                        format!("the table {name} has no valid range"),
                    )
                })?;
                // The totals below a table are no records.
                place.last_row = place.last_row.saturating_sub(table.totals);
                blocks.push(Block {
                    name: name.clone(),
                    cells: Some(place),
                    has_header: table.has_header,
                });
            }
        }
    }
    Ok(blocks)
}

/// What the part of a table says of it.
struct Table {
    name: String,
    range: String,
    has_header: bool,
    totals: u32,
}

/// The tables in a package. Calamine finds them too, but gives where they are only together
/// with all of their cells.
fn tables(bytes: &[u8]) -> Result<Vec<Table>> {
    /// More than the first element of a table takes.
    const START_BYTES: u64 = 1 << 14;
    let broken = |e: zip::result::ZipError| err("INVALID_XLSX", e.to_string());
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(broken)?;
    let mut tables = Vec::new();
    for at in 0..archive.len() {
        let entry = archive.by_index(at).map_err(broken)?;
        let mut start = Vec::new();
        entry
            .take(START_BYTES)
            .read_to_end(&mut start)
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        tables.extend(table(&start));
    }
    Ok(tables)
}

/// The table whose part starts with `start`. None for another part.
fn table(start: &[u8]) -> Option<Table> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(start);
    let mut buffer = Vec::new();
    let root = loop {
        buffer.clear();
        match reader.read_event_into(&mut buffer).ok()? {
            Event::Start(root) => break root.into_owned(),
            Event::Eof | Event::Empty(_) => return None,
            _ => {}
        }
    };
    if root.local_name().as_ref() != "table" {
        return None;
    }
    let text = |name: &str| {
        let value = root.try_get_attribute(name).ok()??.value;
        quick_xml::escape::unescape(&value)
            .ok()
            .map(|text| text.into_owned())
    };
    let count = |name: &str, unsaid: u32| text(name).map_or(Some(unsaid), |n| n.parse().ok());
    Some(Table {
        name: text("displayName")?,
        range: text("ref")?,
        has_header: count("headerRowCount", 1)? > 0,
        totals: count("totalsRowCount", 0)?,
    })
}

/// The cells that a name refers to, such as `'My sheet'!$A$4:$F$90`.
fn cells_of(refers_to: &str) -> Option<Place> {
    let (sheet, range) = refers_to.rsplit_once('!')?;
    let quoted = sheet.strip_prefix('\'').and_then(|s| s.strip_suffix('\''));
    let sheet = quoted.map_or_else(|| sheet.to_owned(), |sheet| sheet.replace("''", "'"));
    block_of(range, sheet)
}

/// The cells of `sheet` in a range such as `A4:F90`, or in whole columns or rows.
fn block_of(range: &str, sheet: String) -> Option<Place> {
    let (first, last) = range.split_once(':').unwrap_or((range, range));
    let is_one = !range.contains(':');
    let (first, last) = (corner(first)?, corner(last)?);
    let bounds = |first: Option<u32>, last: Option<u32>| match (first, last) {
        (Some(first), Some(last)) => Some((first.min(last), first.max(last))),
        // A name for a single column has a colon too.
        (None, None) if !is_one => Some((0, u32::MAX)),
        _ => None,
    };
    let (first_column, last_column) = bounds(first.0, last.0)?;
    let (top, last_row) = bounds(first.1, last.1)?;
    Some(Place {
        sheet,
        top,
        header_row: top,
        last_row,
        first_column,
        last_column,
    })
}

/// The column and the row of `$A$4`, or only one of them.
fn corner(text: &str) -> Option<(Option<u32>, Option<u32>)> {
    let text = text.strip_prefix('$').unwrap_or(text);
    let letters = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    let (column, row) = text.split_at(letters);
    let row = match column.is_empty() {
        true => row,
        false => row.strip_prefix('$').unwrap_or(row),
    };
    let digits = row.bytes().all(|byte| byte.is_ascii_digit());
    if letters > 3 || row.len() > 7 || !digits || text.is_empty() {
        return None;
    }
    let column = column.bytes().fold(0, |all, letter| {
        all * 26 + u32::from(letter.to_ascii_uppercase() - b'A') + 1
    });
    let row = match row {
        "" => 0,
        row => row.parse().ok().filter(|row| *row > 0)?,
    };
    (column <= COLUMNS && row <= ROWS).then_some((column.checked_sub(1), row.checked_sub(1)))
}

fn invalid(message: String) -> Error {
    err("INVALID_BINDING", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_refers_to_one_block_of_cells() {
        let found = |text: &str| {
            let place = cells_of(text)?;
            let columns = (place.first_column, place.last_column);
            Some((place.sheet, columns, (place.top, place.last_row)))
        };
        let all = u32::MAX;
        let known = [
            ("Data!$B$4:$F$90", "Data", (1, 5), (3, 89)),
            ("'It''s mine!'!$A$1:$AB$2", "It's mine!", (0, 27), (0, 1)),
            ("Data!$C$3", "Data", (2, 2), (2, 2)),
            ("Data!$B:$D", "Data", (1, 3), (0, all)),
            ("Data!$4:$9", "Data", (0, all), (3, 8)),
            ("Data!C9:A1", "Data", (0, 2), (0, 8)),
        ];
        for (text, sheet, columns, rows) in known {
            assert_eq!(found(text), Some((sheet.into(), columns, rows)), "{text}");
        }
        for text in [
            "0.2",
            "#REF!",
            "Data!#REF!",
            "OFFSET(Data!$A$1,0,0,5,2)",
            "Data!$A:$B$4",
            "Data!$A",
            "Data!$A$0:$B$2",
            "Data!$XFE$1",
            "Data!$A$1:$B$2:$C$3",
            "Data!",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }
}
