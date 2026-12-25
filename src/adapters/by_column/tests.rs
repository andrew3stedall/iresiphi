//! A source read by column is what reading it record by record gives, or it is given up.
mod arrays;
mod databases;
mod workbooks;

use super::super::{
    SourceRead,
    materialize::{Kept, Retention, read_all},
};
use super::*;
use crate::held::HeldRows;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::AtomicBool;

/// So small that a few records are split over several threads.
const SMALL: Sizes = Sizes {
    thread: 1,
    whole: 600,
    together: 600,
    part: 90,
    sample: 60,
};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 20
    }
    fn below(&mut self, count: usize) -> usize {
        self.next() as usize % count
    }
    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }
    fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// How often something unusual is written.
#[derive(Clone, Copy)]
struct Style {
    /// One value in this many is odd, but allowed.
    odd: usize,
    /// One value in this many cannot be read.
    wrong: usize,
}

struct Writer {
    random: Random,
    style: Style,
    text: String,
}

impl Writer {
    fn odd(&mut self) -> bool {
        self.random.one_in(self.style.odd)
    }
    fn wrong(&mut self) -> bool {
        self.random.one_in(self.style.wrong)
    }
    fn space(&mut self) {
        if self.odd() {
            self.text += self.random.pick(&[" ", "  ", "\t", " \r"]);
        }
    }
    /// An object of `members`, each a key and its value.
    fn object(&mut self, mut members: Vec<(&str, String)>) -> String {
        if self.odd() && members.len() > 1 {
            let (a, b) = (
                self.random.below(members.len()),
                self.random.below(members.len()),
            );
            members.swap(a, b);
        }
        if self.odd() {
            let extra = self.random.pick(&[
                "[]",
                "{}",
                "[1,{\"a\":[2.5e3]},null]",
                "\"\\u00fc\"",
                "-0.5",
            ]);
            let at = self.random.below(members.len() + 1);
            members.insert(at, (self.random.pick(&["extra", "more", ""]), extra.into()));
        }
        if self.odd() && !members.is_empty() {
            members.remove(self.random.below(members.len()));
        }
        if self.wrong() && !members.is_empty() {
            members.push(members[self.random.below(members.len())].clone());
        }
        let outer = std::mem::take(&mut self.text);
        self.text.push('{');
        for (at, (key, value)) in members.iter().enumerate() {
            if at > 0 {
                self.text.push(',');
            }
            self.space();
            match self.odd() && *key == "id" {
                true => self.text += "\"\\u0069d\"",
                false => self.text += &format!("\"{key}\""),
            }
            self.space();
            self.text.push(':');
            self.space();
            self.text += value;
            self.space();
        }
        if members.is_empty() {
            self.space();
        }
        self.text.push('}');
        std::mem::replace(&mut self.text, outer)
    }
    fn array(&mut self, elements: Vec<String>) -> String {
        let outer = std::mem::take(&mut self.text);
        self.text.push('[');
        for (at, element) in elements.iter().enumerate() {
            if at > 0 {
                self.text.push(',');
            }
            self.space();
            self.text += element;
            self.space();
        }
        self.text.push(']');
        std::mem::replace(&mut self.text, outer)
    }
    fn pick(&mut self, usual: String, odd: &[&str], wrong: &[&str]) -> String {
        if self.wrong() {
            self.random.pick(wrong).into()
        } else if self.odd() {
            self.random.pick(odd).into()
        } else {
            usual
        }
    }
    fn name(&mut self) -> String {
        let usual = format!("\"name {}\"", self.random.below(30));
        let odd = [
            "null",
            "\"\"",
            "\"a\\\"b\\\\c\\/\\n\\u00e9\"",
            "\"\\ud83d\\ude00\"",
            "\"é, ü and a text of more than sixteen bytes\"",
            "\"x\\ty\"",
            "\"\\b\\f\\r\"",
        ];
        self.pick(
            usual,
            &odd,
            &["\"\\ud83d\"", "\"\\x\"", "7", "true", "\"a\u{1}b\"", "[1]"],
        )
    }
    fn amount(&mut self) -> String {
        let (whole, part) = (self.random.below(5000), self.random.below(100));
        let usual = match self.random.below(3) {
            0 => format!("{whole}.{part:02}"),
            1 => format!("\"-{whole}.{part}\""),
            _ => whole.to_string(),
        };
        let odd = [
            "null",
            "0.000",
            "\"+7.10\"",
            "\"007\"",
            "\"-0.0\"",
            "-0",
            "\"123456789012345678\"",
            "\"1234567890123456789.5\"",
        ];
        self.pick(
            usual,
            &odd,
            &[
                "1e3", "\"\"", "\"1.\"", "\".5\"", "01", "1.", "{}", "\"1,5\"",
            ],
        )
    }
    fn day(&mut self) -> String {
        let usual = format!(
            "\"2024-0{}-1{}\"",
            1 + self.random.below(9),
            self.random.below(10)
        );
        self.pick(
            usual,
            &["null", "\"2024-02-29\""],
            &["\"2023-02-29\"", "20240101", "\"1/2/24\""],
        )
    }
    /// A day that digits alone say, as [`case`] declares.
    fn short_day(&mut self) -> String {
        let usual = format!("2402{}", 10 + self.random.below(19));
        self.pick(
            usual,
            &["null", "\"240229\"", "240229"],
            &["240230", "2402", "\"24-02-29\"", "240201.0", "-240201"],
        )
    }
    fn open(&mut self) -> String {
        let usual = self.random.pick(&["true", "false"]).into();
        self.pick(usual, &["null", "\"true\""], &["\"yes\"", "tru", "1"])
    }
    fn number(&mut self) -> String {
        let usual = match self.random.below(4) {
            0 => format!("\"{}\"", self.random.below(100_000)),
            _ => self.random.below(100_000).to_string(),
        };
        self.pick(
            usual,
            &["null", "-17", "\"+4\"", "\"0009\"", "9223372036854775807"],
            &["1.0", "\"a\"", "1e2", "-", "9223372036854775808", "\" 1\""],
        )
    }
    fn identity(&mut self, number: &mut usize) -> String {
        *number += usize::from(!self.wrong());
        number.to_string()
    }
}

