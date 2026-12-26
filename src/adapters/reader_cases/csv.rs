//! Random CSV files, with totals among their records and in several encodings.
use super::*;

/// Writes CSV files.
struct CsvWriter<'a> {
    writer: &'a mut Writer,
    delimiter: &'static str,
    quote: &'static str,
    ending: &'static str,
    /// Whether some rows are totals.
    total: bool,
}

impl CsvWriter<'_> {
    fn cell(&mut self, text: &str) -> String {
        let quote = self.quote;
        let special = [self.delimiter, quote, "\n", "\r"];
        let must = special.iter().any(|special| text.contains(special));
        match must && !self.writer.wrong() || self.writer.odd() {
            true => format!("{quote}{}{quote}", text.replace(quote, &quote.repeat(2))),
            false => text.to_owned(),
        }
    }

    /// A cell for the field `name`.
    fn value(&mut self, name: &str, number: &mut usize) -> String {
        let random = &mut self.writer.random;
        let (usual, odd, wrong): (String, &[&str], &[&str]) = match name {
            "id" => return self.writer.identity(number),
            "name" | "again" => (
                format!("name {}", random.below(30)),
                &[
                    "",
                    "\\N",
                    "\\\\N",
                    "\\\\",
                    "\\x",
                    "a,b;c\td",
                    "a\"b'c",
                    "\"",
                    "x\ny",
                    "\r\n",
                    "é, ü and a text of more than sixteen bytes",
                    " spaced ",
                    "-",
                    "n/a",
                    "a\u{1}b",
                ],
                &[NOT_UTF8],
            ),
            "age" => (
                random.below(100_000).to_string(),
                &["", "\\N", "-17", "+4", "0009", "9223372036854775807"],
                &["1.0", "a", "1e2", "-", "9223372036854775808", " 1", "\\\\7"],
            ),
            "amount" => (
                format!("{}.{:02}", random.below(5000), random.below(100)),
                &[
                    "",
                    "\\N",
                    "0.000",
                    "+7.10",
                    "007",
                    "-0.0",
                    "-0",
                    "-12",
                    "1234567890123456789.5",
                ],
                &["1e3", "1.", ".5", "1,5", "--1"],
            ),
            "day" => (
                format!("2024-0{}-1{}", 1 + random.below(9), random.below(10)),
                &["", "\\N", "2024-02-29"],
                &["2023-02-29", "20240101", "1/2/24"],
            ),
            "other day" => (
                format!("1{}/0{}/2024", random.below(10), 1 + random.below(9)),
                &["", "29/02/2024"],
                &["2024-02-01", "30/02/2024"],
            ),
            "open" => (
                random.pick(&["true", "false"]).into(),
                &["", "\\N"],
                &["yes", "True", "1"],
            ),
            "when" => ("2024-01-02T03:04:05Z".into(), &["", "\\N"], &["x", "3"]),
            _ => (
                random.below(9).to_string(),
                &["", "\"", "Total"],
                &[NOT_UTF8],
            ),
        };
        let text = self.writer.pick(usual, odd, wrong);
        self.cell(&text)
    }

    fn file(&mut self, names: &[&str], above: usize, records: usize, number: &mut usize) -> String {
        let mut names = names.to_vec();
        if self.writer.random.one_in(3) {
            let by = self.writer.random.below(names.len());
            names.rotate_left(by);
        }
        if self.writer.wrong() {
            names.pop();
        }
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..above {
            lines.push(self.writer.random.pick(&["A \"title", "", ",,,,"]).into());
        }
        let header: Vec<_> = names.iter().map(|name| self.cell(name)).collect();
        lines.push(header.join(self.delimiter));
        for _ in 0..records {
            if self.total && self.writer.random.one_in(4) {
                let cells = names.iter().map(|name| match *name {
                    "name" | "id" => "Total",
                    _ => "",
                });
                lines.push(cells.collect::<Vec<_>>().join(self.delimiter));
            }
            let cells = names.iter().map(|name| self.value(name, number));
            let mut cells: Vec<_> = cells.collect();
            if self.writer.wrong() {
                cells.pop();
            }
            lines.push(cells.join(self.delimiter));
            if self.writer.wrong() {
                lines.push(self.writer.random.pick(&["", "\r", " "]).into());
            }
        }
        let mark = if self.writer.odd() { "\u{feff}" } else { "" };
        let last = self.writer.random.pick(&["", self.ending]);
        mark.to_owned() + &lines.join(self.ending) + last
    }
}

pub(super) fn case(kind: usize, writer: &mut Writer) -> Case {
    let records = writer.random.pick(&[0, 1, 3, 12, 40]);
    let files = writer.random.pick(&[1, 1, 2, 11]);
    let above = writer.random.pick(&[0, 0, 2]);
    let nulls = writer.random.pick(&[&["\\N"][..], &["-", "", "n/a"], &[]]);
    let (delimiter, quote) = writer.random.pick(&[(",", "\""), (";", "\""), ("\t", "'")]);
    let mut settings = serde_json::json!({
        "delimiter": delimiter, "quote": quote, "header_row": above + 1, "null_tokens": nulls,
    });
    let mut source = flat("flat", None);
    let fields = source["projection"]["fields"].as_object_mut().unwrap();
    for field in fields.values_mut() {
        let name = field["path"].as_str().unwrap().rsplit('/').next().unwrap();
        field["path"] = format!("/{name}").into();
    }
    let mut names = vec![
        "id", "name", "age", "unread", "amount", "day", "open", "when",
    ];
    match kind {
        // Fields of one kind only, and nothing that is not read.
        1 => {
            fields.retain(|name, _| name == "id");
            names.truncate(1);
        }
        2 => {
            fields.insert("again".into(), field("name", "string"));
            fields.insert("third".into(), field("/name", "string"));
            fields.insert("other".into(), field("/other day", "date"));
            names.push("other day");
            settings["date_format"] = serde_json::json!({"other": "DD/MM/YYYY"});
        }
        _ => {}
    }
    let total = writer.random.one_in(3);
    if total {
        let by_id = serde_json::json!({"id": {"starts_with": ["T", "x"]}});
        settings["leave_out"] = match kind {
            1 => by_id,
            _ => writer.random.pick(&[
                &by_id,
                &serde_json::json!({"name": "Total"}),
                &serde_json::json!({"unread": "Total", "name": {"equals": "", "starts_with": "To"}}),
            ])
            .clone(),
        };
    }
    if writer.random.one_in(3) {
        settings["encoding"] = writer.random.pick(&["windows-1252", "utf-16le"]).into();
    }
    let mut csv = CsvWriter {
        total,
        ending: writer.random.pick(&["\n", "\r\n"]),
        writer,
        delimiter,
        quote,
    };
    let mut number = 0;
    let files = (0..files).map(|_| csv.file(&names, above, records, &mut number));
    Case {
        files: files.collect(),
        sources: vec![source],
        adapter: Adapter::Csv,
        settings,
    }
}
