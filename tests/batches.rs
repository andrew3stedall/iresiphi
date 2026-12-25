//! What a run gives does not depend on how many lines it calculates at a time, on where a
//! source is queried or on how many files a source has. Also where a run may write its
//! temporary files.
#[path = "support/customer_month.rs"]
mod customer_month;
#[path = "support/invoice.rs"]
mod invoice;
#[path = "support/workbook.rs"]
mod workbook_support;
use customer_month::{equal, field, named, not, text as string_literal};
use iresiphi::{ExecutionContext, Pipeline, RunReport, model::*, validation::DataChecks};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

/// Files of a bundle other than its manifest, which holds timings and run IDs.
fn bundle_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != "manifest.json")
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// Everything a run reports other than timings, run IDs and source reads.
fn same_results(report: &RunReport, expected: &RunReport) {
    assert_eq!(report.status, expected.status);
    assert_eq!(report.tables, expected.tables);
    assert_eq!(report.evidence, expected.evidence);
    assert_eq!(report.candidate_evidence, expected.candidate_evidence);
    assert_eq!(report.detail_evidence, expected.detail_evidence);
    assert_eq!(
        serde_json::to_value(&report.diagnostics).unwrap(),
        serde_json::to_value(&expected.diagnostics).unwrap()
    );
    for key in [
        "counts",
        "totals",
        "evidence",
        "resolved_rows",
        "unresolved_rows",
        "retained_result_bytes",
        "check_results",
    ] {
        assert_eq!(report.manifest[key], expected.manifest[key], "{key}");
    }
}

/// A run gives the same tables, evidence and diagnostics whatever the batch size, in
/// memory and as a bundle, and the bundle holds the tables of the run in memory.
#[test]
fn results_do_not_depend_on_the_batch_size() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = invoice::fixture(root.path());
    let context = ExecutionContext::default();
    let cancel = AtomicBool::new(false);
    for evidence in [policy.evidence, Evidence::default()] {
        policy.evidence = evidence;
        let mut expected = None;
        for batch_rows in [8192, 2, 1] {
            policy.limits.batch_rows = batch_rows;
            let report = if batch_rows == 1 {
                Pipeline::new(recipe.clone(), bindings.clone(), policy.clone())
                    .collect(&context, &cancel)
            } else {
                context.run(&recipe, &bindings, &policy, &cancel)
            };
            assert_ne!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
            let destination = root.path().join(format!("{evidence:?}-{batch_rows}"));
            let bundle = context.run_bundle(&recipe, &bindings, &policy, &destination, &cancel);
            assert_ne!(bundle.status.as_str(), "failed", "{:?}", bundle.diagnostics);
            let files = bundle_files(&destination);
            let Some((whole, whole_files)) = &expected else {
                let tables = iresiphi::sink::read_bundle(&destination).unwrap();
                for output in ["a_review", "b_review"] {
                    assert_eq!(tables[output], report.tables[output], "{output}");
                }
                expected = Some((report, files));
                continue;
            };
            same_results(&report, whole);
            assert_eq!(files, *whole_files, "{batch_rows}");
        }
    }
}

/// Eight anchor lines, each matching one target record that carries a wide
/// field only an output column reads. Another source looks up the lines.
fn wide_target() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<_> = (0..8).map(|i| json!({"id": i.to_string()})).collect();
    let notes: Vec<_> = (0..8)
        .map(|i| json!({"id": i.to_string(), "text": format!("{i}{}", "w".repeat(2048))}))
        .collect();
    std::fs::write(
        dir.path().join("lines.json"),
        serde_json::to_vec(&lines).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("notes.json"),
        serde_json::to_vec(&notes).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.path().join("refs.json"), r#"[{"id":"r","line":"3"}]"#).unwrap();
    let string = |p: &str| json!({"path":p,"data_type":{"kind":"string"}});
    let doc = json!({
        "format_version":"0.1", "name":"wide target",
        "sources":[
            {"id":"lines","identity":["id"],"grain":["id"],
                "projection":{"array":"","fields":{"id":string("/id")}}},
            {"id":"notes","identity":["id"],"grain":["id"],
                "projection":{"array":"","fields":{"id":string("/id"),"text":string("/text")}}},
            {"id":"refs","identity":["id"],"grain":["id"],
                "projection":{"array":"","fields":{"id":string("/id"),"line":string("/line")}}}],
        "relationships":[{"id":"note","from":"lines","to":"notes","from_keys":["id"],
            "to_keys":["id"],"cardinality":"many_to_one"},
            {"id":"ref","from":"refs","to":"lines","from_keys":["line"],"to_keys":["id"],
                "cardinality":"many_to_one"}],
        "outputs":[{"id":"review","anchor":"lines","columns":[
            {"name":"id","expr":{"op":"field","source":"lines","field":"id","path":[]}},
            {"name":"text","expr":{"op":"field","source":"notes","field":"text","path":["note"]}}
        ]}]
    });
    let recipe: Recipe = serde_json::from_value(doc).unwrap();
    let bindings = (recipe.sources.iter())
        .map(|source| {
            let id = &source.id;
            (
                id.to_string(),
                Binding {
                    path: dir.path().join(format!("{id}.json")).into(),
                    adapter: Adapter::Json,
                    settings: BTreeMap::new(),
                },
            )
        })
        .collect();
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
    (dir, recipe, bindings, policy)
}