fn field(path: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({"path": path, "data_type": {"kind": kind}, "nullable": true})
}

/// A name is compared in blocks of 32 bytes. This one ends in the second, and the other after
/// that.
const LONG_NAME: &str = "a name that takes more than one block";
const LONGER_NAME: &str = "a name that starts like others and ends after the two blocks looked at";

/// The members of a record of [`flat`].
fn record(writer: &mut Writer, number: &mut usize) -> String {
    let who = [("name", writer.name()), ("age", writer.number())];
    let who = writer.object(who.into());
    let members = vec![
        ("id", writer.identity(number)),
        ("who", if writer.odd() { "null".into() } else { who }),
        ("amount", writer.amount()),
        ("day", writer.day()),
        ("open", writer.open()),
        ("short", writer.short_day()),
        (
            "when",
            writer.pick(
                "\"2024-01-02T03:04:05Z\"".into(),
                &["null"],
                &["\"x\"", "3"],
            ),
        ),
        ("unread", writer.name()),
        (LONG_NAME, writer.number()),
        (LONGER_NAME, writer.name()),
    ];
    writer.object(members)
}

fn flat(id: &str, array: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": id, "identity": ["id"], "grain": ["id"],
        "projection": {"array": array, "fields": {
            "id": {"path": "/id", "data_type": {"kind": "int64"}},
            "name": field("/who/name", "string"), "age": field("/who/age", "int64"),
            "amount": field("/amount", "decimal"), "day": field("/day", "date"),
            "open": field("/open", "boolean"), "when": field("/when", "timestamp"),
        }},
    })
}

fn nested(id: &str, array: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "identity": ["part", "n"], "grain": ["part", "n"],
        "projection": {
            "array": array,
            "each": [{"path": "/parts", "inherit": ["group"]}, {"path": "/items", "inherit": ["part", "kind"]}],
            "fields": {
                "group": field("/id", "int64"), "part": field("/id", "int64"),
                "kind": field("/what/kind", "string"),
                "n": {"path": "/n", "data_type": {"kind": "int64"}},
                "value": field("/value", "decimal"),
            },
        },
    })
}

