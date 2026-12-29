//! Aggregate and broadcast measures without changing their ownership, through
//! the public validate/explain/run seam over real CSV, JSON and XLSX files.
#[path = "support/invoice.rs"]
mod invoice;
#[path = "support/workbook.rs"]
mod workbook_support;
use iresiphi::{
    ExecutionContext, RunReport,
    engine::Table,
    model::*,
    validation::{explain, validate},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

// --- Ledger fixture ------------------------------------------------------------
//
// Four invoice lines. L1 and L2 are both billed 10.00 but carry three and one
// observed components; L3 is billed 110.00 with three components; L4 (USD) has no
// components at all. Adjustments are a second, independent detail collection: L1
// has two all-null adjustments, L2 one adjustment of 7.00, L3 and L4 none.

const LINES: &str = "id,customer,currency,month,billed,quantity\nL1,C1,AUD,2026-01,10,1\nL2,C1,AUD,2026-01,10,2\nL3,C2,AUD,2026-03,110,1\nL4,C2,USD,2026-03,5,1\n";
const CUSTOMERS: &str = "id,budget\nC1,1000\nC2,500\n";
const COMPONENTS: &str =
    "id,line,amount\nk1,L1,1\nk2,L1,2\nk3,L1,3\nk4,L2,4\nk5,L3,50\nk6,L3,30\nk7,L3,30\n";
const ADJUSTMENTS: &str = "id,line,amount\nj1,L1,\\N\nj2,L1,\\N\nj3,L2,7\n";

fn string() -> Json {
    json!({"kind":"string"})
}
fn decimal() -> Json {
    json!({"kind":"decimal"})
}
fn column(path: &str, data_type: Json) -> Json {
    json!({"path":path,"data_type":data_type})
}
fn field(source: &str, name: &str) -> Json {
    json!({"op":"field","source":source,"field":name})
}
fn via(source: &str, name: &str, path: &[&str]) -> Json {
    json!({"op":"field","source":source,"field":name,"path":path})
}
fn dec(value: &str) -> Json {
    json!({"op":"literal","value":{"kind":"decimal","value":value}})
}
fn text_literal(value: &str) -> Json {
    json!({"op":"literal","value":{"kind":"string","value":value}})
}
/// A per-line aggregate over a one-to-many detail relationship.
fn detail(relationship: &str, function: &str, field: Option<&str>) -> Json {
    json!({"op":"aggregate","relationship":relationship,"function":function,"field":field})
}
/// A grouped aggregate declaration.
fn measure(name: &str, function: &str, expr: Json) -> Json {
    json!({"name":name,"function":function,"expr":expr})
}
fn named(name: &str, expr: Json) -> Json {
    json!({"name":name,"expr":expr})
}

struct Ledger {
    _root: tempfile::TempDir,
    doc: Json,
    bindings: Bindings,
    policy: Policy,
}

fn ledger() -> Ledger {
    let root = tempfile::tempdir().unwrap();
    let files = [
        ("lines", LINES),
        ("customers", CUSTOMERS),
        ("components", COMPONENTS),
        ("adjustments", ADJUSTMENTS),
    ];
    let mut bindings = Bindings::new();
    for (id, content) in files {
        let path = root.path().join(format!("{id}.csv"));
        std::fs::write(&path, content).unwrap();
        bindings.insert(
            id.into(),
            Binding {
                path: path.into(),
                adapter: Adapter::Csv,
                settings: BTreeMap::new(),
            },
        );
    }
    let detail_fields = json!({"id":column("id",string()),"line":column("line",string()),"amount":{"path":"amount","data_type":decimal(),"nullable":true}});
    let doc = json!({
        "format_version":"0.1",
        "name":"ledger",
        "sources":[
            {"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":column("id",string()),"customer":column("customer",string()),
                "currency":column("currency",string()),"month":column("month",string()),
                "billed":column("billed",decimal()),"quantity":column("quantity",decimal())}}},
            {"id":"customers","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":column("id",string()),"budget":column("budget",decimal())}}},
            {"id":"components","identity":["id"],"grain":["id"],"projection":{"fields":detail_fields}},
            {"id":"adjustments","identity":["id"],"grain":["id"],"projection":{"fields":detail_fields}},
        ],
        "relationships":[
            {"id":"customer","from":"lines","to":"customers","from_keys":["customer"],"to_keys":["id"],"cardinality":"many_to_one"},
            {"id":"line_components","from":"lines","to":"components","from_keys":["id"],"to_keys":["line"],"cardinality":"one_to_many"},
            {"id":"line_adjustments","from":"lines","to":"adjustments","from_keys":["id"],"to_keys":["line"],"cardinality":"one_to_many"},
        ],
        "outputs":[{"id":"review","anchor":"lines","columns":[
            named("id",field("lines","id")),
            named("customer",field("lines","customer")),
            named("currency",field("lines","currency")),
            named("month",field("lines","month")),
            named("billed",field("lines","billed")),
        ]}],
    });
    let policy = Policy {
        allowed_read_roots: vec![root.path().into()],
        allowed_output_roots: vec![root.path().into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    Ledger {
        _root: root,
        doc,
        bindings,
        policy,
    }
}

impl Ledger {
    fn output(&mut self) -> &mut Json {
        &mut self.doc["outputs"][0]
    }
    fn add_column(&mut self, name: &str, expr: Json) {
        self.output()["columns"]
            .as_array_mut()
            .unwrap()
            .push(named(name, expr));
    }
    fn group(&mut self, keys: &[&str], measures: Vec<Json>) {
        self.output()["group_by"] = json!(keys);
        self.output()["aggregates"] = json!(measures);
    }
    fn write(&self, id: &str, content: &str) {
        std::fs::write(&self.bindings[id].path.first(), content).unwrap();
    }
    /// The recipe as declared, without static validation (so invalid documents
    /// reach `validate` and `run`).
    fn recipe(&self) -> Recipe {
        serde_json::from_value(self.doc.clone()).unwrap()
    }
    fn run(&self) -> RunReport {
        ExecutionContext::default().run(
            &self.recipe(),
            &self.bindings,
            &self.policy,
            &AtomicBool::new(false),
        )
    }
    fn succeeded(&self) -> RunReport {
        let report = self.run();
        assert!(
            report.status.as_str().starts_with("succeeded"),
            "{} {:?}",
            report.status,
            report.diagnostics
        );
        report
    }
}

fn static_code(recipe: &Recipe) -> String {
    validate(recipe)
        .checks
        .iter()
        .find_map(|c| c.diagnostic.as_ref().map(|d| d.code.clone()))
        .unwrap_or_else(|| "valid".into())
}
fn text(v: &Value) -> &str {
    match v {
        Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Int64 { value }
        | Value::Date { value } => value,
        other => panic!("expected scalar text, got {other:?}"),
    }
}
/// The row of `table` whose `key` columns hold `values`.
fn row<'a>(table: &'a Table, keys: &[(&str, &str)]) -> &'a BTreeMap<String, Value> {
    table
        .iter()
        .find(|r| keys.iter().all(|(k, v)| r.get(*k).map(text) == Some(*v)))
        .unwrap_or_else(|| panic!("no row {keys:?} in {table:?}"))
}
fn failure(report: &RunReport) -> &str {
    assert_eq!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
    assert!(report.tables.is_empty(), "failed runs publish no tables");
    &report.diagnostics[0].code
}

// --- Supported aggregates at explicit grouping keys ------------------------------

