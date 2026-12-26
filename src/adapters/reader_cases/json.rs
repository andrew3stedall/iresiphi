//! Random JSON documents and lines of JSON, with flat and nested records.
use super::*;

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

pub(in crate::adapters) fn nested(id: &str, array: &str) -> serde_json::Value {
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

pub(super) fn case(kind: usize, writer: &mut Writer) -> Case {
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

/// Writes values of which many are not what a field expects.
struct Faulty {
    random: Random,
    /// One value in this many is wrong.
    wrong: usize,
    number: usize,
}

impl Faulty {
    fn wrong(&mut self) -> bool {
        self.random.one_in(self.wrong)
    }

    fn space(&mut self) -> &'static str {
        self.random.pick(&["", "", "", " ", "\t"])
    }

    /// A value that no field may expect.
    fn any(&mut self, depth: usize) -> String {
        let kinds = if depth > 4 { 14 } else { 18 };
        match self.random.below(kinds) {
            14 | 15 => {
                let elements = (0..self.random.below(4)).map(|_| self.any(depth + 1));
                let elements: Vec<_> = elements.collect();
                format!("[{}]", elements.join(","))
            }
            16 | 17 => {
                let count = self.random.below(4);
                let members = (0..count).map(|_| {
                    let keys = [
                        "a", "b", "c", "d", "e", "f", "x", "y", "kids", "0", "\\u0062",
                    ];
                    let key = self.random.pick(&keys);
                    format!("\"{key}\"{}:{}", self.space(), self.any(depth + 1))
                });
                let members: Vec<_> = members.collect();
                format!("{{{}}}", members.join(","))
            }
            kind => [
                "null",
                "null",
                "true",
                "7",
                "-0.50",
                "1e3",
                "1E+2",
                "12345678901234567890.5",
                "\"text\"",
                "\"\"",
                "\"\\u00e9\\n\"",
                "\"\\ud83d\\ude00\"",
                "\"é\"",
                "\"2024-01-02\"",
            ][kind]
                .into(),
        }
    }

    fn or_any(&mut self, usual: String) -> String {
        if self.wrong() { self.any(0) } else { usual }
    }

    fn object(&mut self, mut members: Vec<(&str, String)>) -> String {
        if self.random.one_in(6) {
            let (a, b) = (
                self.random.below(members.len()),
                self.random.below(members.len()),
            );
            members.swap(a, b);
        }
        if self.wrong() {
            members.remove(self.random.below(members.len()));
        }
        if self.wrong() && !members.is_empty() {
            let key = members[self.random.below(members.len())].0;
            members.push((key, self.any(1)));
        }
        let members = members.into_iter().map(|(key, value)| {
            let key = match key == "a" && self.random.one_in(20) {
                true => "\\u0061",
                false => key,
            };
            format!("\"{key}\":{}{value}{}", self.space(), self.space())
        });
        let members: Vec<_> = members.collect();
        format!("{{{}}}", members.join(","))
    }

    /// A record, with `kids` inside it down to `levels` more.
    fn record(&mut self, levels: usize) -> String {
        self.number += usize::from(!self.random.one_in(30 * self.wrong));
        let number = self.number.to_string();
        let amount = format!("{}.5", self.random.below(100));
        let word = self.random.below(9);
        let inner = self.or_any(format!("\"{word}\""));
        let inner = self.object(vec![("c", inner), ("e", "null".into())]);
        let list = format!("[{},\"two\"]", self.random.below(50));
        let mut members = vec![
            ("a", self.or_any(number)),
            ("b", self.or_any(inner)),
            ("d", self.or_any(list)),
            ("f", self.or_any(amount)),
        ];
        if self.random.one_in(4) {
            members.push(("x", self.any(0)));
        }
        // Rarely, what no field reads is wrong too.
        if self.wrong() {
            let odd = ["\"\\ud83d\"", "{\"k\":1,\"k\":2}", "[1e]", "\"\\q\""];
            members.push(("z", self.random.pick(&odd).into()));
        }
        if levels > 0 {
            let kids = (0..self.random.below(4)).map(|_| self.record(levels - 1));
            let kids: Vec<_> = kids.collect();
            let kids = format!("[{}]", kids.join(","));
            let at = self.random.below(members.len() + 1);
            members.insert(at, ("kids", self.or_any(kids)));
        }
        let record = self.object(members);
        self.or_any(record)
    }

    /// A source that reads such records from `array`, of which some are inside others.
    fn source(
        &mut self,
        id: &str,
        array: Option<&str>,
        levels: usize,
        by_line: bool,
    ) -> serde_json::Value {
        let mut path = |kind: usize| {
            let odd = self.random.one_in(8);
            self.random.pick(match (kind, odd) {
                (0, _) => &["/a"],
                (1, false) => &["/b/c"],
                (1, true) => &["/b", "/b/c/d", "", "/b/0", "/b/e/g"],
                (2, false) => &["/d/0"],
                (2, true) => &["/d/01", "/d/x", "/d", "/d/9", "/d/1", "/kids/0/a"],
                (_, false) => &["/f"],
                (_, true) => &["/a", "/f/g", "/none"],
            })
        };
        let paths = [path(0), path(1), path(2), path(3)];
        let typed = |random: &mut Random, path: &str, kinds: &[&str]| {
            let kind = if random.one_in(8) {
                random.pick(kinds)
            } else {
                kinds[0]
            };
            let nullable = !random.one_in(6);
            serde_json::json!({"path": path, "data_type": {"kind": kind}, "nullable": nullable})
        };
        let random = &mut self.random;
        let all = ["int64", "string", "decimal", "boolean", "date", "timestamp"];
        let texts = ["string", "int64", "decimal", "boolean", "date", "timestamp"];
        let mut fields = serde_json::json!({
            "f": typed(random, paths[3], &["decimal", "string"]),
            "c": typed(random, paths[1], &["string", "int64"]),
            "e": typed(random, paths[2], &["int64", "decimal"]),
        });
        // The names decide which of two values that fail is the one that counts.
        let identity = random.pick(&["a", "z"]);
        fields[identity] = typed(random, paths[0], &["int64"]);
        fields[identity]["nullable"] = false.into();
        if random.one_in(6) {
            fields["again"] = typed(random, paths[0], &all);
        }
        if array.is_some() && random.one_in(if by_line { 60 } else { 3 }) {
            let name = random.pick(&["b", "y"]);
            let path = random.pick(&["/title", "/meta/title", "/none", "/meta", "/rows/0/a", ""]);
            fields[name] = typed(random, path, &texts);
            fields[name]["header"] = true.into();
        }
        let mut each = Vec::new();
        for level in 0..levels {
            let name = format!("g{level}");
            let path = random.pick(&["/a", "/a", "/f", "/b/c"]);
            let kind = if path == "/b/c" { "string" } else { "decimal" };
            fields[&name] = typed(random, path, &[kind]);
            fields[&name]["nullable"] = (!random.one_in(6)).into();
            let path = match random.one_in(12) {
                true => random.pick(&["/d", "/b", "/none", "/kids/0"]),
                false => "/kids",
            };
            each.push(serde_json::json!({"path": path, "inherit": [name]}));
        }
        let mut source = serde_json::json!({
            "id": id, "identity": [identity], "grain": [identity],
            "projection": {"array": array, "fields": fields},
        });
        if levels > 0 {
            source["projection"]["each"] = each.into();
        }
        source
    }
}

/// Files in which much is wrong, and the limits they are read with. Some are read by several
/// sources, which check different parts of them.
pub(in crate::adapters) fn faulty_json(seed: u64) -> (Case, Vec<(&'static str, usize)>) {
    let mut random = Random((seed + 1) * 15_485_863);
    (0..3).for_each(|_| _ = random.next());
    let wrong = random.pick(&[12, 60, 400, 4000, 100_000]);
    let mut own = Faulty {
        random,
        wrong,
        number: 0,
    };
    let by_line = own.random.one_in(3);
    let levels = own.random.pick(&[0, 0, 1, 1, 2]);
    let array = match by_line {
        true => own.random.pick(&[Some(""), Some(""), None]),
        false => {
            let odd = own.random.pick(&[Some("/meta/0"), Some("/title/x"), None]);
            let usual = own.random.pick(&[Some("/rows"), Some("")]);
            own.random.pick(&[usual, usual, usual, usual, odd])
        }
    };
    let deepest = if array.is_some() { levels } else { 0 };
    let count = own.random.pick(&[1, 1, 1, 2, 3]);
    let sources = (0..count).map(|nth| {
        let levels = own.random.below(deepest + 1);
        own.source(["one", "two", "three"][nth], array, levels, by_line)
    });
    let mut sources: Vec<_> = sources.collect();
    if by_line && array.is_none() {
        // A field of such a line is a key, as that of a CSV file is a column.
        for source in &mut sources {
            let fields = source["projection"]["fields"].as_object_mut().unwrap();
            for field in fields.values_mut() {
                let path = field["path"].as_str().unwrap().trim_start_matches('/');
                let path = path.split('/').next().unwrap();
                field["path"] = if path.is_empty() { "a" } else { path }.into();
            }
        }
    }
    let files = (0..own.random.pick(&[1, 1, 1, 2, 3])).map(|_| {
        let count = own.random.pick(&[0, 1, 3, 10, 60]);
        let records: Vec<_> = (0..count).map(|_| own.record(levels)).collect();
        let mut text = if by_line {
            let ending = own.random.pick(&["\n", "\n", "\r\n"]);
            records.join(ending) + own.random.pick(&["", ending, "\n \n"])
        } else {
            let records = format!("[{}]", records.join(own.random.pick(&[",", ", ", ",\n"])));
            match array {
                Some("") => own.or_any(records),
                None => own.record(levels),
                Some(_) => {
                    let title = own.or_any("\"title\"".into());
                    let meta = own.or_any("{\"title\":\"7\"}".into());
                    let mut members = vec![("title", title), ("meta", meta)];
                    let at = own.random.below(3);
                    members.insert(at, ("rows", own.or_any(records)));
                    if own.random.one_in(3) {
                        members.push(("x", own.any(0)));
                    }
                    own.object(members)
                }
            }
        };
        if own.random.one_in(5) {
            for _ in 0..own.random.pick(&[1, 1, 4]) {
                let at = own.random.below(text.chars().count() + 1);
                let place = text.char_indices().nth(at).map_or(text.len(), |(at, _)| at);
                let deep = "[".repeat(130);
                let with = own.random.pick(&[
                    "\"", "\\", "{", "}", "[", "]", ",", ":", "\n", "0", "\u{1}", NOT_UTF8,
                    "\\ud800", "", "", &deep,
                ]);
                match text[place..].chars().next().filter(|_| with.is_empty()) {
                    Some(_) => drop(text.remove(place)),
                    None => text.insert_str(place, with),
                }
            }
        }
        if own.random.one_in(30) {
            text.truncate(
                text.char_indices()
                    .nth(text.chars().count() / 2)
                    .map_or(0, |c| c.0),
            );
        }
        text
    });
    let files: Vec<_> = files.collect();
    let random = &mut own.random;
    let size: usize = files.iter().map(String::len).sum();
    let mut limits = Vec::new();
    if random.one_in(3) {
        limits.push(random.pick(&[
            ("field_bytes", 20),
            ("field_bytes", 16),
            ("field_bytes", 5),
            ("lookup_rows", 2),
            ("lookup_rows", 20),
            ("json_depth", 3),
            ("json_depth", 5),
            ("json_depth", 7),
            ("json_depth", 500),
            ("file_bytes", size / 2),
        ]));
        if count == 1 && random.one_in(5) {
            limits.push(("input_bytes", size.saturating_sub(1)));
        }
    }
    let settings = match random.one_in(30) {
        true => random.pick(&[
            r#"{"date_format":"DD"}"#,
            r#"{"date_format":{"none":"DD/MM/YYYY"}}"#,
            r#"{"number_format":{"thousands":","}}"#,
            r#"{"unknown":1}"#,
        ]),
        false => "{}",
    };
    let case = Case {
        files,
        sources,
        adapter: if by_line {
            Adapter::Ndjson
        } else {
            Adapter::Json
        },
        settings: serde_json::from_str(settings).unwrap(),
    };
    (case, limits)
}
