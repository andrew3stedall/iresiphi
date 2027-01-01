//! Outputs that summarise another output, through the public
//! validate/explain/run seam over CSV files.
use iresiphi::{
    ExecutionContext, RunReport,
    engine::Table,
    model::*,
    validation::{explain, output_schema, validate},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

// L2 has no paid amount. L4's customer is unknown, so its charge is null.
const LINES: &str = "id,customer,region,billed,paid\nL1,C1,N,10,10\nL2,C1,N,20,\\N\nL3,C2,N,30,30\nL4,C9,S,40,40\nL5,C2,S,5,5\n";
const CUSTOMERS: &str = "id,rate,budget\nC1,2,1000\nC2,3,1000\n";

fn own(output: &str, name: &str) -> Json {
    json!({"op":"field","source":output,"field":name})
}
fn customer(name: &str) -> Json {
    json!({"op":"field","source":"customers","field":name,"path":["customer"]})
}
fn lit(kind: &str, value: &str) -> Json {
    json!({"op":"literal","value":{"kind":kind,"value":value}})
}
fn binary(op: &str, left: Json, right: Json) -> Json {
    json!({"op":op,"left":left,"right":right})
}
/// An output of the rows of `anchor`: a column per key, and `measures`.
fn summary(id: &str, anchor: &str, keys: &[&str], measures: &[(&str, &str, &str)]) -> Json {
    let measures: Vec<_> = measures
        .iter()
        .map(|(name, function, field)| json!({"name":name,"function":function,"expr":own(anchor, field)}))
        .collect();
    let columns: Vec<_> = keys
        .iter()
        .map(|key| json!({"name":key,"expr":own(anchor, key)}))
        .collect();
    json!({"id":id,"anchor":anchor,"columns":columns,"group_by":keys,"aggregates":measures})
}

struct Fixture {
    root: tempfile::TempDir,
    doc: Json,
    bindings: Bindings,
    policy: Policy,
}
/// `review` lists the lines with what each should cost, followed by `outputs`.
fn fixture(outputs: &[Json]) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let mut bindings = Bindings::new();
    for (id, content) in [("lines", LINES), ("customers", CUSTOMERS)] {
        let path = root.path().join(format!("{id}.csv"));
        std::fs::write(&path, content).unwrap();
        let binding = Binding {
            path: path.into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        };
        bindings.insert(id.into(), binding);
    }
    let of = |kind: &str, name: &str| json!({"path":name,"data_type":{"kind":kind}});
    let review = json!({"id":"review","anchor":"lines","columns":[
        {"name":"id","expr":own("lines","id")},
        {"name":"customer","expr":own("lines","customer")},
        {"name":"region","expr":own("lines","region")},
        {"name":"billed","expr":own("lines","billed")},
        {"name":"paid","expr":own("lines","paid")},
        {"name":"budget","expr":customer("budget")},
        {"name":"charge","expr":binary("multiply", own("lines","billed"), customer("rate"))},
        {"name":"one","expr":lit("decimal","1")},
    ]});
    let mut declared = vec![review];
    declared.extend_from_slice(outputs);
    let doc = json!({
        "format_version":"0.1","name":"stages",
        "sources":[
            {"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":of("string","id"),"customer":of("string","customer"),"region":of("string","region"),
                "billed":of("decimal","billed"),
                "paid":{"path":"paid","data_type":{"kind":"decimal"},"nullable":true}}}},
            {"id":"customers","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":of("string","id"),"rate":of("decimal","rate"),"budget":of("decimal","budget")}}},
        ],
        "relationships":[{"id":"customer","from":"lines","to":"customers",
            "from_keys":["customer"],"to_keys":["id"],"cardinality":"many_to_one"}],
        "outputs":declared,
    });
    let policy = Policy {
        allowed_read_roots: vec![root.path().into()],
        allowed_output_roots: vec![root.path().into()],
        ..Policy::default()
    };
    Fixture {
        root,
        doc,
        bindings,
        policy,
    }
}
impl Fixture {
    fn output(&mut self, id: &str) -> &mut Json {
        let outputs = self.doc["outputs"].as_array_mut().unwrap();
        outputs.iter_mut().find(|o| o["id"] == id).unwrap()
    }
    fn recipe(&self) -> Recipe {
        serde_json::from_value(self.doc.clone()).unwrap()
    }
    fn run(&self) -> RunReport {
        let cancel = AtomicBool::new(false);
        ExecutionContext::default().run(&self.recipe(), &self.bindings, &self.policy, &cancel)
    }
    fn succeeded(&self) -> RunReport {
        let report = self.run();
        assert!(
            report.status.as_str().starts_with("succeeded"),
            "{:?}",
            report.diagnostics
        );
        report
    }
    /// Code and message of the first static failure.
    fn refused(&self) -> (String, String) {
        let checks = validate(&self.recipe()).checks;
        let error = checks.into_iter().find_map(|c| c.diagnostic);
        let error = error.expect("the recipe is refused");
        (error.code, error.message)
    }
}
fn text(v: &Value) -> &str {
    match v {
        Value::String { value } | Value::Decimal { value } | Value::Int64 { value } => value,
        Value::Null => "null",
        other => panic!("{other:?}"),
    }
}
/// Each row's values of `names`, sorted.
fn values(table: &Table, names: &[&str]) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = table
        .iter()
        .map(|row| names.iter().map(|n| text(&row[*n]).to_owned()).collect())
        .collect();
    rows.sort();
    rows
}
fn per_region() -> Json {
    let measures = [
        ("lines", "count_records", "id"),
        ("billed", "sum", "billed"),
        ("paid", "sum", "paid"),
    ];
    summary("regions", "review", &["region"], &measures)
}

