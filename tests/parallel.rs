//! Whatever a run does on more than one core, its results are those of the
//! single-threaded run. Bundles of generated workloads match goldens recorded
//! from the sequential executor, and when several sources or several lines
//! fail, the run reports the failure a sequential run meets first.
//!
//! Goldens live in `tests/fixtures/parallel.goldens.json`. Regenerate them, only
//! for an intended change in results, with
//! `IRESIPHI_BLESS=1 cargo test --test parallel`.
#[path = "support/generated.rs"]
mod generated;
#[path = "support/read_record.rs"]
mod read_record;
use generated::*;
use iresiphi::{ExecutionContext, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::Mutex, sync::atomic::AtomicBool};

const GOLDENS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/parallel.goldens.json"
);

/// Blessing rewrites one shared file; cases record into it one at a time.
static GOLDEN: Mutex<()> = Mutex::new(());

fn check_golden(case: &str, mut actual: Json) {
    let _lock = GOLDEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut goldens: BTreeMap<String, Json> = std::fs::read_to_string(GOLDENS)
        .ok()
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default();
    if std::env::var_os("IRESIPHI_BLESS").is_some() {
        goldens.insert(case.to_owned(), actual);
        std::fs::write(
            GOLDENS,
            serde_json::to_string_pretty(&goldens).unwrap() + "\n",
        )
        .unwrap();
        return;
    }
    let mut expected = goldens
        .remove(case)
        .unwrap_or_else(|| panic!("no golden for {case}; bless it"));
    if read_record::by_column() {
        // The manifest says of each source how the run held it.
        for results in [&mut actual, &mut expected] {
            if let Some(files) = results.get_mut("files").and_then(Json::as_object_mut) {
                files.remove("manifest.json").expect("a manifest");
            }
        }
    }
    assert_eq!(
        actual,
        expected,
        "{case}: results differ from the sequential run\nactual: {}",
        serde_json::to_string_pretty(&actual).unwrap()
    );
}

fn limits(fixture: &mut Generated, set: Json) {
    let mut limits = serde_json::to_value(&fixture.policy.limits).unwrap();
    for (key, value) in set.as_object().unwrap() {
        limits[key] = value.clone();
    }
    fixture.policy.limits = serde_json::from_value(limits).unwrap();
}

fn run(fixture: &Generated, name: &str) -> iresiphi::RunReport {
    ExecutionContext::default().run_bundle(
        &fixture.recipe,
        &fixture.bindings,
        &fixture.policy,
        &fixture.destination(name),
        &AtomicBool::new(false),
    )
}

fn bundle_case(case: &str, args: &[&str], set: Json) {
    let mut fixture = generate(args);
    limits(&mut fixture, set);
    let report = run(&fixture, "bundle");
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{case}: {:?}",
        report.diagnostics
    );
    let digest = bundle_digest(&fixture, &fixture.destination("bundle"));
    check_golden(
        case,
        json!({"status": report.status, "diagnostics": diagnostics(&report), "files": digest}),
    );
}

fn failure_case(case: &str, fixture: &Generated) {
    let report = run(fixture, "bundle");
    assert_eq!(
        report.status.as_str(),
        "failed",
        "{case}: {:?}",
        report.diagnostics
    );
    assert!(!fixture.destination("bundle").exists(), "{case}");
    check_golden(
        case,
        json!({"status": report.status, "diagnostics": diagnostics(&report)}),
    );
}

#[test]
fn invoice_bundle_with_problem_evidence_matches_the_sequential_run() {
    bundle_case(
        "invoice_problems",
        &["--lines", "1200"],
        json!({"batch_rows": 64}),
    );
}

#[test]
fn invoice_bundle_with_full_evidence_matches_the_sequential_run() {
    bundle_case(
        "invoice_full",
        &["--lines", "1200", "--evidence", "full"],
        json!({"batch_rows": 64}),
    );
}

#[test]
fn invoice_bundle_with_uneven_batches_matches_the_sequential_run() {
    bundle_case(
        "invoice_uneven",
        &["--lines", "301"],
        json!({"batch_rows": 7}),
    );
}

#[test]
fn customer_month_bundle_with_spilled_targets_matches_the_sequential_run() {
    bundle_case(
        "customer_month_spilled",
        &[
            "--workload",
            "customer-month",
            "--customers",
            "40",
            "--transactions",
            "3000",
        ],
        json!({"batch_rows": 64, "target_bytes": 4096}),
    );
}

#[test]
fn customer_month_bundle_with_held_targets_matches_the_sequential_run() {
    bundle_case(
        "customer_month_held",
        &[
            "--workload",
            "customer-month",
            "--customers",
            "40",
            "--transactions",
            "3000",
        ],
        json!({}),
    );
}

/// Replace the last cell of a CSV file's last record with text that is not a decimal.
fn corrupt_csv(fixture: &Generated, source: &str) {
    let path = fixture.file(source);
    let text = std::fs::read_to_string(&path).unwrap();
    let body = text.trim_end_matches('\n');
    let cell = body.rfind(',').unwrap();
    std::fs::write(&path, format!("{},x\n", &body[..cell])).unwrap();
}

/// Cut the last bytes of a file so it no longer parses.
fn truncate(fixture: &Generated, source: &str, bytes: usize) {
    let path = fixture.file(source);
    let data = std::fs::read(&path).unwrap();
    std::fs::write(&path, &data[..data.len() - bytes]).unwrap();
}

#[test]
fn of_two_broken_sources_the_first_in_recipe_order_is_reported() {
    let fixture = generate(&["--lines", "300"]);
    // b precedes components in the recipe; components is smaller and would
    // finish first if both were read at once.
    truncate(&fixture, "b", 10);
    corrupt_csv(&fixture, "components");
    failure_case("broken_b_and_components", &fixture);
}

