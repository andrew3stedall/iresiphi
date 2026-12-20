//! Keys that are calculated find what plain keys would find in files prepared
//! beforehand, whatever memory the run may use, and say which calculation they are.
use iresiphi::{ExecutionContext, Recipe, RunReport, draw, explain, model::*, validate};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

fn field(source: &str, name: &str, path: &[&str]) -> Json {
    json!({"op":"field","source":source,"field":name,"path":path})
}
fn clean(e: Json) -> Json {
    json!({"op":"upper","expr":{"op":"trim","expr":e}})
}
fn join(values: &[Json]) -> Json {
    json!({"op":"join_text","values":values,"separator":"-"})
}

fn source(id: &str, fields: &[(&str, &str)]) -> Json {
    let fields: BTreeMap<&str, Json> = fields
        .iter()
        .map(|&(name, kind)| {
            let nullable = matches!(name, "code" | "end" | "low" | "high");
            (
                name,
                json!({"path":name,"data_type":{"kind":kind},"nullable":nullable}),
            )
        })
        .collect();
    json!({"id":id,"identity":["id"],"grain":["id"],"projection":{"fields":fields}})
}

/// Each line looks up its customer by code, then a dated rate for its weight by the
/// customer's region and the item together, and gathers its charges. With
/// `calculated`, the keys are cleaned and joined by the recipe. Without, the files hold
/// them ready.
fn recipe(calculated: bool) -> Json {
    let (customer, customer_to, rate, rate_to, charge, charge_to) = if calculated {
        (
            json!([clean(field("lines", "code", &[]))]),
            json!([clean(field("customers", "code", &[]))]),
            json!([join(&[
                field("customers", "region", &["customer"]),
                clean(field("lines", "item", &[]))
            ])]),
            json!([join(&[
                field("rates", "region", &[]),
                clean(field("rates", "item", &[]))
            ])]),
            json!([clean(field("lines", "id", &[]))]),
            json!([clean(field("charges", "line", &[]))]),
        )
    } else {
        (
            json!(["code"]),
            json!(["code"]),
            json!(["customer.region", "item"]),
            json!(["region", "item"]),
            json!(["id"]),
            json!(["line"]),
        )
    };
    json!({"format_version":"0.1","name":"keys","sources":[
        source("lines", &[("id","string"),("code","string"),("item","string"),("date","date"),("weight","decimal")]),
        source("customers", &[("id","string"),("code","string"),("region","string")]),
        source("rates", &[("id","string"),("region","string"),("item","string"),("start","date"),("end","date"),
            ("low","decimal"),("high","decimal"),("rate","decimal")]),
        source("charges", &[("id","string"),("line","string"),("amount","decimal")]),
    ],"relationships":[
        {"id":"customer","from":"lines","to":"customers","from_keys":customer,"to_keys":customer_to,"cardinality":"many_to_one"},
        {"id":"rate","from":"lines","to":"rates","from_keys":rate,"to_keys":rate_to,"cardinality":"many_to_one",
            "validity":{"date":"date","valid_from":"start","valid_to":"end"},
            "range_keys":[{"value":"weight","lower":"low","upper":"high"}]},
        {"id":"charges_of","from":"lines","to":"charges","from_keys":charge,"to_keys":charge_to,"cardinality":"one_to_many"},
    ],"outputs":[{"id":"review","anchor":"lines","columns":[
        {"name":"id","expr":clean(field("lines","id",&[]))},
        {"name":"region","expr":field("customers","region",&["customer"])},
        {"name":"rate","expr":field("rates","rate",&["rate"])},
        {"name":"charged","expr":{"op":"aggregate","relationship":"charges_of","function":"sum","field":"amount"}},
    ]}]})
}

const LINES: usize = 600;

/// The same records twice: with keys in mixed case and with spaces when `messy`, and
/// ready to match otherwise. Some match nothing, some match several, some are null.
fn write(root: &Path, messy: bool) {
    let key = |text: String, n: usize| match n % 3 {
        _ if !messy => text,
        0 => format!(" {text}"),
        1 => text.to_lowercase(),
        _ => format!("{text}\t"),
    };
    let mut lines = String::from("id,code,item,date,weight\n");
    let mut charges = String::from("id,line,amount\n");
    for i in 0..LINES {
        let code = match i {
            7 => "\\N".into(),
            _ => key(format!("C{}", i % 45), i),
        };
        let item = key(format!("I{}", i % 7), i + 1);
        let id = key(format!("L{i}"), i);
        let (month, day) = (i % 12 + 1, i % 28 + 1);
        lines += &format!("{id},{code},{item},2026-{month:02}-{day:02},{}.5\n", i % 20);
        for part in 0..i % 4 {
            charges += &format!("{i}-{part},{},{part}.25\n", key(format!("L{i}"), part));
        }
    }
    let mut customers = String::from("id,code,region\n");
    for c in 0..40 {
        customers += &format!("c{c},{},R{}\n", key(format!("C{c}"), c + 2), c % 3);
    }
    // Two customers called C1 that agree, and two called C2 that do not.
    customers += &format!("again1,{},R1\n", key("C1".into(), 1));
    customers += &format!("again2,{},R9\n", key("C2".into(), 1));
    let mut rates = String::from("id,region,item,start,end,low,high,rate\n");
    for region in 0..3 {
        for item in 0..6 {
            for month in 1..12 {
                for (band, (low, high)) in [("0", "10"), ("10", "\\N")].iter().enumerate() {
                    rates += &format!(
                        "{region}-{item}-{month}-{band},R{region},{},2026-{month:02}-01,2026-{:02}-01,{low},{high},{month}.{band}{item}\n",
                        key(format!("I{item}"), month),
                        month + 1
                    );
                }
            }
        }
    }
    for (name, text) in [
        ("lines", lines),
        ("customers", customers),
        ("rates", rates),
        ("charges", charges),
    ] {
        std::fs::write(root.join(format!("{name}.csv")), text).unwrap();
    }
}

