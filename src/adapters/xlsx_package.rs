//! Check the parts of a workbook before anything expands them: their sizes, their
//! XML, and whether the sheet has a layout the fast reader can take.
use super::{budgets::limit, check_cancel, err, xlsx_inline};
use crate::model::*;
use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::sync::atomic::AtomicBool;

fn xml_attr<'a>(
    event: &'a quick_xml::events::BytesStart<'_>,
    name: &str,
) -> Result<Option<Cow<'a, str>>> {
    for attribute in event.attributes() {
        let a = attribute.map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        if a.key.as_ref() == name {
            return a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(Some)
                .map_err(xlsx_xml_error);
        }
    }
    Ok(None)
}

pub(super) fn xlsx_xml_error(error: quick_xml::Error) -> Error {
    use quick_xml::escape::{EscapeError, ParseCharRefError};
    let message = match error {
        quick_xml::Error::Escape(EscapeError::UnrecognizedEntity(range, _)) => {
            format!("unrecognized XML entity at {range:?}")
        }
        quick_xml::Error::Escape(EscapeError::InvalidCharRef(
            ParseCharRefError::InvalidCodepoint(_),
        )) => "invalid Unicode code point in XML character reference".into(),
        _ => error.to_string(),
    };
    err("INVALID_XLSX", message)
}

pub(super) fn coordinate(text: &str) -> Result<(usize, usize)> {
    let mut col = 0usize;
    let mut split = 0;
    for b in text.bytes() {
        if b.is_ascii_uppercase() {
            col = col
                .checked_mul(26)
                .and_then(|x| x.checked_add((b - b'A' + 1) as usize))
                .ok_or_else(|| err("RESOURCE_LIMIT", "worksheet coordinate overflow"))?;
            split += 1;
        } else {
            break;
        }
    }
    let row = text[split..]
        .parse::<usize>()
        .map_err(|_| err("INVALID_XLSX", "invalid cell coordinate"))?;
    if col == 0 || row == 0 {
        return Err(err("INVALID_XLSX", "invalid cell coordinate"));
    }
    Ok((row, col))
}

/// Workbook facts established by preflight that calamine does not expose.
pub(super) struct XlsxPreflight {
    pub(super) has_formulas: bool,
    /// A workbook part asks consumers to recalculate on load, so stored formula
    /// results are placeholders whose presence cannot be trusted.
    pub(super) full_calc_on_load: bool,
    pub(super) inline_sheet: Option<xlsx_inline::InlineSheet>,
}

/// Decoded byte length of an XML entity or character reference.
fn xlsx_reference_bytes(reference: &quick_xml::events::BytesRef<'_>) -> Result<usize> {
    if reference.is_char_ref() {
        return reference
            .resolve_char_ref()
            .map_err(xlsx_xml_error)?
            .map(char::len_utf8)
            .ok_or_else(|| err("INVALID_XLSX", "invalid XML character reference"));
    }
    Ok(1)
}

/// Decompress every part of a workbook and check it before calamine allocates a range
/// for the sheet. Every part counts against the budget for expanded bytes.
///
/// Worksheets are identified by their root element, not by a conventional part name, so
/// relocating a sheet (calamine follows package relationships) cannot bypass the limits
/// on cells. Parts that are not named `.xml` are inspected only when their content is a
/// worksheet.
pub(super) fn xlsx_preflight(
    bytes: &[u8],
    limits: &Limits,
    expanded: &mut usize,
    cancel: &AtomicBool,
    selected_sheet: Option<&str>,
) -> Result<XlsxPreflight> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("INVALID_XLSX", e.to_string()))?;
    let inline = selected_sheet
        .is_some_and(|sheet| xlsx_inline::selects_inline_part(&mut archive, sheet, limits));
    let mut found = XlsxPreflight {
        has_formulas: false,
        full_calc_on_load: false,
        inline_sheet: None,
    };
    for i in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive
            .by_index(i)
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        limit(
            entry.size() <= limits.xlsx_bytes as u64,
            "XLSX advertised entry bytes",
        )?;
        let name = entry
            .name()
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?
            .into_owned();
        let size = entry.size();
        let mut data = expand(&mut entry, size, limits, expanded, cancel)?;
        if inline && name == xlsx_inline::SHEET_PART {
            data = match xlsx_inline::InlineSheet::inspect(data, limits, cancel) {
                Ok(sheet) => {
                    found.inline_sheet = Some(sheet);
                    continue;
                }
                Err(data) => data,
            };
        }
        if let Some(part) = inspect_part(&name, &data, limits, cancel)? {
            found.has_formulas |= part.has_formulas;
            found.full_calc_on_load |= part.full_calc_on_load;
        }
    }
    Ok(found)
}

