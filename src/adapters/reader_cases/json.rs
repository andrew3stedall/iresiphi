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