#[test]
fn grouped_counts_sums_and_extremes_execute_at_declared_keys() {
    let mut l = ledger();
    let billed = field("lines", "billed");
    l.group(
        &["currency"],
        vec![
            measure("lines", "count_records", billed.clone()),
            measure("billed_lines", "count_non_null", billed.clone()),
            measure("total", "sum", billed.clone()),
            measure("lowest", "min", billed.clone()),
            measure("highest", "max", billed),
        ],
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(table.len(), 2, "one row per present currency: {table:?}");
    let aud = row(table, &[("currency", "AUD")]);
    assert_eq!(text(&aud["lines"]), "3");
    assert_eq!(text(&aud["billed_lines"]), "3");
    assert_eq!(text(&aud["lowest"]), "10");
    assert_eq!(text(&aud["highest"]), "110");
    // Decimal sum keeps the largest scale of its inputs.
    assert_eq!(
        aud["total"],
        Value::Decimal {
            value: "130".into()
        }
    );
    let usd = row(table, &[("currency", "USD")]);
    assert_eq!(text(&usd["total"]), "5");
    assert_eq!(text(&usd["lines"]), "1");
    // Grouped rows carry exactly the keys, the measures, a status and a reason.
    let mut columns: Vec<_> = aud.keys().map(String::as_str).collect();
    columns.sort_unstable();
    assert_eq!(
        columns,
        [
            "_reason",
            "_status",
            "billed_lines",
            "currency",
            "highest",
            "lines",
            "lowest",
            "total"
        ]
    );
}

#[test]
fn a_distinct_count_counts_each_value_once_and_never_null() {
    let mut l = ledger();
    // 30 and 30.0 are one value; a null is not a value.
    l.write(
        "components",
        "id,line,amount\nk1,L1,1\nk2,L1,2\nk3,L1,\\N\nk4,L2,4\nk5,L3,30.0\nk6,L3,30\nk7,L3,50\n",
    );
    l.add_column(
        "amounts",
        detail("line_components", "count_distinct", Some("amount")),
    );
    l.add_column(
        "adjustments",
        detail("line_adjustments", "count_distinct", Some("amount")),
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    let counts = |id: &str| {
        let line = row(table, &[("id", id)]);
        (
            text(&line["amounts"]).to_owned(),
            text(&line["adjustments"]).to_owned(),
            text(&line["_status"]).to_owned(),
        )
    };
    // A skipped null leaves a count complete: it says what it counted.
    assert_eq!(counts("L1"), ("2".into(), "0".into(), "matched".into()));
    assert_eq!(counts("L2"), ("1".into(), "1".into(), "matched".into()));
    assert_eq!(counts("L3"), ("2".into(), "0".into(), "matched".into()));
    assert_eq!(counts("L4"), ("0".into(), "0".into(), "matched".into()));

    let mut l = ledger();
    l.group(
        &["currency"],
        vec![
            measure("customers", "count_distinct", field("lines", "customer")),
            measure("amounts", "count_distinct", field("lines", "billed")),
            // A looked-up value is context, and counting its values adds nothing up.
            measure(
                "budgets",
                "count_distinct",
                via("customers", "budget", &["customer"]),
            ),
        ],
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    let aud = row(table, &[("currency", "AUD")]);
    assert_eq!(
        [&aud["customers"], &aud["amounts"], &aud["budgets"]].map(text),
        ["2", "2", "2"]
    );
    assert_eq!(aud["customers"], Value::Int64 { value: "2".into() });
    let usd = row(table, &[("currency", "USD")]);
    assert_eq!(
        [&usd["customers"], &usd["amounts"], &usd["budgets"]].map(text),
        ["1", "1", "1"]
    );
    let explained = explain(&l.recipe()).to_string();
    assert!(
        explained.contains("count distinct(lines.customer)"),
        "{explained}"
    );
}

#[test]
fn equal_billed_lines_with_unequal_component_counts_neither_fan_out_nor_deduplicate() {
    let mut l = ledger();
    l.add_column(
        "components",
        detail("line_components", "count_records", None),
    );
    l.add_column(
        "component_total",
        detail("line_components", "sum", Some("amount")),
    );
    let out = |name: &str| field("review", name);
    l.group(
        &["currency", "month"],
        vec![
            measure("billed_sum", "sum", field("lines", "billed")),
            measure("lines", "count_records", field("lines", "id")),
            measure("component_count", "sum", out("components")),
            measure("component_amount", "sum", out("component_total")),
        ],
    );
    let report = l.succeeded();
    let table = &report.tables["review"];
    // L1 and L2 are distinct lines each billed 10.00: 20.00, never 10.00 (DISTINCT)
    // and never 40.00 (one copy per component).
    let january = row(table, &[("currency", "AUD"), ("month", "2026-01")]);
    assert_eq!(text(&january["billed_sum"]), "20");
    assert_eq!(text(&january["lines"]), "2");
    assert_eq!(text(&january["component_count"]), "4");
    assert_eq!(text(&january["component_amount"]), "10");
    // Three components beneath the billed-110 line leave billed at 110; their
    // own total is a separate measure, not presumed equal to the billed charge.
    let march = row(table, &[("currency", "AUD"), ("month", "2026-03")]);
    assert_eq!(text(&march["billed_sum"]), "110");
    assert_eq!(text(&march["lines"]), "1");
    assert_eq!(text(&march["component_count"]), "3");
    assert_eq!(text(&march["component_amount"]), "110");
    // Absent groups are never manufactured: no February row, no USD January row.
    assert_eq!(table.len(), 3, "{table:?}");
    assert!(!table.iter().any(|r| text(&r["month"]) == "2026-02"));
}

#[test]
fn detail_measure_rejects_a_child_claimed_by_two_parents() {
    let mut l = ledger();
    l.doc["relationships"][1]["from_keys"] = json!(["customer"]);
    l.write("lines", &format!("{LINES}L5,C3,AUD,2026-04,7,1\n"));
    l.write("customers", &format!("{CUSTOMERS}C3,700\n"));
    l.write("components", "id,line,amount\nk1,C1,100\nk2,C3,40\n");
    l.policy.limits.batch_rows = 1;
    l.add_column("cost", detail("line_components", "sum", Some("amount")));
    let report = l.run();
    assert_eq!(report.status.as_str(), "failed");
    let error = report
        .diagnostics
        .iter()
        .find(|d| d.code == "DETAIL_MULTIPLE_PARENTS" && d.severity.as_str() == "error")
        .unwrap();
    assert_eq!(error.check.as_deref(), Some("aggregate.detail_parent"));
    assert_eq!(error.count_status.as_str(), "unknown");
    assert_eq!(error.affected_count, None);
    assert_eq!(error.samples.len(), 1);
    assert_eq!(error.samples[0].source.as_ref(), "components");
    assert_eq!(error.samples[0].location, "record:2");
    assert!(
        report.manifest["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "aggregate.detail_parent" && c["status"] == "failed")
    );

    let columns = l.output()["columns"].as_array_mut().unwrap();
    columns.last_mut().unwrap()["expr"]["filter"] =
        json!({"op":"less","left":field("components","amount"),"right":dec("100")});
    let filtered = l.succeeded();
    assert!(
        filtered
            .diagnostics
            .iter()
            .any(|d| d.code == "DETAIL_MULTIPLE_PARENTS" && d.severity.as_str() == "warning")
    );
    assert_eq!(
        text(&row(&filtered.tables["review"], &[("id", "L5")])["cost"]),
        "40"
    );
    assert!(
        filtered.tables["review"]
            .iter()
            .filter(|r| text(&r["id"]) != "L5")
            .all(|row| row["cost"] == Value::Null)
    );
}

#[test]
fn detail_aggregates_in_unselected_feature_branches_still_check_parentage() {
    let mut l = ledger();
    l.doc["relationships"][1]["from_keys"] = json!(["customer"]);
    l.write("components", "id,line,amount\nk1,C1,100\n");
    l.doc["features"] = json!([{
        "id": "component_cost",
        "expr": detail("line_components", "sum", Some("amount"))
    }]);
    let cost = json!({"op": "feature", "id": "component_cost"});
    l.add_column(
        "cost",
        json!({
            "op": "case",
            "condition": {"op": "literal", "value": {"kind": "boolean", "value": false}},
            "then": {"op": "add", "left": cost, "right": cost},
            "otherwise": dec("0")
        }),
    );

    let report = l.run();
    assert_eq!(report.status.as_str(), "failed");
    assert!(report.diagnostics.iter().any(|error| {
        error.code == "DETAIL_MULTIPLE_PARENTS"
            && error.check.as_deref() == Some("aggregate.detail_parent")
            && error.severity.as_str() == "error"
    }));
}

#[test]
fn independent_detail_collections_aggregate_separately_before_combining() {
    let mut l = ledger();
    for (name, relationship, function, field) in [
        ("components", "line_components", "count_records", None),
        ("component_total", "line_components", "sum", Some("amount")),
        ("adjustments", "line_adjustments", "count_records", None),
        (
            "adjustment_values",
            "line_adjustments",
            "count_non_null",
            Some("amount"),
        ),
        (
            "adjustment_total",
            "line_adjustments",
            "sum",
            Some("amount"),
        ),
    ] {
        l.add_column(name, detail(relationship, function, field));
    }
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(table.len(), 4, "one row per line; details never add lines");
    let l1 = row(table, &[("id", "L1")]);
    // A join of L1's three components with its two adjustments would give six rows
    // and a component total of 12.00; each collection is reduced on its own.
    assert_eq!(text(&l1["components"]), "3");
    assert_eq!(text(&l1["component_total"]), "6");
    assert_eq!(text(&l1["adjustments"]), "2");
    assert_eq!(text(&l1["billed"]), "10");
    let l2 = row(table, &[("id", "L2")]);
    assert_eq!(text(&l2["components"]), "1");
    assert_eq!(text(&l2["adjustments"]), "1");
    assert_eq!(text(&l2["adjustment_total"]), "7");
    assert_eq!(text(&l2["adjustment_values"]), "1");

    // The same holds at a coarser grain: per-line measures are summed per group.
    let out = |name: &str| field("review", name);
    l.group(
        &["currency"],
        vec![
            measure("component_count", "sum", out("components")),
            measure("adjustment_count", "sum", out("adjustments")),
            measure("billed_sum", "sum", field("lines", "billed")),
        ],
    );
    let report = l.succeeded();
    let aud = row(&report.tables["review"], &[("currency", "AUD")]);
    assert_eq!(text(&aud["component_count"]), "7");
    assert_eq!(text(&aud["adjustment_count"]), "3");
    assert_eq!(text(&aud["billed_sum"]), "130");
}

// --- Empty and null inputs -------------------------------------------------------

#[test]
fn empty_detail_sets_and_all_null_observations_follow_decision7() {
    let mut l = ledger();
    for function in ["count_records", "count_non_null", "sum", "min", "max"] {
        for (prefix, relationship) in [
            ("component", "line_components"),
            ("adjustment", "line_adjustments"),
        ] {
            l.add_column(
                &format!("{prefix}_{function}"),
                detail(relationship, function, Some("amount")),
            );
        }
    }
    let report = l.succeeded();
    let table = &report.tables["review"];
    // L4 exists with zero related observations: counts are zero, the rest null.
    let l4 = row(table, &[("id", "L4")]);
    assert_eq!(text(&l4["component_count_records"]), "0");
    assert_eq!(text(&l4["component_count_non_null"]), "0");
    for function in ["sum", "min", "max"] {
        assert_eq!(
            l4[&format!("component_{function}")],
            Value::Null,
            "{function}"
        );
    }
    // L1's two adjustments are all null: sum/min/max are null, count_non_null 0.
    let l1 = row(table, &[("id", "L1")]);
    assert_eq!(text(&l1["adjustment_count_records"]), "2");
    assert_eq!(text(&l1["adjustment_count_non_null"]), "0");
    for function in ["sum", "min", "max"] {
        assert_eq!(
            l1[&format!("adjustment_{function}")],
            Value::Null,
            "{function}"
        );
    }
    assert_eq!(text(&l1["component_min"]), "1");
    assert_eq!(text(&l1["component_max"]), "3");

    // At group grain: a group whose inputs are all null has null sum/min/max and a
    // zero non-null count; a sum that skipped a null input is never labelled complete.
    let out = field("review", "adjustment_sum");
    l.group(
        &["currency", "month"],
        vec![
            measure("adjusted", "sum", out.clone()),
            measure("lowest", "min", out.clone()),
            measure("highest", "max", out.clone()),
            measure("observed", "count_non_null", out.clone()),
            measure("lines", "count_records", out),
        ],
    );
    let report = l.succeeded();
    let table = &report.tables["review"];
    let january = row(table, &[("currency", "AUD"), ("month", "2026-01")]);
    assert_eq!(text(&january["adjusted"]), "7");
    assert_eq!(text(&january["observed"]), "1");
    assert_eq!(text(&january["lines"]), "2");
    assert_eq!(text(&january["_status"]), "incomplete");
    // Counts of nothing are counts, so only the other measures left out a null.
    assert_eq!(
        text(&january["_reason"]),
        "adjusted skipped 1 null input; lowest skipped 1 null input; highest skipped 1 null input"
    );
    let march = row(table, &[("currency", "AUD"), ("month", "2026-03")]);
    for name in ["adjusted", "lowest", "highest"] {
        assert_eq!(march[name], Value::Null, "{name}");
    }
    assert_eq!(text(&march["observed"]), "0");
    assert_eq!(text(&march["lines"]), "1");
    assert_ne!(text(&march["_status"]), "matched");
    assert!(
        report.manifest["counts"]["review"]["aggregate_null_inputs"]["adjusted"]
            .as_u64()
            .unwrap()
            >= 2
    );
}

/// Eligibility is about the records themselves. A total is refused also when a column has
/// calculated the same one, but not where the condition does without it.
#[test]
fn eligibility_that_needs_a_total_fails() {
    let mut l = ledger();
    let total = detail("line_components", "sum", Some("amount"));
    l.doc["features"] = json!([{"id": "cost", "expr": total}]);
    let cost = json!({"op": "feature", "id": "cost"});
    l.add_column("cost", cost.clone());
    let known = json!({"op": "not", "expr": {"op": "is_null", "expr": cost}});
    // A total that no line comes to is not needed.
    let always = json!({"op": "literal", "value": {"kind": "boolean", "value": true}});
    l.output()["eligibility"] = json!({"op": "coalesce", "values": [always, known.clone()]});
    assert_eq!(l.succeeded().tables["review"].len(), 4);
    l.output()["eligibility"] = known;
    let report = l.run();
    assert_eq!(failure(&report), "UNSUPPORTED_OPERATION");
    let subject = report.diagnostics[0].subject.as_deref();
    assert_eq!(subject, Some("output:review/eligibility"));
}

#[test]
fn empty_anchor_population_succeeds_with_zero_counts_and_no_manufactured_groups() {
    let mut l = ledger();
    l.group(
        &["currency"],
        vec![
            measure("lines", "count_records", field("lines", "id")),
            measure("total", "sum", field("lines", "billed")),
        ],
    );
    l.output()["eligibility"] = json!({"op":"literal","value":{"kind":"boolean","value":false}});
    let report = l.run();
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert!(
        report.tables["review"].is_empty(),
        "no group is manufactured"
    );
    let counts = &report.manifest["counts"]["review"];
    assert_eq!(counts["source_rows"], 4);
    assert_eq!(counts["eligible_rows"], 0);
    assert_eq!(counts["output_rows"], 0);
    assert_eq!(counts["group_rows"], 0);
    assert_eq!(counts["resolved_rows"], 0);
    assert_eq!(counts["unresolved_rows"], 0);
    assert_eq!(report.manifest["reconciliation"]["status"], "empty");
}

// --- Input versus final filters --------------------------------------------------

#[test]
fn aggregate_input_predicates_apply_before_grouping_and_final_filters_after() {
    let mut l = ledger();
    let billed = field("lines", "billed");
    let large = json!({"op":"less_equal","left":dec("50"),"right":billed});
    let mut big = measure("large", "sum", billed.clone());
    big["filter"] = large.clone();
    let mut big_lines = measure("large_lines", "count_records", billed.clone());
    big_lines["filter"] = large.clone();
    l.group(
        &["currency"],
        vec![
            measure("total", "sum", billed.clone()),
            measure("lines", "count_records", billed.clone()),
            big,
            big_lines,
        ],
    );
    // Input predicates exclude observations from one measure only; the group and
    // its other measures keep the whole population.
    let report = l.succeeded();
    let table = &report.tables["review"];
    let aud = row(table, &[("currency", "AUD")]);
    assert_eq!(text(&aud["total"]), "130");
    assert_eq!(text(&aud["lines"]), "3");
    assert_eq!(text(&aud["large"]), "110");
    assert_eq!(text(&aud["large_lines"]), "1");
    // An existing group whose observations are all excluded keeps its row: count 0,
    // sum null.
    let usd = row(table, &[("currency", "USD")]);
    assert_eq!(usd["large"], Value::Null);
    assert_eq!(text(&usd["large_lines"]), "0");
    assert_eq!(text(&usd["total"]), "5");

    // The final predicate selects group rows after grouping and changes no sum.
    l.output()["filter"] = json!({"op":"less","left":dec("100"),"right":field("review","total")});
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(table.len(), 1);
    assert_eq!(text(&table[0]["currency"]), "AUD");
    assert_eq!(text(&table[0]["total"]), "130");
    assert_eq!(report.manifest["counts"]["review"]["group_rows"], 2);
    assert_eq!(report.manifest["counts"]["review"]["output_rows"], 1);

    // Population eligibility, by contrast, changes the population before grouping.
    l.output()["filter"] = Json::Null;
    l.output()["eligibility"] = large;
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(table.len(), 1, "USD has no eligible line, so no group");
    assert_eq!(text(&table[0]["total"]), "110");

    // A final filter over a line field after grouping has no single value.
    l.output()["eligibility"] = Json::Null;
    l.output()["filter"] = json!({"op":"less","left":dec("100"),"right":field("lines","billed")});
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");
}

/// Two lines of one group. The second has a quantity of zero, and a code that no
/// rate has.
fn quotients(measures: Vec<Json>) -> Ledger {
    let mut l = ledger();
    l.write("lines", "id,g,code,amt,qty\n1,a,R1,10,2\n2,a,R9,5,0\n");
    l.write("customers", "id,rate\nR1,1\n");
    let rates = l.bindings.remove("customers").unwrap();
    l.bindings.insert("rates".into(), rates);
    l.bindings
        .retain(|id, _| ["lines", "rates"].contains(&id.as_str()));
    l.doc = json!({
        "format_version":"0.1",
        "name":"quotients",
        "sources":[
            {"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":column("id",string()),"g":column("g",string()),"code":column("code",string()),
                "amt":column("amt",decimal()),"qty":column("qty",decimal())}}},
            {"id":"rates","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":column("id",string()),"rate":column("rate",decimal())}}},
        ],
        "relationships":[
            {"id":"rate","from":"lines","to":"rates","from_keys":["code"],"to_keys":["id"],"cardinality":"many_to_one"},
        ],
        "outputs":[{"id":"s","anchor":"lines","columns":[named("g",field("lines","g"))],
            "group_by":["g"],"aggregates":measures}],
    });
    l
}
fn quotient() -> Json {
    json!({"op":"divide","left":field("lines","amt"),"right":field("lines","qty"),"scale":2})
}
fn is_zero(expr: Json) -> Json {
    json!({"op":"equal","left":expr,"right":dec("0")})
}
fn has_quantity() -> Json {
    json!({"op":"not","expr":is_zero(field("lines","qty"))})
}
fn filtered(mut measure: Json, filter: Json) -> Json {
    measure["filter"] = filter;
    measure
}

