//! Text functions: what each gives, what a recipe may ask of them, and a run that
//! cleans codes before it groups by them.
use iresiphi::{
    ExecutionContext, Recipe, RunReport,
    eval::eval,
    explain,
    model::{Adapter, Binding, Expr, Limits, Policy, Result, Value},
    validate,
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

fn lit(text: &str) -> Json {
    json!({"op":"literal","value":{"kind":"string","value":text}})
}
fn null() -> Json {
    json!({"op":"literal","value":{"kind":"null"}})
}
fn number() -> Json {
    json!({"op":"literal","value":{"kind":"int64","value":"7"}})
}
fn field(name: &str) -> Json {
    json!({"op":"field","source":"lines","field":name})
}

/// `op` applied to `expr`, with the keys of `choices`.
fn on(op: &str, expr: Json, choices: Json) -> Json {
    let mut e = json!({"op":op,"expr":expr});
    for (key, value) in choices.as_object().unwrap() {
        e[key] = value.clone();
    }
    e
}
fn join(values: &[Json], separator: &str) -> Json {
    json!({"op":"join_text","values":values,"separator":separator})
}

fn recipe(columns: Json, rest: Json) -> Json {
    let text = json!({"kind":"string"});
    let mut output = json!({"id":"review","anchor":"lines","columns":columns});
    for (key, value) in rest.as_object().unwrap() {
        output[key] = value.clone();
    }
    json!({"format_version":"0.1","name":"text","sources":[{"id":"lines","identity":["id"],"grain":["id"],
        "projection":{"array":"","fields":{
            "id":{"path":"/id","data_type":text},
            "code":{"path":"/code","data_type":text,"nullable":true},
            "amount":{"path":"/amount","data_type":{"kind":"decimal"}}}}}],
        "outputs":[output]})
}
fn load(document: &Json) -> Recipe {
    Recipe::from_json(&document.to_string()).unwrap()
}
fn run_expr(e: &Json) -> Result<Value> {
    let e: Expr = serde_json::from_value(e.clone()).unwrap();
    let recipe = load(&recipe(
        json!([{"name":"id","expr":field("id")}]),
        json!({}),
    ));
    eval(&e, &recipe, &mut |_, _, _| panic!("no source access"))
}
/// The text `e` gives, or none for a null.
fn gives(e: &Json) -> Option<String> {
    match run_expr(e).unwrap_or_else(|error| panic!("{e}: {error:?}")) {
        Value::String { value } => Some(value.to_string()),
        Value::Null => None,
        other => panic!("{e} gave {other:?}"),
    }
}

fn run(document: &Json, rows: Json) -> RunReport {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("lines.json");
    std::fs::write(&input, rows.to_string()).unwrap();
    let bindings = BTreeMap::from([(
        "lines".into(),
        Binding {
            path: input.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    )]);
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Default::default(),
        spill_directory: None,
        ..Policy::default()
    };
    ExecutionContext::default().run(&load(document), &bindings, &policy, &AtomicBool::new(false))
}

#[test]
fn trim_and_case_change_only_what_they_name() {
    for (op, text, expected) in [
        ("trim", "  A 1\t\r\n", "A 1"),
        // A space that does not break a line, as web pages and workbooks hold it.
        ("trim", "\u{a0}A\u{a0}", "A"),
        ("trim", " \t ", ""),
        ("upper", "ab-é1ß", "AB-É1SS"),
        ("lower", "AB-É1 ΟΔΟΣ", "ab-é1 οδος"),
        ("upper", "", ""),
    ] {
        assert_eq!(gives(&on(op, lit(text), json!({}))).unwrap(), expected);
    }
}

#[test]
fn a_slice_counts_characters_from_either_end() {
    for (text, start, end, expected) in [
        ("ABC-123", 0, Some(3), "ABC"),
        ("ABC-123", 4, None, "123"),
        ("ABC-123", -3, None, "123"),
        ("ABC-123", 0, Some(-4), "ABC"),
        ("ABC-123", -100, Some(100), "ABC-123"),
        ("ABC-123", 5, Some(2), ""),
        ("ABC-123", 7, None, ""),
        ("ABC-123", 0, Some(0), ""),
        ("ABC", i64::MIN, Some(i64::MAX), "ABC"),
        ("é😀ü", 1, Some(2), "😀"),
        ("é😀ü", -2, None, "😀ü"),
        ("", -1, None, ""),
    ] {
        let e = on("slice", lit(text), json!({"start":start,"end":end}));
        assert_eq!(gives(&e).unwrap(), expected, "{text:?} {start}..{end:?}");
    }
    // The end can be left out of the document.
    let e = on("slice", lit("ABC"), json!({"start":1}));
    assert_eq!(gives(&e).unwrap(), "BC");
}

#[test]
fn a_part_that_is_not_there_is_null() {
    for (text, separator, index, expected) in [
        ("EU-104-B", "-", 0, Some("EU")),
        ("EU-104-B", "-", 2, Some("B")),
        ("EU-104-B", "-", -1, Some("B")),
        ("EU-104-B", "-", -3, Some("EU")),
        ("EU-104-B", "-", 3, None),
        ("EU-104-B", "-", -4, None),
        ("EU-104-B", "-", i64::MIN, None),
        ("EU--B", "-", 1, Some("")),
        ("EU", "-", 0, Some("EU")),
        ("EU", "-", 1, None),
        ("", "-", 0, Some("")),
        ("a, b", ", ", 1, Some("b")),
        // The same parts from either end, although "--" fits in "---" in two places.
        ("a---b", "--", 1, Some("-b")),
        ("a---b", "--", -1, Some("-b")),
    ] {
        let e = on(
            "part",
            lit(text),
            json!({"separator":separator,"index":index}),
        );
        assert_eq!(gives(&e).as_deref(), expected, "{text:?} part {index}");
    }
}

#[test]
fn replace_takes_text_and_not_a_pattern() {
    for (text, old, new, expected) in [
        ("1 234 567", " ", "", "1234567"),
        ("a.b.c", ".", "-", "a-b-c"),
        ("aaa", "aa", "b", "ba"),
        ("ab", "c", "d", "ab"),
        ("a", "a", "aa", "aa"),
    ] {
        let e = on("replace", lit(text), json!({"old":old,"new":new}));
        assert_eq!(gives(&e).unwrap(), expected);
    }
}

#[test]
fn padding_never_shortens() {
    for (text, length, fill, side, expected) in [
        ("42", 6, "0", "start", "000042"),
        ("42", 4, " ", "end", "42  "),
        ("1234567", 6, "0", "start", "1234567"),
        ("", 3, "0", "start", "000"),
        ("é", 3, "ü", "end", "éüü"),
    ] {
        let e = on(
            "pad",
            lit(text),
            json!({"length":length,"fill":fill,"side":side}),
        );
        assert_eq!(gives(&e).unwrap(), expected);
    }
}

#[test]
fn joining_puts_the_separator_between() {
    assert_eq!(
        gives(&join(&[lit("EU"), lit(""), lit("104")], "-")).unwrap(),
        "EU--104"
    );
    assert_eq!(gives(&join(&[lit("EU")], "-")).unwrap(), "EU");
    let plain = json!({"op":"join_text","values":[lit("a"), lit("b")]});
    assert_eq!(gives(&plain).unwrap(), "ab");
}

#[test]
fn a_null_gives_null() {
    for e in [
        on("trim", null(), json!({})),
        on("upper", null(), json!({})),
        on("lower", null(), json!({})),
        on("slice", null(), json!({"start":0})),
        on("part", null(), json!({"separator":"-","index":0})),
        on("replace", null(), json!({"old":"a","new":"b"})),
        on("pad", null(), json!({"length":3,"fill":"0","side":"start"})),
        join(&[lit("a"), null()], "-"),
    ] {
        assert_eq!(gives(&e), None, "{e}");
    }
}

#[test]
fn a_text_cannot_grow_without_end() {
    let mut e = lit(&"a".repeat(1000));
    for _ in 0..4 {
        e = on("replace", e, json!({"old":"a","new":"a".repeat(1000)}));
    }
    assert_eq!(run_expr(&e).unwrap_err().code, "TEXT_TOO_LONG");
    let half = lit(&"a".repeat(1 << 19));
    assert_eq!(
        gives(&join(&[half.clone(), half.clone()], ""))
            .unwrap()
            .len(),
        1 << 20
    );
    assert_eq!(
        run_expr(&join(&[half.clone(), half], "-"))
            .unwrap_err()
            .code,
        "TEXT_TOO_LONG"
    );
}

#[test]
fn mistakes_are_found_before_a_run() {
    let pad = |length: u32, fill: &str| json!({"length":length,"fill":fill,"side":"start"});
    for (e, code, message) in [
        (
            on("trim", number(), json!({})),
            "TYPE_MISMATCH",
            "cast it to string",
        ),
        (
            join(&[lit("a"), number()], ""),
            "TYPE_MISMATCH",
            "cast it to string",
        ),
        (join(&[], ""), "INVALID_EXPRESSION", "requires values"),
        (
            on("part", lit("a"), json!({"separator":"","index":0})),
            "INVALID_EXPRESSION",
            "separator of at least one character",
        ),
        (
            on("replace", lit("a"), json!({"old":"","new":"b"})),
            "INVALID_EXPRESSION",
            "old of at least one character",
        ),
        (
            on("pad", lit("a"), pad(3, "00")),
            "INVALID_EXPRESSION",
            "one character, not \"00\"",
        ),
        (
            on("pad", lit("a"), pad(3, "")),
            "INVALID_EXPRESSION",
            "one character",
        ),
        (
            on("pad", lit("a"), pad(0, "0")),
            "INVALID_EXPRESSION",
            "1 to 1000",
        ),
        (
            on("pad", lit("a"), pad(1001, "0")),
            "INVALID_EXPRESSION",
            "1 to 1000",
        ),
    ] {
        let document = recipe(json!([{"name":"id","expr":e}]), json!({}));
        let error = Recipe::from_json(&document.to_string())
            .and_then(|recipe| {
                let report = serde_json::to_value(validate(&recipe)).unwrap();
                panic!("{e} was accepted: {report}")
            })
            .map(|()| ())
            .unwrap_err();
        assert_eq!(error.code, code, "{e}");
        assert!(error.message.contains(message), "{}", error.message);
    }
}

#[test]
fn a_run_groups_by_a_cleaned_code_and_explains_it() {
    let clean = on("upper", on("trim", field("code"), json!({})), json!({}));
    let region = on("part", clean, json!({"separator":"-","index":0}));
    let document = recipe(
        json!([{"name":"region","expr":region},{"name":"amount","expr":field("amount")}]),
        json!({"group_by":["region"],
            "aggregates":[{"name":"total","function":"sum","expr":{"op":"field","source":"review","field":"amount"}}]}),
    );
    let report = run(
        &document,
        json!([{"id":"1","code":" eu-104","amount":"1.50"},{"id":"2","code":"EU-9 ","amount":"2.25"},
            {"id":"3","code":"us","amount":"4"},{"id":"4","code":null,"amount":"8"}]),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let mut totals: Vec<_> = report.tables["review"]
        .iter()
        .map(|row| (gives_value(&row["region"]), gives_value(&row["total"])))
        .collect();
    totals.sort();
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(
        totals,
        [
            (None, some("8")),
            (some("EU"), some("3.75")),
            (some("US"), some("4")),
        ]
    );
    let explained = explain(&load(&document)).to_string();
    assert!(
        explained.contains(r#"part(upper(trim(lines.code)) by \"-\", 0)"#),
        "{explained}"
    );
}

fn gives_value(value: &Value) -> Option<String> {
    match value {
        Value::String { value } | Value::Decimal { value } => Some(value.to_string()),
        _ => None,
    }
}

#[test]
fn a_failure_names_the_record() {
    let long = on(
        "replace",
        field("code"),
        json!({"old":"a","new":"b".repeat(1 << 20)}),
    );
    let document = recipe(json!([{"name":"long","expr":long}]), json!({}));
    let report = run(
        &document,
        json!([{"id":"1","code":"x","amount":"1"},{"id":"2","code":"aa","amount":"1"}]),
    );
    assert_eq!(report.status.as_str(), "failed");
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "TEXT_TOO_LONG");
    assert_eq!(error.samples.len(), 1);
    assert_eq!(error.samples[0].location, "/1");
}

#[test]
fn literal_regexes_match_extract_and_replace() {
    let pattern = r"([A-Z]+)-([0-9]+)";
    let text = "EU-10 US-20";
    assert_eq!(
        run_expr(&on("regex_match", lit(text), json!({"pattern": pattern}))).unwrap(),
        Value::Boolean { value: true }
    );
    assert_eq!(
        gives(&on(
            "regex_extract",
            lit(text),
            json!({"pattern": pattern, "group": 2})
        )),
        Some("10".into())
    );
    assert_eq!(
        gives(&on(
            "regex_replace",
            lit(text),
            json!({"pattern": pattern, "replacement": "$1"})
        )),
        Some("$1 US-20".into())
    );
    assert_eq!(
        gives(&on(
            "regex_extract",
            null(),
            json!({"pattern": pattern, "group": 0})
        )),
        None
    );
    assert_eq!(
        gives(&on(
            "regex_extract",
            lit("other"),
            json!({"pattern": pattern, "group": 0})
        )),
        None
    );
    let invalid = recipe(
        json!([{"name":"bad","expr":on("regex_match", field("code"), json!({"pattern":"["}))}]),
        json!({}),
    );
    let error = Recipe::from_json(&invalid.to_string()).unwrap_err();
    assert_eq!(error.code, "INVALID_REGEX");
}