/// A group of [`nested`], which is also a record of [`flat`].
fn group(writer: &mut Writer, numbers: &mut (usize, usize)) -> String {
    let parts = writer.random.below(4);
    let parts = (0..parts).map(|_| {
        let items = writer.random.pick(&[0, 1, 2, 5]);
        let items = (0..items).map(|n| {
            let n = if writer.wrong() { 0 } else { n };
            let members = vec![("n", n.to_string()), ("value", writer.amount())];
            writer.object(members)
        });
        let items: Vec<_> = items.collect();
        let kind = vec![("kind", writer.name())];
        let members = vec![
            ("id", writer.identity(&mut numbers.1)),
            ("items", writer.array(items)),
            ("what", writer.object(kind)),
        ];
        writer.object(members)
    });
    let parts: Vec<_> = parts.collect();
    let parts = writer.array(parts);
    let own = record(writer, &mut numbers.0);
    let own = own.trim_end().strip_suffix('}').unwrap();
    let comma = if own.trim_end().ends_with('{') {
        ""
    } else {
        ","
    };
    format!("{own}{comma}\"parts\":{parts}}}")
}

struct Case {
    sources: Vec<serde_json::Value>,
    adapter: Adapter,
    settings: serde_json::Value,
    /// The contents of each file. [`NOT_UTF8`] stands for a byte that is not UTF-8.
    files: Vec<String>,
}

const NOT_UTF8: &str = "\u{f8ff}";

/// The kinds of documents that [`case`] makes: JSON and lines of JSON, then CSV files, and
/// then workbooks.
const KINDS: usize = SHEETS + workbooks::KINDS;
const CSV: usize = 8;
const SHEETS: usize = 11;

/// Writes CSV files.
struct CsvWriter<'a> {
    writer: &'a mut Writer,
    delimiter: &'static str,
    quote: &'static str,
    ending: &'static str,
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
            _ => (random.below(9).to_string(), &["", "\""], &[NOT_UTF8]),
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