#[test]
fn a_filter_keeps_a_left_out_input_from_failing() {
    let per = |input: Json| measure("per", "sum", input);
    let report = quotients(vec![filtered(per(quotient()), has_quantity())]).succeeded();
    let group = &report.tables["s"][0];
    assert_eq!(text(&group["g"]), "a");
    assert_eq!(text(&group["per"]), "5.00");
    assert_eq!(text(&group["_status"]), "matched");

    // The filter leaves the line out of its own measure only.
    let lines = measure("n", "count_records", field("lines", "amt"));
    let report = quotients(vec![filtered(per(quotient()), has_quantity()), lines]).succeeded();
    let group = &report.tables["s"][0];
    assert_eq!(text(&group["per"]), "5.00");
    assert_eq!(text(&group["n"]), "2");

    let input_fails = "per: a divisor is zero (lines record 3)";
    let filter_fails = "per filter: a divisor is zero (lines record 3)";
    let amt = || field("lines", "amt");
    for (failing, message) in [
        (per(quotient()), input_fails),
        (
            filtered(per(quotient()), is_zero(field("lines", "qty"))),
            input_fails,
        ),
        (filtered(per(amt()), is_zero(quotient())), filter_fails),
        (filtered(per(quotient()), is_zero(quotient())), filter_fails),
    ] {
        let report = quotients(vec![failing.clone()]).run();
        assert_eq!(failure(&report), "DIVISION_BY_ZERO", "{failing}");
        let error = &report.diagnostics[0];
        assert_eq!(error.subject.as_deref(), Some("output:s/aggregate:per"));
        assert_eq!(error.message, message, "{failing}");
    }
}

#[test]
fn the_first_declared_measure_that_fails_names_the_error() {
    let first = filtered(
        measure("first", "sum", field("lines", "amt")),
        is_zero(quotient()),
    );
    let second = measure("second", "sum", quotient());
    for (measures, subject) in [
        (
            vec![first.clone(), second.clone()],
            "output:s/aggregate:first",
        ),
        (vec![second, first], "output:s/aggregate:second"),
    ] {
        let report = quotients(measures).run();
        assert_eq!(failure(&report), "DIVISION_BY_ZERO");
        assert_eq!(report.diagnostics[0].subject.as_deref(), Some(subject));
    }
}

#[test]
fn a_left_out_input_still_reports_the_lookups_it_read() {
    let rate = || via("rates", "rate", &["rate"]);
    let run = |left: Json, right: Json| {
        let sum = json!({"op":"add","left":left,"right":right});
        // A looked-up value is not added up; it may be the one value of its group.
        let mut per = filtered(measure("per", "max", sum), has_quantity());
        per["context"] = json!(true);
        quotients(vec![per]).succeeded()
    };
    // The division fails before the rate is read.
    let report = run(quotient(), rate());
    let group = &report.tables["s"][0];
    assert_eq!(text(&group["per"]), "6.00");
    assert_eq!(text(&group["_status"]), "matched");

    let report = run(rate(), quotient());
    let group = &report.tables["s"][0];
    assert_eq!(text(&group["per"]), "6.00");
    assert_eq!(text(&group["_status"]), "unresolved");
    let reason = text(&group["_reason"]);
    assert!(
        reason.starts_with("1 of 2 rows: rate unmatched: "),
        "{reason}"
    );
}

#[test]
fn measures_read_the_line_columns_they_name() {
    let own = |name: &str| field("s", name);
    let looked_up = |filter: Option<Json>| {
        // A looked-up value is not added up; it may be the one value of its group.
        let mut rate = measure("rate", "max", own("c"));
        rate["context"] = json!(true);
        if let Some(filter) = filter {
            rate = filtered(rate, filter);
        }
        let mut l = quotients(vec![rate, measure("total", "sum", own("a"))]);
        l.add_column("c", via("rates", "rate", &["rate"]));
        l.add_column("a", field("lines", "amt"));
        l.succeeded()
    };
    // The column and the measure read the same lookup, which is one cause.
    let assert_cause = |reason: &Value| {
        let causes: Vec<_> = text(reason).split("; ").collect();
        let cause = "1 of 2 rows: rate unmatched: no candidate with an equal key";
        assert_eq!(causes[0], cause);
        assert!(!causes[1..].iter().any(|c| c.contains("unmatched")));
    };
    let report = looked_up(None);
    let group = &report.tables["s"][0];
    assert_eq!(text(&group["rate"]), "1");
    assert_eq!(text(&group["total"]), "15");
    assert_eq!(text(&group["_status"]), "unresolved");
    assert_cause(&group["_reason"]);

    // A filter reads the status that the line settled on.
    let status = |word: &str| {
        let is = json!({"op":"equal","left":own("_status"),"right":text_literal(word)});
        let report = looked_up(Some(is));
        let group = report.tables["s"][0].clone();
        assert_cause(&group["_reason"]);
        group["rate"].clone()
    };
    assert_eq!(text(&status("matched")), "1");
    assert_eq!(status("unmatched"), Value::Null);
}