#[test]
fn a_summary_reads_the_rows_a_filter_kept() {
    let mut f = fixture(&[per_region()]);
    // L4's charge is null, which is not at least 20. L5 is charged 15.
    f.output("review")["filter"] =
        binary("less_equal", lit("decimal", "20"), own("review", "charge"));
    let report = f.succeeded();
    assert_eq!(report.tables["review"].len(), 3);
    assert_eq!(
        values(
            &report.tables["regions"],
            &["region", "lines", "billed", "paid", "_status"]
        ),
        [["N", "3", "60", "40", "incomplete"]]
    );
    // It names what this summary left out, and not the line that the filter did.
    assert_eq!(
        values(&report.tables["regions"], &["_reason"]),
        [["paid skipped 1 null input"]]
    );
    // The summary shows nothing of L4, so the run and its evidence must.
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(report.manifest["unresolved_rows"], 1);
    assert_eq!(report.manifest["resolved_rows"], 3);
    let counts = &report.manifest["counts"];
    assert_eq!(counts["review"]["unresolved_rows"], 0);
    assert_eq!(counts["review"]["excluded_unresolved_rows"], 1);
    assert_eq!(
        counts["regions"],
        json!({"source_rows":3,"eligible_rows":3,"output_rows":1,"group_rows":1,
            "resolved_rows":3,"unresolved_rows":0,"incomplete_rows":0,
            "aggregate_null_inputs":{"paid":1}})
    );
    assert_eq!(report.evidence.len(), 1);
    assert_eq!(report.evidence[0]["original"]["id"], "L4");
    assert_eq!(report.evidence[0]["output"], "review");
    assert_eq!(report.evidence[0]["excluded"], true);

    // Full evidence lists every line and every row that was read, and says which
    // lines the filter left out.
    f.policy.evidence = Evidence::Full;
    let full = f.succeeded();
    let left_out = full.evidence.iter().filter(|r| r["excluded"] == true);
    let left_out: Vec<_> = left_out.map(|r| &r["original"]["id"]).collect();
    assert_eq!(left_out, ["L4", "L5"]);
    let of = |output: &str| {
        full.evidence
            .iter()
            .filter(|r| r["output"] == output)
            .count()
    };
    assert_eq!((of("review"), of("regions")), (5, 3));
    assert_eq!(full.manifest["counts"], report.manifest["counts"]);
    f.policy.evidence = Evidence::Problems;

    // Without a summary, a filtered output says nothing about what it left out.
    f.doc["outputs"].as_array_mut().unwrap().truncate(1);
    let report = f.succeeded();
    assert_eq!(report.status.as_str(), "succeeded");
    assert!(report.evidence.is_empty());
}