fn csv_case(kind: usize, writer: &mut Writer) -> Case {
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
    let mut csv = CsvWriter {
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

/// Write one byte of a file wrong, or leave out the rest of it from there.
fn break_a_file(files: &mut [String], writer: &mut Writer, bytes_of_syntax: &[u8]) {
    let file = writer.random.below(files.len());
    let mut bytes = std::mem::take(&mut files[file]).into_bytes();
    let at = writer.random.below(bytes.len().max(1));
    let byte = writer.random.pick(bytes_of_syntax);
    match writer.random.below(3) {
        0 => bytes.truncate(at),
        1 if !bytes.is_empty() => bytes[at] = byte,
        _ => bytes.insert(at.min(bytes.len()), byte),
    }
    files[file] = String::from_utf8_lossy(&bytes).into_owned();
}

fn case(kind: usize, writer: &mut Writer) -> Case {
    if kind >= SHEETS {
        let mut case = workbooks::case(kind - SHEETS, writer);
        if writer.wrong() {
            break_a_file(&mut case.files, writer, b"<>/\"12 r_");
        }
        return case;
    }
    if kind >= CSV {
        let mut case = csv_case(kind - CSV, writer);
        if writer.wrong() {
            break_a_file(&mut case.files, writer, b"\"',;\t\n\r x");
        }
        return case;
    }
    let records = writer.random.pick(&[0, 1, 3, 12, 40]);
    let files = writer.random.pick(&[1, 1, 2, 11]);
    let mut numbers = (0, 0);
    let title = |mut source: serde_json::Value| {
        source["projection"]["fields"]["title"] = serde_json::json!(
            {"path": "/meta/title", "data_type": {"kind": "string"}, "nullable": true, "header": true}
        );
        source
    };
    let mut sources = match kind {
        0 => vec![title(flat("flat", Some("/rows")))],
        1 => vec![flat("flat", Some(""))],
        2 => vec![flat("flat", None)],
        3 => vec![nested("nested", "/rows")],
        // One document read by two sources, one of them its nested records.
        4 => vec![
            title(flat("flat", Some("/rows"))),
            nested("nested", "/rows"),
        ],
        5 => vec![
            flat("flat", Some("/rows")),
            title(flat("other", Some("/more"))),
        ],
        6 => vec![flat("flat", Some(""))],
        _ => vec![nested("nested", ""), flat("flat", Some(""))],
    };
    for source in &mut sources {
        let projection = &mut source["projection"];
        let mut more = vec![("short", field("/short", "date"))];
        if projection.get("each").is_some() {
            // Nested records inherit fields of every kind.
            more.extend([
                ("paid", field("/amount", "decimal")),
                ("day", field("/day", "date")),
                ("open", field("/open", "boolean")),
                ("when", field("/when", "timestamp")),
            ]);
            let inherited = more.iter().map(|(name, _)| *name);
            let inherited: Vec<_> = inherited.chain(["group"]).collect();
            projection["each"][0]["inherit"] = inherited.into();
        } else {
            more.push(("long", field(&format!("/{LONG_NAME}"), "int64")));
            if kind % 2 == 1 {
                more.push(("longer", field(&format!("/{LONGER_NAME}"), "string")));
            }
        }
        let fields = projection["fields"].as_object_mut().unwrap();
        fields.extend(more.into_iter().map(|(name, field)| (name.into(), field)));
    }
    let files = (0..files).map(|_| {
        let elements: Vec<_> = (0..records)
            .map(|_| match kind {
                3 | 4 | 7 => group(writer, &mut numbers),
                _ => record(writer, &mut numbers.0),
            })
            .collect();
        match kind {
            1 => writer.array(elements),
            2 => record(writer, &mut numbers.0),
            6 | 7 => {
                let ending = writer.random.pick(&["\n", "\r\n"]);
                let last = writer.random.pick(&["", "\n", "\n \n"]);
                let wrong = if writer.wrong() { "\n\n" } else { "" };
                elements.join(ending) + wrong + last
            }
            _ => {
                let more = (0..records / 2).map(|_| record(writer, &mut numbers.0));
                let more: Vec<_> = more.collect();
                let meta = vec![("title", writer.name())];
                let mut members = vec![("meta", writer.object(meta))];
                members.push(("rows", writer.array(elements)));
                members.push(("more", writer.array(more)));
                if writer.random.one_in(2) {
                    members.rotate_left(1);
                }
                writer.object(members)
            }
        }
    });
    let mut files: Vec<String> = files.collect();
    if writer.wrong() {
        break_a_file(&mut files, writer, b"\"\\{}[],:0 x\n");
    }
    Case {
        sources,
        settings: serde_json::json!({"date_format": {"short": "YYMMDD"}}),
        adapter: if kind >= 6 {
            Adapter::Ndjson
        } else {
            Adapter::Json
        },
        files,
    }
}

/// What can be compared of a source's read, however it was made.
fn described(read: &SourceRead) -> serde_json::Value {
    let mut read = serde_json::json!(read);
    for volatile in ["access_us", "parse_us", "streamed", "spilled", "by_column"] {
        read.as_object_mut().unwrap().remove(volatile);
    }
    read
}

/// Read `case` both ways, and give how many sources were read by column. None when the
/// case has an error.
fn compare(case: &Case, policy: &Policy, retention: &Retention, threads: usize) -> Option<usize> {
    let files = case.files.iter().map(|text| {
        let mut bytes = Vec::new();
        for (nth, piece) in text.split(NOT_UTF8).enumerate() {
            bytes.extend((nth > 0).then_some(0xff));
            bytes.extend(piece.as_bytes());
        }
        match case.adapter {
            Adapter::Xlsx => workbooks::workbook(&bytes),
            _ => bytes,
        }
    });
    let files: Vec<_> = files.collect();
    let written = (case.adapter, &case.settings);
    compare_files(&case.sources, written, &files, policy, retention, threads)
}

/// [`compare`] for `files` that are written as an adapter with some settings reads them.
fn compare_files(
    sources: &[serde_json::Value],
    (adapter, settings): (Adapter, &serde_json::Value),
    files: &[Vec<u8>],
    policy: &Policy,
    retention: &Retention,
    threads: usize,
) -> Option<usize> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let in_memory = adapter == Adapter::Json && files.iter().map(Vec::len).sum::<usize>() % 3 == 0;
    let paths = files.iter().enumerate().map(|(at, bytes)| {
        if in_memory {
            return SourceFile::from(Document::new(bytes.clone()));
        }
        let path = root.join(format!("{at}.data"));
        std::fs::write(&path, bytes).unwrap();
        SourceFile::from(path)
    });
    let paths: Vec<_> = paths.collect();
    // The text of a file whose reading went wrong.
    let shown = || files.iter().map(|file| String::from_utf8_lossy(file));
    let shown = || shown().collect::<Vec<_>>();
    let recipe: Recipe = serde_json::from_value(serde_json::json!({
        "format_version": "0.1", "name": "case", "sources": sources, "outputs": [],
    }))
    .unwrap();
    let binding = Binding {
        path: SourceFiles::try_from(paths).unwrap(),
        adapter,
        settings: serde_json::from_value(settings.clone()).unwrap(),
    };
    let sources = recipe.sources.iter().map(|source| {
        let mut binding = binding.clone();
        if adapter == Adapter::Sqlite {
            // Each source reads the table with its name.
            let table = source.id.as_str().into();
            binding.settings.insert("table".into(), table);
        }
        (source.id.clone(), binding)
    });
    let bindings: Bindings = sources.collect();
    let policy = Policy {
        allowed_read_roots: vec![root],
        ..policy.clone()
    };
    let plan = crate::placement::plan(&recipe, &bindings, &policy).unwrap();
    let run = SourceReader {
        recipe: &recipe,
        bindings: &bindings,
        policy: &policy,
        plan: &plan,
        snapshots: &BTreeMap::new(),
        json: &BTreeMap::new(),
        checked: &BTreeMap::new(),
        retention,
        cancel: &AtomicBool::new(false),
    };
    let hashing = Hashing::new(threads - 1);
    let mut by_column = read(&run, threads, SMALL, &hashing);
    for load in by_column.values_mut() {
        load.read.settle(&load.late);
    }
    let read_all = AssertUnwindSafe(|| read_all(&run, BTreeMap::new()));
    let by_record = match catch_unwind(read_all) {
        // The libraries that decode such files panic for some that are broken.
        Err(_) if matches!(adapter, Adapter::Parquet | Adapter::Arrow) => {
            assert!(by_column.is_empty());
            return None;
        }
        by_record => by_record.unwrap_or_else(|panic| resume_unwind(panic)),
    };
    let expected: Kept = match by_record {
        Ok(kept) => kept.unwrap(),
        Err(error) => {
            // The source that the error names cannot have been read.
            let at_fault = |id: &String| {
                let subject = error.subject.as_deref().unwrap_or_default();
                subject.ends_with(id.as_str())
            };
            assert!(!by_column.keys().any(at_fault), "{error:?}\n{:?}", shown());
            return None;
        }
    };
    for (id, load) in &by_column {
        let rows = &expected.rows[id];
        assert_eq!(described(&load.read), described(&expected.reads[id]));
        if let HeldRows::Whole(rows) = rows {
            let table = load.rows.columns().unwrap();
            for (at, row) in rows.iter().enumerate() {
                let size = crate::admission::row_json_size(row) as u128;
                let expected = serde_json::json!(row);
                assert_eq!(
                    table.whole_size(at..at + 1),
                    size,
                    "record {at}: {expected}"
                );
            }
        }
        assert_eq!(load.rows.retained_bytes(), rows.retained_bytes(), "{id}");
        assert_eq!(load.used.retained, rows.retained_bytes(), "{id}");
        assert_eq!(load.rows.len(), rows.len(), "{id}");
        let whole = matches!(rows, HeldRows::Whole(_));
        for (found, expected) in load.rows.iter().zip(rows.iter()) {
            assert_eq!(found.reference(), expected.reference(), "{:?}", shown());
            assert_eq!(found.location(), expected.location());
            if whole {
                assert_eq!(
                    serde_json::json!(found.row()),
                    serde_json::json!(expected.row())
                );
            }
        }
    }
    Some(by_column.len())
}

#[test]
fn records_read_by_column_are_those_read_one_by_one() {
    let policy = Policy::default();
    std::thread::scope(|scope| {
        for kind in 0..KINDS {
            let policy = &policy;
            scope.spawn(move || {
                let (mut read, mut sources, mut given_up) = (0, 0, 0);
                for seed in 0..220u64 {
                    // Mostly plain, then with what is unusual, then also with what is wrong.
                    let style = match seed % 4 {
                        0 => Style {
                            odd: usize::MAX,
                            wrong: usize::MAX,
                        },
                        1 => Style {
                            odd: 40,
                            wrong: usize::MAX,
                        },
                        2 => Style {
                            odd: 8,
                            wrong: usize::MAX,
                        },
                        _ => Style {
                            odd: 30,
                            wrong: 400,
                        },
                    };
                    let mut writer = Writer {
                        random: Random((seed + 1) * 7919 + kind as u64 * 104_729),
                        style,
                        text: String::new(),
                    };
                    (0..3).for_each(|_| _ = writer.random.next());
                    let case = case(kind, &mut writer);
                    let threads = [1, 3][seed as usize / 4 % 2];
                    let count = compare(&case, policy, &Retention::default(), threads);
                    let Some(count) = count else { continue };
                    if seed % 4 == 0 {
                        assert_eq!(count, case.sources.len(), "{:?}", case.files);
                    }
                    if kind >= CSV && seed % 4 == 1 {
                        given_up += usize::from(count == 0);
                    }
                    read += count;
                    sources += case.sources.len();
                }
                // Unusual documents are read here too, not only plain ones.
                assert!(read * 10 > sources * 7, "kind {kind}: {read} of {sources}");
                // Among what is allowed, a decimal of too many digits is given up, and so
                // is a sheet with a formula.
                assert!(given_up < 12, "kind {kind}: {given_up} given up");
            });
        }
    });
}

#[test]
fn a_repeated_key_is_found_however_it_is_written() {
    let ways = ["\"x\":", "\"x\" :", "\"x\": ", "\"\\u0078\":"];
    // Records that teach a reader every way to write the key, before another and after it.
    let known = ways.iter().enumerate().flat_map(|(at, key)| {
        [
            format!("{{\"id\":\"{at}\",{key}1,\"y\":2}}"),
            format!("{{\"id\":\"{at}, last\",\"y\":2,{key}1}}"),
        ]
    });
    let known: Vec<String> = known.collect();
    let count = |records: &[String]| {
        let case = Case {
            sources: vec![serde_json::json!({
                "id": "flat", "identity": ["id"], "grain": ["id"],
                "projection": {"array": "", "fields": {
                    "id": {"path": "/id", "data_type": {"kind": "string"}},
                }},
            })],
            adapter: Adapter::Json,
            settings: serde_json::json!({}),
            files: vec![format!("[{}]", records.join(","))],
        };
        compare(&case, &Policy::default(), &Retention::default(), 1)
    };
    for before in 1..=known.len() {
        assert_eq!(count(&known[..before]), Some(1), "{:?}", &known[..before]);
    }
    for first in ways {
        for second in ways {
            for between in ["", "\"y\":1,"] {
                let twice = format!("{{\"id\":\"twice\",{first}1,{between}{second}2}}");
                for before in 0..=known.len() {
                    let mut records = known[..before].to_vec();
                    records.push(twice.clone());
                    assert_eq!(count(&records), None, "{records:?}");
                }
            }
        }
    }
}

#[test]
fn a_field_that_a_shorter_file_lacks_is_missing_there() {
    // In the first file the values stand further on than the other file is long.
    let long = "x".repeat(3000);
    let group = |id: usize, what: &str| {
        format!("{{\"unread\":\"{long}\",\"id\":{id},{what}\"items\":[{{\"n\":1}},{{\"n\":2}}]}}")
    };
    let short = |rows: &str| format!("{{\"rows\":[{rows}]}}");
    let mut nested = nested("nested", "/rows");
    nested["projection"]["each"] = serde_json::json!([
        {"path": "/items", "inherit": ["part", "kind"]}
    ]);
    let fields = nested["projection"]["fields"].as_object_mut().unwrap();
    fields.remove("group");
    fields.insert(
        "title".into(),
        serde_json::json!(
            {"path": "/meta/title", "data_type": {"kind": "string"}, "nullable": true, "header": true}
        ),
    );
    let first = format!(
        "{{\"rows\":[{}],\"meta\":{{\"title\":\"known\"}}}}",
        group(1, "\"what\":{\"kind\":\"known\"},")
    );
    let case = Case {
        sources: vec![nested],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: vec![
            first,
            short("{\"id\":2,\"items\":[{\"n\":1}]}"),
            short("{\"id\":3,\"items\":[{\"n\":1},{\"n\":2}]}"),
        ],
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), &Retention::default(), threads);
        assert_eq!(read, Some(1));
    }
}

