//! What a workbook says about how to read its sheet: which parts of the package have the
//! sheet and the texts that its cells share, how its styles show numbers, and how it counts
//! days.
//!
//! Calamine answers this, so that the sheet is read as the reader of single records reads
//! it. It is asked about small workbooks: they have the parts of the real one that it looks
//! at first, and short parts in the place of those that take long to read. What such a part
//! holds says which one it stands for.
use super::super::{
    check_cancel, xlsx_package,
    xlsx_place::{Place, Wanted},
};
use super::scan::PADDING;
use super::shared_texts::SharedTexts;
use super::{GiveUp, Read};
use crate::columns::{DateSystem, FormulaTexts};
use crate::model::*;
use bytes::Bytes;
use calamine::{Data, Reader as _, Xlsx};
use std::io::{Cursor, Read as _, Write as _};
use std::sync::atomic::AtomicBool;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

/// How a style shows a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shows {
    Number,
    Date,
    Duration,
}

/// The most styles that a workbook may have.
const MOST_STYLES: usize = 1 << 16;

/// A workbook whose sheet can be read.
pub(super) struct Package {
    archive: ZipArchive<Cursor<Bytes>>,
    /// The bytes that its parts expand to together.
    pub(super) expanded: usize,
    /// The part that is the sheet, and the one that has the texts its cells share.
    sheet: usize,
    /// Which of its cells are read.
    pub(super) place: Place,
    shared: Option<usize>,
    /// Parts that no one has looked at.
    pub(super) unread: Vec<usize>,
    /// How each style shows a number. A workbook may have more styles than these.
    pub(super) styles: Vec<Shows>,
    pub(super) system: DateSystem,
    /// Whether it asks to be calculated again when it is opened, so that the results stored
    /// with its formulas may be old.
    pub(super) recalculates: bool,
}

/// What a part has, by its name.
enum Has {
    Sheet,
    SharedTexts,
    /// What Calamine never looks at, and may be large.
    Unused,
    /// XML that it may look at.
    Small,
    /// Something else.
    Other,
}

impl Has {
    fn of(name: &str) -> Self {
        let name = name.replace('\\', "/").to_ascii_lowercase();
        let (folder, file) = name.rsplit_once('/').unwrap_or(("", &name));
        if !file.ends_with(".xml") {
            return match file.ends_with(".rels") {
                true => Self::Small,
                false => Self::Other,
            };
        }
        if folder == "worksheets" || folder.ends_with("/worksheets") {
            Self::Sheet
        } else if file == "sharedstrings.xml" {
            Self::SharedTexts
        } else if file.starts_with("pivotcache") || file == "calcchain.xml" {
            Self::Unused
        } else {
            Self::Small
        }
    }
}