#[test]
fn of_two_broken_late_sources_the_first_in_recipe_order_is_reported() {
    let fixture = generate(&["--lines", "300"]);
    corrupt_csv(&fixture, "components");
    std::fs::write(fixture.file("enrichment"), b"not a workbook").unwrap();
    failure_case("broken_components_and_enrichment", &fixture);
}

#[test]
fn a_duplicated_identity_beside_a_parse_error_reports_the_earlier_source() {
    let fixture = generate(&["--lines", "300"]);
    // Repeat a's first line in a, and break the later rates file.
    let path = fixture.file("a");
    let mut document: Json = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let lines = document["lines"].as_array_mut().unwrap();
    lines.push(lines[0].clone());
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    truncate(&fixture, "rates", 30);
    failure_case("duplicate_a_and_broken_rates", &fixture);
}

#[test]
fn aggregate_input_bytes_fail_at_the_same_source_as_a_sequential_read() {
    let mut fixture = generate(&["--lines", "300"]);
    // The budget runs out halfway through components, the fifth of six sources.
    let size = |id: &str| std::fs::metadata(fixture.file(id)).unwrap().len();
    let budget =
        ["a", "b", "mapping", "rates"].map(size).iter().sum::<u64>() + size("components") / 2;
    limits(&mut fixture, json!({"input_bytes": budget}));
    failure_case("input_bytes", &fixture);
}

#[test]
fn retained_bytes_fail_at_the_same_source_as_a_sequential_read() {
    let mut fixture = generate(&["--lines", "300"]);
    limits(&mut fixture, json!({"retained_bytes": 150_000}));
    failure_case("retained_bytes", &fixture);
}

/// A recipe over `rows` JSON lines whose columns cast `n` to Int64 and `flag`
/// to Boolean, so a line with bad text fails with a message naming the column.
fn casting(rows: usize, bad_n: usize, bad_flag: usize) -> Generated {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("fixture");
    std::fs::create_dir(&root).unwrap();
    let lines: Vec<Json> = (0..rows)
        .map(|i| {
            json!({
                "id": format!("L{i:05}"),
                "code": (["A", "B", "C"][i % 3]),
                "n": if i == bad_n { "x".to_owned() } else { i.to_string() },
                "flag": if i == bad_flag { "maybe" } else { "true" },
            })
        })
        .collect();
    std::fs::write(root.join("lines.json"), serde_json::to_vec(&lines).unwrap()).unwrap();
    std::fs::write(root.join("rates.csv"), "id,code,rate\nr1,A,1.5\nr2,B,2\n").unwrap();
    let string = |p: &str| json!({"path":p,"data_type":{"kind":"string"}});
    let field =
        |s: &str, f: &str, path: &[&str]| json!({"op":"field","source":s,"field":f,"path":path});
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"casting lines",
            "sources":[
                {"id":"lines","identity":["id"],"grain":["id"],"projection":{"array":"","fields":{
                    "id":string("/id"),"code":string("/code"),"n":string("/n"),"flag":string("/flag")}}},
                {"id":"rates","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":string("id"),"code":string("code"),
                    "rate":{"path":"rate","data_type":{"kind":"decimal"}}}}}
            ],
            "relationships":[
                {"id":"rate","from":"lines","to":"rates","from_keys":["code"],"to_keys":["code"],
                 "cardinality":"many_to_one"}
            ],
            "outputs":[{"id":"cast","anchor":"lines","columns":[
                {"name":"id","expr":field("lines","id",&[])},
                {"name":"rate","expr":field("rates","rate",&["rate"])},
                {"name":"n","expr":{"op":"cast","expr":field("lines","n",&[]),"data_type":{"kind":"int64"}}},
                {"name":"flag","expr":{"op":"cast","expr":field("lines","flag",&[]),"data_type":{"kind":"boolean"}}}
            ]}]
        })
        .to_string(),
    )
    .unwrap();
    let bindings = [
        ("lines", "lines.json", "json"),
        ("rates", "rates.csv", "csv"),
    ]
    .into_iter()
    .map(|(id, file, adapter)| {
        (
            id.to_owned(),
            Binding {
                path: root.join(file).into(),
                adapter: Adapter::named(adapter).unwrap(),
                settings: BTreeMap::new(),
            },
        )
    })
    .collect();
    let mut limits = Limits::default();
    limits.batch_rows = 32;
    let policy = Policy {
        allowed_read_roots: vec![root.clone()],
        allowed_output_roots: vec![root],
        limits,
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Problems,
        spill_directory: None,
        ..Policy::default()
    };
    Generated {
        dir,
        recipe,
        bindings,
        policy,
    }
}

#[test]
fn the_first_failing_line_decides_the_error_across_batches() {
    // The Int64 failure is on an earlier line, in an earlier batch.
    failure_case("cast_n_then_flag", &casting(2000, 250, 1450));
    // The Boolean failure is on an earlier line; the later one is cheap to reach.
    failure_case("cast_flag_then_n", &casting(2000, 1450, 250));
    // Failures on the first and the last line.
    failure_case("cast_first_and_last", &casting(2000, 1999, 0));
}

#[test]
fn an_output_byte_budget_fails_where_the_sequential_run_fails() {
    let mut fixture = generate(&["--lines", "1200", "--evidence", "full"]);
    for batch_rows in [1, 64, 512] {
        limits(
            &mut fixture,
            json!({"batch_rows": batch_rows, "output_bytes": 400_000}),
        );
        failure_case("output_bytes", &fixture);
    }
}