#[test]
fn a_part_that_starts_inside_an_element_is_read_again() {
    // Every nested record starts with the keys that the record around it starts with.
    let id = serde_json::json!({"path": "/id", "data_type": {"kind": "int64"}});
    let outer = serde_json::json!({
        "id": "outer", "identity": ["id"], "grain": ["id"],
        "projection": {"array": "", "fields": {"id": id, "name": field("/name", "string")}},
    });
    let inner = serde_json::json!({
        "id": "inner", "identity": ["around", "id"], "grain": ["around", "id"],
        "projection": {
            "array": "",
            "each": [{"path": "/parts", "inherit": ["around"]}],
            "fields": {"around": id, "id": id, "name": field("/name", "string")},
        },
    });
    let element = |id: usize| {
        let parts = (0..id % 7).map(|n| format!("{{\"id\":{n},\"name\":\"part {n}\"}}"));
        let parts = parts.collect::<Vec<_>>().join(",");
        format!("{{\"id\":{id},\"name\":\"whole {id}\",\"parts\":[{parts}]}}")
    };
    let elements: Vec<_> = (0..60).map(element).collect();
    let case = Case {
        sources: vec![outer, inner],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: vec![format!("[{}]", elements.join(","))],
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), &Retention::default(), threads);
        assert_eq!(read, Some(2));
    }
}

