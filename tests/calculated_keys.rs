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

/// `date` as a calculation that comes to the same day.
fn same_day(date: Json) -> Json {
    let days =
        |days: i64| json!({"op":"literal","value":{"kind":"int64","value":days.to_string()}});
    let next = json!({"op":"add_days","expr":date,"days":days(1)});
    json!({"op":"add_days","expr":next,"days":days(-1)})
}
/// `value` as a calculation that comes to the same number.
fn same_number(value: Json) -> Json {
    let one = json!({"op":"literal","value":{"kind":"decimal","value":"1"}});
    json!({"op":"multiply","left":value,"right":one})
}

/// Each line looks up its customer by code, then a dated rate for its weight by the
/// customer's region and the item together, and gathers its charges. With
/// `calculated`, the keys are cleaned and joined by the recipe, and the date and the
/// weight are calculated too. Without, the files hold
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
    let (date, weight) = if calculated {
        (
            same_day(field("lines", "date", &[])),
            same_number(field("lines", "weight", &[])),
        )
    } else {
        (json!("date"), json!("weight"))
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
            "validity":{"date":date,"valid_from":"start","valid_to":"end"},
            "range_keys":[{"value":weight,"lower":"low","upper":"high"}]},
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
        evidence: Evidence::Full,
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
    let reason = match &found.tables["review"][7]["_reason"] {
        Value::String { value } => value.to_string(),
        other => panic!("{other:?}"),
    };
    assert!(
        reason.contains("customer unmatched: null key component upper(trim(lines.code))"),
        "{reason}"
    );
    let unmatched = found
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_UNMATCHED")
        .unwrap();
    let shown = serde_json::to_string(unmatched).unwrap();
    assert!(
        shown.contains(r#""upper(trim(lines.code))":"C40""#),
        "{shown}"
    );

    let limits = Limits {
        batch_rows: 64,
        ..Limits::default()
    };
    let found = run(&recipe(true), &files.messy, limits);
    assert_eq!(results(&found), expected);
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

fn coalesce(values: &[Json]) -> Json {
    json!({"op":"coalesce","values":values})
}

/// A key that reads the mapping only for a line whose `raw` is `zz`.
fn mapped_only_for_zz() -> Json {
    let zz = json!({"op":"literal","value":{"kind":"string","value":"zz"}});
    let is_zz = json!({"op":"equal","left":field("lines", "raw", &[]),"right":zz});
    json!({"op":"case","condition":is_zz,"then":field("mapping", "item", &["map"]),
        "otherwise":field("lines", "raw", &[])})
}

/// Each line looks up its rate by the item its mapping gives, or by its own `raw`.
fn fallback_recipe(key: Json) -> Json {
    let mut mapping = source(
        "mapping",
        &[("id", "string"), ("raw", "string"), ("item", "string")],
    );
    mapping["projection"]["fields"]["item"]["nullable"] = json!(true);
    json!({"format_version":"0.1","name":"fallback","sources":[
        source("lines", &[("id","string"),("raw","string")]),
        mapping,
        source("rates", &[("id","string"),("item","string"),("rate","decimal")]),
    ],"relationships":[
        {"id":"map","from":"lines","to":"mapping","from_keys":["raw"],"to_keys":["raw"],"cardinality":"many_to_one"},
        {"id":"rate","from":"lines","to":"rates","from_keys":[key],"to_keys":["item"],"cardinality":"many_to_one"},
    ],"outputs":[{"id":"review","anchor":"lines","columns":[
        {"name":"id","expr":field("lines","id",&[])},
        {"name":"rate","expr":field("rates","rate",&["rate"])},
    ]}]})
}

fn mapped_or_raw() -> Json {
    coalesce(&[
        field("mapping", "item", &["map"]),
        field("lines", "raw", &[]),
    ])
}

/// Run `recipe` over sources given as the rows of a CSV file after its header.
fn run_rows(recipe: &Json, files: &[(&str, &str)]) -> RunReport {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (name, text) in files {
        std::fs::write(root.join(format!("{name}.csv")), text).unwrap();
    }
    run(recipe, &root, Limits::default())
}

fn run_fallback(recipe: &Json, line: &str, mapping: &str, rates: &str) -> RunReport {
    run_rows(
        recipe,
        &[
            ("lines", &format!("id,raw\n{line}\n")),
            ("mapping", &format!("id,raw,item\n{mapping}")),
            ("rates", &format!("id,item,rate\n{rates}")),
        ],
    )
}

/// `column`, `_status` and `_reason` of the only row.
fn only_row<'a>(report: &'a RunReport, column: &str) -> [Option<&'a str>; 3] {
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{:?}",
        report.diagnostics
    );
    let [row] = report.tables["review"].as_slice() else {
        panic!("one row expected");
    };
    [column, "_status", "_reason"].map(|name| match &row[name] {
        Value::Null => None,
        Value::String { value } | Value::Decimal { value } => Some(value.as_str()),
        other => panic!("{other:?}"),
    })
}