/// Every source is held in memory, so one that takes more than `limits.retained_bytes`
/// fails the run, which names it.
#[test]
fn a_source_larger_than_the_retained_budget_fails_the_run() {
    let (_dir, recipe, bindings, mut policy) = wide_target();
    policy.limits.retained_bytes = 8192;
    let report = invoice::run(&recipe, &bindings, &policy);
    let (code, message) = failure(&report);
    assert_eq!(code, "RESOURCE_LIMIT");
    assert!(message.contains("limits.retained_bytes"), "{message}");
    assert_eq!(
        report.diagnostics[0].subject.as_deref(),
        Some("source:notes")
    );
    policy.limits.retained_bytes = 32 << 10;
    let report = invoice::run(&recipe, &bindings, &policy);
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.tables["review"].len(), 8);
}

/// Every record of a source is checked before any output is made: a duplicated identity
/// leaves no trace of a bundle.
#[test]
fn a_source_is_checked_in_full_before_any_output() {
    let (dir, recipe, bindings, policy) = wide_target();
    let records = json!([{"id": "1"}, {"id": "2"}, {"id": "1"}]);
    std::fs::write(&bindings["lines"].path.first(), records.to_string()).unwrap();
    let destination = dir.path().join("bundle");
    let cancel = AtomicBool::new(false);
    let report =
        ExecutionContext::default().run_bundle(&recipe, &bindings, &policy, &destination, &cancel);
    assert_eq!(failure(&report).0, "DUPLICATE_IDENTITY");
    let error = &report.diagnostics[0];
    assert_eq!(error.affected_count, Some(2));
    let places = error.samples.iter().map(|sample| &*sample.location);
    assert_eq!(places.collect::<Vec<_>>(), ["/0", "/2"]);
    assert!(!destination.exists());
    let delivery = report.manifest.get("delivery");
    assert!(delivery.is_none(), "no staging began");
}

const ORDERS_CSV: &str = "order_no,cust\n1,A\n2,A\n3,B\n4,C\n5,Z\n";
const CUSTOMERS: &str = "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT, Note TEXT);
    INSERT INTO customers VALUES ('A','North','first'),('B','North',NULL),('C','South','third'),('E','East','fifth');";

/// Orders in a CSV file look up customers in a SQLite table.
fn orders_and_customers() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let orders = dir.path().join("orders.csv");
    std::fs::write(&orders, ORDERS_CSV).unwrap();
    let crm = dir.path().join("crm.db");
    rusqlite::Connection::open(&crm)
        .unwrap()
        .execute_batch(CUSTOMERS)
        .unwrap();
    let column = |p: &str| json!({"path":p,"data_type":{"kind":"string"}});
    let recipe: Recipe = serde_json::from_value(json!({
        "format_version":"0.1", "name":"orders",
        "sources":[
            {"id":"orders","identity":["order_no"],"grain":["order_no"],"projection":{"fields":{
                "order_no":column("order_no"),"cust":column("cust")}}},
            {"id":"customers","identity":["CustNo"],"grain":["CustNo"],"projection":{"fields":{
                "CustNo":column("CustNo"),"SalesArea":column("SalesArea"),
                "Note":{"path":"Note","data_type":{"kind":"string"},"nullable":true}}}}],
        "relationships":[{"id":"customer","from":"orders","to":"customers",
            "from_keys":["cust"],"to_keys":["CustNo"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"orders_out","anchor":"orders","columns":[
            {"name":"order_no","expr":{"op":"field","source":"orders","field":"order_no","path":[]}},
            {"name":"area","expr":{"op":"field","source":"customers","field":"SalesArea","path":["customer"]}},
            {"name":"note","expr":{"op":"field","source":"customers","field":"Note","path":["customer"]}}
        ]}]
    }))
    .unwrap();
    let mut bindings = Bindings::new();
    bindings.insert(
        "orders".into(),
        Binding {
            path: orders.into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        },
    );
    bindings.insert(
        "customers".into(),
        Binding {
            path: crm.into(),
            adapter: Adapter::Sqlite,
            settings: BTreeMap::from([("table".into(), json!("customers"))]),
        },
    );
    let policy = local_policy(dir.path());
    (dir, recipe, bindings, policy)
}

// --- One-to-many details and anchored targets -------------------------

/// A per-line aggregate over a one-to-many detail relationship.
fn aggregate(relationship: &str, function: &str, input: Option<&str>) -> Json {
    json!({"op": "aggregate", "relationship": relationship, "function": function, "field": input})
}

/// Local placement, no transfers and full evidence.
fn local_policy(dir: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![dir.into()],
        allowed_output_roots: vec![dir.into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Placement::Local,
        transfers: Transfers::None,
        evidence: Evidence::Full,
        spill_directory: None,
        ..Policy::default()
    }
}

const LEDGER_LINES: &str = "id,currency,month,billed\nL1,AUD,2026-01,10\nL2,AUD,2026-01,10\nL3,AUD,2026-03,110\nL4,USD,2026-03,5\n";
const LEDGER_COMPONENTS: &str =
    "id,line,amount\nk1,L1,1\nk2,L1,2\nk3,L1,3\nk4,L2,4\nk5,L3,50\nk6,L3,\\N\nk7,L9,30\n";