/// Check the expanded part `name`. None for one that is no XML.
pub(super) fn inspect_part(
    name: &str,
    data: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<Option<Part>> {
    // Malformed `.xml` parts fail; other parts only matter if they hold a worksheet.
    let strict = name.to_ascii_lowercase().ends_with(".xml");
    let text = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let starts_xml = text.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<');
    match strict || starts_xml {
        true => Part::inspect(data, strict, limits, cancel).map(Some),
        false => Ok(None),
    }
}

/// Fail when a workbook says it is over a limit, from the sizes of its parts and the
/// start of each, where a worksheet declares its range. It is checked in full when it
/// is read, so whatever else is wrong with it is left until then.
pub(super) fn check_declared_size(
    file: std::fs::File,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<()> {
    const START_BYTES: u64 = 4096;
    let Ok(mut archive) = zip::ZipArchive::new(std::io::BufReader::new(file)) else {
        return Ok(());
    };
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            return Ok(());
        };
        limit(
            entry.size() <= limits.xlsx_bytes as u64,
            "XLSX advertised entry bytes",
        )?;
        let mut start = Vec::new();
        if entry.take(START_BYTES).read_to_end(&mut start).is_err() {
            return Ok(());
        }
        match Part::inspect(&start, false, limits, cancel) {
            Err(error) if error.code == "RESOURCE_LIMIT" => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// The expanded bytes of one part that says it has `size`, counted in `expanded`.
pub(super) fn expand(
    entry: &mut impl Read,
    size: u64,
    limits: &Limits,
    expanded: &mut usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    // Grown as it is read, the buffer would end up to twice the size of the part. The
    // size is what the workbook says, so it may be wrong and reserving it may fail.
    let allowed = limits.xlsx_bytes.saturating_sub(*expanded);
    let _ = data.try_reserve_exact(allowed.min(usize::try_from(size).unwrap_or(usize::MAX)));
    let mut chunk = [0u8; 65536];
    loop {
        check_cancel(cancel)?;
        let n = entry
            .read(&mut chunk)
            .map_err(|e| err("INVALID_XLSX", e.to_string()))?;
        if n == 0 {
            return Ok(data);
        }
        *expanded = expanded.saturating_add(n);
        limit(
            *expanded <= limits.xlsx_bytes,
            "aggregate actual XLSX decompression bytes",
        )?;
        data.extend_from_slice(&chunk[..n]);
    }
}

/// One XML part while its elements are read.
#[derive(Default)]
pub(super) struct Part {
    /// The part is named `.xml`, so it has to be well formed whatever it holds.
    strict: bool,
    root_seen: bool,
    pub(super) is_worksheet: bool,
    is_workbook: bool,
    pub(super) has_formulas: bool,
    pub(super) full_calc_on_load: bool,
    /// Extent of the cells seen, and how many there are.
    max_row: usize,
    max_col: usize,
    pub(super) cells: usize,
    /// The cell being read.
    cell: Option<OpenCell>,
    in_value: bool,
    /// Bytes of the text field being read. The runs of a rich text (`si` or `is`) are
    /// one field; any other element starts a new one.
    field_bytes: usize,
    in_rich_text: bool,
}

/// What a cell that is being read has held so far.
#[derive(Default)]
struct OpenCell {
    has_formula: bool,
    has_value: bool,
    /// The stored value has text.
    has_text: bool,
    /// The cell holds a string, for which an empty stored value is a result too.
    is_string: bool,
}

impl Part {
    /// Read the part's XML. A part that is not `strict` is left as soon as it turns
    /// out not to be a worksheet.
    fn inspect(data: &[u8], strict: bool, limits: &Limits, cancel: &AtomicBool) -> Result<Self> {
        use quick_xml::events::Event;
        let mut part = Self {
            strict,
            ..Self::default()
        };
        let mut reader = quick_xml::Reader::from_reader(data);
        loop {
            check_cancel(cancel)?;
            let event = match reader.read_event() {
                Ok(event) => event,
                Err(e) if strict || part.root_seen => return Err(xlsx_xml_error(e)),
                Err(_) => return Ok(part),
            };
            match event {
                Event::Text(e) => part.text(e.len(), limits)?,
                Event::CData(e) => part.text(e.len(), limits)?,
                Event::GeneralRef(e) => part.text(xlsx_reference_bytes(&e)?, limits)?,
                Event::Start(e) => part.start(&e, false, limits)?,
                Event::Empty(e) => part.start(&e, true, limits)?,
                Event::End(e) => part.end(e.local_name().as_ref())?,
                Event::DocType(_) => {
                    return Err(err("INVALID_XLSX", "XML document types are forbidden"));
                }
                Event::Eof => return Ok(part),
                _ => {}
            }
            if part.root_seen && !part.matters() {
                return Ok(part);
            }
        }
    }

    fn matters(&self) -> bool {
        self.strict || self.is_worksheet
    }

    fn text(&mut self, bytes: usize, limits: &Limits) -> Result<()> {
        self.field_bytes = self.field_bytes.saturating_add(bytes);
        limit(
            self.field_bytes <= limits.field_bytes,
            "XLSX field/token bytes",
        )?;
        if self.in_value
            && bytes > 0
            && let Some(cell) = &mut self.cell
        {
            cell.has_text = true;
        }
        Ok(())
    }

    fn start(
        &mut self,
        element: &quick_xml::events::BytesStart<'_>,
        empty: bool,
        limits: &Limits,
    ) -> Result<()> {
        let name = element.local_name();
        let name = name.as_ref();
        if matches!(name, "si" | "is") {
            self.in_rich_text = !empty;
            self.field_bytes = 0;
        } else if !self.in_rich_text {
            self.field_bytes = 0;
        }
        if !self.root_seen {
            self.root_seen = true;
            self.is_worksheet = matches!(name, "worksheet" | "dialogsheet");
            self.is_workbook = name == "workbook";
            if !self.matters() {
                return Ok(());
            }
        }
        match name {
            "calcPr" if self.is_workbook => {
                let asked = xml_attr(element, "fullCalcOnLoad")?;
                self.full_calc_on_load |= matches!(asked.as_deref(), Some("1" | "true"));
            }
            "dimension" if self.is_worksheet => {
                if let Some(range) = xml_attr(element, "ref")? {
                    let end = range.rsplit(':').next().unwrap_or(&range);
                    let (rows, cols) = coordinate(end)?;
                    let cells = rows.checked_mul(cols);
                    limit(
                        cells.is_some_and(|n| n <= limits.worksheet_cells),
                        "worksheet declared range cells",
                    )?;
                }
            }
            "c" if self.is_worksheet => self.start_cell(element, empty, limits)?,
            "f" => {
                self.has_formulas = true;
                if let Some(cell) = &mut self.cell {
                    cell.has_formula = true;
                }
            }
            // An empty `<v/>` holds no stored value.
            "v" if !empty => {
                if let Some(cell) = &mut self.cell {
                    cell.has_value = true;
                    self.in_value = true;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Count a cell and the range it extends the sheet to.
    fn start_cell(
        &mut self,
        element: &quick_xml::events::BytesStart<'_>,
        empty: bool,
        limits: &Limits,
    ) -> Result<()> {
        self.in_value = false;
        self.cell = None;
        let is_string = xml_attr(element, "t")?.as_deref() == Some("str");
        if !empty {
            self.cell = Some(OpenCell {
                is_string,
                ..OpenCell::default()
            });
        }
        self.cells += 1;
        let reference = xml_attr(element, "r")?.ok_or_else(|| {
            err(
                "INVALID_XLSX",
                "cell coordinates required for bounded range preflight",
            )
        })?;
        let (row, col) = coordinate(&reference)?;
        self.max_row = self.max_row.max(row);
        self.max_col = self.max_col.max(col);
        let range = self.max_row.checked_mul(self.max_col);
        limit(
            self.cells <= limits.worksheet_cells
                && range.is_some_and(|n| n <= limits.worksheet_cells),
            "worksheet cell/range limit",
        )
    }

    fn end(&mut self, name: &str) -> Result<()> {
        if matches!(name, "si" | "is") {
            self.in_rich_text = false;
        }
        if !self.in_rich_text {
            self.field_bytes = 0;
        }
        match name {
            "v" => self.in_value = false,
            "c" => {
                if let Some(cell) = self.cell.take()
                    && cell.has_formula
                    && !(cell.has_value && (cell.has_text || cell.is_string))
                {
                    return Err(err(
                        "FORMULA_CACHE_MISSING",
                        "formula requires an unambiguous stored cached value; formulas are not evaluated",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }
}