impl Package {
    /// Open a workbook and find out what it says about the sheet with the cells that are `wanted`.
    pub(super) fn open(
        file: Bytes,
        wanted: &Wanted,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Read<Self> {
        let mut archive = ZipArchive::new(Cursor::new(file)).map_err(|_| GiveUp)?;
        if archive.has_duplicate_names() {
            return Err(GiveUp);
        }
        let mut expanded = 0u64;
        let mut parts = Vec::with_capacity(archive.len());
        for at in 0..archive.len() {
            let entry = archive.by_index_raw(at).map_err(|_| GiveUp)?;
            expanded = expanded.checked_add(entry.size()).ok_or(GiveUp)?;
            parts.push(entry.name().map_err(|_| GiveUp)?.into_owned());
        }
        let expanded = usize::try_from(expanded).map_err(|_| GiveUp)?;
        if expanded > limits.xlsx_bytes {
            return Err(GiveUp);
        }
        let mut recalculates = false;
        let mut unread = Vec::new();
        let mut stand_in = StandIn::default();
        for (at, name) in parts.into_iter().enumerate() {
            let has = Has::of(&name);
            if matches!(has, Has::Sheet | Has::SharedTexts | Has::Unused) {
                unread.push(at);
            }
            let content = match has {
                Has::Unused => continue,
                Has::Sheet => Content::Sheet(at),
                Has::SharedTexts => Content::SharedTexts(at),
                Has::Small | Has::Other => {
                    let content = checked(&mut archive, at, limits, cancel)?;
                    // A sheet is only known by the folder it is in.
                    if content.is_sheet {
                        return Err(GiveUp);
                    }
                    recalculates |= content.recalculates;
                    if matches!(has, Has::Other) {
                        continue;
                    }
                    Content::Same(content.bytes)
                }
            };
            stand_in.parts.push((name, content));
        }
        let found = stand_in.parts_of(wanted)?;
        unread.retain(|at| *at != found.sheet && Some(*at) != found.shared);
        Ok(Self {
            archive,
            expanded,
            sheet: found.sheet,
            shared: found.shared,
            unread,
            styles: stand_in.styles(&found.place.sheet, found.sheet)?,
            place: found.place,
            system: found.system,
            recalculates,
        })
    }

    /// Check a part that nothing is read from, as it is checked for the reader of single
    /// records.
    pub(super) fn check(&self, part: usize, limits: &Limits, cancel: &AtomicBool) -> Read<()> {
        checked(&mut self.archive.clone(), part, limits, cancel).map(drop)
    }

    /// Read the texts that cells share.
    pub(super) fn shared_texts(&self, limits: &Limits, cancel: &AtomicBool) -> Read<SharedTexts> {
        let Some(part) = self.shared else {
            return Ok(SharedTexts::default());
        };
        let mut archive = self.archive.clone();
        let entry = archive.by_index(part).map_err(|_| GiveUp)?;
        let size = usize::try_from(entry.size()).map_err(|_| GiveUp)?;
        let mut text = Vec::with_capacity(size + PADDING);
        // One byte more than the part says it has shows that it says so wrongly.
        let mut entry = entry.take(size as u64 + 1);
        entry.read_to_end(&mut text).map_err(|_| GiveUp)?;
        if text.len() != size {
            return Err(GiveUp);
        }
        text.resize(size + PADDING, 0);
        SharedTexts::read(text, size, limits, cancel)
    }

    /// Have `read` expand the sheet, which says it has the size that it is given.
    pub(super) fn read_sheet<T>(
        &self,
        read: impl FnOnce(&mut dyn std::io::Read, usize) -> Read<T>,
    ) -> Read<T> {
        let mut archive = self.archive.clone();
        let mut entry = archive.by_index(self.sheet).map_err(|_| GiveUp)?;
        let size = usize::try_from(entry.size()).map_err(|_| GiveUp)?;
        read(&mut entry, size)
    }
}

struct Checked {
    bytes: Vec<u8>,
    is_sheet: bool,
    recalculates: bool,
}

/// Expand a part and check it. It has the size it says.
fn checked(
    archive: &mut ZipArchive<Cursor<Bytes>>,
    part: usize,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Read<Checked> {
    check_cancel(cancel).map_err(|_| GiveUp)?;
    let mut entry = archive.by_index(part).map_err(|_| GiveUp)?;
    let name = entry.name().map_err(|_| GiveUp)?.into_owned();
    let size = entry.size();
    let bytes = xlsx_package::expand(&mut entry, size, limits, &mut 0, cancel);
    let bytes = bytes.map_err(|_| GiveUp)?;
    let found = xlsx_package::inspect_part(&name, &bytes, limits, cancel).map_err(|_| GiveUp)?;
    match bytes.len() as u64 == size {
        true => Ok(Checked {
            bytes,
            is_sheet: found.as_ref().is_some_and(|part| part.is_worksheet),
            recalculates: found.is_some_and(|part| part.full_calc_on_load),
        }),
        false => Err(GiveUp),
    }
}

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

/// The parts of a workbook that Calamine is asked about, in the order of the real one.
#[derive(Default)]
struct StandIn {
    parts: Vec<(String, Content)>,
}

/// The bytes of a small part, or what stands in the place of another, by its number.
enum Content {
    Same(Vec<u8>),
    Sheet(usize),
    SharedTexts(usize),
}

/// What Calamine takes for the sheet, the texts that cells share, and the first day.
struct Found {
    sheet: usize,
    place: Place,
    shared: Option<usize>,
    system: DateSystem,
}

impl StandIn {
    /// The workbook that has the rows that `rows` gives for each sheet.
    fn packed(&self, rows: impl Fn(usize) -> String) -> Read<Vec<u8>> {
        let parts = self.parts.iter().map(|(name, content)| {
            let bytes = match content {
                Content::Same(bytes) => bytes.clone(),
                Content::Sheet(at) => sheet_of(&rows(*at)).into_bytes(),
                Content::SharedTexts(at) => shared_of(&format!("<si><t>{at}</t></si>")).into(),
            };
            (name.as_str(), bytes)
        });
        packed(parts)
    }

    /// Find the parts of the sheet with the cells that are `wanted`.
    fn parts_of(&self, wanted: &Wanted) -> Read<Found> {
        let mut parts = self.parts.iter();
        let shares = parts.any(|(_, content)| matches!(content, Content::SharedTexts(_)));
        let package = self.packed(|at| {
            let shared = match shares {
                true => "<c r=\"B1\" t=\"s\"><v>0</v></c>",
                false => "",
            };
            format!("<row r=\"1\"><c r=\"A1\"><v>{at}</v></c>{shared}</row>")
        })?;
        let mut book = opened(package.clone())?;
        let place = wanted.find(&mut book, &package).map_err(|_| GiveUp)?;
        let cells = book.worksheet_range(&place.sheet).map_err(|_| GiveUp)?;
        let Some(Data::Float(part)) = cells.get_value((0, 0)) else {
            return Err(GiveUp);
        };
        let shared = match cells.get_value((0, 1)) {
            Some(Data::String(text)) => Some(text.parse().map_err(|_| GiveUp)?),
            _ => None,
        };
        Ok(Found {
            sheet: *part as usize,
            place,
            shared,
            system: match book.has_1904_epoch() {
                true => DateSystem::From1904,
                false => DateSystem::From1900,
            },
        })
    }

    /// How each style of the workbook shows a number, asked with a cell for each in `sheet`,
    /// which is part `part`.
    fn styles(&self, sheet: &str, part: usize) -> Read<Vec<Shows>> {
        let of_part = |(name, content): &(String, Content)| match content {
            Content::Same(bytes) if name.to_ascii_lowercase().ends_with("styles.xml") => {
                bytes.windows(3).filter(|at| at == b"xf ").count()
            }
            _ => 0,
        };
        // Without any, a cell can still say that it has the first.
        let count = 1 + self.parts.iter().map(of_part).max().unwrap_or(0);
        if count > MOST_STYLES {
            return Err(GiveUp);
        }
        let package = self.packed(|at| {
            let rows = (0..if at == part { count } else { 0 }).map(|style| {
                let row = style + 1;
                format!("<row r=\"{row}\"><c r=\"A{row}\" s=\"{style}\"><v>1</v></c></row>")
            });
            rows.collect()
        })?;
        let mut book = opened(package)?;
        let cells = book.worksheet_range(sheet).map_err(|_| GiveUp)?;
        let shows = (0..count).map(|style| match cells.get_value((style as u32, 0)) {
            Some(Data::Float(_)) => Ok(Shows::Number),
            Some(Data::DateTime(number)) if number.is_duration() => Ok(Shows::Duration),
            Some(Data::DateTime(_)) => Ok(Shows::Date),
            _ => Err(GiveUp),
        });
        shows.collect()
    }
}

fn sheet_of(rows: &str) -> String {
    format!("<worksheet xmlns=\"{MAIN}\"><sheetData>{rows}</sheetData></worksheet>")
}

fn shared_of(items: &str) -> String {
    format!("<sst xmlns=\"{MAIN}\">{items}</sst>")
}

/// Open a workbook of these parts.
fn open<'p>(parts: impl Iterator<Item = (&'p str, Vec<u8>)>) -> Read<Xlsx<Cursor<Vec<u8>>>> {
    opened(packed(parts)?)
}