const LEDGER_PARTS: &str =
    "id,component,note\np1,k1,first\np2,k1,second\np3,k5,third\np4,k9,orphan\n";

/// Lines with a one-to-many component detail, whose components have a
/// one-to-many part detail. k6 has
/// no amount; k7 and p4 have no parent. The review drops L2 with an output
/// filter, and components count the parts whose note is not `second`.
fn ledger() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let mut bindings = Bindings::new();
    for (id, content) in [
        ("lines", LEDGER_LINES),
        ("components", LEDGER_COMPONENTS),
        ("parts", LEDGER_PARTS),
    ] {
        let path = dir.path().join(format!("{id}.csv"));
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
    let string = |p: &str| json!({"path": p, "data_type": {"kind": "string"}});
    let money = json!({"kind": "decimal"});
    let recipe: Recipe = serde_json::from_value(json!({
        "format_version": "0.1", "name": "ledger",
        "sources": [
            {"id": "lines", "identity": ["id"], "grain": ["id"], "projection": {"fields": {
                "id": string("id"), "currency": string("currency"), "month": string("month"),
                "billed": {"path": "billed", "data_type": money}}}},
            {"id": "components", "identity": ["id"], "grain": ["id"], "projection": {"fields": {
                "id": string("id"), "line": string("line"),
                "amount": {"path": "amount", "data_type": money, "nullable": true}}}},
            {"id": "parts", "identity": ["id"], "grain": ["id"], "projection": {"fields": {
                "id": string("id"), "component": string("component"), "note": string("note")}}}],
        "relationships": [
            {"id": "line_components", "from": "lines", "to": "components", "from_keys": ["id"],
                "to_keys": ["line"], "cardinality": "one_to_many"},
            {"id": "component_parts", "from": "components", "to": "parts", "from_keys": ["id"],
                "to_keys": ["component"], "cardinality": "one_to_many"}],
        "outputs": [
            {"id": "review", "anchor": "lines", "columns": [
                named("id", field("lines", "id")),
                named("currency", field("lines", "currency")),
                named("billed", field("lines", "billed")),
                named("components", aggregate("line_components", "count_records", None)),
                named("component_total", aggregate("line_components", "sum", Some("amount")))],
                "filter": not(equal(field("review", "id"), string_literal("L2")))},
            {"id": "by_month", "anchor": "lines", "group_by": ["currency", "month"],
                "columns": [
                    named("currency", field("lines", "currency")),
                    named("month", field("lines", "month")),
                    named("component_total", aggregate("line_components", "sum", Some("amount")))],
                "aggregates": [
                    {"name": "billed", "function": "sum", "expr": field("lines", "billed")},
                    {"name": "component_amount", "function": "sum",
                        "expr": field("by_month", "component_total")}]},
            {"id": "components_detail", "anchor": "components", "detail": true, "columns": [
                named("id", field("components", "id")),
                named("amount", field("components", "amount")),
                named("parts", aggregate("component_parts", "count_records", None)),
                named("kept_parts", {
                    let mut kept = aggregate("component_parts", "count_records", None);
                    kept["filter"] = not(equal(field("parts", "note"), string_literal("second")));
                    kept
                })]},
            {"id": "parts_detail", "anchor": "parts", "detail": true, "columns": [
                named("id", field("parts", "id")),
                named("note", field("parts", "note"))]}]
    }))
    .unwrap();
    let policy = local_policy(dir.path());
    (dir, recipe, bindings, policy)
}

/// Details give the same per-line aggregates, grouped measures, detail outputs, parent
/// references and orphan diagnostics whatever the batch size, including a detail whose
/// parent is a detail.
#[test]
fn details_do_not_depend_on_the_batch_size() {
    let (dir, recipe, bindings, policy) = ledger();
    let context = ExecutionContext::default();
    let cancel = AtomicBool::new(false);
    let held = context.run(&recipe, &bindings, &policy, &cancel);
    assert!(
        held.status.as_str().starts_with("succeeded"),
        "{} {:?}",
        held.status,
        held.diagnostics
    );
    let row = |table: &str, id: &str| {
        held.tables[table]
            .iter()
            .find(|r| r.get("id").map(invoice::text) == Some(id))
            .unwrap_or_else(|| panic!("no {id} in {table}"))
            .clone()
    };
    let l1 = row("review", "L1");
    assert_eq!(invoice::text(&l1["components"]), "3");
    assert_eq!(invoice::text(&l1["component_total"]), "6");
    let k1 = row("components_detail", "k1");
    assert_eq!(invoice::text(&k1["parts"]), "2");
    assert_eq!(invoice::text(&k1["kept_parts"]), "1");
    assert_eq!(held.tables["review"].len(), 3, "the filter drops L2");
    assert_eq!(held.tables["components_detail"].len(), 7);
    assert_eq!(held.tables["parts_detail"].len(), 4);
    assert_eq!(
        held.diagnostics
            .iter()
            .filter(|d| d.code == "ORPHAN_DETAIL")
            .count(),
        2,
        "k7 and p4: {:?}",
        held.diagnostics
    );
    let destination = dir.path().join("bundle-held");
    let report = context.run_bundle(&recipe, &bindings, &policy, &destination, &cancel);
    assert_ne!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
    let held_files = bundle_files(&destination);

    for batch_rows in [2, 1] {
        let mut policy = policy.clone();
        policy.limits.batch_rows = batch_rows;
        let batched = context.run(&recipe, &bindings, &policy, &cancel);
        same_results(&batched, &held);
        let destination = dir.path().join(format!("bundle-{batch_rows}"));
        let report = context.run_bundle(&recipe, &bindings, &policy, &destination, &cancel);
        assert_ne!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
        assert_eq!(bundle_files(&destination), held_files, "{batch_rows}");
    }

    // Under the default evidence level only unresolved lines record evidence.
    let mut policy = policy.clone();
    policy.evidence = Default::default();
    let held = context.run(&recipe, &bindings, &policy, &cancel);
    policy.limits.batch_rows = 1;
    same_results(&context.run(&recipe, &bindings, &policy, &cancel), &held);
}

