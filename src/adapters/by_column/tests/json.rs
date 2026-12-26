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
