//! Fast path for a single dense worksheet of plain inline strings. Any
//! other package, coordinate layout or cell representation uses Calamine.

use crate::model::Limits;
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

/// A dense worksheet whose every cell is plain text, read in place.
pub(super) struct InlineSheet {
    data: String,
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
        let parts = (data.len() / PART_BYTES).clamp(1, crate::parallel::workers());
        match inspect(&data, limits, cancel, parts) {
            // The accepted grammar is ASCII throughout.
            Some((cells, rows, columns)) => Ok(Self {
                data: String::from_utf8(data).expect("validated ASCII worksheet"),
                cells,
                rows,
                columns,
            }),
            None => Err(data),
        }
    }

    /// Zero-based last row and column.
    pub(super) fn end(&self) -> (u32, u32) {
        (self.rows - 1, self.columns - 1)
    }

    /// Text of the zero-based cell, if it lies inside the sheet.
    pub(super) fn text(&self, row: u32, column: u32) -> Option<&str> {
        if row >= self.rows || column >= self.columns {
            return None;
        }
        let index = row as usize * self.columns as usize + column as usize;
        Some(&self.data[self.cells[index].clone()])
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

/// Whether `text` starts with a character written as `_xHHHH_`, by its code in UTF-16. Any
/// other underscore stands for itself.
#[inline]
pub(super) fn is_escape(text: &[u8]) -> bool {
    match text.first_chunk::<7>() {
        Some([b'_', b'x', code @ .., b'_']) => code.iter().all(u8::is_ascii_hexdigit),
        _ => false,
    }
}

/// How much plain text `text` starts with, when something else follows it there.
fn plain_length(text: &[u8]) -> Option<usize> {
    let ends = |b: &u8| !(b' '..=b'~').contains(b) || matches!(b, b'<' | b'>' | b'&' | b'_');
    let mut from = 0;
    loop {
        let end = from + text[from..].iter().position(ends)?;
        if text[end] != b'_' || is_escape(&text[end..]) {
            return Some(end);
        }
        from = end + 1;
    }
}

pub(super) const HEAD: &[u8] =
    br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#;
const TAIL: &[u8] = b"</sheetData></worksheet>";
pub(super) const ROW: &[u8; 8] = br#"<row r=""#;
/// Smallest part of a worksheet's rows that one thread inspects.
const PART_BYTES: usize = 1 << 20;

/// The cells of a worksheet made only of dense rows of plain inline text, its
/// row count and its width.
///
/// The rows are inspected in parts on several threads. Text in an accepted
/// cell never contains `<`, so every `<row r="` of an accepted sheet starts a
/// row, and the parts are cut there. Each part must hold whole consecutive
/// rows of the first row's width, and each part must start at the row after
/// the last of the part before it, so a sheet is accepted exactly when one
/// pass over all of it accepts it.
fn inspect(
    data: &[u8],
    limits: &Limits,
    cancel: &AtomicBool,
    parts: usize,
) -> Option<(Vec<Span<usize>>, u32, u32)> {
    let body = HEAD.len()..data.len().checked_sub(TAIL.len())?;
    if !data.starts_with(HEAD) || !data.ends_with(TAIL) || body.start > body.end {
        return None;
    }
    // The first row sets the width every row must have.
    let width = {
        let mut rest = &data[body.clone()];
        let mut cells = Vec::new();
        rows(data, &mut rest, 1, None, limits, cancel, &mut cells)?.1
    };
    let mut cuts = vec![body.start];
    for n in 1..parts {
        let from = (body.start + body.len() * n / parts).max(*cuts.last()?);
        match data[from..body.end]
            .windows(ROW.len())
            .position(|w| w == ROW)
        {
            Some(at) if from + at > *cuts.last()? => cuts.push(from + at),
            _ => {}
        }
    }
    cuts.push(body.end);
    let inspect_part = |part: Span<usize>| {
        let mut rest = &data[part];
        let mut cells = Vec::new();
        let first = {
            let mut peek = rest.strip_prefix(ROW)?;
            row_number(&mut peek)?
        };
        let (last, _) = rows(
            data,
            &mut rest,
            first,
            Some(width),
            limits,
            cancel,
            &mut cells,
        )?;
        rest.is_empty().then_some((first, last, cells))
    };
    let inspected: Vec<Option<(u32, u32, Vec<Span<usize>>)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = cuts
            .windows(2)
            .skip(1)
            .map(|cut| {
                let part = cut[0]..cut[1];
                let run = part.clone();
                crate::parallel::spawn(scope, move || inspect_part(run)).ok_or(part)
            })
            .collect();
        let mut inspected = vec![inspect_part(cuts[0]..cuts[1])];
        for handle in handles {
            inspected.push(match handle {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(part) => inspect_part(part),
            });
        }
        inspected
    });
    let total: usize = inspected.iter().flatten().map(|part| part.2.len()).sum();
    let mut next = 1u32;
    let mut cells = Vec::new();
    for part in inspected {
        let (first, last, part_cells) = part?;
        if first != next {
            return None;
        }
        next = last.checked_add(1)?;
        if cells.is_empty() {
            cells = part_cells;
            cells.reserve_exact(total.saturating_sub(cells.len()));
        } else {
            cells.extend_from_slice(&part_cells);
        }
    }
    let rows = next - 1;
    ((rows as usize).checked_mul(width as usize)? <= limits.worksheet_cells)
        .then_some((cells, rows, width))
}