const ORDER_LINES: &str = "CREATE TABLE order_lines (LineNo TEXT, OrderNo TEXT, Qty INTEGER);
    INSERT INTO order_lines VALUES ('l1','1',2),('l2','1',3),('l3','3',1),('l4','9',5);";

/// The orders also have a one-to-many detail of order lines in the customers'
/// database: each order counts its lines and sums their quantity, and a detail
/// output is anchored at the lines. Line l4 has no order.
fn orders_with_lines() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let (dir, mut recipe, mut bindings, policy) = orders_and_customers();
    let crm = dir.path().join("crm.db");
    rusqlite::Connection::open(&crm)
        .unwrap()
        .execute_batch(ORDER_LINES)
        .unwrap();
    let column = |p: &str| json!({"path": p, "data_type": {"kind": "string"}});
    recipe.sources.push(
        serde_json::from_value(json!({"id": "order_lines", "identity": ["LineNo"],
            "grain": ["LineNo"], "projection": {"fields": {
                "LineNo": column("LineNo"), "OrderNo": column("OrderNo"),
                "Qty": {"path": "Qty", "data_type": {"kind": "int64"}}}}}))
        .unwrap(),
    );
    recipe.relationships.push(
        serde_json::from_value(json!({"id": "items", "from": "orders", "to": "order_lines",
            "from_keys": ["order_no"], "to_keys": ["OrderNo"], "cardinality": "one_to_many"}))
        .unwrap(),
    );
    for (name, expr) in [
        ("items", aggregate("items", "count_records", None)),
        ("qty", aggregate("items", "sum", Some("Qty"))),
    ] {
        recipe.outputs[0]
            .columns
            .push(serde_json::from_value(named(name, expr)).unwrap());
    }
    recipe.outputs.push(
        serde_json::from_value(json!({"id": "lines_out", "anchor": "order_lines",
            "detail": true, "columns": [
                named("line", field("order_lines", "LineNo")),
                named("qty", field("order_lines", "Qty"))]}))
        .unwrap(),
    );
    bindings.insert(
        "order_lines".into(),
        Binding {
            path: crm.into(),
            adapter: Adapter::Sqlite,
            settings: BTreeMap::from([("table".into(), json!("order_lines"))]),
        },
    );
    (dir, recipe, bindings, policy)
}

/// Reading SQLite tables where they are gives what reading them whole does, for a lookup,
/// for a detail and for the output of its records, whatever the batch size.
#[test]
fn sqlite_sources_give_the_same_wherever_they_are_queried() {
    let (_dir, recipe, bindings, mut policy) = orders_with_lines();
    let expected = invoice::run(&recipe, &bindings, &policy);
    assert_ne!(
        expected.status.as_str(),
        "failed",
        "{:?}",
        expected.diagnostics
    );
    assert_eq!(expected.tables["lines_out"].len(), 4);
    for placement in [Placement::Local, Placement::PreferSource] {
        for batch_rows in [8192, 2] {
            policy.placement = placement;
            policy.limits.batch_rows = batch_rows;
            same_results(&invoice::run(&recipe, &bindings, &policy), &expected);
        }
    }
}

/// One output is made of the records that look up the lines of another, and reaches the
/// targets beyond those.
#[test]
fn an_output_of_a_lookup_target_reads_through_it() {
    let (_dir, mut recipe, bindings, mut policy) = wide_target();
    recipe.outputs.push(
        serde_json::from_value(json!({"id": "refs_out", "anchor": "refs", "columns": [
            named("id", field("refs", "id")),
            named("text", json!({"op": "field", "source": "notes", "field": "text",
                "path": ["ref", "note"]}))]}))
        .unwrap(),
    );
    policy.evidence = Evidence::Full;
    let cancel = AtomicBool::new(false);
    let context = ExecutionContext::default();
    let held = context.run(&recipe, &bindings, &policy, &cancel);
    assert_eq!(held.status.as_str(), "succeeded", "{:?}", held.diagnostics);
    assert_eq!(
        invoice::text(&held.tables["refs_out"][0]["text"]),
        format!("3{}", "w".repeat(2048))
    );
    for batch_rows in [2, 1] {
        let mut policy = policy.clone();
        policy.limits.batch_rows = batch_rows;
        let report = context.run(&recipe, &bindings, &policy, &cancel);
        same_results(&report, &held);
    }
}