/// The code and subject of each warning.
fn warnings(report: &RunReport) -> Vec<(&str, &str)> {
    let warnings = report.diagnostics.iter();
    warnings
        .map(|d| (d.code.as_str(), d.subject.as_deref().unwrap_or_default()))
        .collect()
}

const MAP_UNMATCHED: &str = "map unmatched: no candidate with an equal key";
const MAP_AMBIGUOUS: &str = "map ambiguous: 2 qualified candidates";

#[test]
fn a_fallback_key_keeps_its_match_and_reports_the_lookup() {
    let recipe = fallback_recipe(mapped_or_raw());
    // The mapping resolved, whether or not its item is null.
    for (line, mapping, rates, rate) in [
        ("L1,a", "m1,a,X\n", "r1,X,1.5\n", "1.5"),
        ("L4,c", "m1,c,\\N\n", "r1,c,3\n", "3"),
    ] {
        let report = run_fallback(&recipe, line, mapping, rates);
        assert_eq!(
            only_row(&report, "rate"),
            [Some(rate), Some("matched"), None]
        );
        assert_eq!(report.status.as_str(), "succeeded");
    }

    let unresolved = |report: &RunReport| {
        assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
        assert_eq!(warnings(report), [("LOOKUP_UNMATCHED", "relationship:map")]);
        assert_eq!(report.manifest["counts"]["review"]["resolved_rows"], 0);
        assert_eq!(report.manifest["counts"]["review"]["unresolved_rows"], 1);
    };
    let report = run_fallback(&recipe, "L2,X", "", "r1,X,1.5\n");
    let expected = [Some("1.5"), Some("unmatched"), Some(MAP_UNMATCHED)];
    assert_eq!(only_row(&report, "rate"), expected);
    unresolved(&report);

    // A column that reads the same lookup gives the same reason, said once.
    let mut with_column = recipe.clone();
    let columns = with_column["outputs"][0]["columns"].as_array_mut().unwrap();
    columns.push(json!({"name":"mapped","expr":field("mapping","item",&["map"])}));
    let report = run_fallback(&with_column, "L2,X", "", "r1,X,1.5\n");
    assert_eq!(only_row(&report, "rate"), expected);
    assert_eq!(
        only_row(&report, "mapped"),
        [None, Some("unmatched"), Some(MAP_UNMATCHED)]
    );
    unresolved(&report);

    // A key that never reads the mapping does not report it.
    let raw_first = coalesce(&[
        field("lines", "raw", &[]),
        field("mapping", "item", &["map"]),
    ]);
    for key in [raw_first, mapped_only_for_zz()] {
        let recipe = fallback_recipe(key);
        let report = run_fallback(&recipe, "L2,X", "", "r1,X,1.5\n");
        assert_eq!(
            only_row(&report, "rate"),
            [Some("1.5"), Some("matched"), None]
        );
        assert_eq!(report.status.as_str(), "succeeded");
        let report = run_fallback(&recipe, "L2,X", "", "r1,other,1.5\n");
        assert_eq!(
            only_row(&report, "rate"),
            [
                None,
                Some("unmatched"),
                Some("rate unmatched: no candidate with an equal key")
            ]
        );
    }
}