/// Each of a line's expressions may need totals over details that the others do not,
/// and an input that fails leaves the totals after it uncounted.
#[test]
fn measures_and_filters_find_their_own_detail_totals() {
    let mut l = ledger();
    let amount = |function: &str| detail("line_components", function, Some("amount"));
    let count = || detail("line_components", "count_records", None);
    let int = |value: &str| json!({"op":"literal","value":{"kind":"int64","value":value}});
    let has_components = || json!({"op":"less","left":int("0"),"right":count()});
    // L4 has no components, so its share fails unless the filter leaves it out.
    let share = json!({"op":"divide","left":count(),"right":count(),"scale":2});
    l.group(
        &["currency"],
        vec![
            filtered(measure("share", "sum", share), has_components()),
            filtered(measure("total", "sum", amount("sum")), has_components()),
            measure("largest", "max", amount("max")),
            measure("lines", "sum", count()),
        ],
    );
    let report = l.succeeded();
    let table = &report.tables["review"];
    let aud = row(table, &[("currency", "AUD")]);
    assert_eq!(text(&aud["share"]), "3.00");
    assert_eq!(text(&aud["total"]), "120");
    assert_eq!(text(&aud["largest"]), "50");
    assert_eq!(text(&aud["lines"]), "7");
    let usd = row(table, &[("currency", "USD")]);
    assert_eq!(usd["share"], Value::Null);
    assert_eq!(usd["total"], Value::Null);
    assert_eq!(usd["largest"], Value::Null);
    assert_eq!(text(&usd["lines"]), "0");
}

/// The operands of an expression are checked in the order of their names, whether a
/// column or a measure holds it.
#[test]
fn the_first_detail_total_that_fails_is_the_same_in_a_column_and_a_measure() {
    let date = json!({"op":"aggregate","relationship":"line_components","function":"max",
        "expr":{"op":"cast","expr":field("components","d"),"data_type":{"kind":"date"}}});
    let days = detail("line_components", "sum", Some("n"));
    let today = json!({"op":"literal","value":{"kind":"date","value":"2026-01-01"}});
    let later = json!({"op":"add_days","expr":date,"days":days});
    // The end overflows and the start is not a date.
    let between = json!({"op":"days_between","start":date,
        "end":{"op":"add_days","expr":today,"days":days}});
    for (expr, function) in [(later, "max"), (between, "sum")] {
        for grouped in [false, true] {
            let mut l = ledger();
            l.doc["sources"][2]["projection"]["fields"] = json!({
                "id":column("id",string()),"line":column("line",string()),
                "d":column("d",string()),"n":column("n",json!({"kind":"int64"}))});
            l.write(
                "components",
                &format!("id,line,d,n\nk1,L1,not-a-date,{MAX}\nk2,L1,2026-01-01,1\n"),
            );
            let subject = if grouped {
                l.group(&["currency"], vec![measure("due", function, expr.clone())]);
                "output:review/aggregate:due"
            } else {
                l.add_column("due", expr.clone());
                "output:review/column:due"
            };
            assert_int_overflow(
                &l.run(),
                subject,
                "due: sum of int64 values is outside the int64 range (lines record 2)",
            );
        }
    }
}

#[test]
fn a_final_filter_that_fails_is_named() {
    // Of the rows of a listing, and of the groups of a summary.
    let mut listing = quotients(vec![]);
    listing.output()["group_by"] = json!([]);
    listing.output()["filter"] = is_zero(quotient());
    let mut grouped = quotients(vec![measure("low", "min", field("lines", "qty"))]);
    let own = |name: &str| field("s", name);
    grouped.output()["filter"] =
        is_zero(json!({"op":"divide","left":own("low"),"right":own("low"),"scale":2}));
    for (l, message) in [
        (listing, "filter: a divisor is zero (lines record 3)"),
        (grouped, "filter: a divisor is zero"),
    ] {
        let report = l.run();
        assert_eq!(failure(&report), "DIVISION_BY_ZERO");
        let error = &report.diagnostics[0];
        assert_eq!(error.subject.as_deref(), Some("output:s/filter"));
        assert_eq!(error.message, message);
    }
}

/// A name in a measure's input and input filter is the line column; in the final
/// filter it is the measure.
#[test]
fn a_measure_may_share_the_name_of_the_line_column_it_reads() {
    let mut l = ledger();
    let own = |name: &str| field("review", name);
    let mut billed = measure("billed", "sum", own("billed"));
    billed["filter"] = json!({"op":"less_equal","left":dec("10"),"right":own("billed")});
    l.group(&["currency"], vec![billed]);
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(
        text(&row(table, &[("currency", "AUD")])["billed"]),
        "130",
        "each line is compared with 10, not the total"
    );
    assert_eq!(row(table, &[("currency", "USD")])["billed"], Value::Null);

    l.output()["filter"] = json!({"op":"less","left":dec("120"),"right":own("billed")});
    let report = l.succeeded();
    assert_eq!(
        report.tables["review"].len(),
        1,
        "no line is over 120, but one total is"
    );
    let columns = &iresiphi::validation::output_schema(&l.recipe())["review"]["columns"];
    assert_eq!(columns[0]["name"], "currency");
    assert_eq!(columns[1]["name"], "billed");
    assert_eq!(columns[1]["role"], "aggregate");
    assert_eq!(columns[2]["name"], "_status");

    // The names of a group row stay unique.
    l.output()["filter"] = Json::Null;
    l.group(
        &["currency"],
        vec![measure("currency", "max", own("currency"))],
    );
    assert_eq!(static_code(&l.recipe()), "DUPLICATE_ID");
    let twice = vec![measure("billed", "sum", own("billed")); 2];
    l.group(&["currency"], twice);
    assert_eq!(static_code(&l.recipe()), "DUPLICATE_ID");
}

/// Two lines of a group match no customer, so their expected amount is null.
fn ledger_with_totals() -> Ledger {
    let mut l = ledger();
    l.write(
        "lines",
        "id,customer,currency,month,billed,quantity\nL1,C1,AUD,2026-01,1100,1\nL2,C9,AUD,2026-01,40,2\nL3,C2,USD,2026-03,400,1\n",
    );
    l.add_column(
        "expected",
        json!({"op":"multiply","left":field("lines","quantity"),"right":via("customers","budget",&["customer"])}),
    );
    let own = |name: &str| field("review", name);
    l.add_column(
        "variance",
        json!({"op":"subtract","left":field("lines","billed"),"right":json!({"op":"multiply","left":field("lines","quantity"),"right":via("customers","budget",&["customer"])})}),
    );
    let mut expected = measure("expected", "sum", own("expected"));
    expected["hidden"] = json!(true);
    l.group(
        &["currency"],
        vec![
            measure("billed", "sum", own("billed")),
            expected,
            measure("line_variance", "sum", own("variance")),
        ],
    );
    l.output()["computed"] = json!([named(
        "variance",
        json!({"op":"subtract","left":own("billed"),"right":own("expected")})
    )]);
    l
}

#[test]
fn computed_columns_combine_the_totals_of_a_group() {
    let mut l = ledger_with_totals();
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    let aud = row(table, &[("currency", "AUD")]);
    // 1140 was billed, and the known expected amounts add up to 1000. The line
    // without one is missing from the total of the differences altogether.
    assert_eq!(text(&aud["variance"]), "140");
    assert_eq!(text(&aud["line_variance"]), "100");
    assert_eq!(text(&aud["_status"]), "unresolved");
    assert_eq!(
        text(&aud["_reason"]),
        "1 of 2 rows: customer unmatched: no candidate with an equal key; \
         expected skipped 1 null input; line_variance skipped 1 null input"
    );
    let usd = row(table, &[("currency", "USD")]);
    assert_eq!(text(&usd["variance"]), "-100");
    assert_eq!(text(&usd["_status"]), "matched");

    // A hidden measure is not a result column, but it is accounted for.
    assert!(!aud.contains_key("expected"));
    let counts = &report.manifest["counts"]["review"];
    assert_eq!(counts["aggregate_null_inputs"]["expected"], 1);
    assert_eq!(report.evidence[0]["aggregate_inputs"]["expected"], true);
    let schema = iresiphi::validation::output_schema(&l.recipe());
    let columns = schema["review"]["columns"].as_array().unwrap();
    let names: Vec<_> = columns
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "currency",
            "billed",
            "line_variance",
            "variance",
            "_status",
            "_reason"
        ]
    );
    assert_eq!(columns[3]["role"], "computed");
    assert_eq!(columns[3]["type"]["kind"], "decimal");
    let sources: Vec<_> = columns[3]["origins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["field"].as_str().unwrap())
        .collect();
    assert_eq!(sources, ["budget", "billed", "quantity"]);

    // The final filter reads computed columns and hidden measures.
    for name in ["variance", "expected"] {
        l.output()["filter"] =
            json!({"op":"less_equal","left":dec("140"),"right":field("review",name)});
        assert_eq!(static_code(&l.recipe()), "valid");
    }
    l.output()["filter"] =
        json!({"op":"equal","left":dec("140"),"right":field("review","variance")});
    let table = &l.succeeded().tables["review"];
    assert_eq!(table.len(), 1);
    assert_eq!(text(&table[0]["currency"]), "AUD");

    // A null total makes the computed value null.
    l.output()["filter"] = Json::Null;
    l.write(
        "lines",
        "id,customer,currency,month,billed,quantity\nL2,C9,AUD,2026-01,40,2\n",
    );
    let report = l.succeeded();
    assert_eq!(report.tables["review"][0]["variance"], Value::Null);
}

#[test]
fn computed_columns_read_only_the_group_row() {
    let code = |change: &dyn Fn(&mut Json)| {
        let mut l = ledger_with_totals();
        change(l.output());
        static_code(&l.recipe())
    };
    let own = |name: &str| field("review", name);
    let computed = |expr: Json| move |o: &mut Json| o["computed"][0]["expr"] = expr.clone();
    assert_eq!(code(&computed(own("currency"))), "valid");
    assert_eq!(code(&computed(own("_status"))), "valid");
    assert_eq!(code(&computed(field("lines", "billed"))), "GRAIN_VIOLATION");
    // `id` is a line column of the output, with many values for a group.
    assert_eq!(code(&computed(own("id"))), "GRAIN_VIOLATION");
    assert_eq!(
        code(&computed(detail("line_components", "sum", Some("amount")))),
        "GRAIN_VIOLATION"
    );
    assert_eq!(
        code(&computed(
            json!({"op":"add","left":own("billed"),"right":own("currency")})
        )),
        "TYPE_MISMATCH"
    );
    assert_eq!(code(&computed(own("variance"))), "INVALID_GROUPING");
    for taken in ["currency", "billed", "expected", "_status"] {
        assert_eq!(
            code(&|o| o["computed"][0]["name"] = json!(taken)),
            "DUPLICATE_ID"
        );
    }
    assert_eq!(
        code(&|o| {
            o["aggregates"] = json!([]);
            o["group_by"] = json!([]);
        }),
        "INVALID_GROUPING"
    );
}

#[test]
fn recipes_without_computed_columns_keep_their_document() {
    let mut l = ledger();
    l.group(
        &["currency"],
        vec![measure("billed", "sum", field("lines", "billed"))],
    );
    let written = l.recipe().canonical_json().unwrap();
    assert!(!written.contains("computed") && !written.contains("hidden"));
}

/// An aggregate over a calculation on each detail record.
fn detail_of(relationship: &str, function: &str, expr: Json) -> Json {
    json!({"op":"aggregate","relationship":relationship,"function":function,"expr":expr})
}
fn square(source: &str) -> Json {
    json!({"op":"multiply","left":field(source,"amount"),"right":field(source,"amount")})
}

