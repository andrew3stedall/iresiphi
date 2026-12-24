//! Stacking outputs: rows from sources of different layouts become one table that a
//! summary reads, in one run and without preparing a combined file first.
use iresiphi::{ExecutionContext, RunReport, model::*, validation::validate};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Carrier A sends nested JSON: invoices, each with lines, and a fuel surcharge per invoice.
const A_JSON: &str = r#"{"carrier":"A","invoices":[
  {"invoice":"1","period":"2026-11","fuel":"5.00","lines":[{"line":"1","charge":"10.00"},{"line":"2","charge":"2.50"}]},
  {"invoice":"2","period":"2026-12","fuel":"1.00","lines":[{"line":"1","charge":"4.00"}]}]}"#;
/// Carrier B sends one flat CSV row per line. Its invoice 1 line 1 has the same keys as A's.
const B_CSV: &str =
    "carrier,invoice,period,line,charge,fuel\nB,1,2026-11,1,7.00,0.50\nB,7,2026-12,1,3.25,0.25\n";

fn field(path: &str, kind: &str) -> Json {
    json!({"path": path, "data_type": {"kind": kind}})
}
fn header(path: &str, kind: &str) -> Json {
    json!({"path": path, "data_type": {"kind": kind}, "header": true})
}
fn of(source: &str, name: &str) -> Json {
    json!({"op": "field", "source": source, "field": name})
}
fn columns(source: &str, names: &[&str]) -> Json {
    names
        .iter()
        .map(|n| json!({"name": n, "expr": of(source, n)}))
        .collect()
}
const COLUMNS: [&str; 5] = ["carrier", "invoice", "period", "line", "charge"];

fn document() -> Json {
    json!({
        "format_version": "0.1",
        "name": "freight",
        "sources": [
            {"id": "a", "identity": ["invoice", "line"], "grain": ["invoice", "line"],
             "projection": {"array": "/invoices",
                 "each": [{"path": "/lines", "inherit": ["invoice", "period", "fuel"]}],
                 "fields": {"carrier": header("/carrier", "string"), "invoice": field("/invoice", "string"),
                            "period": field("/period", "string"), "fuel": field("/fuel", "decimal"),
                            "line": field("/line", "string"), "charge": field("/charge", "decimal")}}},
            {"id": "b", "identity": ["invoice", "line"], "grain": ["invoice", "line"],
             "projection": {"fields": {"carrier": field("carrier", "string"), "invoice": field("invoice", "string"),
                            "period": field("period", "string"), "fuel": field("fuel", "decimal"),
                            "line": field("line", "string"), "charge": field("charge", "decimal")}}}
        ],
        "outputs": [
            {"id": "a_lines", "anchor": "a", "columns": columns("a", &COLUMNS)},
            {"id": "b_lines", "anchor": "b", "columns": columns("b", &COLUMNS)},
            {"id": "lines", "anchor": "a_lines", "stack": ["b_lines"], "columns": columns("a_lines", &COLUMNS)},
            {"id": "by_carrier_period", "anchor": "lines", "group_by": ["carrier", "period"],
             "columns": columns("lines", &["carrier", "period"]),
             "aggregates": [
                {"name": "charge", "function": "sum", "expr": of("lines", "charge")},
                {"name": "lines", "function": "count_records", "expr": of("lines", "line")}]}
        ]
    })
}

fn load(doc: &Json) -> Recipe {
    Recipe::from_json(&doc.to_string()).unwrap()
}

fn bindings(root: &Path, a: &str, b: &str) -> Bindings {
    std::fs::write(root.join("a.json"), a).unwrap();
    std::fs::write(root.join("b.csv"), b).unwrap();
    [("a", "a.json", "json"), ("b", "b.csv", "csv")]
        .into_iter()
        .map(|(id, file, adapter)| {
            let binding = Binding {
                path: root.join(file).into(),
                adapter: Adapter::named(adapter).unwrap(),
                settings: BTreeMap::new(),
            };
            (id.to_owned(), binding)
        })
        .collect()
}

fn policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.to_owned()],
        allowed_output_roots: vec![root.to_owned()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Full,
        spill_directory: None,
        ..Policy::default()
    }
}