/// Everything a population run reports beyond `same_results`: allocation
/// evidence, population reports and allocation summaries.
fn same_population_results(report: &RunReport, expected: &RunReport) {
    same_results(report, expected);
    assert_eq!(report.allocation_evidence, expected.allocation_evidence);
    for key in ["populations", "allocations"] {
        assert_eq!(report.manifest[key], expected.manifest[key], "{key}");
    }
}

/// The customer/month fixture with transactions that match no member, so
/// activity coverage has unmatched samples to report.
fn customer_month_with_strays() -> customer_month::Fixture {
    let fixture = customer_month::fixture();
    fixture.write(
        "transactions",
        &format!(
            "{}t6,D,2026-01-09,10\nt7,A,2026-03-02,30\n",
            customer_month::TRANSACTIONS
        ),
    );
    fixture
}

fn run_fixture(fixture: &customer_month::Fixture, policy: &Policy) -> RunReport {
    ExecutionContext::default().run(
        &fixture.recipe(),
        &fixture.bindings,
        policy,
        &AtomicBool::new(false),
    )
}

/// The customer/month fixture whose allocation weights and recipient filter
/// read a lookup from the population: C has no weight record.
fn weighted_customer_month() -> customer_month::Fixture {
    let mut fixture = customer_month::fixture();
    let path = fixture.dir.path().join("weights.csv");
    std::fs::write(&path, "Cust,Weight,Tier\nA,2,gold\nB,5,none\n").unwrap();
    fixture.bindings.insert(
        "weights".into(),
        Binding {
            path: path.into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        },
    );
    fixture.doc["sources"].as_array_mut().unwrap().push(json!({
        "id": "weights", "identity": ["Cust"], "grain": ["Cust"],
        "projection": {"fields": {
            "Cust": {"path": "Cust", "data_type": {"kind": "string"}},
            "Weight": {"path": "Weight", "data_type": {"kind": "int64"}},
            "Tier": {"path": "Tier", "data_type": {"kind": "string"}}}}}));
    fixture.doc["relationships"].as_array_mut().unwrap().push(
        json!({"id": "weight", "from": "customer_month", "to": "weights",
            "from_keys": ["CustNo"], "to_keys": ["Cust"], "cardinality": "many_to_one"}),
    );
    let allocation = fixture.allocation();
    allocation["weight"] = customer_month::via("weights", "Weight", &["weight"]);
    allocation["null_weight"] = json!("zero");
    allocation["unallocated"] = json!("report");
    // B is excluded; C, with no weight record, is a recipient of weight zero.
    allocation["recipient_filter"] = customer_month::or(
        not(equal(
            customer_month::via("weights", "Tier", &["weight"]),
            string_literal("none"),
        )),
        equal(field("customer_month", "CustNo"), string_literal("C")),
    );
    fixture
}

/// Allocation weights and recipient filters read lookups.
#[test]
fn allocation_weights_read_lookups_whatever_the_batch_size() {
    let fixture = weighted_customer_month();
    let expected = fixture.succeeded();
    for batch_rows in [2, 1] {
        let mut policy = fixture.policy.clone();
        policy.limits.batch_rows = batch_rows;
        same_population_results(&run_fixture(&fixture, &policy), &expected);
    }
}

/// Each allocation's summary gives its entries and their bytes, and those
/// entries count toward `limits.retained_bytes`.
#[test]
fn allocation_entries_count_toward_retained_bytes() {
    let mut fixture = customer_month::fixture();
    let summary =
        fixture.succeeded().manifest["allocations"]["customer_targets"]["allocated_target"].clone();
    assert_eq!(summary["entries"], 6);
    let entry_bytes = summary["entry_bytes"].as_u64().unwrap() as usize;
    assert!(entry_bytes > 0);

    let allocation_subject = "output:customer_targets/allocation:allocated_target";
    let mut bundles = 0;
    let mut run = |fixture: &customer_month::Fixture| {
        bundles += 1;
        ExecutionContext::default().run_bundle(
            &fixture.recipe(),
            &fixture.bindings,
            &fixture.policy,
            &fixture.dir.path().join(format!("bundle-{bundles}")),
            &AtomicBool::new(false),
        )
    };
    // The smallest budget that holds every source record; members are derived
    // and add nothing.
    let mut limited_before_allocation = |fixture: &customer_month::Fixture| {
        let report = run(fixture);
        report.status.as_str() == "failed"
            && report.diagnostics[0].subject.as_deref() != Some(allocation_subject)
    };
    let (mut low, mut high) = (1usize, 1 << 20);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        fixture.policy.limits.retained_bytes = middle;
        if limited_before_allocation(&fixture) {
            low = middle;
        } else {
            high = middle;
        }
    }
    fixture.policy.limits.retained_bytes = high;
    let report = run(&fixture);
    assert_eq!(report.status.as_str(), "failed");
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "RESOURCE_LIMIT");
    assert_eq!(error.subject.as_deref(), Some(allocation_subject));
    assert!(
        error.message.contains("limits.retained_bytes"),
        "{}",
        error.message
    );
    fixture.policy.limits.retained_bytes = high + entry_bytes;
    let report = run(&fixture);
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
}

