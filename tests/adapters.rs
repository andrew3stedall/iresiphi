//! Reading JSON, CSV and XLSX files: exact values, and what is refused.
use iresiphi::{adapters::read_sources, model::*};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};
fn fixture(adapter: &str, contents: &[u8]) -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, contents).unwrap();
    let recipe:Recipe=serde_json::from_value(serde_json::json!({"format_version":"0.1","name":"adapter","sources":[{"id":"lines","projection":{"array":"/lines","fields":{"id":{"path":"/id","data_type":{"kind":"string"}},"amount":{"path":"/amount","data_type":{"kind":"decimal"}},"supplier":{"path":"/supplier","header":true,"data_type":{"kind":"string"}}}},"identity":["id"],"grain":["id"]}],"outputs":[]})).unwrap();
    let bindings = BTreeMap::from([(
        "lines".into(),
        Binding {
            path: path.into(),
            adapter: Adapter::named(adapter).unwrap(),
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
        evidence: iresiphi::model::Evidence::Full,
        spill_directory: None,
        ..Policy::default()
    };
    (dir, recipe, bindings, policy)
}
#[test]
fn json_projects_header_and_preserves_exact_numeric_lexeme() {
    let (_dir, r, b, p) = fixture(
        "json",
        br#"{"supplier":"A","lines":[{"id":"x","amount":9007199254740993.01}]}"#,
    );
    let rows = read_sources(&r, &b, &p, &AtomicBool::new(false)).unwrap();
    let row = &rows["lines"][0];
    assert_eq!(
        row.fields["amount"],
        Value::Decimal {
            value: "9007199254740993.01".into(),
        }
    );
    assert_eq!(row.fields["supplier"], Value::String { value: "A".into() });
    assert_eq!(row.reference.location, "/lines/0");
    assert_eq!(row.raw["amount"].to_string(), "9007199254740993.01");
}
#[test]
fn cancellation_and_tiny_limits_fail_before_result() {
    let (_dir, r, b, mut p) = fixture(
        "json",
        br#"{"supplier":"A","lines":[{"id":"x","amount":"1.00"}]}"#,
    );
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(true))
            .unwrap_err()
            .code,
        "CANCELLED"
    );
    p.limits.file_bytes = 1;
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
    p.limits = Limits::default();
    p.limits.lookup_rows = 0;
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
}
#[path = "support/workbook.rs"]
mod workbook_support;
use workbook_support::workbook_bytes as workbook;

fn xlsx_fixture(cell: &str, epoch1904: bool) -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let (d, r, mut b, p) = fixture("xlsx", &workbook(cell, epoch1904));
    b.get_mut("lines").unwrap().settings = BTreeMap::from([
        ("sheet".into(), serde_json::json!("Review")),
        ("header_row".into(), serde_json::json!(1)),
    ]);
    (d, r, b, p)
}
#[test]
fn json_null_identity_depth_and_token_limits_fail() {
    let (_dir, r, b, p) = fixture(
        "json",
        br#"{"supplier":"A","lines":[{"id":null,"amount":"1.00"}]}"#,
    );
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "NULL_REQUIRED"
    );
    let (_dir, r, b, mut p) = fixture(
        "json",
        br#"{"supplier":"A","lines":[{"id":"x","amount":"1.00"}]}"#,
    );
    p.limits.json_depth = 2;
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
    p.limits = Limits::default();
    p.limits.field_bytes = 3;
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
}
#[test]
fn xlsx_empty_cached_string_is_not_missing_cache_or_null() {
    let (_dir, mut r, b, p) = xlsx_fixture(r#"<c r="B2" t="str"><f>""</f><v></v></c>"#, false);
    r.sources[0]
        .projection
        .fields
        .get_mut("amount")
        .unwrap()
        .data_type = Type::String;
    let rows = read_sources(&r, &b, &p, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        rows["lines"][0].fields["amount"],
        Value::String { value: "".into() }
    );
}
#[test]
fn xlsx_error_cells_fail() {
    let (_dir, r, b, p) = xlsx_fixture(r#"<c r="B2" t="e"><v>#DIV/0!</v></c>"#, false);
    assert_eq!(
        read_sources(&r, &b, &p, &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "XLSX_CELL_ERROR"
    );
}
/// `lines` of `count` records, large enough for a file to be read on several threads.
fn many_lines(count: usize, record: impl Fn(usize) -> String) -> String {
    let lines: Vec<_> = (0..count).map(record).collect();
    format!("\"lines\":[{}]", lines.join(","))
}
fn padded(n: usize, amount: &str) -> String {
    let pad = "x".repeat(100);
    format!(r#"{{"id":"{n}","amount":"{amount}","pad":"{pad}"}}"#)
}
#[test]
fn a_field_around_the_records_is_read_wherever_it_stands() {
    let lines = many_lines(3000, |n| padded(n, "1.00"));
    for (document, path, supplier) in [
        (format!(r#"{{"supplier":"A",{lines}}}"#), "/supplier", "A"),
        (format!(r#"{{{lines},"supplier":"A"}}"#), "/supplier", "A"),
        // Found only once 1,700 records have been read.
        (format!("{{{lines}}}"), "/lines/1700/id", "1700"),
    ] {
        let (_dir, mut r, b, p) = fixture("json", document.as_bytes());
        let projection = &mut r.sources[0].projection;
        projection.fields.get_mut("supplier").unwrap().path = path.into();
        let rows = read_sources(&r, &b, &p, &AtomicBool::new(false)).unwrap();
        let rows = &rows["lines"];
        assert_eq!(rows.len(), 3000);
        for (n, row) in rows.iter().enumerate() {
            let text = |value: &str| Value::String {
                value: value.into(),
            };
            assert_eq!(row.fields["id"], text(&n.to_string()));
            assert_eq!(row.fields["supplier"], text(supplier), "{path}");
            assert_eq!(row.reference.location, format!("/lines/{n}"));
        }
    }
}
#[test]
fn an_error_after_the_records_outranks_a_refused_record() {
    let bad = many_lines(3000, |n| padded(n, if n == 3 { "bad" } else { "1.00" }));
    let good = many_lines(3000, |n| padded(n, "1.00"));
    for (rest, code) in [
        (r#","unused":{"x":1,"x":2}}"#, "DUPLICATE_JSON_KEY"),
        (",}", "INVALID_JSON"),
    ] {
        for (lines, rows) in [(&bad, 1_000_000), (&good, 600)] {
            let document = format!(r#"{{"supplier":"A",{lines}{rest}"#);
            let (_dir, r, b, mut p) = fixture("json", document.as_bytes());
            p.limits.lookup_rows = rows;
            let error = read_sources(&r, &b, &p, &AtomicBool::new(false)).unwrap_err();
            assert_eq!(error.code, code);
        }
    }
    for (lines, rows, code) in [
        (&bad, 1_000_000, "INVALID_DECIMAL"),
        (&good, 600, "RESOURCE_LIMIT"),
    ] {
        let document = format!(r#"{{"supplier":"A",{lines}}}"#);
        let (_dir, r, b, mut p) = fixture("json", document.as_bytes());
        p.limits.lookup_rows = rows;
        let error = read_sources(&r, &b, &p, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(error.code, code);
    }
}