#[test]
fn a_detail_total_may_be_of_a_calculation() {
    let mut l = ledger();
    let squares = detail_of("line_components", "sum", square("components"));
    l.add_column("squares", squares.clone());
    let mut large = squares.clone();
    large["filter"] = json!({"op":"less","left":dec("30"),"right":field("components","amount")});
    l.add_column("large_squares", large);
    l.add_column(
        "largest",
        detail_of("line_components", "max", square("components")),
    );
    l.add_column("plain", detail("line_components", "sum", Some("amount")));
    let doubled = json!({"op":"add","left":field("adjustments","amount"),"right":field("adjustments","amount")});
    l.add_column(
        "doubled",
        detail_of("line_adjustments", "sum", doubled.clone()),
    );
    l.add_column(
        "known",
        detail_of("line_adjustments", "count_non_null", doubled),
    );
    // The same total from an output with one row per component.
    l.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id":"by_line","anchor":"components","group_by":["line"],
        "columns":[named("line",field("components","line")), named("square",square("components"))],
        "aggregates":[measure("squares","sum",field("by_line","square"))],
    }));
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let review = &report.tables["review"];
    let grouped = &report.tables["by_line"];
    for (id, squares) in [("L1", "14"), ("L2", "16"), ("L3", "4300")] {
        assert_eq!(text(&row(review, &[("id", id)])["squares"]), squares);
        assert_eq!(text(&row(grouped, &[("line", id)])["squares"]), squares);
    }
    let l3 = row(review, &[("id", "L3")]);
    assert_eq!(text(&l3["large_squares"]), "2500");
    assert_eq!(text(&l3["largest"]), "2500");
    assert_eq!(text(&l3["plain"]), "110");
    // No detail, and details without an amount, behave as they do for a field.
    let l4 = row(review, &[("id", "L4")]);
    assert_eq!(l4["squares"], Value::Null);
    let l1 = row(review, &[("id", "L1")]);
    assert_eq!(l1["doubled"], Value::Null);
    assert_eq!(text(&l1["known"]), "0");
    assert_eq!(text(&row(review, &[("id", "L2")])["doubled"]), "14");

    let schema = iresiphi::validation::output_schema(&l.recipe());
    let origin = &schema["review"]["columns"][5]["origins"][0];
    assert_eq!(schema["review"]["columns"][5]["name"], "squares");
    assert_eq!(origin["field"], "amount");
    assert_eq!(origin["transition"], "aggregated");

    l.policy.limits.batch_rows = 1;
    for evidence in [
        iresiphi::model::Evidence::Full,
        iresiphi::model::Evidence::Problems,
    ] {
        l.policy.evidence = evidence;
        assert_eq!(l.succeeded().tables, report.tables);
    }

    // A component of two lines has no single line to count for.
    l.doc["relationships"][1]["from_keys"] = json!(["customer"]);
    l.write("components", "id,line,amount\nk1,C1,100\n");
    assert_eq!(failure(&l.run()), "DETAIL_MULTIPLE_PARENTS");
}

#[test]
fn a_detail_calculation_reads_the_detail_record_only() {
    let code = |expr: Json| {
        let mut l = ledger();
        l.doc["features"] = json!([{"id":"budget","expr":via("customers","budget",&["customer"])}]);
        l.add_column("total", expr);
        static_code(&l.recipe())
    };
    let of = |expr: Json| code(detail_of("line_components", "sum", expr));
    assert_eq!(of(square("components")), "valid");
    assert_eq!(of(field("lines", "billed")), "INVALID_PATH");
    assert_eq!(
        of(via("customers", "budget", &["customer"])),
        "INVALID_PATH"
    );
    assert_eq!(of(json!({"op":"feature","id":"budget"})), "INVALID_PATH");
    assert_eq!(
        of(detail("line_adjustments", "sum", Some("amount"))),
        "GRAIN_VIOLATION"
    );
    assert_eq!(of(field("components", "line")), "TYPE_MISMATCH");
    let mut both = detail_of("line_components", "sum", square("components"));
    both["field"] = json!("amount");
    assert_eq!(code(both), "INVALID_RECIPE");
    assert_eq!(
        code(detail_of(
            "line_components",
            "count_records",
            square("components")
        )),
        "INVALID_RECIPE"
    );
    assert_eq!(
        code(detail("line_components", "sum", None)),
        "MISSING_REFERENCE"
    );
    // A document that totals a field is written as before.
    let mut l = ledger();
    l.add_column("total", detail("line_components", "sum", Some("amount")));
    let written = serde_json::to_value(l.recipe()).unwrap();
    let total = &written["outputs"][0]["columns"][5]["expr"];
    assert!(total.get("expr").is_none(), "{total}");
}

#[test]
fn detail_input_predicates_apply_before_reduction() {
    let mut l = ledger();
    let mut large = detail("line_components", "sum", Some("amount"));
    large["filter"] =
        json!({"op":"less_equal","left":dec("30"),"right":field("components","amount")});
    let total = detail("line_components", "sum", Some("amount"));
    l.add_column("all_components", total.clone());
    l.add_column("large_components", large.clone());
    l.add_column("all_again", total);
    large["function"] = json!("count_records");
    l.add_column("large_component_count", large);
    let report = l.succeeded();
    let table = &report.tables["review"];
    let l3 = row(table, &[("id", "L3")]);
    assert_eq!(text(&l3["large_components"]), "110");
    assert_eq!(text(&l3["large_component_count"]), "3");
    let l1 = row(table, &[("id", "L1")]);
    assert_eq!(text(&l1["all_components"]), "6");
    assert_eq!(l1["all_components"], l1["all_again"]);
    assert_eq!(l1["large_components"], Value::Null);
    assert_eq!(text(&l1["large_component_count"]), "0");
    // Detail predicates read the detail record only; line fields need a column.
    let mut wrong = detail("line_components", "sum", Some("amount"));
    wrong["filter"] = json!({"op":"less_equal","left":dec("30"),"right":field("lines","billed")});
    l.add_column("wrong", wrong);
    assert_eq!(static_code(&l.recipe()), "INVALID_PATH");
}

#[test]
fn ungrouped_final_filters_select_lines_by_their_own_columns() {
    let mut l = ledger();
    l.add_column(
        "components",
        detail("line_components", "count_records", None),
    );
    l.output()["filter"] = json!({"op":"less","left":{"op":"literal","value":{"kind":"int64","value":"1"}},"right":field("review","components")});
    let report = l.succeeded();
    let ids: Vec<_> = report.tables["review"]
        .iter()
        .map(|r| text(&r["id"]).to_owned())
        .collect();
    assert_eq!(ids, ["L1", "L3"]);
    assert_eq!(report.manifest["counts"]["review"]["output_rows"], 2);
    assert_eq!(report.manifest["counts"]["review"]["eligible_rows"], 4);
}

// --- Decimal precision and overflow ----------------------------------------------

#[test]
fn decimal_sum_overflow_and_integer_overflow_fail_the_run() {
    let mut l = ledger();
    let nines = format!("{}.00", "9".repeat(36));
    l.write(
        "lines",
        &format!("id,customer,currency,month,billed,quantity\nL1,C1,AUD,2026-01,{nines},1\nL2,C1,AUD,2026-01,{nines},1\n"),
    );
    l.group(
        &["currency"],
        vec![measure("total", "sum", field("lines", "billed"))],
    );
    assert_eq!(failure(&l.run()), "ARITHMETIC_OVERFLOW");
    // A single value at the limit is representable and keeps its scale.
    l.write(
        "lines",
        &format!("id,customer,currency,month,billed,quantity\nL1,C1,AUD,2026-01,{nines},1\n"),
    );
    let report = l.succeeded();
    assert_eq!(text(&report.tables["review"][0]["total"]), nines);

    // Only the total has to fit an int64, whatever the order of the records.
    let sum_of = |values: &[&str], expr: Json| {
        let mut l = ledger();
        l.doc["sources"][0]["projection"]["fields"]["units"] =
            column("units", json!({"kind":"int64"}));
        l.write("lines", &unit_lines(values));
        l.group(&["currency"], vec![measure("total", "sum", expr)]);
        l.run()
    };
    let units = field("lines", "units");
    for (values, total) in [
        ([MAX, "1", "-1"], MAX),
        ([MAX, "-1", "1"], MAX),
        ([MIN, MAX, "1"], "0"),
    ] {
        let report = sum_of(&values, units.clone());
        assert_succeeded(&report);
        assert_eq!(
            report.tables["review"][0]["total"],
            Value::Int64 {
                value: total.into()
            }
        );
    }
    for values in [[MAX, "1"], [MIN, "-1"]] {
        let report = sum_of(&values, units.clone());
        assert_int_overflow(
            &report,
            "output:review/aggregate:total",
            "total: sum of int64 values is outside the int64 range",
        );
    }
    // The way out that the remediation names.
    let report = sum_of(
        &[MAX, "1"],
        json!({"op":"cast","expr":units,"data_type":decimal()}),
    );
    assert_succeeded(&report);
    assert_eq!(
        report.tables["review"][0]["total"],
        Value::Decimal {
            value: "9223372036854775808".into()
        }
    );
}

fn assert_succeeded(report: &RunReport) {
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{:?}",
        report.diagnostics
    );
}

const MAX: &str = "9223372036854775807";
const MIN: &str = "-9223372036854775808";

/// Invoice lines L1, L2 and so on, of one currency, with these `units`.
fn unit_lines(units: &[&str]) -> String {
    let mut content = "id,customer,currency,month,billed,quantity,units\n".to_owned();
    for (index, units) in units.iter().enumerate() {
        content += &format!("L{},C1,AUD,2026-01,1,1,{units}\n", index + 1);
    }
    content
}

fn assert_int_overflow(report: &RunReport, subject: &str, message: &str) {
    assert_eq!(failure(report), "ARITHMETIC_OVERFLOW");
    let diagnostic = &report.diagnostics[0];
    assert_eq!(diagnostic.phase, Phase::Aggregate);
    assert_eq!(diagnostic.check.as_deref(), Some("data.types"));
    assert_eq!(diagnostic.subject.as_deref(), Some(subject));
    assert_eq!(diagnostic.message, message);
    assert_eq!(
        diagnostic.remediation.as_deref(),
        Some(
            "The exact total does not fit a 64-bit integer (-9223372036854775808 to 9223372036854775807). Cast the input to decimal before summing it, which allows 38 digits, or group more finely."
        )
    );
    assert_eq!(diagnostic.loosens, None);
}

#[test]
fn a_manifest_total_of_integers_has_no_int64_limit() {
    let mut l = ledger();
    l.doc["sources"][0]["projection"]["fields"]["units"] = column("units", json!({"kind":"int64"}));
    l.write("lines", &unit_lines(&[MAX, "1"]));
    l.add_column("units", field("lines", "units"));
    let report = l.succeeded();
    let totals = &report.manifest["totals"]["by_output"]["review"]["columns"];
    assert_eq!(totals["units"]["population"], "9223372036854775808");
}