#[test]
fn a_status_that_the_rows_never_have_is_warned_about() {
    let is =
        |output: &str, word: &str| binary("equal", own(output, "_status"), lit("string", word));
    // Each output keeps the rows with `word`; `lines` counts the rows of `review` with it.
    let outputs = |word: &str| {
        let mut groups = summary(
            "groups",
            "review",
            &["region"],
            &[("billed", "sum", "billed")],
        );
        groups["filter"] = is("groups", word);
        let mut lines = summary("lines_with", "review", &[], &[("billed", "sum", "billed")]);
        lines["aggregates"][0]["filter"] = is("lines_with", word);
        [groups, lines]
    };
    let warned = |word: &str| {
        let f = fixture(&outputs(word));
        let recipe = Recipe::from_json(&f.doc.to_string()).unwrap();
        let checked = validate(&recipe);
        assert!(checked.valid && checked.error().is_none());
        let report = f.run();
        assert!(
            report.status.as_str().starts_with("succeeded"),
            "{:?}",
            report.diagnostics
        );
        let of = |found: &[Error]| -> Vec<String> {
            let found = found.iter().filter(|d| d.code == "IMPOSSIBLE_STATUS");
            found.map(|d| d.subject.clone().unwrap()).collect()
        };
        assert_eq!(of(&report.diagnostics), of(&checked.warnings), "{word}");
        of(&checked.warnings)
    };
    let (groups, lines) = ("output:groups/filter", "output:lines_with/aggregate:billed");
    assert!(warned("matched").is_empty());
    assert_eq!(warned("unresolved"), [lines]);
    assert_eq!(warned("incomplete"), [lines]);
    assert_eq!(warned("unmatched"), [groups]);
    assert_eq!(warned("Unmatched"), [groups, lines]);
}

#[test]
fn a_summary_of_a_stack_reads_the_statuses_of_its_parts() {
    let part = |id: &str| {
        json!({"id":id,"anchor":"lines","columns":[
            {"name":"billed","expr":own("lines","billed")}]})
    };
    let warnings = |word: &str| {
        let stack = json!({"id":"both","anchor":"one","stack":["two"],"columns":[
            {"name":"billed","expr":own("one","billed")}]});
        let mut total = summary("total", "both", &[], &[("billed", "sum", "billed")]);
        let is = binary("equal", lit("string", word), own("total", "_status"));
        total["aggregates"][0]["filter"] = json!({"op":"not","expr":is});
        let f = fixture(&[part("one"), part("two"), stack, total]);
        let checked = validate(&Recipe::from_json(&f.doc.to_string()).unwrap());
        assert!(checked.valid, "{:?}", checked.checks);
        checked.warnings.len()
    };
    assert_eq!(warnings("duplicate"), 0);
    assert_eq!(warnings("unresolved"), 1);
}

