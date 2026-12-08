//! Fast path for a single dense worksheet of plain inline strings. Any
//! other package, coordinate layout or cell representation uses Calamine.

use crate::model::Limits;
use calamine::{Data, Range};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use std::{
    io::{Cursor, Read},
    ops::Range as Span,
    sync::atomic::{AtomicBool, Ordering},
};
use zip::ZipArchive;

pub(super) const SHEET_PART: &str = "xl/worksheets/sheet1.xml";
const OFFICE_DOCUMENT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
const WORKSHEET: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";

/// Establish that the declared sheet resolves to the one worksheet part
/// the fast path can decode. The package has one workbook relationship and
/// one sheet relationship, with an exact link through the sheet's r:id.
pub(super) fn selects_inline_part(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    sheet: &str,
    limits: &Limits,
) -> bool {
    fn read_part(
        archive: &mut ZipArchive<Cursor<&[u8]>>,
        path: &str,
        limit: usize,
    ) -> Option<Vec<u8>> {
        let entry = archive.by_name(path).ok()?;
        if entry.size() > limit as u64 {
            return None;
        }
        let mut data = Vec::new();
        entry.take(limit as u64 + 1).read_to_end(&mut data).ok()?;
        (data.len() <= limit).then_some(data)
    }

    const PARTS: [&str; 5] = [
        "[Content_Types].xml",
        "_rels/.rels",
        "xl/workbook.xml",
        "xl/_rels/workbook.xml.rels",
        SHEET_PART,
    ];
    if archive.len() != PARTS.len()
        || !PARTS
            .iter()
            .all(|part| archive.index_for_name(part).is_some())
    {
        return false;
    }

    let limit = limits.xlsx_bytes.min(64 << 10);
    let mut selected = || -> Option<bool> {
        let root = read_part(archive, "_rels/.rels", limit)?;
        let (_, document_type, target) = relationship(&root)?;
        if document_type != OFFICE_DOCUMENT || target != "xl/workbook.xml" {
            return Some(false);
        }
        let workbook = read_part(archive, "xl/workbook.xml", limit)?;
        let sheet_element = single_leaf(&workbook, &["workbook", "sheets"], "sheet")?;
        let (mut name, mut relationship_id) = (None, None);
        for attr in sheet_element.attributes() {
            let attr = attr.ok()?;
            let value = attr.value.as_ref();
            if value.contains('&') {
                return Some(false);
            }
            match attr.key.as_ref() {
                "name" => name = Some(value.to_owned()),
                "r:id" => relationship_id = Some(value.to_owned()),
                "sheetId" => {}
                _ => return Some(false),
            }
        }
        let sheets = read_part(archive, "xl/_rels/workbook.xml.rels", limit)?;
        let (id, sheet_type, target) = relationship(&sheets)?;
        Some(
            name.as_deref() == Some(sheet)
                && relationship_id.as_deref() == Some(id.as_str())
                && sheet_type == WORKSHEET
                && target == "worksheets/sheet1.xml",
        )
    };
    selected().unwrap_or(false)
}

fn relationship(xml: &[u8]) -> Option<(String, String, String)> {
    let node = single_leaf(xml, &["Relationships"], "Relationship")?;
    let (mut id, mut kind, mut target) = (None, None, None);
    for attr in node.attributes() {
        let attr = attr.ok()?;
        let value = attr.value.as_ref();
        if value.contains('&') {
            return None;
        }
        match attr.key.as_ref() {
            "Id" => id = Some(value.to_owned()),
            "Type" => kind = Some(value.to_owned()),
            "Target" => target = Some(value.to_owned()),
            _ => return None,
        }
    }
    Some((id?, kind?, target?))
}

/// Accept only the given sequence of enclosing elements and a single leaf.
fn single_leaf<'a>(xml: &'a [u8], parents: &[&str], leaf: &str) -> Option<BytesStart<'a>> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);
    for &name in parents {
        if !matches!(reader.read_event().ok()?, Event::Start(e) if e.name().as_ref() == name) {
            return None;
        }
    }
    let Event::Empty(child) = reader.read_event().ok()? else {
        return None;
    };
    if child.name().as_ref() != leaf {
        return None;
    }
    for &name in parents.iter().rev() {
        if !matches!(reader.read_event().ok()?, Event::End(e) if e.name().as_ref() == name) {
            return None;
        }
    }
    matches!(reader.read_event().ok()?, Event::Eof).then_some(child)
}