#[test]
fn a_detail_total_of_integers_must_fit_only_at_the_end() {
    let run = |amounts: &[&str]| {
        let mut l = ledger();
        l.doc["sources"][2]["projection"]["fields"]["amount"] =
            column("amount", json!({"kind":"int64"}));
        let mut content = "id,line,amount\n".to_owned();
        for (index, amount) in amounts.iter().enumerate() {
            content += &format!("k{index},L1,{amount}\n");
        }
        l.write("components", &content);
        l.add_column("t", detail("line_components", "sum", Some("amount")));
        l.run()
    };
    let report = run(&[MAX, "1", "-1"]);
    assert_succeeded(&report);
    assert_eq!(
        text(&row(&report.tables["review"], &[("id", "L1")])["t"]),
        MAX
    );
    assert_int_overflow(
        &run(&[MAX, "1"]),
        "output:review/column:t",
        "sum of int64 values is outside the int64 range (lines record 2)",
    );
}

#[test]
fn detail_and_grouped_sums_combine_directly_without_narrowing_casts() {
    let mut l = ledger();
    let total = detail("line_components", "sum", Some("amount"));
    l.add_column(
        "gross",
        json!({"op":"add","left":total,"right":field("lines","billed")}),
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    assert_eq!(
        text(&row(&report.tables["review"], &[("id", "L1")])["gross"]),
        "16"
    );

    // Grouped measures also combine directly in final predicates without casts.
    let mut l = ledger();
    l.group(
        &["currency"],
        vec![measure("total", "sum", field("lines", "billed"))],
    );
    l.output()["filter"] = json!({"op":"less","left":dec("100"),"right":{"op":"add","left":field("review","total"),"right":dec("1")}});
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    assert_eq!(report.tables["review"].len(), 1);
}

// --- Broadcast -------------------------------------------------------------------

#[test]
fn broadcast_context_cannot_be_reaggregated_at_recipient_grain() {
    let mut l = ledger();
    let budget = via("customers", "budget", &["customer"]);
    // As context on each line, a validated to-one broadcast is allowed.
    l.add_column("budget", budget.clone());
    let report = l.succeeded();
    assert_eq!(
        text(&row(&report.tables["review"], &[("id", "L1")])["budget"]),
        "1000"
    );

    // A customer budget repeated on lines is not one budget per line.
    for (function, expr) in [
        ("sum", budget.clone()),
        ("sum", field("review", "budget")),
        (
            "sum",
            json!({"op":"add","left":field("lines","billed"),"right":budget.clone()}),
        ),
        (
            "sum",
            json!({"op":"coalesce","values":[budget.clone(),dec("0")]}),
        ),
        ("min", budget.clone()),
        ("max", budget.clone()),
    ] {
        l.group(
            &["currency"],
            vec![measure("wrong", function, expr.clone())],
        );
        assert_eq!(
            static_code(&l.recipe()),
            "GRAIN_VIOLATION",
            "{function} {expr}"
        );
        assert_eq!(failure(&l.run()), "GRAIN_VIOLATION");
    }
    // A recipient-owned measure scaled by broadcast context is owned by the line.
    l.group(
        &["currency"],
        vec![
            measure(
                "scaled",
                "sum",
                json!({"op":"multiply","left":field("lines","quantity"),"right":budget.clone()}),
            ),
            measure("lines_with_budget", "count_non_null", budget),
        ],
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let aud = row(&report.tables["review"], &[("currency", "AUD")]);
    assert_eq!(text(&aud["scaled"]), "3500");
    assert_eq!(text(&aud["lines_with_budget"]), "3");

    // A per-line aggregate over a to-one lookup would reduce its candidates.
    let mut l = ledger();
    l.add_column("budgets", detail("customer", "sum", Some("budget")));
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");
}

#[test]
fn named_context_reduction_requires_equal_values_in_every_group() {
    let mut l = ledger();
    let budget = via("customers", "budget", &["customer"]);
    let mut context = measure("budget", "max", budget.clone());
    context["context"] = json!(true);
    l.group(
        &["customer", "currency"],
        vec![
            context.clone(),
            measure("billed_sum", "sum", field("lines", "billed")),
        ],
    );
    assert_eq!(static_code(&l.recipe()), "valid");
    let report = l.succeeded();
    let table = &report.tables["review"];
    assert_eq!(table.len(), 3);
    let c1 = row(table, &[("customer", "C1"), ("currency", "AUD")]);
    assert_eq!(text(&c1["budget"]), "1000");
    assert_eq!(text(&c1["billed_sum"]), "20");
    assert_eq!(
        text(&row(table, &[("customer", "C2"), ("currency", "USD")])["budget"]),
        "500"
    );

    // Grouped by currency alone, AUD mixes two customers' budgets: not one context.
    l.group(&["currency"], vec![context.clone()]);
    let report = l.run();
    assert_eq!(failure(&report), "CONTEXT_NOT_CONSTANT");
    let diagnostic = &report.diagnostics[0];
    assert_eq!(
        diagnostic.subject.as_deref(),
        Some("output:review/aggregate:budget")
    );
    assert_eq!(diagnostic.affected_count, Some(3));
    assert!(diagnostic.values.is_none(), "values are omitted by default");

    // A context reduction names min or max only.
    let mut summed = context;
    summed["function"] = json!("sum");
    l.group(&["customer", "currency"], vec![summed]);
    assert_eq!(static_code(&l.recipe()), "UNSUPPORTED_OPERATION");
}

/// One group with a line for each of `budgets`, reduced to the budget its customers share.
fn one_context(budgets: impl IntoIterator<Item = String>) -> Ledger {
    let mut l = ledger();
    let mut lines = String::from("id,customer,currency,month,billed,quantity\n");
    let mut customers = String::from("id,budget\n");
    for (i, budget) in budgets.into_iter().enumerate() {
        lines.push_str(&format!("L{i},C{i},AUD,2026-01,1,1\n"));
        customers.push_str(&format!("C{i},{budget}\n"));
    }
    l.write("lines", &lines);
    l.write("customers", &customers);
    l.doc["sources"][1]["projection"]["fields"]["budget"]["nullable"] = json!(true);
    let mut context = measure("budget", "max", via("customers", "budget", &["customer"]));
    context["context"] = json!(true);
    l.group(&["currency"], vec![context]);
    l
}

#[test]
fn context_values_that_are_equal_are_one_value_however_they_are_written() {
    let shared = |budgets: &[&str], kind: &str| {
        let mut l = one_context(budgets.iter().map(|b| b.to_string()));
        l.doc["sources"][1]["projection"]["fields"]["budget"]["data_type"] = json!({"kind":kind});
        let report = l.succeeded();
        let table = &report.tables["review"];
        assert_eq!(table.len(), 1);
        let aud = row(table, &[("currency", "AUD")]);
        let budget = serde_json::to_value(&aud["budget"]).unwrap()["value"].clone();
        (budget, aud["_status"].clone())
    };
    let (budget, status) = shared(&["10.5", "10.50", "10.500"], "decimal");
    assert_eq!(budget, "10.5");
    assert_eq!(text(&status), "matched");
    assert_eq!(shared(&["5", "", "5"], "decimal").0, "5");
    let instants = ["2026-01-01T10:00:00+10:00", "2026-01-01T00:00:00Z"];
    assert_eq!(shared(&instants, "timestamp").0, "2026-01-01T00:00:00Z");
}

#[test]
fn a_large_group_reports_exactly_how_many_context_values_it_has() {
    let mut l = one_context((0..20_000).map(|i| i.to_string()));
    l.policy.diagnostic_values = true;
    let report = l.run();
    assert_eq!(failure(&report), "CONTEXT_NOT_CONSTANT");
    let diagnostic = &report.diagnostics[0];
    assert_eq!(
        diagnostic.message,
        "context reduction budget of output review found 20000 different values in one group of 20000 lines; broadcast context is not additive and has no single value here"
    );
    assert_eq!(diagnostic.affected_count, Some(20_000));
    // The first different values, in the order of the lines.
    let first: Vec<Json> = (0..20).map(|i| json!(i.to_string())).collect();
    assert_eq!(json!(diagnostic.values), json!(first));

    // Two spellings of a value count once, and only the lines are counted twice.
    let budgets = (0..60).map(|i| format!("{}{}", i / 2, if i % 2 == 0 { "" } else { ".0" }));
    let mut l = one_context(budgets);
    l.policy.diagnostic_values = true;
    let report = l.run();
    let diagnostic = &report.diagnostics[0];
    assert!(
        diagnostic
            .message
            .contains("found 30 different values in one group of 60 lines"),
        "{}",
        diagnostic.message
    );
    assert_eq!(json!(diagnostic.values), json!(first));
}

#[test]
fn nested_component_scalars_stay_invalid_without_explicit_aggregation() {
    let component = via("components", "amount", &["line_components"]);
    let mut l = ledger();
    l.add_column("component", component.clone());
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");

    let mut l = ledger();
    l.group(&["currency"], vec![measure("c", "sum", component.clone())]);
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");

    let mut l = ledger();
    let mut filtered = measure("c", "sum", field("lines", "billed"));
    filtered["filter"] = json!({"op":"is_null","expr":component.clone()});
    l.group(&["currency"], vec![filtered]);
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");

    let mut l = ledger();
    l.output()["filter"] = json!({"op":"is_null","expr":component});
    assert_eq!(static_code(&l.recipe()), "GRAIN_VIOLATION");
}

#[test]
fn duplicate_detail_identity_fails_instead_of_deduplicating_amounts() {
    let l = ledger();
    l.write("components", "id,line,amount\nk1,L1,1\nk1,L1,1\n");
    let report = l.run();
    assert_eq!(failure(&report), "DUPLICATE_IDENTITY");
    assert_eq!(
        report.diagnostics[0].subject.as_deref(),
        Some("source:components")
    );
}

// --- Explain and schema ----------------------------------------------------------

#[test]
fn explain_and_output_schema_expose_grain_transitions_and_measure_origins() {
    let mut l = ledger();
    l.add_column("budget", via("customers", "budget", &["customer"]));
    let explained = explain(&l.recipe());
    let node = |explained: &Json, id: &str| {
        explained["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .unwrap_or_else(|| panic!("{id}"))
            .clone()
    };
    // A broadcast column names the to-one path and the grain it originates at.
    let budget = node(&explained, "output:review/column:budget");
    let origin = &budget["measure_origins"][0];
    assert_eq!(origin["source"], "source:customers");
    assert_eq!(origin["path"], json!(["customer"]));
    assert_eq!(origin["origin_grain"], json!(["id"]));
    assert_eq!(origin["transition"], "broadcast");
    assert!(
        budget["grain_transitions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["operation"] == "broadcast"
                && t["from"] == "source:customers"
                && t["to"] == "source:lines"),
        "{budget}"
    );
    let schema = &explained["output_schema"]["review"];
    let budget_column = schema["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "budget")
        .unwrap();
    assert_eq!(budget_column["ownership"], "broadcast");
    assert_eq!(budget_column["origins"][0]["origin_grain"], json!(["id"]));
    assert_eq!(
        node(&explained, "output:review/column:billed")["measure_origins"][0]["transition"],
        "owned"
    );

    // Grouped: grain, stage order, measure origins and aggregate input predicates.
    let billed = field("lines", "billed");
    let mut large = measure("large", "sum", billed.clone());
    large["filter"] = json!({"op":"less_equal","left":dec("50"),"right":billed.clone()});
    l.group(&["currency"], vec![measure("total", "sum", billed), large]);
    l.output()["filter"] = json!({"op":"less","left":dec("100"),"right":field("review","total")});
    let explained = explain(&l.recipe());
    assert_eq!(
        explained["validation"]["valid"], true,
        "{}",
        explained["validation"]
    );
    let output = node(&explained, "output:review");
    assert_eq!(output["grain"], json!(["currency"]));
    assert_eq!(output["anchor_grain"], json!(["id"]));
    let filter = node(&explained, "output:review/filter");
    assert_eq!(filter["applies"], "after_grouping");
    let aggregate = node(&explained, "output:review/aggregate:large");
    assert_eq!(aggregate["input_filter"]["applies"], "before_grouping");
    assert_eq!(
        aggregate["measure_origins"][0]["origin_grain"],
        json!(["id"])
    );
    let schema = &explained["output_schema"]["review"];
    assert_eq!(schema["grain"], json!(["currency"]));
    let names: Vec<_> = schema["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["currency", "total", "large", "_status", "_reason"]);
    let total = &schema["columns"][1];
    assert_eq!(total["type"], decimal());
    assert_eq!(total["role"], "aggregate");
    assert_eq!(total["function"], "sum");
    assert_eq!(total["origins"][0]["source"], "source:lines");
    assert_eq!(total["origins"][0]["origin_grain"], json!(["id"]));
    // Unpublished line columns are inputs, not output columns.
    assert!(
        schema["line_inputs"]
            .as_array()
            .unwrap()
            .contains(&json!("budget"))
    );
    // Runs carry the same schema in their manifest.
    let report = l.succeeded();
    assert_eq!(report.manifest["output_schema"]["review"], *schema);
}

// --- Invoice comparison summary --------------------------------------------------

#[test]
fn comparison_summary_selects_resolved_lines_explicitly_and_never_claims_completeness() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, bindings, policy) = invoice::fixture(root.path());
    for id in ["a", "b"] {
        let summary = format!("{id}_summary");
        let out = |name: &str| field(&summary, name);
        let resolved = json!({"op":"equal","left":out("_status"),"right":text_literal("matched")});
        let unresolved = json!({"op":"not","expr":resolved.clone()});
        let filtered = |name: &str, function: &str, expr: Json, filter: &Json| {
            let mut m = measure(name, function, expr);
            m["filter"] = filter.clone();
            m
        };
        let rate = format!("{id}_rate");
        let expected = json!({"op":"quantize","expr":{"op":"multiply","left":field(id,"quantity"),"right":via("rates","rate",&[rate.as_str()])},"scale":2,"rounding":"half_even"});
        let output = json!({
            "id":summary,"anchor":id,
            "columns":[
                named("currency",field(id,"currency")),
                named("billed",field(id,"billed")),
                named("expected",expected.clone()),
                named("variance",json!({"op":"subtract","left":field(id,"billed"),"right":expected})),
                named("components",detail(&format!("{id}_components"),"sum",Some("amount"))),
            ],
            "group_by":["currency"],
            "aggregates":[
                measure("lines","count_records",out("billed")),
                filtered("resolved_lines","count_records",out("billed"),&resolved),
                filtered("unresolved_lines","count_records",out("billed"),&unresolved),
                measure("billed_total","sum",out("billed")),
                filtered("billed_comparable","sum",out("billed"),&resolved),
                filtered("expected_comparable","sum",out("expected"),&resolved),
                filtered("variance_comparable","sum",out("variance"),&resolved),
                filtered("billed_unresolved","sum",out("billed"),&unresolved),
                measure("expected_ignoring_nulls","sum",out("expected")),
                measure("component_total","sum",out("components")),
            ],
        });
        recipe.outputs.push(serde_json::from_value(output).unwrap());
    }
    assert_eq!(static_code(&recipe), "valid");
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let a = &report.tables["a_summary"][0];
    let b = &report.tables["b_summary"][0];
    let sum_num = |name: &str| -> i64 {
        [a, b]
            .iter()
            .map(|r| match &r[name] {
                Value::Null => 0,
                v => text(v).replace('.', "").parse::<i64>().unwrap(),
            })
            .sum()
    };
    assert_eq!(sum_num("billed_total"), 180);
    assert_eq!(sum_num("billed_comparable"), 160);
    assert_eq!(sum_num("expected_comparable"), 14500);
    assert_eq!(sum_num("variance_comparable"), 1500);
    assert_eq!(sum_num("billed_unresolved"), 20);
    assert_eq!(sum_num("lines"), 3);
    assert_eq!(sum_num("resolved_lines"), 2);
    assert_eq!(sum_num("unresolved_lines"), 1);
    assert_eq!(text(&a["billed_comparable"]), "110");
    assert_eq!(text(&b["variance_comparable"]), "5.00");
    // A sum that skipped the unresolved line's null expected value is never labelled
    // complete: its group carries the unresolved status.
    assert_eq!(text(&a["expected_ignoring_nulls"]), "100.00");
    assert_eq!(text(&a["_status"]), "unresolved");
    assert_eq!(
        text(&a["_reason"]),
        "1 of 2 rows: a_rate unmatched: requires a_mapping (a_mapping unmatched: no candidate with an equal key); \
         expected_ignoring_nulls skipped 1 null input; component_total skipped 1 null input"
    );
    assert_eq!(text(&b["_status"]), "matched");
    assert_eq!(b["_reason"], Value::Null);
    assert_eq!(b["billed_unresolved"], Value::Null);
    // Observed component totals are their own measure, unrelated to billed.
    assert_eq!(text(&a["component_total"]), "6");
    assert_eq!(text(&b["component_total"]), "4");
    // The run-level summary is unchanged by the extra grouped outputs: lines are
    // counted once, not once per output that reads them.
    let manifest = &report.manifest;
    assert_eq!(manifest["reconciliation"]["status"], "partial");
    assert_eq!(manifest["resolved_rows"], 2);
    assert_eq!(manifest["unresolved_rows"], 1);
    let combined = &manifest["totals"]["combined"];
    assert_eq!(combined["columns"]["billed"]["population"], "180");
    assert_eq!(combined["columns"]["billed"]["comparable"], "160");
    assert_eq!(combined["columns"]["expected"]["population"], Json::Null);
    let counts = &manifest["counts"]["a_summary"];
    assert_eq!(counts["eligible_rows"], 2);
    assert_eq!(counts["resolved_rows"], 1);
    assert_eq!(counts["unresolved_rows"], 1);
    assert_eq!(counts["output_rows"], 1);
    // Line evidence names the group each line contributed to.
    let evidence: Vec<_> = report
        .evidence
        .iter()
        .filter(|e| e["output"] == "a_summary")
        .collect();
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0]["group"]["currency"], "AUD");
    assert_eq!(
        evidence
            .iter()
            .filter(|e| e["aggregate_inputs"]["billed_comparable"] == true)
            .count(),
        1
    );
}

#[test]
fn decimal_sum_keeps_wide_intermediates_until_opposite_terms_cancel() {
    let mut l = ledger();
    let amount = "9".repeat(38);
    let lines = format!(
        "id,customer,currency,month,billed,quantity
L1,C1,AUD,2026-01,{amount},1
L2,C1,AUD,2026-01,{amount},1
L3,C1,AUD,2026-01,-{amount},1
L4,C1,AUD,2026-01,-{amount},1
L5,C1,AUD,2026-01,0.001,1
"
    );
    l.write("lines", &lines);
    l.group(
        &["currency"],
        vec![measure("total", "sum", field("lines", "billed"))],
    );
    let report = l.succeeded();
    assert_eq!(text(&report.tables["review"][0]["total"]), "0.001");
}

#[test]
fn order_statistics_interpolate_exactly_at_detail_and_group_grain() {
    let mut detail_fixture = ledger();
    detail_fixture.write(
        "components",
        "id,line,amount\nk1,L1,1.01\nk2,L1,2.02\nk3,L1,\\N\nk4,L3,\\N\n",
    );
    let mut median = detail("line_components", "median", Some("amount"));
    median["order_statistic"] = json!({"interpolation":"linear","scale":2,"rounding":"half_even"});
    let mut upper = detail("line_components", "percentile", Some("amount"));
    upper["order_statistic"] = json!({
        "fraction": dec("0.1")["value"],
        "interpolation":"higher","scale":2,"rounding":"half_even"
    });
    detail_fixture.add_column("median", median);
    detail_fixture.add_column("upper", upper);
    let report = detail_fixture.succeeded();
    let rows = &report.tables["review"];
    let first = row(rows, &[("id", "L1")]);
    assert_eq!(text(&first["median"]), "1.52");
    assert_eq!(text(&first["upper"]), "2.02");
    assert_eq!(row(rows, &[("id", "L3")])["median"], Value::Null);

    let mut group_fixture = ledger();
    let mut percentile = measure("p75", "percentile", field("lines", "billed"));
    percentile["order_statistic"] = json!({
        "fraction":{"kind":"decimal","value":"0.75"},
        "interpolation":"linear","scale":2,"rounding":"half_even"
    });
    group_fixture.group(&["currency"], vec![percentile]);
    let report = group_fixture.succeeded();
    assert_eq!(
        text(&row(&report.tables["review"], &[("currency", "AUD")])["p75"]),
        "60.00"
    );
}

#[test]
fn windows_order_partitions_without_reordering_outputs_or_allowing_resums() {
    let mut f = ledger();
    f.output()["columns"] = json!([
        {"name":"id","expr":field("lines","id")},
        {"name":"currency","expr":field("lines","currency")},
        {"name":"amount","expr":field("lines","billed")}
    ]);
    let names = ["id", "currency", "amount"];
    let window = |name: &str, function: &str, value: Option<&str>| {
        let mut declared = json!({
            "name":name, "function":function, "partition_by":["currency"],
            "order_by":[{"field":"amount"}]
        });
        if let Some(value) = value {
            declared["value"] = json!(value);
        }
        declared
    };
    f.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id":"ranked","anchor":"review","columns":names.map(|name| json!({"name":name,"expr":field("review",name)})),
        "windows":[
            window("row_number", "row_number", None), window("rank", "rank", None),
            window("dense_rank", "dense_rank", None), window("lagged", "lag", Some("amount")),
            window("lead", "lead", Some("amount")), window("sum", "running_sum", Some("amount")),
            window("min", "running_min", Some("amount")), window("max", "running_max", Some("amount")),
            window("count", "running_count", None)
        ]
    }));
    let report = f.succeeded();
    let input = &report.tables["review"];
    let ranked = &report.tables["ranked"];
    assert_eq!(
        input
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>(),
        ranked
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>()
    );
    let aud: Vec<_> = ranked
        .iter()
        .filter(|row| text(&row["currency"]) == "AUD")
        .collect();
    let top = aud
        .iter()
        .find(|row| text(&row["amount"]) == "110")
        .unwrap();
    assert_eq!(text(&top["row_number"]), "3");
    assert_eq!(text(&top["rank"]), "3");
    assert_eq!(text(&top["dense_rank"]), "2");
    assert_eq!(text(&top["lagged"]), "10");
    assert_eq!(top["lead"], Value::Null);
    assert_eq!(text(&top["sum"]), "130");
    assert_eq!(text(&top["min"]), "10");
    assert_eq!(text(&top["max"]), "110");
    assert_eq!(text(&top["count"]), "3");
    f.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id":"bad","anchor":"ranked","columns":[],
        "aggregates":[{"name":"wrong","function":"sum","expr":field("ranked","sum")}]
    }));
    assert_eq!(static_code(&f.recipe()), "GRAIN_VIOLATION");
    f.doc["outputs"].as_array_mut().unwrap().last_mut().unwrap()["aggregates"][0]["per_line"] =
        json!(true);
    assert_eq!(static_code(&f.recipe()), "GRAIN_VIOLATION");
}