fn opened(package: Vec<u8>) -> Read<Xlsx<Cursor<Vec<u8>>>> {
    calamine::open_workbook_from_rs(Cursor::new(package)).map_err(|_| GiveUp)
}

/// The package that has these parts.
fn packed<'p>(parts: impl Iterator<Item = (&'p str, Vec<u8>)>) -> Read<Vec<u8>> {
    let mut package = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in parts {
        package.start_file(name, options).map_err(|_| GiveUp)?;
        package.write_all(&bytes).map_err(|_| GiveUp)?;
    }
    Ok(package.finish().map_err(|_| GiveUp)?.into_inner())
}

/// The formulas of `sheet` in the workbook `file`, which was read already. They are those that
/// Calamine makes of cells that share one.
pub(super) fn formulas(file: Bytes, sheet: &str) -> FormulaTexts {
    let book = calamine::open_workbook_from_rs(Cursor::new(file));
    let mut book: Xlsx<_> = book.expect("the workbook was opened before");
    let formulas = book.worksheet_formula(sheet);
    formulas.expect("the cells of the sheet were read before")
}

/// What Calamine reads for texts, each given by what stands between the tags of its `si` or
/// `is` element. [`super::xml_text::element_end`] found where each ends.
pub(super) fn texts_of<'t>(
    items: impl ExactSizeIterator<Item = &'t [u8]>,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Read<Vec<String>> {
    const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let count = items.len();
    let mut shared = String::new();
    for item in items {
        shared += "<si>";
        shared += std::str::from_utf8(item).map_err(|_| GiveUp)?;
        shared += "</si>";
    }
    let shared = shared_of(&shared).into_bytes();
    // This also counts the bytes of each text.
    let name = "xl/sharedStrings.xml";
    xlsx_package::inspect_part(name, &shared, limits, cancel).map_err(|_| GiveUp)?;
    let relations = |kind: &str, target: &str| {
        format!(
            "<Relationships><Relationship Id=\"a\" Type=\"{OFFICE}/{kind}\" Target=\"{target}\"/></Relationships>"
        )
        .into_bytes()
    };
    let book = format!(
        "<workbook xmlns=\"{MAIN}\" xmlns:r=\"{OFFICE}\"><sheets><sheet name=\"a\" sheetId=\"1\" r:id=\"a\"/></sheets></workbook>"
    );
    let rows = (0..count).map(|at| {
        let row = at + 1;
        format!("<row r=\"{row}\"><c r=\"A{row}\" t=\"s\"><v>{at}</v></c></row>")
    });
    let rows: String = rows.collect();
    let parts = [
        (
            "_rels/.rels",
            relations("officeDocument", "xl/workbook.xml"),
        ),
        ("xl/workbook.xml", book.into_bytes()),
        (
            "xl/_rels/workbook.xml.rels",
            relations("worksheet", "worksheets/sheet1.xml"),
        ),
        (name, shared),
        ("xl/worksheets/sheet1.xml", sheet_of(&rows).into_bytes()),
    ];
    let mut book = open(parts.into_iter())?;
    let cells = book.worksheet_range("a").map_err(|_| GiveUp)?;
    let texts = (0..count).map(|at| match cells.get_value((at as u32, 0)) {
        Some(Data::String(text)) => Ok(text.clone()),
        _ => Err(GiveUp),
    });
    texts.collect()
}