#[test]
fn a_fallback_key_reports_an_ambiguous_lookup() {
    let recipe = fallback_recipe(mapped_or_raw());
    let two = "m1,b,Y\nm2,b,Z\n";
    let report = run_fallback(&recipe, "L3,b", two, "r1,b,7\n");
    assert_eq!(
        only_row(&report, "rate"),
        [Some("7"), Some("ambiguous"), Some(MAP_AMBIGUOUS)]
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(
        warnings(&report),
        [("LOOKUP_AMBIGUOUS", "relationship:map")]
    );

    let report = run_fallback(&recipe, "L3,b", two, "r1,other,7\n");
    let inherited = format!("rate ambiguous: requires map ({MAP_AMBIGUOUS})");
    assert_eq!(
        only_row(&report, "rate"),
        [None, Some("ambiguous"), Some(inherited.as_str())]
    );

    // The later lookup is ambiguous itself, and says so first.
    let report = run_fallback(&recipe, "L2,X", "", "r1,X,1.5\nr2,X,2.5\n");
    let both = format!("rate ambiguous: 2 qualified candidates; {MAP_UNMATCHED}");
    assert_eq!(
        only_row(&report, "rate"),
        [None, Some("ambiguous"), Some(both.as_str())]
    );
}

#[test]
fn a_fallback_key_passes_its_lookup_on_to_a_later_key() {
    let own = field("lines", "raw", &[]);
    let through_rate = field("rates", "item", &["rate"]);
    // The later key reads the rate as a plain key, as a calculated one, and past a
    // rate that is ambiguous itself.
    for (key, rates, reason) in [
        (json!("rate.item"), "r1,X,1.5\n", MAP_UNMATCHED.to_owned()),
        (
            coalesce(&[through_rate.clone(), own.clone()]),
            "r1,X,1.5\n",
            MAP_UNMATCHED.to_owned(),
        ),
        (
            coalesce(&[through_rate, own]),
            "r1,X,1.5\nr2,X,2.5\n",
            format!("rate ambiguous: 2 qualified candidates; {MAP_UNMATCHED}"),
        ),
    ] {
        let mut recipe = fallback_recipe(mapped_or_raw());
        let sources = recipe["sources"].as_array_mut().unwrap();
        sources.push(source(
            "zones",
            &[("id", "string"), ("item", "string"), ("zone", "string")],
        ));
        let relationships = recipe["relationships"].as_array_mut().unwrap();
        relationships.push(
            json!({"id":"zone","from":"lines","to":"zones","from_keys":[key],
            "to_keys":["item"],"cardinality":"many_to_one"}),
        );
        recipe["outputs"][0]["columns"][1] =
            json!({"name":"zone","expr":field("zones","zone",&["zone"])});
        // Two rates disagree only on a field that the recipe reads somewhere.
        let outputs = recipe["outputs"].as_array_mut().unwrap();
        outputs.push(json!({"id":"rates_read","anchor":"lines","columns":[
            {"name":"rate","expr":field("rates","rate",&["rate"])}]}));
        let report = run_rows(
            &recipe,
            &[
                ("lines", "id,raw\nL2,X\n"),
                ("mapping", "id,raw,item\n"),
                ("rates", &format!("id,item,rate\n{rates}")),
                ("zones", "id,item,zone\nz1,X,north\n"),
            ],
        );
        let status = reason.split(' ').nth(1).unwrap().trim_end_matches(':');
        assert_eq!(
            only_row(&report, "zone"),
            [Some("north"), Some(status), Some(reason.as_str())]
        );
    }
}

/// Every line keeps its own outcome when the keys are calculated in parallel.
#[test]
fn many_fallback_keys_each_report_their_own_lookup() {
    let recipe = fallback_recipe(mapped_or_raw());
    // Keys are calculated on one thread for fewer than 8192 records.
    let count = 9_000;
    let mut lines = String::from("id,raw\n");
    let mut mapping = String::from("id,raw,item\n");
    for i in 0..count {
        lines += &format!("L{i},k{i}\n");
        // One in three is mapped, one has two mappings and one none.
        for n in 0..i % 3 {
            mapping += &format!("m{i}-{n},k{i},Y{n}\n");
        }
    }
    let mut rates = String::from("id,item,rate\nY0,Y0,1\n");
    for i in 0..count {
        rates += &format!("r{i},k{i},2\n");
    }
    let files = [
        ("lines", lines.as_str()),
        ("mapping", mapping.as_str()),
        ("rates", rates.as_str()),
    ];
    let report = run_rows(&recipe, &files);
    let rows = &report.tables["review"];
    assert_eq!(rows.len(), count, "{:?}", report.diagnostics);
    for (i, row) in rows.iter().enumerate() {
        let status = ["unmatched", "matched", "ambiguous"][i % 3];
        assert_eq!(
            row["_status"],
            Value::String {
                value: status.into()
            },
            "{i}"
        );
    }
}

/// Lines that look up a rate by nothing but their date and their weight.
fn qualified_only(date: Json, weight: Json) -> Json {
    json!({"format_version":"0.1","name":"qualified","sources":[
        source("lines", &[("id","string"),("end","date"),("high","decimal")]),
        source("rates", &[("id","string"),("start","date"),("end","date"),("low","decimal"),("high","decimal"),("rate","decimal")]),
    ],"relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":[],"to_keys":[],"cardinality":"many_to_one",
        "validity":{"date":date,"valid_from":"start","valid_to":"end"},
        "range_keys":[{"value":weight,"lower":"low","upper":"high"}]}],
    "outputs":[{"id":"review","anchor":"lines","columns":[{"name":"rate","expr":field("rates","rate",&["rate"])}]}]})
}