/// A source read only for a population's periods gives its distinct ones, and gives the
/// same when an output is made of its records as well.
#[test]
fn periods_come_from_a_source() {
    let mut fixture = customer_month::sales_fixture();
    fixture.doc["populations"][0]["period"] = json!({"field": "month", "calendar": "month", "from": {"source": "targets", "field": "Period"}});
    let report = fixture.succeeded();
    let read = &report.manifest["sources"]["targets"];
    assert_eq!(read["rows"], 4);
    assert_eq!(
        report.manifest["populations"]["customer_sales"]["periods"],
        json!(["2026-01", "2026-02"])
    );

    fixture.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "target_list", "anchor": "targets",
        "columns": [named("Territory", field("targets", "Territory"))]}));
    let report = fixture.succeeded();
    assert_eq!(
        report.manifest["populations"]["customer_sales"]["periods"],
        json!(["2026-01", "2026-02"])
    );

    // A value that is not a calendar month still fails the run.
    fixture.write(
        "targets",
        &format!("{}East,2026-1,5\n", customer_month::TARGETS),
    );
    let report = fixture.run();
    assert_eq!(report.status.as_str(), "failed");
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "INVALID_PERIOD");
    assert_eq!(error.affected_count, Some(1));
    assert_eq!(error.samples.len(), 1);
}

// --- Derived members --------------------------------------------------

/// The customer/month fixture with stray transactions, a population that
/// leaves out customers whose share is 3 (B), and an output anchored at the
/// customers themselves.
fn filtered_customer_month() -> customer_month::Fixture {
    let mut fixture = customer_month_with_strays();
    fixture.doc["populations"][0]["filter"] = not(equal(
        field("customers", "Share"),
        json!({"op": "literal", "value": {"kind": "int64", "value": "3"}}),
    ));
    fixture.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "customer_list", "anchor": "customers",
        "columns": [named("CustNo", field("customers", "CustNo")),
            named("Share", field("customers", "Share"))]}));
    fixture
}

/// Members are derived from their recipient and period whatever the batch size, including
/// batches that split a recipient's periods, and activity without a member is reported.
#[test]
fn members_are_derived_whatever_the_batch_size() {
    let fixture = filtered_customer_month();
    let held = fixture.succeeded();
    let population = &held.manifest["populations"]["customer_targets"];
    assert_eq!(population["recipient_records"], 3, "{population}");
    assert_eq!(population["recipients"], 2, "{population}");
    assert_eq!(population["members"], 4, "{population}");
    assert_eq!(population["derived"]["stored"], false, "{population}");
    assert_eq!(population["activity"]["sales"]["unmatched_records"], 4);
    assert_eq!(held.tables["customer_list"].len(), 3);
    for batch_rows in [3, 1] {
        let mut policy = fixture.policy.clone();
        policy.limits.batch_rows = batch_rows;
        let report = run_fixture(&fixture, &policy);
        same_population_results(&report, &held);
    }
    // Bundles match byte for byte.
    let held_bundle = fixture.dir.path().join("held");
    let report = ExecutionContext::default().run_bundle(
        &fixture.recipe(),
        &fixture.bindings,
        &fixture.policy,
        &held_bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(report.status, held.status, "{:?}", report.diagnostics);
    let mut policy = fixture.policy.clone();
    policy.limits.batch_rows = 3;
    let batched_bundle = fixture.dir.path().join("batched");
    let report = ExecutionContext::default().run_bundle(
        &fixture.recipe(),
        &fixture.bindings,
        &policy,
        &batched_bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(report.status, held.status, "{:?}", report.diagnostics);
    assert_eq!(bundle_files(&batched_bundle), bundle_files(&held_bundle));
}

/// A detail output anchored at the transactions takes its parent lines from the
/// population: each parent is a member, derived when it is read, and its
/// identity and reference are those of a stored member.
#[test]
fn a_detail_output_takes_derived_members_as_parents() {
    let mut fixture = customer_month_with_strays();
    fixture.doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "sales_detail", "anchor": "transactions", "detail": true,
        "columns": [named("receipt_id", field("transactions", "receipt_id")),
            named("gross", field("transactions", "gross"))]}));
    let held = fixture.succeeded();
    let parents: Vec<&Json> = held
        .evidence
        .iter()
        .filter(|record| record["output"] == "sales_detail")
        .map(|record| &record["parent"])
        .collect();
    assert_eq!(parents.len(), 7, "{parents:?}");
    assert_eq!(
        parents
            .iter()
            .filter(|parent| parent["source"] == "customer_month")
            .count(),
        5,
        "{parents:?}"
    );
    let mut policy = fixture.policy.clone();
    policy.limits.batch_rows = 1;
    same_population_results(&run_fixture(&fixture, &policy), &held);
}

/// The code of a failed run's first diagnostic.
fn failure(report: &RunReport) -> (&str, &str) {
    assert_eq!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
    let diagnostic = &report.diagnostics[0];
    (&diagnostic.code, &diagnostic.message)
}