fn run(recipe: &Json, root: &Path, limits: Limits) -> RunReport {
    let recipe = Recipe::from_json(&recipe.to_string()).unwrap();
    let bindings = recipe
        .sources
        .iter()
        .map(|source| {
            let binding = Binding {
                path: root.join(format!("{}.csv", source.id)).into(),
                adapter: Adapter::Csv,
                settings: BTreeMap::new(),
            };
            (source.id.clone(), binding)
        })
        .collect();
    let policy = Policy {
        allowed_read_roots: vec![root.to_owned()],
        allowed_output_roots: vec![root.to_owned()],
        limits,
        diagnostic_values: true,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Full,
        spill_directory: Some(root.to_owned()),
        ..Policy::default()
    };
    ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false))
}

/// The rows without their reasons, which name the keys.
fn results(report: &RunReport) -> Vec<Vec<Value>> {
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{:?}",
        report.diagnostics
    );
    report.tables["review"]
        .iter()
        .map(|row| {
            ["id", "region", "rate", "charged", "_status"]
                .map(|name| row[name].clone())
                .to_vec()
        })
        .collect()
}

struct Files {
    _dir: tempfile::TempDir,
    messy: std::path::PathBuf,
    ready: std::path::PathBuf,
}
fn files() -> Files {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (messy, ready) = (root.join("messy"), root.join("ready"));
    for (path, is_messy) in [(&messy, true), (&ready, false)] {
        std::fs::create_dir(path).unwrap();
        write(path, is_messy);
    }
    Files {
        _dir: dir,
        messy,
        ready,
    }
}

#[test]
fn a_calculated_key_finds_what_a_prepared_file_would() {
    let files = files();
    let expected = results(&run(&recipe(false), &files.ready, Limits::default()));
    let count = |status: &str| {
        let is = |row: &&Vec<Value>| matches!(&row[4], Value::String { value } if value == status);
        expected.iter().filter(is).count()
    };
    assert!(count("matched") > 100 && count("unmatched") > 50 && count("ambiguous") > 5);
    let plain = run(&recipe(false), &files.messy, Limits::default());
    assert_ne!(results(&plain), expected);
    let found = run(&recipe(true), &files.messy, Limits::default());
    assert_eq!(results(&found), expected);
    // Spilled targets, and lines that are read again, keep only what the keys read.
    for target_bytes in [1, 4096] {
        let limits = Limits {
            target_bytes,
            batch_rows: 64,
            ..Limits::default()
        };
        let found = run(&recipe(true), &files.messy, limits);
        assert_eq!(results(&found), expected, "{target_bytes}");
    }
}

#[test]
fn memory_limits_change_how_it_matches_and_not_what() {
    let files = files();
    let expected = results(&run(&recipe(false), &files.ready, Limits::default()));
    let (mut failed, mut finished) = (0, 0);
    let mut engine_bytes = 1 << 10;
    while engine_bytes < 4 << 20 {
        let limits = Limits {
            engine_bytes,
            ..Limits::default()
        };
        let report = run(&recipe(true), &files.messy, limits);
        if report.status.as_str() == "failed" {
            assert_eq!(report.diagnostics[0].code, "RESOURCE_LIMIT");
            failed += 1;
        } else {
            assert_eq!(results(&report), expected, "{engine_bytes}");
            finished += 1;
        }
        engine_bytes += engine_bytes / 2;
    }
    assert!(failed > 2 && finished > 5, "{failed} and {finished} runs");
}