/// Inspect the consecutive rows numbered from `row` at the start of `rest`,
/// each `width` cells wide, or only the first row when no width is given.
/// Cells are recorded as spans of `data`, which `rest` is part of. Returns
/// the last row's number and width.
fn rows(
    data: &[u8],
    rest: &mut &[u8],
    mut row: u32,
    width: Option<u32>,
    limits: &Limits,
    cancel: &AtomicBool,
    cells: &mut Vec<Span<usize>>,
) -> Option<(u32, u32)> {
    let most = if width.is_some() { u32::MAX } else { 1 };
    let mut inspected = None;
    for _ in 0..most {
        if !rest.starts_with(b"<row ") {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        consume(rest, ROW)?;
        if row_number(rest)? != row {
            return None;
        }
        consume(rest, br#"">"#)?;
        let mut column = 0u32;
        while rest.starts_with(b"<c ") {
            column = column.checked_add(1)?;
            if (row as usize).checked_mul(column as usize)? > limits.worksheet_cells
                || width.is_some_and(|width| column > width)
            {
                return None;
            }
            consume(rest, br#"<c r=""#)?;
            if column_number(rest)? != column || row_number(rest)? != row {
                return None;
            }
            consume(rest, br#"" t="inlineStr"><is><t>"#)?;
            // Only plain ASCII text without XML or OOXML escapes and without
            // whitespace at the ends is identical to a borrowed cell value.
            let most = rest.len().min(limits.field_bytes.saturating_add(1));
            let length = plain_length(&rest[..most])?;
            if length == 0
                || length > limits.field_bytes
                || rest[0] == b' '
                || rest[length - 1] == b' '
            {
                return None;
            }
            let at = rest.as_ptr() as usize - data.as_ptr() as usize;
            cells.push(at..at + length);
            *rest = &rest[length..];
            consume(rest, b"</t></is></c>")?;
        }
        if column == 0 || width.is_some_and(|width| column != width) {
            return None;
        }
        consume(rest, b"</row>")?;
        inspected = Some((row, column));
        row = row.checked_add(1)?;
    }
    inspected
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dense sheet of `rows` rows (the first a header) of three text
    /// cells, with `edit` applied to each row's XML.
    fn sheet(rows: u32, edit: impl Fn(u32, String) -> String) -> Vec<u8> {
        let mut xml = String::from_utf8(HEAD.to_vec()).unwrap();
        for row in 1..=rows {
            let cells: String = ["A", "B", "C"]
                .iter()
                .map(|column| {
                    format!(
                        r#"<c r="{column}{row}" t="inlineStr"><is><t>{column} {row}</t></is></c>"#
                    )
                })
                .collect();
            xml.push_str(&edit(row, format!(r#"<row r="{row}">{cells}</row>"#)));
        }
        xml.push_str(std::str::from_utf8(TAIL).unwrap());
        xml.into_bytes()
    }

    fn inspected(data: &[u8], limits: &Limits, parts: usize) -> Option<(Vec<String>, u32, u32)> {
        let (cells, rows, width) = inspect(data, limits, &AtomicBool::new(false), parts)?;
        let text = cells
            .into_iter()
            .map(|span| String::from_utf8(data[span].to_vec()).unwrap())
            .collect();
        Some((text, rows, width))
    }

    /// Inspection in parts accepts and rejects exactly the sheets one pass
    /// does, and finds the same cells.
    #[test]
    fn parts_agree_with_one_pass() {
        let limits = Limits::default();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("dense", sheet(400, |_, row| row)),
            ("one row", sheet(1, |_, row| row)),
            (
                "a missing row",
                sheet(400, |row, xml| if row == 250 { String::new() } else { xml }),
            ),
            (
                "a narrower row",
                sheet(400, |row, xml| {
                    if row == 300 {
                        xml.replace(r#"<c r="C300" t="inlineStr"><is><t>C 300</t></is></c>"#, "")
                    } else {
                        xml
                    }
                }),
            ),
            (
                "an escaped cell",
                sheet(400, |row, xml| {
                    if row == 350 {
                        xml.replace("B 350", "B &amp; 350")
                    } else {
                        xml
                    }
                }),
            ),
            (
                "text after the rows",
                sheet(400, |row, xml| if row == 400 { xml + "<x/>" } else { xml }),
            ),
            ("no rows", sheet(0, |_, row| row)),
        ];
        for (name, data) in cases {
            let whole = inspected(&data, &limits, 1);
            for parts in [2, 3, 7, 64] {
                assert_eq!(
                    inspected(&data, &limits, parts),
                    whole,
                    "{name} in {parts} parts"
                );
            }
            assert_eq!(
                whole.is_some(),
                matches!(name, "dense" | "one row"),
                "{name}"
            );
        }
        let (cells, rows, width) = inspected(&sheet(400, |_, row| row), &limits, 7).unwrap();
        assert_eq!((rows, width, cells.len()), (400, 3, 1200));
        assert_eq!(cells[3..6], ["A 2", "B 2", "C 2"]);
        assert_eq!(cells[1199], "C 400");
    }

    /// The columns of most workbooks have names with underscores.
    #[test]
    fn an_underscore_ends_plain_text_only_where_an_escape_starts() {
        let plain = ["customer_id", "_", "a__b_", "_x00e_", "_X0041_", "_x00g1_"];
        for text in plain {
            let cell = format!("{text}</t>");
            assert_eq!(plain_length(cell.as_bytes()), Some(text.len()), "{text}");
        }
        for (text, length) in [("_x0041_", 0), ("a_b_x00fF_c", 3), ("__x005F_", 1)] {
            let cell = format!("{text}</t>");
            assert_eq!(plain_length(cell.as_bytes()), Some(length), "{text}");
        }
        assert_eq!(plain_length(b"cut_x00"), None);
        let named = |name: &'static str| {
            sheet(400, move |row, xml| match row {
                1 => xml.replace("B 1", name),
                _ => xml,
            })
        };
        let limits = Limits::default();
        let (cells, ..) = inspected(&named("supplier_id"), &limits, 4).unwrap();
        assert_eq!(cells[1], "supplier_id");
        assert_eq!(inspected(&named("supplier_x0041_"), &limits, 4), None);
    }

    #[test]
    fn parts_count_every_cell_toward_the_range_limit() {
        let data = sheet(400, |_, row| row);
        let mut limits = Limits::default();
        limits.worksheet_cells = 1200;
        assert!(inspected(&data, &limits, 4).is_some());
        limits.worksheet_cells = 1199;
        for parts in [1, 4] {
            assert_eq!(inspected(&data, &limits, parts), None);
        }
    }
}