#[test]
fn a_calculated_value_that_is_null_matches_nothing_and_is_named() {
    let recipe = qualified_only(
        same_day(field("lines", "end", &[])),
        same_number(field("lines", "high", &[])),
    );
    let rates = "id,start,end,low,high,rate\nr,2026-01-01,\\N,0,\\N,5\n";
    for (line, rate, reason) in [
        ("1,2026-02-01,3", Some("5"), None),
        ("1,\\N,3", None, Some("null validity date")),
        ("1,2026-02-01,\\N", None, Some("null range key")),
        ("1,2025-12-31,3", None, Some("no candidate matched range")),
    ] {
        let lines = format!("id,end,high\n{line}\n");
        let report = run_rows(&recipe, &[("lines", &lines), ("rates", rates)]);
        let [found, _, why] = only_row(&report, "rate");
        assert_eq!(found, rate, "{line}");
        match reason {
            None => assert_eq!(why, None),
            Some(reason) => assert!(why.unwrap().contains(reason), "{line}: {why:?}"),
        }
    }
}

#[test]
fn a_calculated_qualifier_is_checked_like_a_key() {
    let mut deep = field("lines", "end", &[]);
    for _ in 0..12 {
        deep = same_day(deep);
    }
    let high = || field("lines", "high", &[]);
    for (date, weight, code) in [
        (deep, json!("high"), "EXPRESSION_DEPTH"),
        (
            same_day(field("rates", "start", &[])),
            json!("high"),
            "INVALID_PATH",
        ),
        (same_number(high()), json!("high"), "TYPE_MISMATCH"),
        (
            json!("end"),
            same_day(field("lines", "end", &[])),
            "TYPE_MISMATCH",
        ),
        (
            same_day(field("rates", "start", &["rate"])),
            json!("high"),
            "INVALID_PATH",
        ),
    ] {
        let recipe = Recipe::from_json(&qualified_only(date, weight).to_string());
        let error = match recipe {
            Err(error) => error,
            Ok(recipe) => validate(&recipe).error().unwrap(),
        };
        assert_eq!(error.code, code, "{}", error.message);
    }
}