#[cfg(test)]
mod tests {
    use super::super::xml_text::decoded;
    use super::*;

    #[test]
    fn texts_are_what_calamine_makes_of_them() {
        let read = |items: &[&str]| {
            let items = items.iter().map(|item| item.as_bytes());
            texts_of(items, &Limits::default(), &AtomicBool::new(false))
        };
        let items = [
            "<t>plain</t>",
            "<t>  around  </t>",
            "<t xml:space=\"preserve\">  around  </t>",
            "<r><rPr><b/></rPr><t>two </t></r><r><t xml:space=\"preserve\"> runs</t></r>",
            "<t>漢字</t><rPh sb=\"0\" eb=\"2\"><t>かんじ</t></rPh>",
            "<t>a_x000D_\nb</t>",
            "",
            "<t/>",
        ];
        let expected = [
            "plain",
            "around",
            "  around  ",
            "two runs",
            "漢字",
            "a\r\nb",
            "",
            "",
        ];
        assert_eq!(read(&items).unwrap(), expected);
        assert_eq!(read(&["<t>a</b>"]), Err(GiveUp));
        assert_eq!(read(&["<t>a &unknown; b</t>"]), Err(GiveUp));
        assert_eq!(read(&[]), Ok(Vec::new()));
        let mut limits = Limits::default();
        limits.field_bytes = 4;
        let long = texts_of(
            [&b"<t>long</t>"[..]].into_iter(),
            &limits,
            &AtomicBool::new(false),
        );
        assert_eq!(long, Ok(vec!["long".into()]));
        let long = texts_of(
            [&b"<t>longe</t>"[..]].into_iter(),
            &limits,
            &AtomicBool::new(false),
        );
        assert_eq!(long, Err(GiveUp));
    }