#[test]
fn a_running_sum_of_integers_must_fit_at_every_row() {
    let run = |units: &[&str]| {
        let mut l = ledger();
        l.doc["sources"][0]["projection"]["fields"]["units"] =
            json!({"path":"units","data_type":{"kind":"int64"},"nullable":true});
        l.write("lines", &unit_lines(units));
        l.add_column("units", field("lines", "units"));
        l.doc["outputs"].as_array_mut().unwrap().push(json!({
            "id":"ranked","anchor":"review",
            "columns":[named("id",field("review","id")),named("units",field("review","units"))],
            "windows":[{"name":"so_far","function":"running_sum","value":"units",
                "partition_by":[],"order_by":[{"field":"id"}]}]
        }));
        l.run()
    };
    // Every row's total is a result, so a later record cannot bring one back in range.
    assert_int_overflow(
        &run(&[MAX, "1", "-1"]),
        "output:ranked/window:so_far",
        "so_far: running sum of int64 values is outside the int64 range",
    );
    // A null adds nothing: the total before the first value is null.
    let report = run(&["\\N", MAX, "-1", "\\N", "1"]);
    assert_succeeded(&report);
    let totals: Vec<_> = report.tables["ranked"]
        .iter()
        .map(|row| row["so_far"].clone())
        .collect();
    let int = |value: &str| Value::Int64 {
        value: value.into(),
    };
    let less = int("9223372036854775806");
    assert_eq!(
        totals,
        [Value::Null, int(MAX), less.clone(), less, int(MAX)]
    );
}