#[test]
fn three_stages_carry_the_status_of_the_first() {
    let by_customer = summary(
        "by_customer",
        "review",
        &["region", "customer"],
        &[
            ("billed", "sum", "billed"),
            ("paid", "sum", "paid"),
            ("charge", "sum", "charge"),
        ],
    );
    let mut by_region = summary(
        "by_region",
        "by_customer",
        &["region"],
        &[
            ("customers", "count_records", "customer"),
            ("billed", "sum", "billed"),
            ("paid", "sum", "paid"),
            ("largest", "max", "billed"),
        ],
    );
    // Only the resolved customers are added up. The region is still unresolved.
    by_region["aggregates"].as_array_mut().unwrap().push(json!({
        "name":"resolved","function":"sum","expr":own("by_region","billed_column"),
        "filter":binary("equal", own("by_region","_status"), lit("string","matched"))}));
    by_region["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"billed_column","expr":own("by_customer","billed")}));
    by_region["computed"] = json!([{"name":"unpaid","expr":
        binary("subtract", own("by_region","billed"), own("by_region","paid"))}]);
    let total = summary(
        "total",
        "by_region",
        &[],
        &[("billed", "sum", "billed"), ("unpaid", "sum", "unpaid")],
    );
    let mut f = fixture(&[by_customer, by_region, total, per_region()]);
    let report = f.succeeded();
    // Adding up the customers of a region gives what adding up its lines does.
    let totals = ["region", "billed", "paid", "_status"];
    assert_eq!(
        values(&report.tables["by_region"], &totals),
        values(&report.tables["regions"], &totals)
    );
    assert_eq!(
        values(
            &report.tables["by_region"],
            &[
                "region",
                "customers",
                "billed",
                "paid",
                "largest",
                "resolved",
                "unpaid",
                "_status"
            ]
        ),
        [
            ["N", "2", "60", "40", "30", "30", "20", "incomplete"],
            ["S", "2", "45", "45", "40", "5", "0", "unresolved"],
        ]
    );
    assert_eq!(
        values(&report.tables["total"], &["billed", "unpaid", "_status"]),
        [["105", "20", "unresolved"]]
    );
    // Each summary names the causes of the first, counted in the rows it read.
    let reasons = |output: &str| values(&report.tables[output], &["_status", "_reason"]);
    let unmatched = "customer unmatched: no candidate with an equal key";
    assert_eq!(
        reasons("by_customer"),
        [
            ["incomplete", "paid skipped 1 null input"],
            ["matched", "null"],
            ["matched", "null"],
            [
                "unresolved",
                &format!("1 of 1 row: {unmatched}; charge skipped 1 null input")
            ],
        ]
    );
    let paid = "by_customer.paid skipped 1 null input across 1 of 2 groups";
    let charge = "by_customer.charge skipped 1 null input across 1 of 2 groups";
    let south = format!("1 of 2 groups: {unmatched}; {charge}");
    assert_eq!(
        reasons("by_region"),
        [["incomplete", paid], ["unresolved", &south]]
    );
    assert_eq!(
        reasons("total"),
        [["unresolved", &format!("{south}; {paid}")]]
    );
    // The evidence of a summary gives the reason of the row it read.
    let records = report.evidence.iter().filter(|r| r["output"] == "total");
    let recorded: Vec<_> = records.map(|r| &r["reason"]["value"]).collect();
    assert_eq!(recorded, [paid, south.as_str()]);
    // Five lines, whichever outputs read them; each summary counts its own input.
    assert_eq!(report.manifest["resolved_rows"], 4);
    assert_eq!(report.manifest["unresolved_rows"], 1);
    let counts = &report.manifest["counts"];
    let standings = |output: &str| {
        ["resolved_rows", "unresolved_rows", "incomplete_rows"]
            .map(|name| counts[output][name].as_u64().unwrap())
    };
    assert_eq!(standings("by_region"), [2, 1, 1]);
    assert_eq!(standings("total"), [0, 1, 1]);
    let recorded = |output: &str| {
        let records = report.evidence.iter().filter(|r| r["output"] == output);
        records
            .map(|r| {
                (
                    r["source"]["source"].clone(),
                    r["source"]["location"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(recorded("review").len(), 1);
    assert_eq!(
        recorded("by_region"),
        [
            (
                json!("by_customer"),
                json!(r#"{"customer":"C1","region":"N"}"#)
            ),
            (
                json!("by_customer"),
                json!(r#"{"customer":"C9","region":"S"}"#)
            ),
        ]
    );
    assert_eq!(recorded("total").len(), 2);

    // Leaving the unresolved region out leaves its lines in the run's counts.
    f.output("by_region")["filter"] =
        binary("equal", own("by_region", "region"), lit("string", "N"));
    let report = f.succeeded();
    assert_eq!(
        values(&report.tables["total"], &["billed", "_status"]),
        [["60", "incomplete"]]
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(report.manifest["unresolved_rows"], 1);

    // The same rows reach a bundle.
    let cancel = AtomicBool::new(false);
    let bundle = f.root.path().join("bundle");
    let written = ExecutionContext::default().run_bundle(
        &f.recipe(),
        &f.bindings,
        &f.policy,
        &bundle,
        &cancel,
    );
    assert_eq!(written.status, report.status, "{:?}", written.diagnostics);
    assert_eq!(written.manifest["counts"], report.manifest["counts"]);
    let schema = std::fs::read_to_string(bundle.join("schema.json")).unwrap();
    let schema: Json = serde_json::from_str(&schema).unwrap();
    let file = schema["csv"]["files"]["total"].as_str().unwrap();
    let total = std::fs::read_to_string(bundle.join(file)).unwrap();
    assert_eq!(
        total.lines().nth(1),
        Some("60,20,incomplete,by_customer.paid skipped 1 null input across 1 of 1 group")
    );
}

#[test]
fn a_repeated_value_stays_repeated_through_every_stage() {
    // Each customer's budget repeats on its lines, and on its groups by region.
    let mut by_customer = summary(
        "by_customer",
        "review",
        &["customer", "region", "budget", "one"],
        &[("billed", "sum", "billed"), ("cap", "max", "budget")],
    );
    by_customer["aggregates"][1]["context"] = json!(true);
    by_customer["computed"] = json!([
        {"name":"cap_again","expr":binary("add", own("by_customer","cap"), lit("decimal","0"))},
        {"name":"left","expr":binary("subtract", own("by_customer","cap"), own("by_customer","billed"))},
        {"name":"scaled","expr":binary("multiply", own("by_customer","one"), own("by_customer","cap"))},
    ]);
    let middle = summary(
        "middle",
        "by_customer",
        &["region", "cap_again"],
        &[("billed", "sum", "billed")],
    );
    for column in ["budget", "cap", "cap_again", "left", "scaled"] {
        let last = summary("last", "by_customer", &[], &[("total", "sum", column)]);
        let (code, message) = fixture(&[by_customer.clone(), last]).refused();
        assert_eq!(code, "GRAIN_VIOLATION", "{column}: {message}");
        assert!(message.contains("broadcast"), "{message}");
    }
    let last = summary("last", "middle", &[], &[("total", "sum", "cap_again")]);
    let refused = fixture(&[by_customer.clone(), middle.clone(), last]).refused();
    assert_eq!(refused.0, "GRAIN_VIOLATION");

    // Read as context, every value has to be the same.
    let mut last = summary(
        "last",
        "middle",
        &[],
        &[("cap", "max", "cap_again"), ("billed", "sum", "billed")],
    );
    last["aggregates"][0]["context"] = json!(true);
    let f = fixture(&[by_customer, middle, last]);
    let report = f.succeeded();
    assert_eq!(
        values(&report.tables["last"], &["cap", "billed"]),
        [["1000", "105"]]
    );
    let schema = output_schema(&f.recipe());
    let key = &schema["middle"]["columns"][1];
    assert_eq!(key["name"], "cap_again");
    assert_eq!(key["ownership"], "broadcast");
    std::fs::write(
        &f.bindings["customers"].path.first(),
        "id,rate,budget\nC1,2,1000\nC2,3,500\n",
    )
    .unwrap();
    let report = f.run();
    assert_eq!(report.diagnostics[0].code, "CONTEXT_NOT_CONSTANT");
    assert_eq!(report.diagnostics[0].affected_outputs, ["last"]);
    // The records it names are the rows it summarises.
    let samples = report.diagnostics[0].samples.iter();
    let named: Vec<_> = samples.map(|r| (&*r.source, &*r.location)).collect();
    assert_eq!(
        named,
        [
            ("middle", r#"{"cap_again":"1000","region":"N"}"#),
            ("middle", r#"{"cap_again":"500","region":"N"}"#),
            ("middle", r#"{"cap_again":"500","region":"S"}"#),
            ("middle", r#"{"cap_again":null,"region":"S"}"#),
        ]
    );
}

#[test]
fn outputs_are_read_in_the_order_they_are_declared() {
    let count = [("n", "count_records", "region")];
    let later = fixture(&[summary("total", "regions", &[], &count), per_region()]);
    let (code, message) = later.refused();
    assert_eq!(code, "FORWARD_REFERENCE");
    assert_eq!(
        message,
        "output total reads output regions, which is declared after it; declare regions first"
    );
    let cycle = fixture(&[
        summary("a", "c", &["region"], &count),
        summary("b", "a", &["region"], &count),
        summary("c", "b", &["region"], &count),
    ]);
    let (code, message) = cycle.refused();
    assert_eq!(code, "DEPENDENCY_CYCLE");
    assert_eq!(
        message,
        "outputs summarise each other in a cycle: a reads c reads b reads a"
    );
    // An output before the cycle only reads one that comes later.
    let before = fixture(&[
        summary("early", "b", &[], &count),
        summary("a", "b", &["region"], &count),
        summary("b", "a", &["region"], &count),
    ]);
    assert_eq!(before.refused().0, "FORWARD_REFERENCE");
    let itself = fixture(&[summary("a", "a", &["region"], &count)]);
    assert_eq!(itself.refused().0, "DEPENDENCY_CYCLE");
    // Explaining an invalid recipe ends too.
    for f in [later, cycle, before, itself] {
        assert_eq!(explain(&f.recipe())["validation"]["valid"], false);
    }
}

#[test]
fn an_output_is_read_by_summaries_only() {
    let code = |change: &dyn Fn(&mut Json)| {
        let mut f = fixture(&[per_region()]);
        change(&mut f.doc);
        let checks = validate(&f.recipe()).checks;
        let error = checks.into_iter().find_map(|c| c.diagnostic);
        error.map_or("valid".to_owned(), |d| d.code)
    };
    assert_eq!(code(&|_| ()), "valid");
    let group = |change: Json| {
        move |doc: &mut Json| {
            let output = doc["outputs"][1].as_object_mut().unwrap();
            output.extend(change.as_object().unwrap().clone());
        }
    };
    assert_eq!(
        code(&group(json!({"aggregates":[],"group_by":[]}))),
        "INVALID_GROUPING"
    );
    let wanted = binary("equal", own("review", "region"), lit("string", "N"));
    assert_eq!(
        code(&group(json!({"eligibility":wanted}))),
        "INVALID_GROUPING"
    );
    assert_eq!(code(&group(json!({"detail":true}))), "INVALID_DETAIL");
    assert_eq!(
        code(&group(json!({"complete":["customer"]}))),
        "INVALID_POPULATION"
    );
    // A row of `review` has its columns, and no relationships.
    for expr in [
        own("review", "rate"),
        own("review", "_status"),
        own("lines", "region"),
        customer("budget"),
    ] {
        let columns = json!({"columns":[{"name":"region","expr":expr}]});
        assert_ne!(code(&group(columns)), "valid");
    }
    let related = |from: &str, to: &str, keys: [&str; 2]| {
        let relationship = json!({"id":"more","from":from,"to":to,
            "from_keys":[keys[0]],"to_keys":[keys[1]],"cardinality":"many_to_one"});
        move |doc: &mut Json| {
            doc["relationships"]
                .as_array_mut()
                .unwrap()
                .push(relationship.clone())
        }
    };
    assert_eq!(
        code(&related("review", "customers", ["customer", "id"])),
        "INVALID_RELATIONSHIP"
    );
    assert_eq!(
        code(&related("lines", "review", ["id", "id"])),
        "INVALID_RELATIONSHIP"
    );
    assert_eq!(
        code(&|doc| {
            doc["required_capabilities"] = json!(["population"]);
            doc["populations"] = json!([{"id":"months","recipients":"review",
                    "period":{"field":"month","calendar":"month","values":["2026-01"]}}]);
        }),
        "INVALID_POPULATION"
    );
    // The name of an output is still no other declaration's.
    assert_eq!(
        code(&|doc| {
            let mut source = doc["sources"][1].clone();
            source["id"] = json!("review");
            doc["sources"].as_array_mut().unwrap().push(source);
        }),
        "DUPLICATE_ID"
    );
}

#[test]
fn explain_names_the_output_and_columns_a_summary_reads() {
    let f = fixture(&[
        per_region(),
        summary("total", "regions", &[], &[("billed", "sum", "billed")]),
    ]);
    let plan = explain(&f.recipe());
    assert_eq!(plan["validation"]["valid"], true);
    let nodes = plan["nodes"].as_array().unwrap();
    let node = |id: &str| nodes.iter().find(|n| n["id"] == id).unwrap();
    assert_eq!(node("output:regions")["anchor"], "output:review");
    assert_eq!(node("output:regions")["anchor_grain"], json!(["id"]));
    assert_eq!(node("output:total")["anchor_grain"], json!(["region"]));
    assert_eq!(
        node("output:regions/aggregate:billed")["depends_on"],
        json!(["output:review/column:billed"])
    );
    assert_eq!(
        node("output:total/aggregate:billed")["measure_origins"],
        json!([{"source":"output:regions","field":"billed","path":[],
            "origin_grain":["region"],"transition":"owned"}])
    );
    for node in nodes {
        for id in node["depends_on"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            let known = nodes.iter().any(|n| n["id"] == id) || id.contains("/field:");
            assert!(known, "{id} is not a node");
        }
    }
    assert!(!nodes.iter().any(|n| n["id"] == "source:review"));
}

/// The least `limits.retained_bytes` that a bundle of `outputs` needs.
fn least(outputs: &[Json]) -> usize {
    let mut f = fixture(outputs);
    let (mut fails, mut works) = (0, 1 << 20);
    while works - fails > 1 {
        let limit = (fails + works) / 2;
        f.policy.limits.retained_bytes = limit;
        let bundle = f.root.path().join(format!("bundle{limit}"));
        let report = ExecutionContext::default().run_bundle(
            &f.recipe(),
            &f.bindings,
            &f.policy,
            &bundle,
            &AtomicBool::new(false),
        );
        match report
            .diagnostics
            .iter()
            .find(|d| d.severity.as_str() == "error")
        {
            None => works = limit,
            Some(error) => {
                assert_eq!(error.code, "RESOURCE_LIMIT", "{}", error.message);
                fails = limit;
            }
        }
    }
    works
}

#[test]
fn kept_rows_count_once_until_the_last_summary_has_read_them() {
    let total = |id: &str, anchor: &str| summary(id, anchor, &[], &[("n", "count_records", "id")]);
    let one = least(&[total("t1", "review")]);
    assert!(one > least(&[]));
    assert_eq!(least(&[total("t1", "review"), total("t2", "review")]), one);
    // Another output of the same rows, read after the first ones were dropped.
    let mut f = fixture(&[]);
    let again = |id: &str| {
        let mut again = f.doc["outputs"][0].clone();
        again["id"] = json!(id);
        again
    };
    let (second, third) = (again("second"), again("third"));
    f.doc = Json::Null;
    let both = [
        total("t1", "review"),
        second.clone(),
        total("t2", "second"),
        third.clone(),
        total("t3", "third"),
    ];
    assert_eq!(least(&both), one);
    let together = [
        second,
        third,
        total("t1", "review"),
        total("t2", "second"),
        total("t3", "third"),
    ];
    assert!(least(&together) > one);
}

#[test]
fn window_values_count_and_so_do_their_rows_when_a_later_output_reads_them() {
    let ranked = json!({"id":"ranked","anchor":"review",
        "columns":[{"name":"id","expr":own("review","id")}],
        "windows":[{"name":"nth","function":"row_number","partition_by":["region"],
            "order_by":[{"field":"id"}]}]});
    let total = |anchor: &str| summary("total", anchor, &[], &[("n", "count_records", "id")]);
    let read = least(&[total("review")]);
    let windowed = least(std::slice::from_ref(&ranked));
    assert!(windowed > read);
    // Kept beside the rows they are made from.
    let kept = least(&[ranked, total("ranked")]);
    assert!(kept > windowed, "{kept} is not more than {windowed}");
}

fn divide(left: Json, right: Json) -> Json {
    json!({"op":"divide","left":left,"right":right,"scale":2})
}

#[test]
fn a_ratio_of_totals_is_not_a_total_of_ratios() {
    let mut regions = per_region();
    regions["computed"] = json!([
        {"name":"mean","expr":divide(own("regions","billed"), lit("decimal","2"))},
        {"name":"paid_share","expr":divide(own("regions","paid"), own("regions","billed"))},
    ]);
    regions["aggregates"].as_array_mut().unwrap().push(json!(
        {"name":"shares","function":"sum","expr":own("review","share")}
    ));
    let mut f = fixture(&[regions]);
    let columns = f.output("review")["columns"].as_array_mut().unwrap();
    columns.push(json!({"name":"share","expr":divide(own("lines","paid"), own("lines","billed"))}));
    let report = f.succeeded();
    // L2 has no paid amount, so it has no share; the totals skip it on one side only.
    assert_eq!(
        values(
            &report.tables["regions"],
            &["region", "mean", "paid_share", "shares"]
        ),
        [
            ["N", "30.00", "0.67", "2.00"],
            ["S", "22.50", "1.00", "2.00"]
        ]
    );
}

#[test]
fn a_zero_divisor_fails_on_the_record_that_holds_it_or_gives_null() {
    let mut f = fixture(&[]);
    std::fs::write(
        &f.bindings["customers"].path.first(),
        "id,rate,budget\nC1,2,1000\nC2,0,1000\n",
    )
    .unwrap();
    let columns = f.output("review")["columns"].as_array_mut().unwrap();
    columns.push(json!({"name":"units","expr":divide(own("lines","billed"), customer("rate"))}));
    let report = f.run();
    assert_eq!(report.status.as_str(), "failed");
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "DIVISION_BY_ZERO");
    assert_eq!(error.phase.as_str(), "execution");
    assert_eq!(error.subject.as_deref(), Some("output:review/column:units"));
    assert_eq!(error.message, "units: a divisor is zero (lines record 4)");
    assert_eq!(error.samples.len(), 1);
    assert_eq!(error.samples[0].location, "record:4");
    assert_eq!(
        error.remediation.as_deref(),
        Some("Correct the zero divisor.")
    );
    // This accepts the division, and corrects nothing.
    assert!(error.loosens.as_deref().unwrap().contains("on_zero"));

    let columns = f.output("review")["columns"].as_array_mut().unwrap();
    columns.last_mut().unwrap()["expr"]["on_zero"] = json!("null");
    let report = f.succeeded();
    // A declared null is not an unresolved line. L4's customer is unknown.
    assert_eq!(
        values(&report.tables["review"], &["id", "units", "_status"]),
        [
            ["L1", "5.00", "matched"],
            ["L2", "10.00", "matched"],
            ["L3", "null", "matched"],
            ["L4", "null", "unmatched"],
            ["L5", "null", "matched"],
        ]
    );
}

#[test]
fn a_filter_keeps_a_left_out_input_of_a_summary_from_failing() {
    let mut per = summary(
        "per_region",
        "review",
        &["region"],
        &[("per", "sum", "one")],
    );
    let measure = &mut per["aggregates"][0];
    measure["expr"] = divide(own("review", "billed"), own("review", "paid"));
    let zero = binary("equal", own("review", "paid"), lit("decimal", "0"));
    measure["filter"] = json!({"op":"not","expr":zero});
    let mut f = fixture(&[per]);
    std::fs::write(
        &f.bindings["lines"].path.first(),
        "id,customer,region,billed,paid\nL1,C1,N,10,2\nL2,C1,N,5,0\n",
    )
    .unwrap();
    let report = f.succeeded();
    assert_eq!(
        values(&report.tables["per_region"], &["region", "per", "_status"]),
        [["N", "5.00", "matched"]]
    );

    // A filter that fails says that it is the filter.
    let quotient = divide(own("review", "billed"), own("review", "paid"));
    f.output("per_region")["aggregates"][0]["filter"] =
        binary("equal", quotient, lit("decimal", "0"));
    let report = f.run();
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "DIVISION_BY_ZERO");
    assert_eq!(
        error.subject.as_deref(),
        Some("output:per_region/aggregate:per")
    );
    assert!(
        error.message.starts_with("per filter: a divisor is zero"),
        "{}",
        error.message
    );
}

#[test]
fn a_quotient_is_owned_as_its_numerator_is() {
    let one = || lit("decimal", "1");
    let billed = || own("lines", "billed");
    for (left, right, owned) in [
        (billed(), customer("rate"), true),
        (billed(), billed(), true),
        (billed(), one(), true),
        (one(), billed(), true),
        (customer("rate"), billed(), false),
        (customer("rate"), one(), false),
        (one(), customer("rate"), false),
    ] {
        let expr = divide(left, right);
        let totals = summary("totals", "review", &[], &[("total", "sum", "ratio")]);
        let mut f = fixture(&[totals]);
        let columns = f.output("review")["columns"].as_array_mut().unwrap();
        columns.push(json!({"name":"ratio","expr":expr}));
        if owned {
            f.succeeded();
        } else {
            let (code, message) = f.refused();
            assert_eq!(code, "GRAIN_VIOLATION", "{expr}");
            assert!(message.contains("broadcast"), "{message}");
        }
    }
}