#[test]
fn a_nested_record_without_any_value_is_a_record() {
    let mut source = nested("nested", "");
    // The record around it identifies it.
    source["identity"] = serde_json::json!(["part"]);
    source["grain"] = serde_json::json!(["part"]);
    source["projection"]["each"] = serde_json::json!([{"path": "/items", "inherit": ["part"]}]);
    source["projection"]["fields"] = serde_json::json!({
        "part": field("/id", "int64"), "n": field("/n", "int64"), "value": field("/value", "decimal"),
    });
    let files = [
        r#"[{"id":1,"items":[{}]},{"id":2,"items":[{"n":1}]},{"id":3,"items":[]}]"#,
        r#"[{"id":4,"items":[{"value":1.5}]},{"items":[{ }],"id":5},{"id":6,"items":[{}]}]"#,
    ];
    let case = Case {
        sources: vec![source],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: files.map(String::from).into(),
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), &Retention::default(), threads);
        assert_eq!(read, Some(1));
    }
}

#[test]
fn records_count_toward_the_limits_as_they_do_one_by_one() {
    let ids = ["flat", "nested", "other"].map(String::from);
    let retentions = [
        Retention {
            streamed: ids.clone().into(),
            ..Retention::default()
        },
        Retention {
            spillable: ids.clone().into(),
            ..Retention::default()
        },
    ];
    for seed in 0..60u64 {
        let mut writer = Writer {
            random: Random(seed * 31 + 5),
            style: Style {
                odd: 40,
                wrong: usize::MAX,
            },
            text: String::new(),
        };
        let case = case(seed as usize % KINDS, &mut writer);
        let mut policy = Policy::default();
        policy.limits.batch_rows = [1, 7, 8192][seed as usize % 3];
        policy.limits.target_bytes = [0, 900, 4000, 1 << 20][seed as usize / 8 % 4];
        for retention in &retentions {
            compare(&case, &policy, retention, 2);
        }
        // Around the size of what is read, some limits allow it and some do not.
        for bytes in [300, 2_000, 9_000, 40_000] {
            let mut policy = Policy::default();
            match seed % 3 {
                0 => policy.limits.batch_bytes = bytes,
                1 => policy.limits.file_bytes = bytes,
                _ => policy.limits.lookup_rows = bytes / 300,
            }
            compare(&case, &policy, &Retention::default(), 2);
        }
    }
}