#[test]
fn a_reason_names_the_calculation() {
    let files = files();
    let report = run(&recipe(true), &files.messy, Limits::default());
    let reason = match &report.tables["review"][7]["_reason"] {
        Value::String { value } => value.to_string(),
        other => panic!("{other:?}"),
    };
    assert!(
        reason.contains("customer unmatched: null key component upper(trim(lines.code))"),
        "{reason}"
    );
    let unmatched = report
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_UNMATCHED")
        .unwrap();
    let shown = serde_json::to_string(unmatched).unwrap();
    assert!(
        shown.contains(r#""upper(trim(lines.code))":"C40""#),
        "{shown}"
    );
}

#[test]
fn a_key_that_cannot_be_calculated_names_the_record() {
    let files = files();
    let mut document = recipe(true);
    let number = |source: &str| json!([{"op":"cast","expr":field(source, "code", &[]),"data_type":{"kind":"int64"}}]);
    document["relationships"][0]["from_keys"] = number("lines");
    document["relationships"][0]["to_keys"] = number("customers");
    let report = run(&document, &files.messy, Limits::default());
    let error = &report.diagnostics[0];
    assert_eq!(error.code, "INVALID_CAST");
    assert_eq!(error.subject.as_deref(), Some("relationship:customer"));
    assert!(
        error.message.contains("(customers record 2)"),
        "{}",
        error.message
    );
}

#[test]
fn explain_and_draw_show_the_calculation() {
    let loaded = Recipe::from_json(&recipe(true).to_string()).unwrap();
    let again = Recipe::from_json(&loaded.canonical_json().unwrap()).unwrap();
    assert_eq!(again.hash().unwrap(), loaded.hash().unwrap());
    let explained = explain(&loaded);
    let node = |id: &str| {
        let nodes = explained["nodes"].as_array().unwrap();
        nodes.iter().find(|n| n["id"] == id).unwrap().clone()
    };
    let rate = node("relationship:rate");
    assert_eq!(
        rate["keys"],
        json!([{
            "from": "join(customer.region, upper(trim(lines.item)) with \"-\" between)",
            "to": "join(rates.region, upper(trim(rates.item)) with \"-\" between)",
            "from_reads": [{"via":["customer"],"field":"region"},{"via":[],"field":"item"}],
            "to_reads": [{"via":[],"field":"region"},{"via":[],"field":"item"}],
        }])
    );
    let depends = rate["depends_on"].as_array().unwrap();
    assert!(depends.contains(&json!("relationship:customer")));
    let page = draw(&loaded, None, None).unwrap();
    assert!(page.contains("upper(trim(lines.code)) = upper(trim(customers.code))"));
    // A plain key keeps the form it had.
    let plain = explain(&Recipe::from_json(&recipe(false).to_string()).unwrap());
    let nodes = plain["nodes"].as_array().unwrap();
    let rate = nodes
        .iter()
        .find(|n| n["id"] == "relationship:rate")
        .unwrap();
    assert_eq!(
        rate["keys"][0],
        json!({"from":"customer.region","to":"region","via":["customer"],"field":"region"})
    );
}

#[test]
fn a_key_cannot_take_the_place_of_a_field_of_its_name() {
    let feature = json!({"op":"feature","id":"code"});
    let with = |from: Json, to: Json| {
        let mut document = recipe(false);
        document["features"] = json!([{"id":"code","expr":clean(field("lines", "code", &[]))}]);
        document["relationships"][0]["from_keys"] = from;
        document["relationships"][0]["to_keys"] = to;
        Recipe::from_json(&document.to_string())
    };
    assert!(with(json!([feature]), json!(["code"])).is_ok());
    assert!(with(json!([feature, feature]), json!(["code", "region"])).is_ok());
    let error = with(json!([feature, "code"]), json!(["code", "region"])).unwrap_err();
    assert_eq!(error.code, "INVALID_RELATIONSHIP");
    assert!(
        error.message.contains("two different keys called code"),
        "{}",
        error.message
    );
}

#[test]
fn a_key_reads_one_record_of_its_own_side() {
    let total = json!({"op":"aggregate","relationship":"charges_of","function":"count_records"});
    let literal = json!({"op":"literal","value":{"kind":"string","value":"C1"}});
    for (side, key, code, message) in [
        (
            "from_keys",
            clean(field("customers", "code", &[])),
            "INVALID_PATH",
            "a key of lines reads only that record's values",
        ),
        (
            "to_keys",
            clean(field("lines", "code", &[])),
            "INVALID_PATH",
            "a key of customers reads only that record's values",
        ),
        (
            "from_keys",
            literal,
            "INVALID_RELATIONSHIP",
            "must read a field",
        ),
        (
            "from_keys",
            json!({"op":"cast","expr":total,"data_type":{"kind":"string"}}),
            "GRAIN_VIOLATION",
            "cannot total others",
        ),
        (
            "from_keys",
            clean(field("customers", "region", &["customer"])),
            "CYCLIC_DEPENDENCY",
            "customer",
        ),
        (
            "from_keys",
            field("lines", "weight", &[]),
            "TYPE_MISMATCH",
            "equal types",
        ),
        (
            "to_keys",
            json!({"op":"trimm","expr":1}),
            "INVALID_RECIPE",
            "relationships[\"customer\"].to_keys[0].expr: expected an expression",
        ),
        (
            "to_keys",
            json!(7),
            "INVALID_RECIPE",
            "relationships[\"customer\"].to_keys[0]: a key is the name of a field, or an expression",
        ),
    ] {
        let mut document = recipe(true);
        document["relationships"][0][side] = json!([key]);
        let error = match Recipe::from_json(&document.to_string()) {
            Err(error) => error,
            Ok(recipe) => panic!("{key}: {:?}", validate(&recipe).valid),
        };
        assert_eq!(error.code, code, "{key}: {}", error.message);
        assert!(error.message.contains(message), "{}", error.message);
    }
}
