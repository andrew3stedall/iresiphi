//! Random CSV files, with totals among their records and in several encodings, and others in
//! which much more is wrong.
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

/// A CSV file with rows of any width, in a dialect of any kind, as a rule damaged, and limits
/// that it may be beyond.
pub(in crate::adapters) fn faulty(seed: u64) -> (Case, Vec<(&'static str, usize)>) {
    let mut random = Random((seed + 1) * 7919);
    (0..3).for_each(|_| _ = random.next());
    let (delimiter, quote) = random.pick(&[
        (",", "\""),
        (",", "\""),
        (";", "'"),
        ("\0", "\""),
        (",", "\0"),
    ]);
    let mut settings = serde_json::json!({"delimiter": delimiter, "quote": quote});
    let header_row = random.pick(&[1, 1, 1, 3]);
    settings["header_row"] = header_row.into();
    let rule = random.below(5);
    settings["leave_out"] = match rule {
        0 => serde_json::json!({"a": "Total"}),
        1 => serde_json::json!({"a": {"starts_with": "To"}, "d": "x"}),
        2 => serde_json::json!({"b": ["", "Total"]}),
        _ => serde_json::json!({}),
    };
    if random.one_in(12) {
        let (name, value) = random.pick(&[
            ("delimiter", "\"ab\""),
            ("quote", "\"\\n\""),
            ("null_tokens", "[1]"),
            ("header_row", "0"),
            ("encoding", "\"none\""),
            ("encoding", "\"utf-16\""),
            ("encoding", "\"windows-1252\""),
            ("date_format", "\"DD\""),
            ("date_format", "{\"c\":\"DD/MM/YYYY\"}"),
            ("leave_out", "{\"z\":\"Total\"}"),
            ("leave_out", "[]"),
            ("unknown", "1"),
        ]);
        settings[name] = serde_json::from_str(value).unwrap();
    }
    let typed = |path: &str, kind: &str, nullable: bool| serde_json::json!({"path": path, "data_type": {"kind": kind}, "nullable": nullable});
    let mut fields = serde_json::json!({
        "a": typed("/a", "int64", false), "b": typed("b", "string", true),
        "c": typed("/c", "decimal", random.one_in(2)), "d": typed("d", "date", true),
    });
    if random.one_in(4) {
        fields["again"] = typed("/a", "string", false);
    }
    let source = serde_json::json!({
        "id": "s", "identity": ["a"], "grain": ["a"], "projection": {"fields": fields},
    });
    // One value or row in this many is wrong.
    let wrong = random.pick(&[8, 60, 1000]);
    let ending = random.pick(&["\n", "\r\n"]);
    let mut number = 0;
    let count = random.pick(&[1, 1, 2, 3]);
    let files = (0..count).map(|_| {
        let mut lines: Vec<String> = (1..header_row).map(|_| "\"a,".into()).collect();
        let mut names = vec!["a", "b", "c", "d", "unread"];
        if random.one_in(40) {
            names.remove(random.below(5));
        }
        lines.push(names.join(delimiter));
        for _ in 0..random.pick(&[0, 1, 4, 30, 200]) {
            if rule < 3 && random.one_in(6) {
                let cells = vec!["Total"; random.pick(&[0, 1, 2, 5, 9])];
                lines.push(cells.join(delimiter));
            }
            number += usize::from(!random.one_in(20 * wrong));
            let quoted =
                |text: &str| format!("{quote}{}{quote}", text.replace(quote, &quote.repeat(2)));
            let text = random.pick(&[
                "b",
                "",
                "b b",
                "x\ny",
                "\\N",
                "'\"",
                "é",
                "a longer text, of some words",
            ]);
            let mut cells = vec![
                number.to_string(),
                quoted(text),
                format!("{}.5", random.below(1000)),
                format!("2024-01-{}", 10 + random.below(20)),
                quoted("unread\r\n"),
            ];
            if random.one_in(wrong) {
                let cell = random.below(4);
                cells[cell] = random
                    .pick(&["", "x", "\\N", "1e5", "Total", "\\\\N"])
                    .into();
            }
            if random.one_in(wrong) {
                match random.one_in(2) {
                    true => cells.truncate(random.below(5)),
                    false => cells.push("more".into()),
                }
            }
            lines.push(cells.join(delimiter));
        }
        let mut text = lines.join(ending) + random.pick(&["", ending]);
        if random.one_in(5) {
            text.insert(0, '\u{feff}');
        }
        if random.one_in(3) {
            for _ in 0..random.pick(&[1, 1, 5]) {
                let at = random.below(text.chars().count() + 1);
                let place = text.char_indices().nth(at).map_or(text.len(), |(at, _)| at);
                let with = random.pick(&["\"", "'", "\r", "\n", ",", "\0", " ", NOT_UTF8, ""]);
                match text[place..].chars().next().filter(|_| with.is_empty()) {
                    Some(_) => drop(text.remove(place)),
                    None => text.insert_str(place, with),
                }
            }
        }
        text
    });
    let case = Case {
        files: files.collect(),
        sources: vec![source],
        adapter: Adapter::Csv,
        settings,
    };
    let size: usize = case.files.iter().map(String::len).sum();
    let mut limits = Vec::new();
    if random.one_in(3) {
        limits.push(random.pick(&[
            ("field_bytes", 28),
            ("field_bytes", 9),
            ("field_bytes", 4),
            ("lookup_rows", 3),
            ("lookup_rows", 40),
            ("input_bytes", size - 1),
            ("input_bytes", size / 2),
            ("file_bytes", size / 2),
        ]));
    }
    (case, limits)
}