/// Keys that take more than `limits.engine_bytes` are sorted in temporary files in the
/// policy's spill directory. The run removes those and gives the same results, and it
/// fails when that directory refuses new files.
#[test]
#[cfg(unix)]
fn temporary_files_are_written_in_the_policy_spill_directory() {
    use std::os::unix::fs::PermissionsExt;
    let (root, doc, bindings) = rates_in_files(&[0..60_000]);
    let recipe: Recipe = serde_json::from_value(doc).unwrap();
    let mut policy = local_policy(root.path());
    policy.evidence = Default::default();
    let held = invoice::run(&recipe, &bindings, &policy);
    assert_eq!(held.status.as_str(), "succeeded", "{:?}", held.diagnostics);
    let spill = root.path().join("spill");
    std::fs::create_dir(&spill).unwrap();
    policy.limits.engine_bytes = 1 << 20;
    policy.spill_directory = Some(spill.clone());

    let before = std::fs::metadata(&spill).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let spilled = invoice::run(&recipe, &bindings, &policy);
    same_results(&spilled, &held);
    assert_eq!(
        spilled.manifest["policy"]["spill_directory"],
        json!(spill.to_str().unwrap())
    );
    // Creating and removing the files changed the directory, and left it empty.
    assert!(std::fs::metadata(&spill).unwrap().modified().unwrap() > before);
    assert_eq!(std::fs::read_dir(&spill).unwrap().count(), 0);

    // Nothing is created in a directory that refuses new files, so the run
    // fails instead of spilling elsewhere. Root ignores the mode.
    if unsafe { libc::geteuid() } != 0 {
        std::fs::set_permissions(&spill, std::fs::Permissions::from_mode(0o500)).unwrap();
        let refused = invoice::run(&recipe, &bindings, &policy);
        std::fs::set_permissions(&spill, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (code, message) = failure(&refused);
        assert_eq!(code, "RESOURCE_LIMIT");
        assert!(message.contains("temporary file"), "{message}");
    }

    // A symlinked spill directory is not followed.
    let link = root.path().join("spill-link");
    std::os::unix::fs::symlink(&spill, &link).unwrap();
    policy.spill_directory = Some(link);
    let linked = invoice::run(&recipe, &bindings, &policy);
    let (code, message) = failure(&linked);
    assert_eq!(code, "POLICY_DENIED", "{message}");
    assert!(message.contains("spill_directory"), "{message}");
}

/// A spill directory outside the allowed output roots fails bound validation
/// and every run before any source is read, whether or not anything is written.
#[test]
fn a_spill_directory_outside_the_output_roots_is_denied() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = invoice::fixture(root.path());
    for directory in [
        elsewhere.path().to_owned(),
        root.path().join("spill/../.."),
        "spill".into(),
    ] {
        policy.spill_directory = Some(directory.clone());
        let report =
            iresiphi::validation::validate_bound(&recipe, &bindings, &policy, DataChecks::None);
        assert!(!report.valid, "{directory:?}");
        let access = report.checks.iter().find(|c| c.id == "access").unwrap();
        let diagnostic = access.diagnostic.as_ref().unwrap();
        assert_eq!(diagnostic.code, "POLICY_DENIED");
        assert!(diagnostic.message.contains("spill_directory"));

        let run = invoice::run(&recipe, &bindings, &policy);
        let (code, message) = failure(&run);
        assert_eq!(code, "POLICY_DENIED");
        assert!(message.contains("spill_directory"), "{message}");
        assert!(
            run.manifest["sources"]
                .as_object()
                .is_none_or(|s| s.is_empty())
        );
    }
}

/// A stated spill directory under an output root that does not exist fails
/// bound validation, which opens it, but not static checks.
#[test]
fn a_missing_spill_directory_fails_bound_validation() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = invoice::fixture(root.path());
    policy.spill_directory = Some(root.path().join("missing"));
    let report =
        iresiphi::validation::validate_bound(&recipe, &bindings, &policy, DataChecks::None);
    assert!(!report.valid);
    let access = report.checks.iter().find(|c| c.id == "access").unwrap();
    let message = &access.diagnostic.as_ref().unwrap().message;
    assert!(message.contains("spill_directory"), "{message}");
}

fn description(item: usize) -> String {
    format!("the rate of item {item} as it was agreed for this year")
}