fn run(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> RunReport {
    ExecutionContext::default().run(recipe, bindings, policy, &AtomicBool::new(false))
}

fn text(v: &Value) -> String {
    match v {
        Value::String { value } | Value::Decimal { value, .. } | Value::Int64 { value } => {
            value.to_string()
        }
        Value::Null => "null".into(),
        other => format!("{other:?}"),
    }
}

/// The rows of `table` as text, one column after another.
fn rows(report: &RunReport, table: &str, names: &[&str]) -> Vec<Vec<String>> {
    report.tables[table]
        .iter()
        .map(|row| names.iter().map(|n| text(&row[*n])).collect())
        .collect()
}

/// The first fault of a document, found when it is loaded or when it is validated.
fn first_code(doc: &Json) -> String {
    let recipe = match Recipe::from_json(&doc.to_string()) {
        Ok(recipe) => recipe,
        Err(error) => return error.code,
    };
    let report = validate(&recipe);
    assert!(!report.valid, "{report:?}");
    let faults: Vec<_> = report
        .checks
        .iter()
        .filter_map(|c| c.diagnostic.as_ref())
        .collect();
    faults[0].code.clone()
}

#[test]
fn one_run_stacks_nested_json_and_flat_csv_into_one_detail_and_summary() {
    let root = tempfile::tempdir().unwrap();
    let recipe = load(&document());
    let report = run(
        &recipe,
        &bindings(root.path(), A_JSON, B_CSV),
        &policy(root.path()),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    // Every row of both layouts, the anchor's first, none merged: A and B both have invoice 1 line 1.
    assert_eq!(
        rows(
            &report,
            "lines",
            &["carrier", "invoice", "line", "charge", "_status"]
        ),
        [
            ["A", "1", "1", "10.00", "matched"],
            ["A", "1", "2", "2.50", "matched"],
            ["A", "2", "1", "4.00", "matched"],
            ["B", "1", "1", "7.00", "matched"],
            ["B", "7", "1", "3.25", "matched"],
        ]
    );
    let mut summary = rows(
        &report,
        "by_carrier_period",
        &["carrier", "period", "charge", "lines"],
    );
    summary.sort();
    assert_eq!(
        summary,
        [
            ["A", "2026-11", "12.50", "2"],
            ["A", "2026-12", "4.00", "1"],
            ["B", "2026-11", "7.00", "1"],
            ["B", "2026-12", "3.25", "1"],
        ]
    );
    assert_eq!(report.manifest["counts"]["lines"]["output_rows"], 5);
    assert_eq!(
        report.manifest["counts"]["lines"]["stacked"],
        json!(["a_lines", "b_lines"])
    );

    // The stacked rows name the record each came from, in its own file and layout.
    let evidence: Vec<_> = report
        .evidence
        .iter()
        .filter(|e| e["output"] == "lines")
        .map(|e| {
            (
                e["source"]["source"].as_str().unwrap(),
                e["source"]["location"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        evidence,
        [
            ("a", "/invoices/0/lines/0"),
            ("a", "/invoices/0/lines/1"),
            ("a", "/invoices/1/lines/0"),
            ("b", "record:2"),
            ("b", "record:3"),
        ]
    );
}

#[test]
fn a_fresh_delivery_of_each_layout_runs_with_the_same_hash() {
    let root = tempfile::tempdir().unwrap();
    let recipe = load(&document());
    let hash = recipe.hash().unwrap();
    let next_a = A_JSON
        .replace("2026-11", "2027-01")
        .replace("2026-12", "2027-01");
    let next_b = "carrier,invoice,period,line,charge,fuel\nB,9,2027-01,1,1.00,0.10\n";
    let saved = Recipe::from_json(&recipe.to_json().unwrap()).unwrap();
    assert_eq!(saved.hash().unwrap(), hash);
    let report = run(
        &saved,
        &bindings(root.path(), &next_a, next_b),
        &policy(root.path()),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let mut summary = rows(
        &report,
        "by_carrier_period",
        &["carrier", "period", "charge"],
    );
    summary.sort();
    assert_eq!(
        summary,
        [["A", "2027-01", "16.50"], ["B", "2027-01", "1.00"]]
    );
}

#[test]
fn a_recipe_without_a_stack_keeps_its_hash() {
    let mut doc = document();
    doc["outputs"].as_array_mut().unwrap().truncate(2);
    let recipe = load(&doc);
    assert!(!recipe.to_json().unwrap().contains("stack"));
    let mut with_empty = doc.clone();
    with_empty["outputs"][0]["stack"] = json!([]);
    assert_eq!(load(&with_empty).hash().unwrap(), recipe.hash().unwrap());
}

#[test]
fn a_value_repeated_in_one_part_is_not_added_up_in_the_stack() {
    // A's fuel surcharge is per invoice, so it repeats on each of the invoice's lines.
    let mut doc = document();
    for (output, source) in [(0, "a"), (1, "b"), (2, "a_lines")] {
        let columns = doc["outputs"][output]["columns"].as_array_mut().unwrap();
        columns.push(json!({"name": "fuel", "expr": of(source, "fuel")}));
    }
    let summary = &mut doc["outputs"][3];
    summary["aggregates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "fuel", "function": "sum", "expr": of("lines", "fuel")}));
    assert_eq!(first_code(&doc), "GRAIN_VIOLATION");
    // Alone, B's fuel is its own line's and adds up.
    let mut b_only = doc.clone();
    b_only["outputs"][3]["anchor"] = json!("b_lines");
    b_only["outputs"][3]["columns"] = columns("b_lines", &["carrier", "period"]);
    b_only["outputs"][3]["aggregates"][2]["expr"] = of("b_lines", "fuel");
    b_only["outputs"][3]["aggregates"][0]["expr"] = of("b_lines", "charge");
    b_only["outputs"][3]["aggregates"][1]["expr"] = of("b_lines", "line");
    assert!(
        validate(&load(&b_only)).valid,
        "{:?}",
        validate(&load(&b_only))
    );
}

#[test]
fn a_stack_refuses_parts_that_do_not_fit() {
    // Another type.
    let mut doc = document();
    doc["sources"][1]["projection"]["fields"]["charge"] = field("charge", "string");
    assert_eq!(first_code(&doc), "TYPE_MISMATCH");
    // Other columns.
    let mut doc = document();
    doc["outputs"][1]["columns"][3]["name"] = json!("line_no");
    assert_eq!(first_code(&doc), "INVALID_GROUPING");
    // Another grain: a summary stacked onto lines.
    let mut doc = document();
    doc["outputs"][1] = json!({"id": "b_lines", "anchor": "b", "group_by": COLUMNS[..4],
        "columns": columns("b", &COLUMNS[..4]),
        "aggregates": [{"name": "charge", "function": "sum", "expr": of("b", "charge")}]});
    assert_eq!(first_code(&doc), "INVALID_GROUPING");
    // A part declared after the stack, or one that is not an output.
    let mut doc = document();
    doc["outputs"][2]["stack"] = json!(["nowhere"]);
    assert_eq!(first_code(&doc), "MISSING_REFERENCE");
    let mut doc = document();
    doc["outputs"][2]["anchor"] = json!("a");
    doc["outputs"][2]["columns"] = columns("a", &COLUMNS);
    assert_eq!(first_code(&doc), "INVALID_GROUPING");
    // The same part twice.
    let mut doc = document();
    doc["outputs"][2]["stack"] = json!(["b_lines", "b_lines"]);
    assert_eq!(first_code(&doc), "INVALID_GROUPING");
}

#[test]
fn explain_and_the_schema_name_every_part_of_a_stack() {
    let recipe = load(&document());
    let explained = iresiphi::validation::explain(&recipe);
    let nodes = explained["nodes"].as_array().unwrap();
    let node = |id: &str| nodes.iter().find(|n| n["id"] == id).unwrap();
    assert_eq!(node("output:lines")["stack"], json!(["output:b_lines"]));
    let depends = node("output:lines/column:charge")["depends_on"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        depends.contains(&json!("output:a_lines/column:charge")),
        "{depends:?}"
    );
    assert!(
        depends.contains(&json!("output:b_lines/column:charge")),
        "{depends:?}"
    );
    let schema = iresiphi::validation::output_schema(&recipe);
    let charge = schema["lines"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "charge")
        .unwrap();
    let sources: Vec<_> = charge["origins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["source"].clone())
        .collect();
    assert_eq!(
        sources,
        [json!("output:a_lines"), json!("output:b_lines")],
        "{charge}"
    );
}

#[test]
fn a_stack_is_written_to_a_result_directory_with_typed_columns() {
    let root = tempfile::tempdir().unwrap();
    let recipe = load(&document());
    let destination = root.path().join("bundle");
    let report = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings(root.path(), A_JSON, B_CSV),
        &policy(root.path()),
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let tables = iresiphi::sink::read_bundle(&destination).unwrap();
    assert_eq!(tables["lines"].len(), 5);
    assert_eq!(text(&tables["lines"][3]["charge"]), "7.00");
    assert_eq!(tables["by_carrier_period"].len(), 4);
}

#[test]
fn an_unresolved_row_keeps_its_status_in_the_stack_and_its_summary() {
    let root = tempfile::tempdir().unwrap();
    let mut doc = document();
    // Carrier B's lines look up a rate, and line 7 has none.
    doc["sources"].as_array_mut().unwrap().push(json!({"id": "rates", "identity": ["invoice"], "grain": ["invoice"],
        "projection": {"fields": {"invoice": field("invoice", "string"), "rate": field("rate", "decimal")}}}));
    doc["relationships"] = json!([{"id": "b_rates", "from": "b", "to": "rates", "cardinality": "many_to_one",
        "from_keys": ["invoice"], "to_keys": ["invoice"]}]);
    let rate = json!({"op": "field", "source": "rates", "field": "rate", "path": ["b_rates"]});
    doc["outputs"][1]["columns"][4] = json!({"name": "charge", "expr": {"op": "multiply", "left": of("b", "charge"), "right": rate}});
    let recipe = load(&doc);
    let mut bindings = bindings(root.path(), A_JSON, B_CSV);
    std::fs::write(root.path().join("rates.csv"), "invoice,rate\n1,7.00\n").unwrap();
    bindings.insert(
        "rates".into(),
        Binding {
            path: root.path().join("rates.csv").into(),
            adapter: Adapter::named("csv").unwrap(),
            settings: BTreeMap::new(),
        },
    );
    let report = run(&recipe, &bindings, &policy(root.path()));
    assert_ne!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
    let statuses = rows(&report, "lines", &["carrier", "invoice", "_status"]);
    assert_eq!(statuses[3], ["B", "1", "matched"]);
    assert_eq!(statuses[4][..2], ["B", "7"]);
    assert_ne!(statuses[4][2], "matched");
    let summary = rows(
        &report,
        "by_carrier_period",
        &["carrier", "period", "_status"],
    );
    let b_december = summary
        .iter()
        .find(|r| r[0] == "B" && r[1] == "2026-12")
        .unwrap();
    assert_ne!(b_december[2], "matched");
    assert_eq!(
        report.manifest["counts"]["lines"]["unresolved_rows"]
            .as_u64()
            .unwrap()
            + report.manifest["counts"]["lines"]["incomplete_rows"]
                .as_u64()
                .unwrap(),
        1
    );
}

#[test]
fn a_fault_in_one_layout_names_the_stack_and_its_summary() {
    let root = tempfile::tempdir().unwrap();
    let recipe = load(&document());
    let broken = B_CSV.replace("charge", "amount");
    let report = run(
        &recipe,
        &bindings(root.path(), A_JSON, &broken),
        &policy(root.path()),
    );
    assert_eq!(report.status.as_str(), "failed");
    let d = &report.diagnostics[0];
    assert_eq!(d.subject.as_deref(), Some("source:b"));
    assert_eq!(
        d.affected_outputs,
        ["b_lines", "lines", "by_carrier_period"]
    );
    assert!(report.tables.is_empty());
}

#[test]
fn a_stack_does_not_change_how_its_parts_are_read_by_others() {
    // A's fuel repeats per invoice and B's is per line. Stacking them must not make
    // B's own fuel a repeated value for an output that reads only B.
    let mut doc = document();
    for (output, source) in [(0, "a"), (1, "b"), (2, "a_lines")] {
        let columns = doc["outputs"][output]["columns"].as_array_mut().unwrap();
        columns.push(json!({"name": "fuel", "expr": of(source, "fuel")}));
    }
    doc["outputs"][2]["anchor"] = json!("b_lines");
    doc["outputs"][2]["stack"] = json!(["a_lines"]);
    doc["outputs"][2]["columns"] = columns(
        "b_lines",
        &["carrier", "invoice", "period", "line", "charge", "fuel"],
    );
    doc["outputs"][3] = json!({"id": "b_fuel", "anchor": "b_lines", "group_by": ["carrier"],
        "columns": columns("b_lines", &["carrier"]),
        "aggregates": [{"name": "fuel", "function": "sum", "expr": of("b_lines", "fuel")}]});
    let report = validate(&load(&doc));
    assert!(report.valid, "{report:?}");
    // The stack itself still holds A's repeated fuel.
    doc["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "all_fuel", "anchor": "lines",
        "group_by": ["carrier"], "columns": columns("lines", &["carrier"]),
        "aggregates": [{"name": "fuel", "function": "sum", "expr": of("lines", "fuel")}]}));
    assert_eq!(first_code(&doc), "GRAIN_VIOLATION");
}

#[test]
fn a_stack_takes_rows_of_records_as_they_are() {
    let stack_of = |doc: &mut Json, anchor: &str, parts: Json| {
        doc["outputs"][2]["anchor"] = json!(anchor);
        doc["outputs"][2]["stack"] = parts;
        doc["outputs"][2]["columns"] = columns(anchor, &COLUMNS);
    };
    // The first fault, found when the document is loaded or validated.
    let message = |doc: &Json| {
        let fault = match Recipe::from_json(&doc.to_string()) {
            Err(error) => error,
            Ok(recipe) => validate(&recipe)
                .checks
                .iter()
                .find_map(|c| c.diagnostic.clone())
                .unwrap(),
        };
        (fault.code, fault.message)
    };
    // A stack of a stack: stack every part in one stack instead.
    let mut doc = document();
    doc["outputs"].as_array_mut().unwrap().insert(
        3,
        json!({"id": "again", "anchor": "lines",
        "stack": ["b_lines"], "columns": columns("lines", &COLUMNS)}),
    );
    let (code, text) = message(&doc);
    assert_eq!(code, "INVALID_GROUPING");
    assert!(
        text.contains("stacks lines, which reads another output"),
        "{text}"
    );
    // A stack of summaries.
    let mut doc = document();
    for (at, source) in [(0, "a"), (1, "b")] {
        doc["outputs"][at] = json!({"id": format!("{source}_lines"), "anchor": source,
            "group_by": ["carrier", "period", "invoice", "line"], "columns": columns(source, &COLUMNS[..4]),
            "aggregates": [{"name": "charge", "function": "sum", "expr": of(source, "charge")}]});
    }
    let (code, text) = message(&doc);
    assert_eq!(code, "INVALID_GROUPING");
    assert!(text.contains("which is a summary"), "{text}");
    // A stack that summarises, filters or calculates.
    let mut doc = document();
    doc["outputs"].as_array_mut().unwrap().truncate(3);
    doc["outputs"][2]["group_by"] = json!(["carrier"]);
    doc["outputs"][2]["columns"] = columns("a_lines", &["carrier"]);
    doc["outputs"][2]["aggregates"] =
        json!([{"name": "charge", "function": "sum", "expr": of("a_lines", "charge")}]);
    let (_, text) = message(&doc);
    assert!(
        text.contains("keeps every row of its parts as it is"),
        "{text}"
    );
    let mut doc = document();
    doc["outputs"][2]["columns"][4]["expr"] =
        json!({"op": "add", "left": of("a_lines", "charge"), "right": of("a_lines", "charge")});
    let (_, text) = message(&doc);
    assert!(
        text.contains("has each column of a_lines under its own name"),
        "{text}"
    );
    // A detail part has a parent the other parts do not.
    let mut doc = document();
    doc["sources"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "inv", "identity": ["invoice"],
        "grain": ["invoice"], "projection": {"fields": {"invoice": field("invoice", "string")}}}));
    doc["relationships"] = json!([{"id": "inv_b", "from": "inv", "to": "b", "from_keys": ["invoice"],
        "to_keys": ["invoice"], "cardinality": "one_to_many"}]);
    doc["outputs"][1]["detail"] = json!(true);
    let (code, text) = message(&doc);
    assert_eq!(code, "INVALID_GROUPING");
    assert!(text.contains("b_lines, which is a detail output"), "{text}");
    // The parts may come in any order.
    let mut doc = document();
    stack_of(&mut doc, "b_lines", json!(["a_lines"]));
    for aggregate in doc["outputs"][3]["aggregates"].as_array_mut().unwrap() {
        aggregate["expr"]["source"] = json!("lines");
    }
    assert!(validate(&load(&doc)).valid);
}

#[test]
fn a_stack_is_not_totalled_again_and_is_drawn_from_every_part() {
    let root = tempfile::tempdir().unwrap();
    let recipe = load(&document());
    let report = run(
        &recipe,
        &bindings(root.path(), A_JSON, B_CSV),
        &policy(root.path()),
    );
    let totals = &report.manifest["totals"];
    assert!(totals["by_output"].get("lines").is_none(), "{totals}");
    assert!(totals.get("combined_withheld_reason").is_none(), "{totals}");
    assert_eq!(
        totals["combined"]["columns"]["charge"]["population"],
        "26.75"
    );

    let page = iresiphi::draw(&recipe, None, None).unwrap();
    let (_, rest) = page.split_once(r#"id="data">"#).unwrap();
    let data: Json = serde_json::from_str(rest.split_once("</script>").unwrap().0).unwrap();
    let mut into_lines: Vec<&str> = data["graph"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|link| link["to"] == "output:lines")
        .map(|link| link["from"].as_str().unwrap())
        .collect();
    into_lines.sort_unstable();
    assert_eq!(into_lines, ["output:a_lines", "output:b_lines"]);
}

/// Workers read a long stack in parts, which start and end anywhere in the outputs it
/// stacks. Its rows, their evidence and what reads them are in order all the same.
#[test]
fn a_long_stack_keeps_the_order_of_its_parts() {
    let mut doc = document();
    let numbered = json!({"id": "numbered", "anchor": "lines", "columns": columns("lines", &["carrier", "line"]),
        "windows": [{"name": "nth", "function": "row_number", "partition_by": [],
            "order_by": [{"field": "carrier"}, {"field": "line"}]}]});
    doc["outputs"].as_array_mut().unwrap().push(numbered);
    let recipe = load(&doc);
    for (from_a, from_b) in [(0, 3000), (1500, 2600), (1024, 1024), (3000, 0), (60, 50)] {
        let dir = tempfile::tempdir().unwrap();
        let lines: Vec<_> = (0..from_a)
            .map(|i| json!({"line": format!("{i:05}"), "charge": "1.00"}))
            .collect();
        let a = json!({"carrier": "A", "invoices": [
            {"invoice": "1", "period": "2026-11", "fuel": "5.00", "lines": lines}]});
        let mut b = "carrier,invoice,period,line,charge,fuel\n".to_string();
        for i in 0..from_b {
            b += &format!("B,1,2026-11,{i:05},2.00,0.50\n");
        }
        let bindings = bindings(dir.path(), &a.to_string(), &b);
        let report = run(&recipe, &bindings, &policy(dir.path()));
        assert_eq!(
            report.status.as_str(),
            "succeeded",
            "{:?}",
            report.diagnostics
        );
        let expected: Vec<Vec<String>> = (0..from_a)
            .map(|i| vec!["A".to_string(), format!("{i:05}")])
            .chain((0..from_b).map(|i| vec!["B".to_string(), format!("{i:05}")]))
            .collect();
        assert_eq!(rows(&report, "lines", &["carrier", "line"]), expected);
        assert_eq!(rows(&report, "numbered", &["carrier", "line"]), expected);
        let nth = rows(&report, "numbered", &["nth"]);
        assert!((1..=expected.len()).map(|n| vec![n.to_string()]).eq(nth));
        for output in ["lines", "numbered", "by_carrier_period"] {
            let records = report.evidence.iter().filter(|r| r["output"] == output);
            let found: Vec<_> = records
                .map(|r| {
                    let original = |name: &str| r["original"][name].as_str().unwrap().to_string();
                    vec![original("carrier"), original("line")]
                })
                .collect();
            assert_eq!(found, expected, "{output}");
        }
        let totals = [("A", from_a, from_a), ("B", from_b, 2 * from_b)]
            .into_iter()
            .filter(|(_, lines, _)| *lines > 0)
            .map(|(carrier, lines, charge)| {
                vec![
                    carrier.to_string(),
                    lines.to_string(),
                    format!("{charge}.00"),
                ]
            });
        let summary = rows(
            &report,
            "by_carrier_period",
            &["carrier", "lines", "charge"],
        );
        assert!(totals.eq(summary));
    }
}
