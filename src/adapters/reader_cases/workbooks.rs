//! Random workbooks, written the ways that different programs write them.
use super::*;

/// The sheet's name has characters that JSON escapes.
const SHEET: &str = "Re\"view\\";

/// The ranges of the sheet that have a name.
const RANGES: [(&str, &str); 3] = [
    ("Top", "$A$1:$Z$30"),
    ("Below", "$A$3:$H$30"),
    ("Middle", "$C$4:$E$8"),
];

/// Stands between the parts of a workbook in the text that has all of them: the sheet, the
/// texts that its cells share, its styles, and what [`extras`] adds.
const NEXT_PART: &str = "\u{f8fe}";

/// The styles that cells have by number: for plain numbers, days, days with a time, times
/// that passed, and numbers with two places.
const STYLES: &str = r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="2"><numFmt numFmtId="164" formatCode="yyyy\-mm\-dd\ hh:mm"/><numFmt numFmtId="165" formatCode="[h]:mm:ss"/></numFmts><cellStyleXfs count="1"><xf numFmtId="0"/></cellStyleXfs><cellXfs count="5"><xf numFmtId="0" xfId="0"/><xf numFmtId="14" xfId="0" applyNumberFormat="1"/><xf numFmtId="164" xfId="0"/><xf numFmtId="165" xfId="0"/><xf numFmtId="2" xfId="0"/></cellXfs></styleSheet>"#;
const DAY: usize = 1;
const TIME: usize = 2;
const DURATION: usize = 3;
const PLACES: usize = 4;

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// Write the workbook that has these parts. One with a sheet alone has nothing else.
pub(in crate::adapters) fn workbook(text: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let relations = "http://schemas.openxmlformats.org/package/2006/relationships";
    let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let mut own: Vec<Vec<u8>> = vec![Vec::new()];
    for byte in text {
        let part = own.last_mut().unwrap();
        part.push(*byte);
        if part.ends_with(NEXT_PART.as_bytes()) {
            part.truncate(part.len() - NEXT_PART.len());
            own.push(Vec::new());
        }
    }
    let extras = own.get(3).cloned().unwrap_or_default();
    let has = |extra: u8| extras.contains(&extra);
    let system = match has(b'4') {
        true => r#"<workbookPr date1904="1"/>"#,
        false => "",
    };
    // The program that opens it is to calculate every formula again.
    let again = match has(b'r') {
        true => r#"<calcPr calcId="1" fullCalcOnLoad="1"/>"#,
        false => "",
    };
    let sheets = match has(b's') {
        true => r#"<sheet name="Other" sheetId="2" r:id="rId2"/>"#,
        false => "",
    };
    let names = RANGES.map(|(name, cells)| {
        format!(r#"<definedName name="{name}">'{SHEET}'!{cells}</definedName>"#)
    });
    let names = format!("<definedNames>{}</definedNames>", names.concat());
    let related = |id: &str, kind: &str, target: &str| {
        format!(r#"<Relationship Id="{id}" Type="{OFFICE}/{kind}" Target="{target}"/>"#)
    };
    let related_all = |all: String| {
        format!(r#"<Relationships xmlns="{relations}">{all}</Relationships>"#).into_bytes()
    };
    let mut parts = vec![
        ("[Content_Types].xml", types.as_bytes().to_vec()),
        (
            "_rels/.rels",
            related_all(related("rId1", "officeDocument", "xl/workbook.xml")),
        ),
        (
            "xl/workbook.xml",
            format!(
                r#"<workbook xmlns="{MAIN}" xmlns:r="{OFFICE}">{system}<sheets>{sheets}<sheet name='{SHEET}' sheetId="1" r:id="rId1"/></sheets>{names}{again}</workbook>"#
            )
            .into_bytes(),
        ),
    ];
    // Where a sheet is does not have to be where Excel writes it.
    let path = match has(b'n') {
        true => "xl/Pages/first.xml",
        false => "xl/worksheets/sheet1.xml",
    };
    let mut all = related("rId1", "worksheet", path.strip_prefix("xl/").unwrap());
    if has(b's') {
        all += &related("rId2", "worksheet", "worksheets/sheet2.xml");
    }
    parts.push(("xl/_rels/workbook.xml.rels", related_all(all)));
    let other = format!(
        r#"<worksheet xmlns="{MAIN}"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
    );
    let theme = b"<a:theme xmlns:a=\"a\"><a:themeElements/></a:theme>".to_vec();
    let more = [
        (b's', "xl/worksheets/sheet2.xml", other.into_bytes()),
        (b't', "xl/theme/theme1.xml", theme),
        (b'i', "xl/media/image1.png", b"\x89PNG\r\n\x1a\n".to_vec()),
        (
            b'c',
            "xl/calcChain.xml",
            b"<calcChain><c r=\"A1\"/></calcChain>".to_vec(),
        ),
        (b'w', "docProps/app.xml", b"<Properties></b>".to_vec()),
        (
            b'x',
            "xl/worksheets/sheet9.xml",
            b"<worksheet></b>".to_vec(),
        ),
    ];
    let more = more.into_iter().filter(|(extra, ..)| has(*extra));
    parts.extend(more.map(|(_, name, bytes)| (name, bytes)));
    let names = [path, "xl/sharedStrings.xml", "xl/styles.xml"];
    parts.extend(names.into_iter().zip(own));
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in parts {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(name, options).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// How a program writes numbers.
#[derive(Clone, Copy)]
enum Numbers {
    /// With as few digits as say them.
    Short,
    /// With 17 digits where fewer do not say them, as Excel does.
    Long,
    /// With a point in all of them, as Java does.
    Pointed,
}

impl Numbers {
    fn write(self, number: f64) -> String {
        let bare = |text: String| match text.contains('.') {
            true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
            false => text,
        };
        let size = number.abs();
        match self {
            Self::Short if size > 0.0 && size < 1e-5 => format!("{number:E}"),
            Self::Short => number.to_string(),
            Self::Long => {
                let text = format!("{number:.16E}");
                let (digits, exponent) = text.split_once('E').unwrap();
                let exponent: i32 = exponent.parse().unwrap();
                if (-5..16).contains(&exponent) {
                    let places = (16 - exponent) as usize;
                    return bare(format!("{number:.places$}"));
                }
                format!("{}E{exponent:+03}", bare(digits.to_owned()))
            }
            Self::Pointed if size == 0.0 || (1e-3..1e7).contains(&size) => format!("{number:?}"),
            Self::Pointed => {
                let text = format!("{number:E}");
                let (digits, exponent) = text.split_once('E').unwrap();
                let point = if digits.contains('.') { "" } else { ".0" };
                format!("{digits}{point}E{exponent}")
            }
        }
    }
}

/// How a program writes the rows of a sheet.
#[derive(Clone, Copy)]
struct Program {
    /// What it writes for texts: one of these types.
    texts: &'static [&'static str],
    /// What it says of a cell with a number.
    number: &'static str,
    numbers: Numbers,
    /// What it says of a row, and what stands around the rows.
    row: &'static str,
    line: &'static str,
    /// Whether it writes cells that have a style and nothing else.
    blank: bool,
}

const PROGRAMS: [Program; 4] = [
    // Excel.
    Program {
        texts: &["s"],
        number: "",
        numbers: Numbers::Long,
        row: " spans=\"1:9\" x14ac:dyDescent=\"0.25\"",
        line: "",
        blank: true,
    },
    // openpyxl.
    Program {
        texts: &["inlineStr"],
        number: " t=\"n\"",
        numbers: Numbers::Short,
        row: "",
        line: "",
        blank: false,
    },
    // Apache POI, when it writes one row after another.
    Program {
        texts: &["inlineStr"],
        number: " t=\"n\"",
        numbers: Numbers::Pointed,
        row: " customFormat=\"1\" customHeight=\"true\" hidden=\"0\" ht=\"15.75\" outlineLevel=\"1\" s=\"4\"",
        line: "\n",
        blank: true,
    },
    // One that writes the results of formulas as values.
    Program {
        texts: &["s", "str", "inlineStr"],
        number: "",
        numbers: Numbers::Short,
        row: "",
        line: "\r\n",
        blank: true,
    },
];

/// What a cell holds.
#[derive(Clone, Copy)]
enum Held<'t> {
    Blank,
    /// A text as XML writes it, or the elements that say it.
    Text(&'t str),
    /// A number in a cell of this style.
    Number(f64, usize),
    Boolean(&'t str),
    /// The attributes of a cell, and what is in it.
    Other(&'t str, &'t str),
}

/// Writes the workbooks of one program.
struct BookWriter<'a> {
    writer: &'a mut Writer,
    program: Program,
    /// The texts that cells share.
    shared: Vec<String>,
    /// How many formulas of the sheet are shared by cells.
    formulas: usize,
    /// Whether some rows are totals or blank.
    total: bool,
}

impl BookWriter<'_> {
    fn pick<'t>(&mut self, usual: Held<'t>, odd: &[Held<'t>], wrong: &[Held<'t>]) -> Held<'t> {
        if self.writer.wrong() {
            self.writer.random.pick(wrong)
        } else if self.writer.odd() {
            self.writer.random.pick(odd)
        } else {
            usual
        }
    }

    /// The cell at `address` that holds this, or nothing.
    fn cell(&mut self, address: &str, held: Held<'_>) -> String {
        let style = |style: usize| match style {
            0 => String::new(),
            _ => format!(" s=\"{style}\""),
        };
        let (attributes, content) = match held {
            Held::Blank if !self.program.blank => return String::new(),
            Held::Blank => {
                let style = self.writer.random.below(5);
                return match self.writer.random.one_in(9) {
                    true => format!("<c r=\"{address}\" s=\"{style}\"></c>"),
                    false => format!("<c r=\"{address}\" s=\"{style}\"/>"),
                };
            }
            Held::Number(number, of) => {
                let number = self.program.numbers.write(number);
                let attributes = style(of) + self.program.number;
                (attributes, format!("<v>{number}</v>"))
            }
            Held::Boolean(value) => (" t=\"b\"".to_owned(), format!("<v>{value}</v>")),
            Held::Other(attributes, content) => (attributes.to_owned(), content.to_owned()),
            Held::Text(text) => {
                let of = self.writer.random.pick(&[0, 0, PLACES]);
                let of_type = match self.writer.random.pick(self.program.texts) {
                    "str" if text.starts_with('<') => "inlineStr",
                    other => other,
                };
                let bare = text.trim() == text || self.writer.odd();
                let space = if bare { "" } else { " xml:space=\"preserve\"" };
                let elements = match text.starts_with('<') {
                    true => text.to_owned(),
                    false => format!("<t{space}>{text}</t>"),
                };
                let content = match of_type {
                    "s" => {
                        let known = self.shared.iter().position(|own| *own == elements);
                        let nth = known.unwrap_or(self.shared.len());
                        if known.is_none() {
                            self.shared.push(elements);
                        }
                        format!("<v>{nth}</v>")
                    }
                    "str" => format!("<v>{text}</v>"),
                    _ => format!("<is>{elements}</is>"),
                };
                (format!("{} t=\"{of_type}\"", style(of)), content)
            }
        };
        let formula = match content.starts_with("<v>") && !attributes.contains("t=\"s\"") {
            true => self.formula(address),
            false => String::new(),
        };
        format!("<c r=\"{address}\"{attributes}>{formula}{content}</c>")
    }

    /// The formula of a cell with a result, if it has one.
    fn formula(&mut self, address: &str) -> String {
        if self.writer.wrong() {
            let wrong = [
                "<f>&unknown;</f>",
                "<f t=\"shared\"/>",
                "<f a=\"1\" a=\"1\"/>",
            ];
            return self.writer.random.pick(&wrong).into();
        }
        if !self.writer.odd() {
            return String::new();
        }
        let nth = self.formulas;
        match self.writer.random.below(6) {
            0 => "<f>IF(A1&lt;3,\"x &amp; y\",$B$2)</f>".into(),
            1 => "<f/>".into(),
            2 => format!("<f t=\"array\" ref=\"{address}\">SUM(A1:A9)</f>"),
            3 => {
                self.formulas += 1;
                let letters = address.trim_end_matches(|last: char| last.is_ascii_digit());
                let row: usize = address[letters.len()..].parse().unwrap();
                let end = row + self.writer.random.below(20);
                format!(
                    "<f t=\"shared\" ref=\"{address}:{letters}{end}\" si=\"{nth}\">A{row}+$B$1</f>"
                )
            }
            4 if nth > 0 => format!("<f t=\"shared\" si=\"{}\"/>", nth - 1),
            _ => "<f>1+1</f>".into(),
        }
    }

    /// The cell at `address` for the field `name`.
    fn value(&mut self, address: &str, name: &str, number: &mut usize) -> String {
        use Held::{Blank, Boolean, Number, Other, Text};
        let some = self.writer.random.below(100_000);
        let text;
        let held = match name {
            "id" => {
                text = self.writer.identity(number);
                let own = Number(*number as f64, 0);
                self.pick(own, &[Text(&text)], &[Blank, Number(0.5, 0)])
            }
            "name" | "again" => {
                text = format!("name {}", some % 30);
                let odd = [
                    "",
                    "a &amp; b",
                    " spaced\n",
                    "é",
                    "&#233; &#x1F600;&lt;x&gt;",
                    "a_x000D_b &amp; _x005F_x000D_",
                    "under_score",
                    "a text of more than sixteen bytes, and of more than thirty-two",
                    "two\nlines\tof it",
                    "a\r\nb",
                    "a > b",
                    "<r><rPr><b/></rPr><t>two </t></r><r><t xml:space=\"preserve\"> runs</t></r>",
                    "<t>漢字</t><rPh sb=\"0\" eb=\"2\"><t>かんじ</t></rPh>",
                    "<t/>",
                ];
                let odd: Vec<_> = odd.into_iter().map(Text).chain([Blank]).collect();
                let wrong = [
                    Number(7.0, 0),
                    Text("&unknown;"),
                    Text(NOT_UTF8),
                    Boolean("1"),
                ];
                self.pick(Text(&text), &odd, &wrong)
            }
            "age" => {
                let odd = [
                    Blank,
                    Number(-17.0, 0),
                    Number(-0.0, 0),
                    Number(9_007_199_254_740_991.0, PLACES),
                    Number(1e15, 0),
                    Text("0009"),
                    Text("-17"),
                    Other("", "<v>5.0</v>"),
                    Other(" t=\"n\"", "<v>1E+3</v>"),
                ];
                let wrong = [
                    Number(1.5, 0),
                    Number(9_007_199_254_740_992.0, 0),
                    Number(45_000.0, DAY),
                    Text("a"),
                    Text("1.0"),
                    Boolean("1"),
                ];
                self.pick(Number(some as f64, 0), &odd, &wrong)
            }
            "amount" => {
                text = format!("{}.{:02}", some / 100, some % 100);
                let usual = Number(text.parse().unwrap(), PLACES);
                let odd = [
                    Blank,
                    Number(0.125, 0),
                    Number(-0.135, 0),
                    Number(1e-7, 0),
                    Number(-0.0, 0),
                    Number(1e20, 0),
                    Number(0.1 + 0.2, 0),
                    Number(1_234_567_890_123.456_7, 0),
                    Number(123_456_789_012_345.68, 0),
                    Text("12.50"),
                    Text("-007.125"),
                    Other("", "<v>1.5000000000000000000001</v>"),
                ];
                let wrong = [Number(1e40, 0), Number(5.5, DAY), Text("1,5"), Text("")];
                self.pick(usual, &odd, &wrong)
            }
            "day" => {
                let usual = Number(44_000.0 + (some % 900) as f64, DAY);
                let odd = [
                    Blank,
                    Number(45_351.0, 0),
                    Number(61.0, TIME),
                    Number(1.0, DAY),
                    Number(2_957_003.0, DAY),
                    Text("2024-02-29"),
                ];
                let wrong = [
                    Number(60.0, DAY),
                    Number(0.0, DAY),
                    Number(45_000.5, DAY),
                    Number(5.0, DURATION),
                    Number(2_958_466.0, DAY),
                    Text("2024-02-30"),
                ];
                self.pick(usual, &odd, &wrong)
            }
            "open" => {
                let usual = Boolean(self.writer.random.pick(&["0", "1"]));
                let odd = [Blank, Boolean("true"), Boolean("false"), Text("true")];
                let wrong = [Number(1.0, 0), Boolean("2"), Boolean("TRUE"), Text("yes")];
                self.pick(usual, &odd, &wrong)
            }
            "when" => {
                let usual = Number(44_000.0 + some as f64 / 86.4, TIME);
                let odd = [
                    Blank,
                    Number(45_351.25, 0),
                    Number(45_351.0, DAY),
                    Text("2024-01-02T03:04:05Z"),
                ];
                let wrong = [Number(60.5, TIME), Number(0.5, DURATION), Text("x")];
                self.pick(usual, &odd, &wrong)
            }
            "more" => {
                text = format!("1{}/0{}/2024", some % 10, 1 + some % 9);
                let odd = [Blank, Text("29/02/2024")];
                let wrong = [
                    Number(45_000.0, DAY),
                    Text("2024-02-01"),
                    Text("30/02/2024"),
                ];
                self.pick(Text(&text), &odd, &wrong)
            }
            _ => {
                let odd = [
                    Blank,
                    Text("&lt;"),
                    Text("a_x000D_"),
                    Number(0.5, DURATION),
                    Number(-1e-7, DAY),
                    Boolean("1"),
                    Text("Total"),
                    Other(" t=\"e\"", "<v>#N/A</v>"),
                    Other(" t=\"e\"", "<f>1/0</f><v>#DIV/0!</v>"),
                ];
                let wrong = [
                    Other(" t=\"e\"", "<v>#OTHER</v>"),
                    Other("", "<f>1+1</f>"),
                    Other("", "<v>abc</v>"),
                    Other("", "<v></v>"),
                    Other(" t=\"s\"", "<v>99999</v>"),
                    Other(" t=\"d\"", "<v>2024-01-01</v>"),
                    Other(" s=\"99\"", "<v>1</v>"),
                    Other(" t=\"wrong\"", "<v>1</v>"),
                    Other(" cm=\"1\"", "<v>1</v>"),
                ];
                self.pick(Number((some % 9) as f64, 0), &odd, &wrong)
            }
        };
        self.cell(address, held)
    }

    /// A row with number `row` and these cells, each written for its address.
    fn row(
        &mut self,
        row: usize,
        columns: usize,
        mut cell: impl FnMut(&mut Self, &str, usize) -> String,
    ) -> String {
        let Program {
            row: attributes,
            line,
            ..
        } = self.program;
        let row = if self.writer.wrong() { row + 1 } else { row };
        let attributes = if self.writer.odd() {
            " ht=\"9\""
        } else {
            attributes
        };
        let mut text = format!("<row r=\"{row}\"{attributes}>{line}");
        for column in 0..columns {
            let letters = crate::adapters::xlsx::column_letters(column as u32);
            text += &cell(self, &format!("{letters}{row}"), column);
        }
        text + "</row>" + line
    }

    /// The rows of a sheet: some `above` the one with `names`, and then `records`.
    fn rows(&mut self, names: &[&str], above: usize, records: usize, number: &mut usize) -> String {
        let mut names = names.to_vec();
        // A column says once where its cells are, so files that differ are given up.
        if self.writer.odd() {
            names.rotate_left(1);
        }
        if self.writer.wrong() {
            names[0] = "name";
        }
        let columns = names.len();
        let mut rows = String::new();
        for row in 1..=above {
            // A title in some of these rows, and some are left out.
            let title = self
                .writer
                .random
                .pick(&["A title", "<r><t>of runs</t></r>", ""]);
            if title.is_empty() {
                continue;
            }
            rows += &self.row(row, 1, |own, address, _| {
                own.cell(address, Held::Text(title))
            });
        }
        rows += &self.row(above + 1, columns, |own, address, column| {
            match names[column] {
                "" => own.cell(address, Held::Blank),
                name => own.cell(address, Held::Text(name)),
            }
        });
        let mut last = above + 1;
        for _ in 0..records {
            last += 1;
            if self.total && self.writer.random.one_in(4) {
                rows += &self.row(last, columns, |own, address, column| {
                    let held = match names[column] {
                        "name" => Held::Text("Total"),
                        _ => Held::Blank,
                    };
                    own.cell(address, held)
                });
                last += 1;
            }
            rows += &self.row(last, columns, |own, address, column| {
                own.value(address, names[column], number)
            });
        }
        // Rows that only look like something.
        for _ in 0..self.writer.random.pick(&[0, 0, 1, 7]) {
            last += self.writer.random.pick(&[1, 1, 3]);
            rows += &match self.writer.random.one_in(2) {
                true => format!("<row r=\"{last}\" ht=\"15\"/>"),
                false => self.row(last, columns, |own, address, _| {
                    own.cell(address, Held::Blank)
                }),
            };
        }
        rows
    }

    /// The text that has all parts of a workbook with one more sheet.
    fn file(
        &mut self,
        names: &[&str],
        above: usize,
        records: usize,
        number: &mut usize,
        extras: &str,
    ) -> String {
        self.shared.clear();
        self.formulas = 0;
        let rows = self.rows(names, above, records, number);
        let (before, after) = match self.writer.random.below(3) {
            0 => (String::new(), ""),
            1 => (format!("<dimension ref=\"A1:Z{}\"/>", above + records + 9), ""),
            _ => (
                "<sheetPr/><dimension ref=\"A1\"/><sheetViews><sheetView workbookViewId=\"0\"/></sheetViews><cols><col min=\"1\" max=\"1\" width=\"9\"/></cols>".into(),
                "<autoFilter ref=\"A1:B2\"/><pageMargins left=\"0.7\" right=\"0.7\"/>",
            ),
        };
        let declared = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n";
        let line = self.program.line;
        let shared = self.shared.iter().map(|text| format!("<si>{text}</si>"));
        let shared: String = shared.collect();
        [
            format!("{declared}<worksheet xmlns=\"{MAIN}\">{before}<sheetData>{line}{rows}</sheetData>{after}</worksheet>"),
            format!("{declared}<sst xmlns=\"{MAIN}\">{shared}</sst>"),
            STYLES.to_owned(),
            extras.to_owned(),
        ]
        .join(NEXT_PART)
    }
}

/// Which rows are no records.
fn left_out(writer: &mut Writer) -> serde_json::Value {
    let rules = [
        serde_json::json!({"name": "Total"}),
        serde_json::json!({"name": {"starts_with": ["Tot", "a"]}}),
        serde_json::json!({"name": ["Total", ""]}),
        serde_json::json!({"name": "Total", "unread": ["Total", "1"]}),
        serde_json::json!({"name": "Total", "unread": ""}),
    ];
    writer.random.pick(&rules.each_ref()).clone()
}

/// Workbooks of nothing but texts, all of them written in the cells.
fn plain_texts(kind: usize, writer: &mut Writer, source: &mut serde_json::Value) -> Case {
    let records = writer.random.pick(&[0, 1, 3, 12, 40]);
    let files = writer.random.pick(&[1, 1, 2, 3]);
    let above = writer.random.pick(&[0, 0, 2]);
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    let mut names = NAMES.to_vec();
    if kind == 1 {
        fields.insert("again".into(), field("/name", "string"));
        // Letters of two columns, and texts that no field reads.
        names.extend(MORE);
    }
    let mut settings = serde_json::json!({"sheet": SHEET, "header_row": above + 1});
    let total = writer.random.one_in(3);
    if total {
        settings["leave_out"] = left_out(writer);
    }
    let mut number = 0;
    let files = (0..files).map(|_| {
        let mut names = names.clone();
        if writer.wrong() {
            let last = names.len() - 1;
            names.swap(0, last);
        }
        let mut rows: Vec<Vec<String>> = Vec::new();
        for _ in 0..above {
            rows.push(names.iter().map(|_| "a title".to_owned()).collect());
        }
        rows.push(names.iter().map(|name| (*name).to_owned()).collect());
        for _ in 0..records {
            if total && writer.random.one_in(4) {
                let cells = names.iter().map(|name| match *name {
                    "name" => "Total".to_owned(),
                    _ => String::new(),
                });
                rows.push(cells.collect());
            }
            let cells = names
                .iter()
                .map(|name| cell_text(writer, name, &mut number));
            rows.push(cells.collect());
        }
        let mut text = String::from(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        for (row, cells) in (1..).zip(rows) {
            let row = if writer.wrong() { row + 1 } else { row };
            text += &format!("<row r=\"{row}\">");
            for (column, cell) in (0..).zip(cells) {
                let letters = crate::adapters::xlsx::column_letters(column);
                text += &match writer.wrong() {
                    true => format!("<c r=\"{letters}{row}\"><v>{column}</v></c>"),
                    false => format!(
                        "<c r=\"{letters}{row}\" t=\"inlineStr\"><is><t>{cell}</t></is></c>"
                    ),
                };
            }
            text += "</row>";
        }
        text + "</sheetData></worksheet>" + if writer.wrong() { " " } else { "" }
    });
    Case {
        files: files.collect(),
        sources: vec![source.clone()],
        adapter: Adapter::Xlsx,
        settings,
    }
}

/// The cells of the field `name` in a sheet of nothing but texts.
fn cell_text(writer: &mut Writer, name: &str, number: &mut usize) -> String {
    let random = &mut writer.random;
    let (usual, odd, wrong): (String, &[&str], &[&str]) = match name {
        "id" => return writer.identity(number),
        "name" => (
            format!("name {}", random.below(30)),
            &[
                "a \"b\" \\c",
                "a text of more than sixteen bytes",
                "x",
                "~!",
                "under_score",
                "_x_x00_xx000D__x0000",
                "more_than_sixteen_bytes_x00g0_",
                "a &amp; b",
                " spaced ",
                "é",
                "a_x000D_b",
                "_x005f_",
                "",
            ],
            &["&unknown;"],
        ),
        "age" => (
            random.below(100_000).to_string(),
            &["-17", "+4", "0009", "9223372036854775807"],
            &["1.0", "a", ""],
        ),
        "amount" => (
            format!("{}.{:02}", random.below(5000), random.below(100)),
            &["0.000", "+7.10", "007", "-0.0", "-12"],
            &["1e3", ".5", ""],
        ),
        "day" => (
            format!("2024-0{}-1{}", 1 + random.below(9), random.below(10)),
            &["2024-02-29"],
            &["2023-02-29", ""],
        ),
        "open" => (
            random.pick(&["true", "false"]).into(),
            &["true"],
            &["yes", ""],
        ),
        "when" => (
            "2024-01-02T03:04:05Z".into(),
            &[" 2024-01-02T03:04:05Z"],
            &["x", ""],
        ),
        _ => (random.below(9).to_string(), &["&lt;"], &["&unknown;"]),
    };
    writer.pick(usual, odd, wrong)
}

const NAMES: [&str; 8] = [
    "id", "name", "age", "unread", "amount", "day", "open", "when",
];
const MORE: [&str; 20] = [
    "m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9", "n0", "n1", "n2", "n3", "n4", "n5",
    "n6", "n7", "n8", "n9",
];

/// How many kinds of workbooks there are: two of plain texts, and one for each program.
pub(super) const KINDS: usize = 2 + PROGRAMS.len();

pub(super) fn case(kind: usize, writer: &mut Writer) -> Case {
    let mut source = flat("flat", None);
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    for field in fields.values_mut() {
        let name = field["path"].as_str().unwrap().rsplit('/').next().unwrap();
        field["path"] = name.into();
    }
    let Some(program) = kind.checked_sub(2).map(|nth| PROGRAMS[nth]) else {
        return plain_texts(kind, writer, &mut source);
    };
    let records = writer.random.pick(&[0, 1, 3, 12, 40]);
    let files = writer.random.pick(&[1, 1, 2, 3]);
    let above = writer.random.pick(&[0, 0, 2]);
    let rounding = writer
        .random
        .pick(&["half_even", "toward_zero", "ceiling", "away_from_zero"]);
    let mut settings = serde_json::json!({
        "sheet": SHEET, "header_row": above + 1,
        "decimal_quantization": {"amount": {"scale": writer.random.pick(&[2, 2, 0, 5]), "rounding": rounding}},
        "excel_dates": ["day", "when"],
        "timezone": writer.random.pick(&["UTC", "America/New_York"]),
    });
    let total = writer.random.one_in(3);
    if total {
        settings["leave_out"] = left_out(writer);
    }
    // Some of the records can be below the range.
    if writer.random.one_in(3) {
        settings.as_object_mut().unwrap().remove("sheet");
        settings["range"] = "Top".into();
        if above == 2 {
            settings["range"] = "Below".into();
            settings["header_row"] = 1.into();
        }
    }
    if writer.wrong() {
        let setting = writer
            .random
            .pick(&["decimal_quantization", "excel_dates", "timezone"]);
        settings.as_object_mut().unwrap().remove(setting);
    }
    let mut names = NAMES.to_vec();
    if writer.random.one_in(3) {
        fields.insert("again".into(), field("/name", "string"));
        fields.insert("other".into(), field("/more", "date"));
        // A column without a name, and one whose name no field has.
        names.extend(["", "more", "m1"]);
        settings["date_format"] = serde_json::json!({"other": "DD/MM/YYYY"});
    }
    let by = writer.random.below(names.len());
    names.rotate_left(by);
    let system = writer.random.pick(&["", "", "4"]);
    let mut book = BookWriter {
        writer,
        program,
        shared: Vec::new(),
        formulas: 0,
        total,
    };
    let mut number = 0;
    let files = (0..files).map(|_| {
        let mut extras = system.to_owned();
        for extra in ["s", "t", "i", "c"] {
            if book.writer.random.one_in(3) {
                extras += extra;
            }
        }
        if book.writer.odd() {
            extras += "r";
        }
        if book.writer.wrong() {
            extras += book.writer.random.pick(&["4", "w", "x"]);
        }
        book.file(&names, above, records, &mut number, &extras)
    });
    Case {
        files: files.collect(),
        sources: vec![source],
        adapter: Adapter::Xlsx,
        settings,
    }
}

/// Workbooks in which much is wrong, and what reads them.
pub(in crate::adapters) struct BooksCase {
    pub(in crate::adapters) sources: Vec<serde_json::Value>,
    pub(in crate::adapters) settings: serde_json::Value,
    pub(in crate::adapters) files: Vec<Vec<u8>>,
}

/// Workbooks in which much is wrong, and limits that some of them are beyond.
pub(in crate::adapters) fn faulty_books(seed: u64) -> (BooksCase, Vec<(&'static str, usize)>) {
    let mut random = Random((seed + 1) * 49_979_687);
    (0..3).for_each(|_| _ = random.next());
    let wrong = random.pick(&[30, 200, 2000, 100_000]);
    let mut writer = Writer {
        random,
        style: Style { odd: 12, wrong },
        text: String::new(),
    };
    let kind = writer.random.below(KINDS);
    let Case {
        mut files,
        sources,
        mut settings,
        ..
    } = case(kind, &mut writer);
    let random = &mut writer.random;
    let mut source = sources.into_iter().next().unwrap();
    wrong_fields(random, &mut source);
    let mut sources = vec![source];
    if random.one_in(6) {
        let mut other = sources[0].clone();
        other["id"] = "other".into();
        if random.one_in(3) {
            let fields = other["projection"]["fields"].as_object_mut().unwrap();
            fields.retain(|name, _| ["id", "name", "amount"].contains(&name.as_str()));
        }
        sources.insert(random.below(2), other);
    }
    if random.one_in(6) {
        wrong_settings(random, &mut settings);
    }
    if random.one_in(3) {
        for _ in 0..random.pick(&[1, 1, 3]) {
            let file = random.below(files.len());
            files[file] = wrong_xml(random, &files[file]);
        }
    }
    if random.one_in(12) {
        let file = random.below(files.len());
        // The extras are last, and a workbook of plain texts has none.
        if files[file].contains(NEXT_PART) {
            files[file] += random.pick(&["n", "r", "x", "w"]);
        }
    }
    let encoded = Case {
        files,
        sources: Vec::new(),
        adapter: Adapter::Xlsx,
        settings: serde_json::json!({}),
    };
    let mut files = encoded.encoded();
    if random.one_in(20) {
        let file = random.below(files.len());
        let bytes = &mut files[file];
        match random.below(6) {
            0 => bytes.clear(),
            1 => bytes.truncate(random.below(bytes.len())),
            2 => bytes[..4].copy_from_slice(b"none"),
            _ => {
                let at = random.below(bytes.len());
                bytes[at] ^= 1 << random.below(8);
            }
        }
    }
    let size: usize = files.iter().map(Vec::len).sum();
    let mut limits = Vec::new();
    if random.one_in(3) {
        limits.push(random.pick(&[
            ("field_bytes", 5),
            ("field_bytes", 15),
            ("field_bytes", 16),
            ("field_bytes", 40),
            ("lookup_rows", 2),
            ("lookup_rows", 20),
            ("xlsx_bytes", 1000),
            ("xlsx_bytes", 4000),
            ("xlsx_bytes", 8000),
            ("xlsx_bytes", 16_000),
            ("xlsx_bytes", 40_000),
            ("worksheet_cells", 9),
            ("worksheet_cells", 60),
            ("worksheet_cells", 200),
            ("worksheet_cells", 900),
            ("batch_rows", 7),
            ("file_bytes", size / 2),
        ]));
        if random.one_in(8) {
            limits.push(("input_bytes", size.saturating_sub(1)));
        }
    }
    let case = BooksCase {
        sources,
        settings,
        files,
    };
    (case, limits)
}

/// Declare some fields other than their columns are.
fn wrong_fields(random: &mut Random, source: &mut serde_json::Value) {
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    for field in fields.values_mut() {
        if random.one_in(12) {
            field["nullable"] = (field["nullable"] != true).into();
        }
        if random.one_in(80) {
            let kind = ["string", "int64", "decimal", "date", "boolean", "timestamp"];
            field["data_type"]["kind"] = random.pick(&kind).into();
        }
        if random.one_in(300) {
            field["path"] = random.pick(&["missing", "/name", "Name"]).into();
        }
    }
    if random.one_in(100) {
        source["projection"]["array"] = "/items".into();
    }
}

fn wrong_settings(random: &mut Random, settings: &mut serde_json::Value) {
    let (name, value) = random.pick(&[
        ("sheet", "\"None\""),
        ("sheet", "1"),
        ("sheet", "2"),
        ("sheet", "0"),
        ("range", "\"None\""),
        ("range", "\"Middle\""),
        ("range", "\"Top\""),
        ("range", "3"),
        ("header_row", "0"),
        ("header_row", "1"),
        ("header_row", "2"),
        ("header_row", "9"),
        ("header_row", "31"),
        ("header_row", "1001"),
        ("header_row", "null"),
        ("excel_dates", "[\"name\"]"),
        ("excel_dates", "[\"day\"]"),
        ("excel_dates", "1"),
        ("decimal_quantization", "{}"),
        (
            "decimal_quantization",
            "{\"amount\":{\"scale\":39,\"rounding\":\"half_even\"}}",
        ),
        (
            "decimal_quantization",
            "{\"amount\":{\"scale\":38,\"rounding\":\"ceiling\"}}",
        ),
        ("timezone", "\"Europe/Nowhere\""),
        ("date_format", "\"DD\""),
        ("date_format", "{\"none\":\"DD/MM/YYYY\"}"),
        ("number_format", "{\"thousands\":\",\"}"),
        ("leave_out", "{\"none\":\"Total\"}"),
        ("leave_out", "{\"name\":\"Total\"}"),
        ("leave_out", "{\"id\":\"\"}"),
        ("leave_out", "1"),
        ("unknown", "1"),
    ]);
    let settings = settings.as_object_mut().unwrap();
    match value {
        "null" => drop(settings.remove(name)),
        value => drop(settings.insert(name.into(), serde_json::from_str(value).unwrap())),
    }
}

/// Write something wrong or unusual in the XML of the parts in `text`.
fn wrong_xml(random: &mut Random, text: &str) -> String {
    // Somewhere that `what` starts.
    let find = |random: &mut Random, what: &str| {
        let found: Vec<_> = text.match_indices(what).map(|(at, _)| at).collect();
        (!found.is_empty()).then(|| random.pick(&found))
    };
    let end_of = |start: usize, what: &str| {
        let end = text[start..].find(what)?;
        Some(start + end + what.len())
    };
    let written = match random.below(8) {
        0 => {
            let mut files = [text.to_owned()];
            let mut writer = Writer {
                random: Random(random.next() | 1),
                style: Style { odd: 9, wrong: 9 },
                text: String::new(),
            };
            break_a_file(&mut files, &mut writer, b"<>/\"&;=12 rcvtA_\0");
            let [text] = files;
            // What is left of half a character.
            return text.replace('\u{fffd}', "");
        }
        1 | 2 => find(random, "<").map(|at| {
            let more = random.pick(&[
                "<!-- a -->",
                "<!DOCTYPE a>",
                "<?a b?>",
                "<![CDATA[x]]>",
                "&unknown;",
                "&amp;",
                "&#1;",
                "&#x110000;",
                "\0",
                " ",
                "x",
                "<f>1</f>",
                "<f/>",
                "<v/>",
                "<v>1</v>",
                "<c/>",
                "<c r=\"B4\"/>",
                "<c r=\"B4\"><v>7</v></c>",
                "<row/>",
                "<row r=\"3\"></row>",
                "<is><t>x</t></is>",
                "<si/>",
                "<mergeCell ref=\"A1:B1\"/>",
                "<dimension ref=\"A1:XFD1048576\"/>",
                "<dimension ref=\"\"/>",
                "<a xmlns=\"b\">",
                "</a>",
            ]);
            format!("{}{more}{}", &text[..at], &text[at..])
        }),
        3..=5 => {
            let (from, to) = random.pick(&[
                (" r=\"", " r='"),
                (" r=\"", " "),
                (" r=\"", " r=\"$"),
                (" r=\"", " r = \""),
                (" r=\"", " x=\"1\" r=\""),
                (" r=\"", " r=\"1\" r=\""),
                (" r=\"", " t=\"n\" r=\""),
                ("<c r=\"B", "<c r=\"A"),
                ("<c r=\"B", "<c r=\"b"),
                ("<c r=\"C", "<c r=\"XFD"),
                ("<c r=\"C", "<c r=\"ZZZZZZZZZZZZZZZZZ"),
                ("<c ", "<x:c "),
                ("<c ", "<d "),
                ("</c>", "</c >"),
                ("</c>", ""),
                ("</c>", "</c>\n "),
                ("<v>", "<v >"),
                ("<v>", "<v> "),
                ("<v>", "<v>-"),
                ("<v>", "<v>9"),
                ("</v>", "</v><v>1</v>"),
                ("</v>", "e5</v>"),
                ("</v>", "</t>"),
                ("<row ", "<rows "),
                ("<row ", "<row\n"),
                ("</row>", ""),
                ("</row>", "</row>text"),
                ("</row><row ", "</row><!-- --><row "),
                (" t=\"s\"", " t=\"str\""),
                (" t=\"s\"", " t='s'"),
                (" t=\"inlineStr\"", " t=\"str\""),
                (" t=\"inlineStr\"", ""),
                (" t=\"b\"", " t=\"e\""),
                (" t=\"n\"", " t=\"d\""),
                (" s=\"1\"", " s=\"-1\""),
                (" s=\"1\"", " s=\"7\""),
                ("<t>", "<t xml:space=\"preserve\"> "),
                ("<t>", "<t><b/>"),
                ("<si>", "<si><phoneticPr/>"),
                ("</si>", "</si> "),
                ("<sheetData>", "<sheetData/>"),
                ("<sheetData>", "<sheetData >"),
                ("</sheetData>", "</sheetData><sheetData></sheetData>"),
                ("</sheetData>", ""),
                ("<worksheet ", "<dialogsheet "),
                ("<worksheet ", "<x:worksheet xmlns:x=\"y\" "),
                ("</worksheet>", "</worksheet><!-- -->"),
                ("</worksheet>", "</worksheet><a/>"),
                ("ref=\"A1", "ref=\"A1:Z99999"),
                ("UTF-8", "UTF-16"),
                ("UTF-8", "ISO-8859-1"),
                ("numFmtId=\"14\"", "numFmtId=\"0\""),
                ("<xf ", "<xf  "),
                ("name ", "Total"),
                ("name ", NOT_UTF8),
            ]);
            find(random, from).map(|at| format!("{}{to}{}", &text[..at], &text[at + from.len()..]))
        }
        // A row or a cell twice, or not at all.
        6 | 7 => {
            let (start, end) = random.pick(&[("<row ", "</row>"), ("<c ", "</c>")]);
            find(random, start).and_then(|start| {
                let end = end_of(start, end)?;
                let own = &text[start..end];
                let times = match random.one_in(2) {
                    true => own.repeat(2),
                    false => String::new(),
                };
                Some(format!("{}{times}{}", &text[..start], &text[end..]))
            })
        }
        _ => unreachable!(),
    };
    written.unwrap_or_else(|| text.to_owned())
}