    /// Every text is decoded here as Calamine does it, or left to it.
    #[test]
    fn decoded_texts_are_what_calamine_makes_of_them() {
        let pieces = [
            "a",
            " ",
            "\t",
            "\n",
            "\r",
            "&amp;",
            "&lt;",
            "&gt;",
            "&quot;",
            "&apos;",
            "&#233;",
            "&#xE9;",
            "&#x1F600;",
            "&#32;",
            "&#10;",
            "&#13;",
            "&#95;x0041_",
            "_x0041_",
            "_",
            "x",
            "é",
            ">",
        ];
        let mut raws: Vec<String> = Vec::new();
        for a in pieces {
            for b in pieces {
                raws.extend(pieces.map(|c| format!("{a}{b}{c}")));
            }
        }
        for trims in [true, false] {
            let space = if trims { "" } else { " xml:space=\"preserve\"" };
            let items = raws.iter().map(|raw| format!("<t{space}>{raw}</t>"));
            let items: Vec<String> = items.collect();
            let items = items.iter().map(|item| item.as_bytes());
            let expected = texts_of(items, &Limits::default(), &AtomicBool::new(false)).unwrap();
            let mut beside = Vec::new();
            let mut left = 0;
            for (raw, expected) in raws.iter().zip(&expected) {
                let Some(span) = decoded(raw.as_bytes(), trims, &mut beside) else {
                    left += 1;
                    continue;
                };
                let spans = [span];
                let found = crate::columns::Spans::new(&[], &beside, &spans, 1);
                assert_eq!(found.text(0), expected.as_bytes(), "{raw:?}");
            }
            assert!(left < raws.len() / 2, "{left} of {}", raws.len());
        }
        let mut beside = Vec::new();
        for left in [
            "&unknown;",
            "&",
            "&amp",
            "&#;",
            "&#x;",
            "&#0;",
            "&#xD800;",
            "&#x110000;",
            "&#+5;",
            "&#99999999;",
            "&#X41;",
            "\u{1}",
            "&AMP;",
        ] {
            assert_eq!(decoded(left.as_bytes(), true, &mut beside), None, "{left}");
        }
        assert!(beside.is_empty());
    }
}