/// `lines` look up `rates` by item, and `rates` is read from one file for each of the
/// ranges, holding the items in it. Item `n` has rate `n.50`.
fn rates_in_files(ranges: &[std::ops::Range<usize>]) -> (tempfile::TempDir, Json, Bindings) {
    let dir = tempfile::tempdir().unwrap();
    let header = "item,rate,descr\n";
    let paths: Vec<_> = (ranges.iter().enumerate())
        .map(|(n, items)| {
            let mut text = header.to_owned();
            for item in items.clone() {
                text += &format!("{item},{item}.50,{}\n", description(item));
            }
            let path = dir.path().join(format!("rates-{n}.csv"));
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect();
    // Lines that reach the start, the middle and the end of every file.
    let mut lines = "id,item\n".to_owned();
    for items in ranges {
        let edge = |n: usize| n - items.start < 10 || n + 1 == items.end;
        for item in (items.clone()).filter(|n| n % 97 == 0 || edge(*n)) {
            lines += &format!("L{item},{item}\n");
        }
    }
    let lines_path = dir.path().join("lines.csv");
    std::fs::write(&lines_path, lines).unwrap();
    let bindings = serde_json::from_value(json!({
        "lines": {"path": lines_path, "adapter": "csv"},
        "rates": {"path": paths, "adapter": "csv"}}))
    .unwrap();
    let column = |path: &str, kind: &str| json!({"path": path, "data_type": {"kind": kind}});
    let doc = json!({
        "format_version": "0.1", "name": "rates in files",
        "sources": [
            {"id": "lines", "identity": ["id"], "grain": ["id"], "projection": {"fields": {
                "id": column("id", "string"), "item": column("item", "string")}}},
            {"id": "rates", "identity": ["item"], "grain": ["item"], "projection": {"fields": {
                "item": column("item", "string"), "rate": column("rate", "decimal"),
                "descr": column("descr", "string")}}}],
        "relationships": [{"id": "rate", "from": "lines", "to": "rates", "from_keys": ["item"],
            "to_keys": ["item"], "cardinality": "many_to_one"}],
        "outputs": [{"id": "review", "anchor": "lines", "columns": [
            named("item", field("lines", "item")),
            named("rate", customer_month::via("rates", "rate", &["rate"]))]}]});
    (dir, doc, bindings)
}

/// Run `doc` with `rates` in the files given, and again with the same records in one
/// file. Both have to succeed with the same rows. Gives the first report.
fn same_as_one_file(dir: &tempfile::TempDir, doc: &Json, bindings: &Bindings) -> RunReport {
    let recipe: Recipe = serde_json::from_value(doc.clone()).unwrap();
    let mut policy = local_policy(dir.path());
    policy.evidence = Default::default();
    let run = |bindings: &Bindings| {
        let cancel = AtomicBool::new(false);
        let report = ExecutionContext::default().run(&recipe, bindings, &policy, &cancel);
        let status = report.status.as_str();
        assert_eq!(status, "succeeded", "{:?}", report.diagnostics);
        report
    };
    let report = run(bindings);

    let files = serde_json::to_value(&bindings["rates"]).unwrap();
    let mut joined = String::new();
    for path in files["path"].as_array().unwrap() {
        let text = std::fs::read_to_string(path.as_str().unwrap()).unwrap();
        let records = text.split_once('\n').unwrap();
        if joined.is_empty() {
            joined = format!("{}\n", records.0);
        }
        joined += records.1;
    }
    let path = dir.path().join("rates-joined.csv");
    std::fs::write(&path, joined).unwrap();
    let mut one = bindings.clone();
    one.get_mut("rates").unwrap().path = path.into();
    assert_eq!(report.tables, run(&one).tables);
    report
}

/// Every row's rate is its item number followed by `.50`.
fn assert_rates(rows: &iresiphi::engine::Table) {
    assert!(!rows.is_empty());
    for row in rows {
        let item = invoice::text(&row["item"]);
        assert_eq!(invoice::text(&row["rate"]), format!("{item}.50"));
    }
}

/// A large file is read on several threads. Records of small files beside it keep their
/// place.
#[test]
fn a_lookup_source_of_several_files_is_in_read_order() {
    let (small, large, last) = (0..10, 10..60_000, 60_000..60_010);
    for files in [
        vec![small.clone(), large.clone()],
        vec![large.clone(), small.clone()],
        vec![small, large, last],
    ] {
        let (dir, doc, bindings) = rates_in_files(&files);
        let report = same_as_one_file(&dir, &doc, &bindings);
        assert_rates(&report.tables["review"]);
    }
}

/// The members of a population are those of one file with all the recipients.
#[test]
fn recipients_of_several_files_are_in_read_order() {
    let (dir, mut doc, bindings) = rates_in_files(&[0..10, 10..60_000]);
    doc["required_capabilities"] = json!(["population"]);
    doc["populations"] = json!([{"id": "item_month", "recipients": "rates",
        "period": {"field": "month", "calendar": "month", "values": ["2026-01"]},
        "filter": not(equal(field("rates", "descr"), string_literal(&description(3))))}]);
    doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "members", "anchor": "item_month", "columns": [
            named("item", field("item_month", "item")),
            named("month", field("item_month", "month")),
            named("rate", field("item_month", "rate"))]}));
    let report = same_as_one_file(&dir, &doc, &bindings);
    let members = &report.tables["members"];
    assert_eq!(members.len(), 59_999, "the filter drops item 3");
    assert_rates(members);
}

/// A detail output has the records of a one-to-many relationship in the order of their
/// files.
#[test]
fn a_detail_source_of_several_files_is_in_read_order() {
    let (dir, mut doc, bindings) = rates_in_files(&[0..10, 10..60_000]);
    // Every rate needs a line, or it is reported as an orphan.
    let lines: String = (0..60_000)
        .map(|item| format!("L{item},{item}\n"))
        .collect();
    std::fs::write(dir.path().join("lines.csv"), format!("id,item\n{lines}")).unwrap();
    doc["relationships"][0]["cardinality"] = json!("one_to_many");
    doc["outputs"] = json!([
        {"id": "review", "anchor": "lines", "columns": [
            named("item", field("lines", "item")),
            named("rate", aggregate("rate", "sum", Some("rate")))]},
        {"id": "rates_detail", "anchor": "rates", "detail": true, "columns": [
            named("item", field("rates", "item")),
            named("rate", field("rates", "rate"))]}]);
    let report = same_as_one_file(&dir, &doc, &bindings);
    assert_rates(&report.tables["review"]);
    let details = &report.tables["rates_detail"];
    assert_eq!(details.len(), 60_000);
    assert_rates(details);
}
