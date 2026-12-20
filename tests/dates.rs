//! Date functions: what each gives, what a recipe may ask of them, and a run that
//! works out how late invoices were paid from terms that a lookup finds.
use iresiphi::{
    ExecutionContext, Recipe, RunReport,
    eval::eval,
    explain,
    model::{Adapter, Binding, Bindings, Expr, Limits, Policy, Result, Value},
    validate,
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

fn lit(kind: &str, value: &str) -> Json {
    json!({"op":"literal","value":{"kind":kind,"value":value}})
}
fn day(text: &str) -> Json {
    lit("date", text)
}
fn whole(n: i64) -> Json {
    lit("int64", &n.to_string())
}
fn null() -> Json {
    json!({"op":"literal","value":{"kind":"null"}})
}
fn add_days(expr: Json, days: Json) -> Json {
    json!({"op":"add_days","expr":expr,"days":days})
}
fn add_months(expr: Json, months: Json) -> Json {
    json!({"op":"add_months","expr":expr,"months":months})
}
fn between(start: Json, end: Json) -> Json {
    json!({"op":"days_between","start":start,"end":end})
}
fn own(source: &str, field: &str) -> Json {
    json!({"op":"field","source":source,"field":field})
}
fn customer(field: &str) -> Json {
    json!({"op":"field","source":"customers","field":field,"path":["customer"]})
}

/// Invoices with the customer each belongs to.
fn recipe(output: Json) -> Json {
    let field = |path: &str, kind: &str| json!({"path":path,"data_type":{"kind":kind},"nullable":path != "id"});
    json!({"format_version":"0.1","name":"dates","sources":[
        {"id":"invoices","identity":["id"],"grain":["id"],"projection":{"fields":{
            "id":field("id","string"),"customer":field("customer","string"),
            "issued":field("issued","date"),"paid":field("paid","date")}}},
        {"id":"customers","identity":["id"],"grain":["id"],"projection":{"fields":{
            "id":field("id","string"),"terms":field("terms","int64"),"joined":field("joined","date")}}}],
        "relationships":[{"id":"customer","from":"invoices","to":"customers","from_keys":["customer"],
            "to_keys":["id"],"cardinality":"many_to_one"}],
        "outputs":[output]})
}
fn load(document: &Json) -> Recipe {
    serde_json::from_value(document.clone()).unwrap()
}
fn columns(columns: Json) -> Json {
    recipe(json!({"id":"review","anchor":"invoices","columns":columns}))
}
fn run_expr(e: &Json) -> Result<Value> {
    let e: Expr = serde_json::from_value(e.clone()).unwrap();
    let recipe = load(&columns(json!([{"name":"id","expr":own("invoices","id")}])));
    eval(&e, &recipe, &mut |_, _, _| panic!("no source access"))
}
fn text(value: &Value) -> Option<&str> {
    match value {
        Value::Date { value } | Value::Int64 { value } | Value::String { value } => Some(value),
        Value::Null => None,
        other => panic!("unexpected {other:?}"),
    }
}
fn gives(e: &Json) -> Option<String> {
    let value = run_expr(e).unwrap_or_else(|error| panic!("{e}: {error:?}"));
    text(&value).map(str::to_owned)
}

fn run(document: &Json, invoices: &str, customers: &str) -> RunReport {
    let dir = tempfile::tempdir().unwrap();
    let mut bindings = Bindings::new();
    for (id, content) in [("invoices", invoices), ("customers", customers)] {
        let path = dir.path().join(format!("{id}.csv"));
        std::fs::write(&path, content).unwrap();
        let binding = Binding {
            path: path.into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        };
        bindings.insert(id.into(), binding);
    }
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
fn days_are_added_across_months_and_leap_years() {
    for (from, days, expected) in [
        ("2026-01-31", 1, "2026-02-01"),
        ("2026-02-28", 1, "2026-03-01"),
        ("2024-02-28", 1, "2024-02-29"),
        ("2026-01-10", 0, "2026-01-10"),
        ("2026-01-10", -10, "2025-12-31"),
        ("2026-01-01", 365, "2027-01-01"),
        ("0001-01-02", -1, "0001-01-01"),
        ("9999-12-30", 1, "9999-12-31"),
    ] {
        let e = add_days(day(from), whole(days));
        assert_eq!(gives(&e).unwrap(), expected, "{from} + {days}");
    }
}

#[test]
fn a_month_too_short_gives_its_last_day() {
    for (from, months, expected) in [
        ("2026-01-31", 1, "2026-02-28"),
        ("2024-01-31", 1, "2024-02-29"),
        ("2026-03-31", -1, "2026-02-28"),
        ("2026-01-31", 2, "2026-03-31"),
        ("2026-08-31", 1, "2026-09-30"),
        ("2024-02-29", 12, "2025-02-28"),
        ("2026-01-15", -1, "2025-12-15"),
        ("2026-02-28", 1, "2026-03-28"),
        ("2026-05-31", 0, "2026-05-31"),
    ] {
        let e = add_months(day(from), whole(months));
        assert_eq!(gives(&e).unwrap(), expected, "{from} + {months}");
    }
    // Two single months lose the day that the short one did not have.
    let twice = add_months(add_months(day("2026-01-31"), whole(1)), whole(1));
    assert_eq!(gives(&twice).unwrap(), "2026-03-28");
}

#[test]
fn days_between_is_negative_when_the_end_is_first() {
    for (start, end, expected) in [
        ("2026-01-31", "2026-03-01", "29"),
        ("2024-01-31", "2024-03-01", "30"),
        ("2026-03-01", "2026-01-31", "-29"),
        ("2026-01-31", "2026-01-31", "0"),
        ("0001-01-01", "9999-12-31", "3652058"),
    ] {
        let e = between(day(start), day(end));
        assert_eq!(gives(&e).unwrap(), expected, "{start} to {end}");
    }
}

#[test]
fn a_null_gives_a_null() {
    let today = || day("2026-01-31");
    for e in [
        add_days(null(), whole(1)),
        add_days(today(), null()),
        add_months(null(), whole(1)),
        add_months(today(), null()),
        between(null(), today()),
        between(today(), null()),
    ] {
        assert_eq!(gives(&e), None, "{e}");
    }
}

#[test]
fn a_date_outside_four_digit_years_fails() {
    for e in [
        add_days(day("9999-12-31"), whole(1)),
        add_days(day("0001-01-01"), whole(-1)),
        add_days(day("2026-01-31"), whole(i64::MAX)),
        add_days(day("2026-01-31"), whole(i64::MIN)),
        add_months(day("9999-12-31"), whole(1)),
        add_months(day("0001-01-01"), whole(-1)),
        add_months(day("2026-01-31"), whole(i64::MAX)),
        add_months(day("2026-01-31"), whole(i64::MIN)),
    ] {
        assert_eq!(run_expr(&e).unwrap_err().code, "DATE_OUT_OF_RANGE", "{e}");
    }
}

#[test]
fn only_dates_and_whole_numbers_are_taken() {
    let today = || day("2026-01-31");
    for (e, message) in [
        (
            add_days(lit("string", "2026-01-31"), whole(1)),
            "cast it to date",
        ),
        (add_months(whole(1), whole(1)), "cast it to date"),
        (add_days(today(), lit("decimal", "1.5")), "cast it to int64"),
        (add_months(today(), lit("string", "1")), "cast it to int64"),
        (
            between(today(), lit("string", "2026-01-31")),
            "cast it to date",
        ),
        (between(whole(1), today()), "cast it to date"),
    ] {
        let error = run_expr(&e).unwrap_err();
        assert_eq!(error.code, "TYPE_MISMATCH", "{e}");
        assert!(error.message.contains(message), "{}", error.message);
    }
}

const INVOICES: &str = "id,customer,issued,paid\n1,A,2026-01-31,2026-03-05\n2,A,2026-02-10,2026-03-10\n3,B,2026-01-01,2026-01-08\n4,B,2026-01-01,\n";
const CUSTOMERS: &str = "id,terms,joined\nA,30,2025-01-01\nB,14,2025-06-01\n";

#[test]
fn days_late_come_from_looked_up_terms_and_add_up() {
    let due = add_days(own("invoices", "issued"), customer("terms"));
    let late = between(due.clone(), own("invoices", "paid"));
    let document = columns(json!([{"name":"id","expr":own("invoices","id")},
        {"name":"due","expr":due},{"name":"late","expr":late}]));
    let report = run(&document, INVOICES, CUSTOMERS);
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let rows: Vec<_> = report.tables["review"]
        .iter()
        .map(|row| ["id", "due", "late"].map(|name| text(&row[name]).map(str::to_owned)))
        .collect();
    let some = |text: &str| Some(text.to_owned());
    assert_eq!(
        rows,
        [
            [some("1"), some("2026-03-02"), some("3")],
            [some("2"), some("2026-03-12"), some("-2")],
            [some("3"), some("2026-01-15"), some("-7")],
            [some("4"), some("2026-01-15"), None],
        ]
    );
    let explained = explain(&load(&document)).to_string();
    let formula = "days((invoices.issued + customer.terms days) to invoices.paid)";
    assert!(explained.contains(formula), "{explained}");
}

#[test]
fn days_are_added_up_only_when_one_date_is_the_rows_own() {
    let total = |days: Json| {
        let document = recipe(json!({"id":"review","anchor":"invoices",
            "columns":[{"name":"customer","expr":own("invoices","customer")}],"group_by":["customer"],
            "aggregates":[{"name":"days","function":"sum","expr":days}]}));
        let report = serde_json::to_value(validate(&load(&document))).unwrap();
        (report["valid"] == true, report.to_string())
    };
    let joined = || customer("joined");
    // Each invoice has a number of days of its own, although the date they count from repeats.
    assert!(total(between(joined(), own("invoices", "paid"))).0);
    // Both dates are the customer's, so every invoice repeats the same days.
    let (valid, report) = total(between(joined(), add_days(joined(), customer("terms"))));
    assert!(!valid && report.contains("GRAIN_VIOLATION"), "{report}");
}

#[test]
fn a_failure_names_the_record_and_not_its_values() {
    let due = add_days(own("invoices", "issued"), customer("terms"));
    let document = columns(json!([{"name":"due","expr":due}]));
    let report = run(&document, INVOICES, "id,terms,joined\nA,30,\nB,99999999,\n");
    assert_eq!(report.status.as_str(), "failed");
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "DATE_OUT_OF_RANGE");
    assert_eq!(error.samples.len(), 1);
    assert!(
        error.message.ends_with("(invoices record 4)"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("99999999"));
}