pub(super) struct InlineSheet {
    data: Vec<u8>,
    cells: Vec<Span<usize>>,
    rows: u32,
    columns: u32,
}

impl InlineSheet {
    /// Validate the complete plain-text worksheet before materializing a range.
    /// Return the original bytes on any mismatch so the usual preflight can
    /// report the same error and enforce the same limits as before.
    pub(super) fn inspect(
        data: Vec<u8>,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Result<Self, Vec<u8>> {
        match inspect(&data, limits, cancel) {
            Some((cells, rows, columns)) => Ok(Self {
                data,
                cells,
                rows,
                columns,
            }),
            None => Err(data),
        }
    }

    pub(super) fn into_range(self, cancel: &AtomicBool) -> crate::model::Result<Range<Data>> {
        let mut range = Range::new((0, 0), (self.rows - 1, self.columns - 1));
        for (index, bytes) in self.cells.into_iter().enumerate() {
            if index % super::CHUNK_ROWS == 0 {
                super::check_cancel(cancel)?;
            }
            let row = (index / self.columns as usize) as u32;
            let column = (index % self.columns as usize) as u32;
            let text = std::str::from_utf8(&self.data[bytes]).expect("validated ASCII cell");
            range.set_value((row, column), Data::String(text.to_owned()));
        }
        Ok(range)
    }
}

fn consume(input: &mut &[u8], prefix: &[u8]) -> Option<()> {
    *input = input.strip_prefix(prefix)?;
    Some(())
}

fn row_number(input: &mut &[u8]) -> Option<u32> {
    let digits = input.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || input[0] == b'0' {
        return None;
    }
    let mut row = 0u32;
    for &digit in &input[..digits] {
        row = row.checked_mul(10)?.checked_add(u32::from(digit - b'0'))?;
    }
    *input = &input[digits..];
    Some(row)
}

fn column_number(input: &mut &[u8]) -> Option<u32> {
    let letters = input.iter().take_while(|b| b.is_ascii_uppercase()).count();
    let mut column = 0u32;
    for &letter in &input[..letters] {
        column = column
            .checked_mul(26)?
            .checked_add(u32::from(letter - b'A' + 1))?;
    }
    *input = &input[letters..];
    (column > 0).then_some(column)
}

fn inspect(
    data: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
) -> Option<(Vec<Span<usize>>, u32, u32)> {
    let mut rest = data;
    consume(&mut rest, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#)?;
    let (mut row, mut width) = (0u32, 0u32);
    let mut cells = Vec::new();
    while rest.starts_with(b"<row ") {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        row = row.checked_add(1)?;
        consume(&mut rest, br#"<row r=""#)?;
        if row_number(&mut rest)? != row {
            return None;
        }
        consume(&mut rest, br#"">"#)?;
        let mut column = 0u32;
        while rest.starts_with(b"<c ") {
            column = column.checked_add(1)?;
            if (row as usize).checked_mul(column as usize)? > limits.worksheet_cells
                || (row > 1 && column > width)
            {
                return None;
            }
            consume(&mut rest, br#"<c r=""#)?;
            if column_number(&mut rest)? != column || row_number(&mut rest)? != row {
                return None;
            }
            consume(&mut rest, br#"" t="inlineStr"><is><t>"#)?;
            // Only plain ASCII text without XML or OOXML escapes and without
            // whitespace at the ends is identical to a borrowed cell value.
            let length = rest[..rest.len().min(limits.field_bytes.saturating_add(1))]
                .iter()
                .position(|&b| {
                    !(b' '..=b'~').contains(&b) || matches!(b, b'<' | b'>' | b'&' | b'_')
                })?;
            if length == 0
                || length > limits.field_bytes
                || rest[0] == b' '
                || rest[length - 1] == b' '
            {
                return None;
            }
            let at = data.len() - rest.len();
            cells.push(at..at + length);
            rest = &rest[length..];
            consume(&mut rest, b"</t></is></c>")?;
        }
        if row == 1 {
            width = column;
        }
        if column != width || column == 0 {
            return None;
        }
        consume(&mut rest, b"</row>")?;
    }
    consume(&mut rest, b"</sheetData></worksheet>")?;
    (row > 0 && rest.is_empty()).then_some((cells, row, width))
}