const BANDS: &str = "id,currency,lower,upper,rate\na,AUD,0,20,2\nb,AUD,20,\\N,3\nc,USD,0,\\N,1.5\n";

/// A ledger that charges each line under the bands of its currency, which lines share.
fn ledger_with_bands() -> Ledger {
    let mut f = ledger();
    let path = f._root.path().join("bands.csv");
    std::fs::write(&path, BANDS).unwrap();
    f.bindings.insert(
        "bands".into(),
        Binding {
            adapter: Adapter::Csv,
            path: path.into(),
            settings: Default::default(),
        },
    );
    f.doc["sources"].as_array_mut().unwrap().push(json!({
        "id":"bands","identity":["id"],"grain":["id"],"projection":{"fields":{
            "id":{"path":"id","data_type":{"kind":"string"}},
            "currency":{"path":"currency","data_type":{"kind":"string"}},
            "lower":{"path":"lower","data_type":{"kind":"decimal"}},
            "upper":{"path":"upper","data_type":{"kind":"decimal"},"nullable":true},
            "rate":{"path":"rate","data_type":{"kind":"decimal"}}
        }}
    }));
    f.doc["relationships"].as_array_mut().unwrap().push(json!({
        "id":"tier_bands","from":"lines","to":"bands","from_keys":["currency"],
        "to_keys":["currency"],"cardinality":"one_to_many"
    }));
    f.output()["graduated"] = json!([{
        "name":"charge","quantity":"billed","relationship":"tier_bands","lower":"lower",
        "upper":"upper","rate":"rate","bounds":"half_open","scale":2,"rounding":"half_even"
    }]);
    f
}

fn shared_detail_warnings(report: &RunReport) -> usize {
    let warnings = report.diagnostics.iter();
    warnings
        .filter(|d| d.code == "DETAIL_MULTIPLE_PARENTS" && d.severity.as_str() == "warning")
        .count()
}

#[test]
fn graduated_charges_allow_shared_schedules_and_quarantine_a_gap() {
    let f = ledger_with_bands();
    let report = f.succeeded();
    assert_eq!(shared_detail_warnings(&report), 0);
    let rows = &report.tables["review"];
    let high = rows
        .iter()
        .find(|row| text(&row["billed"]) == "110")
        .unwrap();
    assert_eq!(text(&high["charge"]), "310.00");
    assert!(report.evidence.iter().any(|evidence| {
        evidence["tiers"]["charge"]["charged"] == "310.00"
            && evidence["tiers"]["charge"]["bands"]
                .as_array()
                .is_some_and(|bands| bands.len() == 2)
    }));
    f.write("bands", &BANDS.replace("b,AUD,20", "b,AUD,21"));
    let report = f.succeeded();
    let high = report.tables["review"]
        .iter()
        .find(|row| text(&row["billed"]) == "110")
        .unwrap();
    assert_eq!(high["charge"], Value::Null);
    assert_eq!(text(&high["_status"]), "unmatched");
}

/// Only a graduated charge reads shared bands as they are meant to be read. A total of
/// them counts a band twice, and a row for each band has no one line it belongs to.
#[test]
fn bands_that_are_read_as_details_too_still_warn_that_they_are_shared() {
    let mut total = detail("tier_bands", "sum", Some("rate"));
    let mut totalled = ledger_with_bands();
    totalled.add_column("rates", total.clone());
    let report = totalled.run();
    assert_eq!(failure(&report), "DETAIL_MULTIPLE_PARENTS");

    // A total that leaves out the shared bands can be made, with a warning, wherever it is.
    total["filter"] = json!({"op":"less","left":field("bands", "rate"),"right":dec("0")});
    let mut filtered = ledger_with_bands();
    filtered.add_column("rates", total.clone());
    assert_eq!(shared_detail_warnings(&filtered.succeeded()), 1);
    let mut in_feature = ledger_with_bands();
    in_feature.doc["features"] = json!([{"id": "rates", "expr": total}]);
    in_feature.add_column("rates", json!({"op": "feature", "id": "rates"}));
    assert_eq!(shared_detail_warnings(&in_feature.succeeded()), 1);

    let mut listed = ledger_with_bands();
    listed.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "bands_used", "anchor": "bands", "detail": true,
        "columns": [named("id", field("bands", "id"))]
    }));
    let report = listed.succeeded();
    assert_eq!(shared_detail_warnings(&report), 1);
    let shared = row(&report.tables["bands_used"], &[("id", "a")]);
    assert_eq!(text(&shared["_status"]), "ambiguous");

    // A lookup that leads to the same bands gives a shared one to several lines.
    let mut looked_up = ledger_with_bands();
    let lookup = json!({
        "id": "band", "from": "lines", "to": "bands", "from_keys": ["currency"],
        "to_keys": ["currency"], "cardinality": "many_to_one",
        "range_keys": [{"value": "billed", "lower": "lower", "upper": "upper", "bounds": "half_open"}]
    });
    let relationships = looked_up.doc["relationships"].as_array_mut().unwrap();
    relationships.push(lookup);
    let rate = json!({"op": "field", "source": "bands", "field": "rate", "path": ["band"]});
    // Neither it nor a feature that reads it counts while no output needs them.
    looked_up.doc["features"] = json!([{"id": "unused", "expr": rate}]);
    assert_eq!(shared_detail_warnings(&looked_up.succeeded()), 0);
    looked_up.doc["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "looked_up", "anchor": "lines",
            "columns": [named("id", field("lines", "id")), named("rate", rate)]
        }));
    assert_eq!(shared_detail_warnings(&looked_up.succeeded()), 1);

    // So does one that leads to a population of the bands.
    looked_up.doc["required_capabilities"] = json!(["population"]);
    looked_up.doc["populations"] = json!([{"id": "monthly_bands", "recipients": "bands",
        "period": {"field": "valid", "calendar": "month", "values": ["2026-01"]}}]);
    let relationships = looked_up.doc["relationships"].as_array_mut().unwrap();
    let band = relationships.last_mut().unwrap();
    band["to"] = json!("monthly_bands");
    band["from_keys"] = json!(["currency", "month"]);
    band["to_keys"] = json!(["currency", "valid"]);
    looked_up.doc["features"] = json!([]);
    let outputs = looked_up.doc["outputs"].as_array_mut().unwrap();
    outputs.last_mut().unwrap()["columns"][1]["expr"]["source"] = json!("monthly_bands");
    assert_eq!(shared_detail_warnings(&looked_up.succeeded()), 1);
}

#[test]
fn a_context_that_differs_names_the_records_of_the_lines_that_gave_it() {
    let mut l = one_context((0..5000).map(|i| (i / 40).to_string()));
    let not_line = |id: &str| {
        json!({"op":"not","expr":{"op":"equal","left":field("lines", "id"),
            "right":{"op":"literal","value":{"kind":"string","value":id}}}})
    };
    // Neither the ineligible lines nor those the filter leaves out are named, and the
    // others keep the position they have in the file.
    l.doc["outputs"][0]["eligibility"] = not_line("L1");
    l.doc["outputs"][0]["aggregates"][0]["filter"] = not_line("L3");
    for batch_rows in [7, 4096] {
        l.policy.limits.batch_rows = batch_rows;
        let report = l.run();
        assert_eq!(failure(&report), "CONTEXT_NOT_CONSTANT");
        let diagnostic = &report.diagnostics[0];
        assert_eq!(diagnostic.affected_count, Some(4998));
        assert!(diagnostic.samples_truncated);
        let named: Vec<_> = diagnostic
            .samples
            .iter()
            .map(|r| (r.source.to_string(), r.location.clone()))
            .collect();
        assert_eq!(named.len(), 20);
        let expected: Vec<_> = (0..)
            .filter(|i| ![1, 3].contains(i))
            .take(named.len())
            .map(|i| ("lines".to_string(), format!("record:{}", i + 2)))
            .collect();
        assert_eq!(named, expected);
    }
}
