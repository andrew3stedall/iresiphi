//! A JSON document gives the same however it is cut, and whichever sources read it with others.
use super::cuts::Files;
use super::*;
use serde_json::{Value as Json, json};

/// A source of the records at `array`, that `id` identifies.
fn source(id: &str, array: &str, fields: Json) -> Json {
    let projection = json!({"array": array, "fields": fields});
    json!({"id": id, "identity": ["id"], "grain": ["id"], "projection": projection})
}

fn rows(id: &str) -> Json {
    source(
        id,
        "/rows",
        json!({"id": field("/id", "string"), "n": field("/n", "int64")}),
    )
}

fn files_of(sources: &[Json], files: &[&str]) -> Files {
    let files: Vec<&[u8]> = files.iter().map(|file| file.as_bytes()).collect();
    Files::new((Adapter::Json, json!({})), sources, &files)
}

#[test]
fn a_document_can_be_cut_at_every_byte() {
    // Texts and objects inside the records look like the start of a record.
    let start = r#"{"rows":[{"id":"a","n":1},{"id":",{\"id\":\"","n":2,"x":[{"id":"a","n":1},{"id":"a","n":1}]},"#;
    let good = start.to_owned() + r#"{"id":"b","n":3}],"more":{"id":"c","n":4}}"#;
    files_of(&[rows("s")], &[&good]).gives(Ok(&[
        r#"/rows/0 "a" "1""#,
        r#"/rows/1 ",{\"id\":\"" "2""#,
        r#"/rows/2 "b" "3""#,
    ]));
    let wrong = start.to_owned() + r#"{"id":"b","n":"x"}],"more":{"id":"c"}}"#;
    let found = files_of(&[rows("s")], &[&wrong]);
    let expected = found.read(1 << 20, 1).unwrap_err();
    assert!(
        expected.starts_with("INVALID_VALUE: /rows/2, field n: "),
        "{expected}"
    );
    found.gives(Err(&expected));
    // What is wrong with the document is worse than a value before it, also after the records.
    let twice = wrong.replace(r#""more":{"id":"c""#, r#""more":{"id":"c","i\u0064":"d""#);
    let column = twice.find(r#":"d""#).unwrap();
    files_of(&[rows("s")], &[&twice]).gives(Err(&format!(
        "DUPLICATE_JSON_KEY: duplicate JSON key at line 1 column {column}"
    )));
}

#[test]
fn a_byte_order_mark_is_not_part_of_a_document_however_it_is_cut() {
    let mark = "\u{feff}";
    let rows_of = |ids: &[&str]| {
        let rows = ids.iter().map(|id| format!(r#"{{"id":"{id}","n":1}}"#));
        rows.collect::<Vec<_>>()
    };
    let document = |ids: &[&str]| format!(r#"{mark}{{"rows":[{}]}}"#, rows_of(ids).join(","));
    // Every file can have its own.
    let files = [document(&["a", "b", "c"]), document(&["d"])];
    files_of(&[rows("s")], &[&files[0], &files[1]]).gives(Ok(&[
        r#"file:1 /rows/0 "a" "1""#,
        r#"file:1 /rows/1 "b" "1""#,
        r#"file:1 /rows/2 "c" "1""#,
        r#"file:2 /rows/0 "d" "1""#,
    ]));
    // A column is counted without the mark, which no editor shows.
    let wrong = document(&["a", "b", "c"]).replace(r#""c","n""#, r#""c","n":2,"n""#);
    let column = wrong.rfind(":1}").unwrap() - mark.len();
    files_of(&[rows("s")], &[&wrong]).gives(Err(&format!(
        "DUPLICATE_JSON_KEY: duplicate JSON key at line 1 column {column}"
    )));

    let fields = json!({"id": field("id", "string"), "n": field("n", "int64")});
    let lines = json!({"id": "s", "identity": ["id"], "grain": ["id"],
        "projection": {"fields": fields}});
    let lines_of = |text: &str| {
        let sources = std::slice::from_ref(&lines);
        Files::new((Adapter::Ndjson, json!({})), sources, &[text.as_bytes()])
    };
    let text = mark.to_owned() + &rows_of(&["a", "b", "c"]).join("\n");
    lines_of(&text).gives(Ok(&[
        r#"line:1 "a" "1""#,
        r#"line:2 "b" "1""#,
        r#"line:3 "c" "1""#,
    ]));
}

#[test]
fn the_array_that_counts_is_the_same_however_a_document_is_cut() {
    // A key twice, each time with records.
    let twice = r#"{"rows":[{"id":"a","n":1},{"id":"b","n":2}],"rows":[{"id":"c","n":3}]}"#;
    let expected = files_of(&[rows("s")], &[twice]).read(1 << 20, 1);
    assert!(
        expected
            .as_ref()
            .unwrap_err()
            .starts_with("DUPLICATE_JSON_KEY")
    );
    files_of(&[rows("s")], &[twice]).gives(Err(&expected.unwrap_err()));
}

#[test]
fn a_document_with_more_keys_than_are_noted_is_read() {
    let count = (1 << 18) + 5_000;
    let keys = |last: &str| {
        let keys = (0..count).map(|n| format!("\"key {n}\":{{\"n\":{n}}},"));
        let keys: String = keys.collect();
        format!("{{{keys}{last}\"rows\":[{{\"id\":\"a\",\"n\":1}}]}}")
    };
    let read = |text: &str, threads| files_of(&[rows("s")], &[text]).read(1 << 20, threads);
    let text = keys("");
    // A key that was noted, and one that there was no room for.
    let wrong = [7, count - 3].map(|n| keys(&format!("\"key {n}\":0,")));
    for threads in [1, 3] {
        let expected = vec!["/rows/0 \"a\" \"1\"".to_owned()];
        assert_eq!(read(&text, threads), Ok(expected));
        for text in &wrong {
            let error = read(text, threads).unwrap_err();
            assert!(error.starts_with("DUPLICATE_JSON_KEY: "), "{error}");
        }
    }
}

#[test]
fn keys_that_are_not_noted_are_told_apart_by_the_object_they_are_in() {
    let many: String = (0..(1 << 18) + 100)
        .map(|n| format!("\"key {n}\":0,"))
        .collect();
    // The first record has the inner object noted before there is no more room.
    let read = |last: &str| {
        let first = r#"{"id":"a","n":1,"in":{"b":1}}"#;
        let second = format!(r#"{{"id":"b",{many}"z":1,"in":{{"b":1,"z":2}},{last}"n":2}}"#);
        let text = format!(r#"{{"rows":[{first},{second}]}}"#);
        files_of(&[rows("s")], &[&text]).read(1 << 20, 1)
    };
    let expected = ["/rows/0 \"a\" \"1\"", "/rows/1 \"b\" \"2\""];
    assert_eq!(read(r#""y":3,"#), Ok(expected.map(str::to_owned).to_vec()));
    let error = read(r#""z":3,"#).unwrap_err();
    assert!(error.starts_with("DUPLICATE_JSON_KEY: "), "{error}");
}

#[test]
fn sources_can_share_some_of_their_documents() {
    let file = |id: &str, n: &str| format!(r#"{{"rows":[{{"id":"{id}","n":{n}}}]}}"#);
    let all = [file("a", "1"), file("b", "2"), file("c", "3")];
    let read = |all: &[String], wanted: std::result::Result<&[&str], &str>| {
        let texts: Vec<&str> = all.iter().map(String::as_str).collect();
        let mut shared = files_of(&[rows("one"), rows("two")], &texts);
        shared.only("one", &[0, 1]);
        shared.only("two", &[1, 2]);
        shared.gives(wanted);
    };
    let good: &[&str] = &[
        r#"file:1 /rows/0 "a" "1""#,
        r#"file:2 /rows/0 "b" "2""#,
        r#"file:1 /rows/0 "b" "2""#,
        r#"file:2 /rows/0 "c" "3""#,
    ];
    read(&all, Ok(good));
    // The first source that reads what is wrong says so.
    let [first, _, last] = all;
    let broken = "{".to_owned();
    let end = "EOF while parsing an object at line 1 column 1";
    read(
        &[first.clone(), broken.clone(), broken.clone()],
        Err(&format!("INVALID_JSON in one: file 2 of 2: {end}")),
    );
    read(
        &[first, last, broken],
        Err(&format!("INVALID_JSON in two: file 2 of 2: {end}")),
    );
}

#[test]
fn a_document_that_is_wrong_for_one_source_is_read_for_the_other() {
    let other = source(
        "other",
        "/rows",
        json!({"id": field("/id", "string"), "m": {"path": "/m", "data_type": {"kind": "int64"}}}),
    );
    let text = r#"{"rows":[{"id":"a","n":1,"m":1},{"id":"b","n":2}]}"#;
    let both = files_of(&[rows("s"), other], &[text]);
    let error = both.read(1 << 20, 1).unwrap_err();
    assert!(
        error.starts_with("NULL_REQUIRED in other: /rows/1, field m: "),
        "{error}"
    );
    both.gives(Err(&error));
}

#[test]
fn a_low_limit_on_values_holds_for_all_of_them() {
    let text = r#"{"rows":[{"id":"abcd","n":1}],"x":"abcde"}"#;
    let mut files = files_of(&[rows("s")], &[text]);
    for (most, passes) in [(5, true), (4, false)] {
        files.policy.limits.field_bytes = most;
        match passes {
            true => files.gives(Ok(&[r#"/rows/0 "abcd" "1""#])),
            false => files.gives(Err("RESOURCE_LIMIT: JSON token bytes")),
        }
    }
}

/// Records of an identity and of `x`, which is read at `path`.
fn with_x(path: &str) -> Json {
    let id = json!({"path": "/id", "data_type": {"kind": "string"}});
    source("s", "", json!({"id": id, "x": field(path, "int64")}))
}

fn no_record_supplied(path: &str) -> String {
    format!(
        "INVALID_PROJECTION: No record supplied the declared JSON field {path}. Source s, field x."
    )
}

#[test]
fn a_field_that_no_record_has_is_refused_however_the_files_are_cut() {
    let absent = |path: &str| Err(no_record_supplied(path));
    let x = |all: &[&str]| Ok(all.iter().map(ToString::to_string).collect::<Vec<_>>());
    type Expected = std::result::Result<Vec<String>, String>;
    let cases: Vec<(&str, &[&[&str]], Expected)> = vec![
        ("/x", &[&[]], x(&[])),
        ("/x", &[&[r#""y":1"#, r#""y":2"#]], absent("/x")),
        (
            "/x",
            &[&[r#""x":null"#, r#""x":null"#]],
            x(&["null", "null"]),
        ),
        // Only the last record has it, and only the last file.
        (
            "/x",
            &[&[r#""y":1"#, r#""y":2"#, r#""x":3"#]],
            x(&["null", "null", "\"3\""]),
        ),
        (
            "/x",
            &[&[r#""y":1"#], &[], &[r#""x":3"#]],
            x(&["null", "\"3\""]),
        ),
        ("/x", &[&[r#""y":1"#], &[r#""y":3"#]], absent("/x")),
        // A null on the way to it counts, but a value without it does not.
        (
            "/p/x",
            &[&[r#""p":null"#, r#""p":{}"#]],
            x(&["null", "null"]),
        ),
        ("/p/x", &[&[r#""y":1"#, r#""p":{}"#]], absent("/p/x")),
        ("/p/q/x", &[&[r#""p":{"q":null}"#]], x(&["null"])),
        ("/p/0", &[&[r#""p":[]"#]], absent("/p/0")),
        ("/p/0", &[&[r#""p":null"#]], x(&["null"])),
        // What looks like a record inside another one is not a record that has it.
        (
            "/x",
            &[&[
                r#""y":[{"id":"a","x":1},{"id":"b","x":2}]"#,
                r#""y":[{"id":"a","x":1},{"id":"b","x":2},{"id":"c","x":3}]"#,
                r#""y":[{"id":"a","x":1},{"id":"b","x":2}]"#,
            ]],
            absent("/x"),
        ),
    ];
    for adapter in [Adapter::Json, Adapter::Ndjson] {
        for (path, files, expected) in &cases {
            let mut number = 0;
            let mut file = |records: &&[&str]| {
                let records = records.iter().map(|record| {
                    number += 1;
                    format!(r#"{{"id":"{number}",{record}}}"#)
                });
                let records: Vec<_> = records.collect();
                match adapter {
                    Adapter::Json => format!("[{}]", records.join(",")),
                    _ => records.join("\n"),
                }
            };
            let files: Vec<String> = files.iter().map(&mut file).collect();
            let bytes: Vec<&[u8]> = files.iter().map(String::as_bytes).collect();
            let read = |settings| Files::new((adapter, settings), &[with_x(path)], &bytes);
            let own = |read: &Files, part, threads| {
                let rows = read.read(part, threads)?;
                let last = |row: &String| row.rsplit(' ').next().unwrap().to_owned();
                Ok(rows.iter().map(last).collect::<Vec<_>>())
            };
            let strict = read(json!({}));
            let allowed = read(json!({"allow_absent_fields": ["x"]}));
            for (part, threads) in [(1 << 20, 1)]
                .into_iter()
                .chain((1..60).flat_map(|part| [(part, 2), (part, 5)]))
            {
                let shown = format!("{adapter} {path} {files:?} in parts of {part}");
                assert_eq!(&own(&strict, part, threads), expected, "{shown}");
                assert!(own(&allowed, part, threads).is_ok(), "{shown}");
            }
        }
    }
}

#[test]
fn what_is_wrong_with_a_record_is_said_before_a_field_that_none_has() {
    for (wrong, code) in [
        (r#"[{"id":"a"},{"id":null}]"#, "NULL_REQUIRED"),
        (r#"[{"id":"a"},{"y":1}]"#, "NULL_REQUIRED"),
        (r#"[{"id":"a"},{"id":{}}]"#, "INVALID_VALUE"),
        (r#"[{"id":"a"},{"id":"a"}]"#, "DUPLICATE_IDENTITY"),
        (r#"[{"id":"a"},{"id":"b"}"#, "INVALID_JSON"),
    ] {
        let files = files_of(&[with_x("/x")], &[wrong]);
        let error = files.read(1 << 20, 1).unwrap_err();
        assert!(error.starts_with(code), "{error}");
        files.gives(Err(&error));
    }
    // It is also said before that of a source that is read later.
    let later = source(
        "t",
        "",
        json!({"id": {"path": "/n", "data_type": {"kind": "string"}}}),
    );
    let files = files_of(&[with_x("/x"), later], &[r#"[{"id":"a"}]"#]);
    let error = files.read(1 << 20, 1).unwrap_err();
    assert!(error.starts_with("NULL_REQUIRED in t: "), "{error}");
    files.gives(Err(&error));
}

#[test]
fn only_a_record_supplies_what_is_around_it() {
    let id = json!({"path": "/id", "data_type": {"kind": "string"}});
    let mut header = source("s", "/rows", json!({"id": id, "x": field("/x", "int64")}));
    header["projection"]["fields"]["x"]["header"] = true.into();
    let without = r#"{"rows":[{"id":"a"},{"id":"b"}]}"#;
    let empty = r#"{"x":1,"rows":[]}"#;
    let null = r#"{"rows":[{"id":"c"}],"x":null}"#;
    files_of(&[header.clone()], &[without, empty]).gives(Err(&no_record_supplied("/x")));
    files_of(&[header], &[without, null]).gives(Ok(&[
        r#"file:1 /rows/0 "a" null"#,
        r#"file:1 /rows/1 "b" null"#,
        r#"file:2 /rows/0 "c" null"#,
    ]));
    let mut inherited = with_x("/x");
    inherited["projection"]["each"] = json!([{"path": "/rows", "inherit": ["x"]}]);
    let of = |parents: &[&str]| format!("[{}]", parents.join(","));
    files_of(&[inherited.clone()], &[&of(&[without, empty])]).gives(Err(&no_record_supplied("/x")));
    files_of(&[inherited], &[&of(&[without, empty, null])]).gives(Ok(&[
        r#"/0/rows/0 "a" null"#,
        r#"/0/rows/1 "b" null"#,
        r#"/2/rows/0 "c" null"#,
    ]));
}
