//! Random files of every format for tests of the readers, plain, unusual and damaged. A seed
//! always gives the same files.
pub(super) mod arrays;
mod csv;
pub(super) mod databases;
mod expected;
mod json;
pub(super) mod workbooks;

pub(super) use csv::faulty;
pub(super) use json::{faulty_json, nested};

use crate::model::Adapter;

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 20
    }
    pub(super) fn below(&mut self, count: usize) -> usize {
        self.next() as usize % count
    }
    pub(super) fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }
    pub(super) fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// How often something unusual is written.
#[derive(Clone, Copy)]
pub(super) struct Style {
    /// One value in this many is odd, but allowed.
    pub(super) odd: usize,
    /// One value in this many cannot be read.
    pub(super) wrong: usize,
}

pub(super) struct Writer {
    pub(super) random: Random,
    pub(super) style: Style,
    pub(super) text: String,
}

impl Writer {
    pub(super) fn odd(&mut self) -> bool {
        self.random.one_in(self.style.odd)
    }
    pub(super) fn wrong(&mut self) -> bool {
        self.random.one_in(self.style.wrong)
    }
    pub(super) fn space(&mut self) {
        if self.odd() {
            self.text += self.random.pick(&[" ", "  ", "\t", " \r"]);
        }
    }
    /// An object of `members`, each a key and its value.
    pub(super) fn object(&mut self, mut members: Vec<(&str, String)>) -> String {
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
    pub(super) fn array(&mut self, elements: Vec<String>) -> String {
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
    pub(super) fn pick(&mut self, usual: String, odd: &[&str], wrong: &[&str]) -> String {
        if self.wrong() {
            self.random.pick(wrong).into()
        } else if self.odd() {
            self.random.pick(odd).into()
        } else {
            usual
        }
    }
    pub(super) fn name(&mut self) -> String {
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
    pub(super) fn amount(&mut self) -> String {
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
    pub(super) fn day(&mut self) -> String {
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
    pub(super) fn short_day(&mut self) -> String {
        let usual = format!("2402{}", 10 + self.random.below(19));
        self.pick(
            usual,
            &["null", "\"240229\"", "240229"],
            &["240230", "2402", "\"24-02-29\"", "240201.0", "-240201"],
        )
    }
    pub(super) fn open(&mut self) -> String {
        let usual = self.random.pick(&["true", "false"]).into();
        self.pick(usual, &["null", "\"true\""], &["\"yes\"", "tru", "1"])
    }
    pub(super) fn number(&mut self) -> String {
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
    pub(super) fn identity(&mut self, number: &mut usize) -> String {
        *number += usize::from(!self.wrong());
        number.to_string()
    }
}

pub(super) fn field(path: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({"path": path, "data_type": {"kind": kind}, "nullable": true})
}

pub(super) fn flat(id: &str, array: Option<&str>) -> serde_json::Value {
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

pub(super) struct Case {
    pub(super) sources: Vec<serde_json::Value>,
    pub(super) adapter: Adapter,
    pub(super) settings: serde_json::Value,
    /// The contents of each file. [`NOT_UTF8`] stands for a byte that is not UTF-8.
    pub(super) files: Vec<String>,
}

pub(super) const NOT_UTF8: &str = "\u{f8ff}";

/// The kinds of documents that [`case`] makes: JSON and lines of JSON, then CSV files, and
/// then workbooks.
pub(super) const KINDS: usize = SHEETS + workbooks::KINDS;
pub(super) const CSV: usize = 8;
pub(super) const SHEETS: usize = 11;

/// The case of a `seed`: mostly plain, then with what is unusual, then also with what is wrong.
pub(super) fn seeded(kind: usize, seed: u64) -> Case {
    let (odd, wrong) = [
        (usize::MAX, usize::MAX),
        (40, usize::MAX),
        (8, usize::MAX),
        (30, 400),
    ][seed as usize % 4];
    let mut writer = Writer {
        random: Random((seed + 1) * 7919 + kind as u64 * 104_729),
        style: Style { odd, wrong },
        text: String::new(),
    };
    (0..3).for_each(|_| _ = writer.random.next());
    case(kind, &mut writer)
}

impl Case {
    /// The bytes of each file.
    pub(super) fn encoded(&self) -> Vec<Vec<u8>> {
        let files = self.files.iter().map(|text| {
            let mut bytes = Vec::new();
            for (nth, piece) in text.split(NOT_UTF8).enumerate() {
                bytes.extend((nth > 0).then_some(0xff));
                match self.settings["encoding"].as_str() {
                    Some("utf-16le") => {
                        bytes.extend(piece.encode_utf16().flat_map(u16::to_le_bytes));
                    }
                    Some(_) => bytes.extend(&*encoding_rs::WINDOWS_1252.encode(piece).0),
                    None => bytes.extend(piece.as_bytes()),
                }
            }
            match self.adapter {
                Adapter::Xlsx => workbooks::workbook(&bytes),
                _ => bytes,
            }
        });
        files.collect()
    }
}

/// Write one byte of a file wrong, or leave out the rest of it from there.
pub(super) fn break_a_file(files: &mut [String], writer: &mut Writer, bytes_of_syntax: &[u8]) {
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

pub(super) fn case(kind: usize, writer: &mut Writer) -> Case {
    if kind >= SHEETS {
        let mut case = workbooks::case(kind - SHEETS, writer);
        if writer.wrong() {
            break_a_file(&mut case.files, writer, b"<>/\"12 r_");
        }
        return case;
    }
    if kind >= CSV {
        let mut case = csv::case(kind - CSV, writer);
        if writer.wrong() {
            break_a_file(&mut case.files, writer, b"\"',;\t\n\r x");
        }
        return case;
    }
    json::case(kind, writer)
}
