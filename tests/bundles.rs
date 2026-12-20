//! Writing a run to a directory and reading it back.
use iresiphi::{ExecutionContext, model::*};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};
fn fixture() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    std::fs::write(&input, br#"[{"id":"a"}]"#).unwrap();
    let recipe: Recipe = serde_json::from_value(serde_json::json!({
        "format_version":"0.1", "name":"bundle test",
        "sources":[{"id":"lines","identity":["id"],"grain":["id"],"projection":{"array":"","fields":{"id":{"path":"/id","data_type":{"kind":"string"}}}}}],
        "outputs":[{"id":"review","anchor":"lines","columns":[
            {"name":"empty","expr":{"op":"literal","value":{"kind":"string","value":""}}},
            {"name":"null","expr":{"op":"literal","value":{"kind":"null"}}},
            {"name":"slash","expr":{"op":"literal","value":{"kind":"string","value":"\\N"}}},
            {"name":"quoted","expr":{"op":"literal","value":{"kind":"string","value":"a,\"b\"\nc"}}}
        ]}]
    })).unwrap();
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
        evidence: iresiphi::model::Evidence::Full,
        spill_directory: None,
        ..Policy::default()
    };
    (dir, recipe, bindings, policy)
}
#[test]
fn bundle_roundtrips_csv_null_empty_backslash_and_quoting_and_refuses_retry() {
    let (dir, recipe, bindings, policy) = fixture();
    let destination = dir.path().join("bundle");
    let context = ExecutionContext::default();
    let run = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(run.status.as_str(), "succeeded", "{:?}", run.diagnostics);
    let schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(destination.join("schema.json")).unwrap()).unwrap();
    let filename = schema["csv"]["files"]["review"].as_str().unwrap();
    let mut reader = csv::Reader::from_path(destination.join(filename)).unwrap();
    let headers = reader.headers().unwrap().clone();
    let record = reader.records().next().unwrap().unwrap();
    let values: BTreeMap<_, _> = headers.iter().zip(record.iter()).collect();
    assert_eq!(values["empty"], "");
    assert_eq!(values["null"], "\\N");
    assert_eq!(values["slash"], "\\\\N");
    assert_eq!(values["quoted"], "a,\"b\"\nc");
    let before = std::fs::read(destination.join("manifest.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&before).unwrap()["complete"],
        true
    );
    let retry = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(retry.status.as_str(), "failed");
    assert_eq!(retry.diagnostics[0].code, "DESTINATION_EXISTS");
    assert_eq!(
        std::fs::read(destination.join("manifest.json")).unwrap(),
        before
    );
}
#[test]
fn cancelled_and_over_budget_runs_publish_nothing_and_leave_no_staging() {
    let (dir, recipe, bindings, mut policy) = fixture();
    let context = ExecutionContext::default();
    let destination = dir.path().join("bundle");
    let cancelled = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(true),
    );
    assert_eq!(cancelled.status.as_str(), "cancelled");
    assert!(!destination.exists());
    policy.limits.output_bytes = 1;
    let failed = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(failed.status.as_str(), "failed");
    assert!(!destination.exists());
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".iresiphi-")
    }));
}
#[test]
#[cfg(unix)]
fn bundle_rejects_symlink_parent_and_outside_roots() {
    let (dir, recipe, bindings, policy) = fixture();
    let other = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(other.path(), dir.path().join("link")).unwrap();
    let context = ExecutionContext::default();
    for destination in [dir.path().join("link/bundle"), other.path().join("bundle")] {
        let report = context.run_bundle(
            &recipe,
            &bindings,
            &policy,
            &destination,
            &AtomicBool::new(false),
        );
        assert_eq!(report.status.as_str(), "failed");
        assert!(!destination.exists());
    }
}

/// Records which run phases were entered.
#[derive(Default)]
struct Phases {
    flag: AtomicBool,
    seen: std::sync::Mutex<Vec<iresiphi::RunPhase>>,
}
impl iresiphi::Cancellation for Phases {
    fn flag(&self) -> &AtomicBool {
        &self.flag
    }
    fn entered(&self, phase: iresiphi::RunPhase) {
        self.seen.lock().unwrap().push(phase);
    }
}

/// The fixture with one wide column, so results are much larger than the source.
fn wide() -> (tempfile::TempDir, Recipe, Bindings, Policy) {
    let (dir, mut recipe, bindings, policy) = fixture();
    let mut declaration = serde_json::to_value(&recipe).unwrap();
    declaration["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"name":"wide","expr":{"op":"literal","value":{"kind":"string","value":"w".repeat(4096)}}}));
    recipe = serde_json::from_value(declaration).unwrap();
    (dir, recipe, bindings, policy)
}

/// A bundle run writes rows as it produces them and keeps none, so
/// `limits.retained_bytes` does not bound its results; `limits.output_bytes`
/// does.
#[test]
fn bundle_runs_retain_no_results() {
    let (dir, recipe, bindings, mut policy) = wide();
    let context = ExecutionContext::default();
    let memory = context.run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        memory.status.as_str(),
        "succeeded",
        "{:?}",
        memory.diagnostics
    );
    let bytes = memory.manifest["retained_result_bytes"].as_u64().unwrap() as usize;
    assert!(bytes > 4096, "{bytes}");

    policy.limits.retained_bytes = bytes - 1;
    let refused = context.run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(refused.status.as_str(), "failed");
    assert_eq!(refused.diagnostics[0].code, "RESOURCE_LIMIT");
    assert_eq!(refused.diagnostics[0].phase.as_str(), "delivery");

    let destination = dir.path().join("bundle");
    let bundled = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(
        bundled.status.as_str(),
        "succeeded",
        "{:?}",
        bundled.diagnostics
    );
    assert!(bundled.tables.is_empty() && bundled.evidence.is_empty());
    // Counts, totals and the measured result size match the memory run exactly.
    for key in [
        "retained_result_bytes",
        "counts",
        "totals",
        "evidence",
        "resolved_rows",
    ] {
        assert_eq!(bundled.manifest[key], memory.manifest[key], "{key}");
    }
    let tables = iresiphi::sink::read_bundle(&destination).unwrap();
    assert_eq!(tables["review"], memory.tables["review"]);
    assert_eq!(tables["_evidence"].len(), memory.evidence.len());

    policy.limits.output_bytes = bytes - 1;
    let over = context.run_bundle(
        &recipe,
        &bindings,
        &policy,
        &dir.path().join("over"),
        &AtomicBool::new(false),
    );
    assert_eq!(over.status.as_str(), "failed");
    assert_eq!(over.diagnostics[0].code, "RESOURCE_LIMIT");
    assert_eq!(over.manifest["delivery"]["committed"], false);
    assert!(!dir.path().join("over").exists());
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".iresiphi-")
    }));
}

/// The destination is approved before any source is read: an existing destination
/// fails the run without opening a source, even one that does not exist.
#[test]
fn an_existing_destination_is_refused_before_any_source_is_read() {
    let (dir, recipe, mut bindings, policy) = fixture();
    bindings.get_mut("lines").unwrap().path = dir.path().join("missing.json").into();
    let destination = dir.path().join("bundle");
    std::fs::create_dir(&destination).unwrap();
    let phases = Phases::default();
    let report =
        ExecutionContext::default().run_bundle(&recipe, &bindings, &policy, &destination, &phases);
    assert_eq!(report.status.as_str(), "failed");
    assert_eq!(report.diagnostics[0].code, "DESTINATION_EXISTS");
    assert_eq!(report.diagnostics[0].phase.as_str(), "delivery");
    assert_eq!(report.manifest["complete"], false);
    assert_eq!(report.manifest["delivery"]["committed"], false);
    assert!(
        phases.seen.lock().unwrap().is_empty(),
        "no phase was entered"
    );
}

/// A destination inside a directory that is not there names that directory and says
/// to create it: a run creates only the bundle directory itself.
#[test]
fn a_destination_in_a_missing_directory_names_the_directory() {
    let (dir, recipe, bindings, policy) = fixture();
    let missing = dir.path().join("bundles");
    let destination = missing.join("2026-11");
    let report = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &Phases::default(),
    );
    assert_eq!(report.status.as_str(), "failed");
    let fault = &report.diagnostics[0];
    assert_eq!(fault.code, "OUTPUT_IO");
    assert_eq!(
        fault.message,
        format!(
            "{} does not exist; a run creates only the bundle directory itself",
            missing.display()
        )
    );
    assert!(
        fault
            .remediation
            .as_deref()
            .unwrap()
            .starts_with(&format!("Create the directory {}", missing.display()))
    );
    assert!(!missing.exists(), "nothing was created");
}

/// A run that fails after output started removes its staged rows and says so.
#[test]
fn a_run_failing_while_writing_removes_its_staging() {
    let (dir, recipe, bindings, mut policy) = wide();
    policy.limits.output_bytes = 4096;
    let phases = Phases::default();
    let destination = dir.path().join("bundle");
    let report =
        ExecutionContext::default().run_bundle(&recipe, &bindings, &policy, &destination, &phases);
    assert_eq!(report.status.as_str(), "failed");
    assert_eq!(report.diagnostics[0].code, "RESOURCE_LIMIT");
    assert_eq!(
        *phases.seen.lock().unwrap(),
        vec![iresiphi::RunPhase::Parse, iresiphi::RunPhase::Write]
    );
    assert_eq!(report.manifest["delivery"]["status"], "failed");
    assert!(report.manifest["cleanup"]["staging"].is_string());
    assert_eq!(
        report.manifest["cleanup"]["leftovers"],
        serde_json::json!([])
    );
    assert!(!destination.exists());
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".iresiphi-")
    }));
}

/// A delivered bundle with typed columns, for corrupting one cell at a time.
fn typed_bundle() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (dir, recipe, bindings, policy) = fixture();
    let mut declaration = serde_json::to_value(&recipe).unwrap();
    for (name, value) in [
        ("count", serde_json::json!({"kind":"int64","value":"7"})),
        (
            "amount",
            serde_json::json!({"kind":"decimal","value":"1.50"}),
        ),
        (
            "day",
            serde_json::json!({"kind":"date","value":"2026-01-02"}),
        ),
        ("flag", serde_json::json!({"kind":"boolean","value":true})),
    ] {
        declaration["outputs"][0]["columns"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"name":name,"expr":{"op":"literal","value":value}}));
    }
    let recipe: Recipe = serde_json::from_value(declaration).unwrap();
    let destination = dir.path().join("bundle");
    let run = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &destination,
        &AtomicBool::new(false),
    );
    assert_eq!(run.status.as_str(), "succeeded", "{:?}", run.diagnostics);
    let schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(destination.join("schema.json")).unwrap()).unwrap();
    let file = destination.join(schema["csv"]["files"]["review"].as_str().unwrap());
    (dir, destination, file)
}

/// Replace column `column` of the first data row of the CSV at `file` with `text`.
fn corrupt_cell(file: &std::path::Path, column: &str, text: &str) {
    let mut reader = csv::Reader::from_path(file).unwrap();
    let headers = reader.headers().unwrap().clone();
    let index = headers.iter().position(|h| h == column).unwrap();
    let mut rows: Vec<Vec<String>> = reader
        .records()
        .map(|r| r.unwrap().iter().map(str::to_owned).collect())
        .collect();
    rows[0][index] = text.to_owned();
    let mut writer = csv::Writer::from_path(file).unwrap();
    writer.write_record(&headers).unwrap();
    for row in rows {
        writer.write_record(&row).unwrap();
    }
    writer.flush().unwrap();
}

/// `Error.message` never contains source data values, and bundle cells hold
/// values derived from source records. A corrupt cell is located, not echoed.
#[test]
fn corrupt_bundle_cells_are_located_without_echoing_their_value() {
    for (column, text) in [
        ("count", "SECRET-4417"),
        ("amount", "SECRET-4417.x"),
        ("day", "SECRET-2026-13-45"),
        ("flag", "SECRET-yes"),
        ("quoted", "\\SECRET-undoubled"),
        ("null", "SECRET-untyped"),
    ] {
        let (_dir, destination, file) = typed_bundle();
        corrupt_cell(&file, column, text);
        let error = iresiphi::sink::read_bundle(&destination).unwrap_err();
        assert_eq!(error.code, "INVALID_BUNDLE", "{column}: {error:?}");
        let located = format!(
            "{} {}",
            error.message,
            error.context.as_deref().unwrap_or("")
        );
        assert!(
            located.contains("review"),
            "{column}: table not named: {error:?}"
        );
        assert!(
            located.contains(column),
            "{column}: column not named: {error:?}"
        );
        assert!(
            located.contains("row"),
            "{column}: row not named: {error:?}"
        );
        assert!(
            !located.contains("SECRET"),
            "{column}: value echoed: {error:?}"
        );
    }
    // Uncorrupted, the same bundle reads back.
    let (_dir, destination, _file) = typed_bundle();
    let tables = iresiphi::sink::read_bundle(&destination).unwrap();
    assert_eq!(tables["review"].len(), 1);
}

#[test]
fn bundle_keeps_cell_order_and_checks_column_types_only_for_non_null_cells() {
    let (_dir, destination, file) = typed_bundle();
    let schema_path = destination.join("schema.json");
    let mut schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&schema_path).unwrap()).unwrap();
    schema["tables"]["review"]["columns"] = serde_json::json!([
        {"name":"z", "type":{"kind":"int64"}},
        {"name":"z", "type":{"kind":"string"}},
        {"name":"a", "type":{"kind":"int64", "unknown":true}},
        {"name":"missing"}
    ]);
    std::fs::write(schema_path, serde_json::to_vec(&schema).unwrap()).unwrap();
    let first = "z,z,a,missing\n7,last,\\N,\\N\n";
    std::fs::write(&file, first).unwrap();
    let tables = iresiphi::sink::read_bundle(&destination).unwrap();
    assert_eq!(
        tables["review"],
        [BTreeMap::from([
            ("a".into(), Value::Null),
            ("missing".into(), Value::Null),
            (
                "z".into(),
                Value::String {
                    value: "last".into()
                }
            ),
        ])]
    );

    for (second, column, reason) in [
        ("private,last,9,\\N", "z", "int64"),
        ("7,last,\\private,\\N", "a", "undoubled leading backslash"),
        ("7,last,9,\\N", "a", "column without a declared type"),
        ("7,last,\\N,9", "missing", "column without a declared type"),
    ] {
        std::fs::write(&file, format!("{first}{second}\n")).unwrap();
        let error = iresiphi::sink::read_bundle(&destination).unwrap_err();
        assert_eq!(error.code, "INVALID_BUNDLE");
        assert!(
            error.message.contains(&format!("column {column:?}")),
            "{error:?}"
        );
        assert!(error.message.contains("row 2"), "{error:?}");
        assert!(error.message.contains(reason), "{error:?}");
        assert!(!error.message.contains("private"), "{error:?}");
    }
}

#[test]
fn bundle_preserves_accepted_date_and_decimal_spellings() {
    let (_dir, destination, file) = typed_bundle();
    for (date, decimal) in [
        ("2024-02-29", "+0001.050".to_owned()),
        ("+10000-2-9", format!("-000{}", "9".repeat(38))),
        ("0000-02-29", format!("0.{}", "0".repeat(38))),
    ] {
        corrupt_cell(&file, "day", date);
        corrupt_cell(&file, "amount", &decimal);
        let tables = iresiphi::sink::read_bundle(&destination).unwrap();
        let row = &tables["review"][0];
        assert_eq!(row["day"], Value::Date { value: date.into() });
        assert_eq!(
            row["amount"],
            Value::Decimal {
                value: decimal.into()
            }
        );
    }
    corrupt_cell(&file, "day", "2023-02-29");
    let error = iresiphi::sink::read_bundle(&destination).unwrap_err();
    assert!(error.message.contains("date"));
    corrupt_cell(&file, "day", "2024-02-29");
    for decimal in [
        "1e0".to_owned(),
        "1.0.0".to_owned(),
        format!("0.{}", "0".repeat(39)),
        "9".repeat(39),
    ] {
        corrupt_cell(&file, "amount", &decimal);
        let error = iresiphi::sink::read_bundle(&destination).unwrap_err();
        assert!(error.message.contains("decimal"));
    }
}

#[test]
fn bundle_keeps_empty_tables_and_physical_row_order() {
    let (_dir, destination, file) = typed_bundle();
    let schema_path = destination.join("schema.json");
    let mut schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&schema_path).unwrap()).unwrap();
    let columns = serde_json::json!([{ "name": "count", "type": { "kind": "int64" } }]);
    schema["tables"]["review"]["columns"] = columns.clone();
    schema["tables"]["empty"] = serde_json::json!({ "columns": columns });
    schema["csv"]["files"]["empty"] = serde_json::json!("table-999.csv");
    std::fs::write(schema_path, serde_json::to_vec(&schema).unwrap()).unwrap();
    std::fs::write(file, "count\n+07\n-2\n").unwrap();
    std::fs::write(destination.join("table-999.csv"), "count\n").unwrap();

    let tables = iresiphi::sink::read_bundle(&destination).unwrap();
    assert!(tables["empty"].is_empty());
    let counts: Vec<_> = tables["review"].iter().map(|row| &row["count"]).collect();
    assert_eq!(
        counts,
        [
            &Value::Int64 {
                value: "+07".into()
            },
            &Value::Int64 { value: "-2".into() },
        ]
    );
}

type Visit = (String, Vec<String>, Vec<Value>);

/// Every visitor call, plus the visitor's final result.
fn visit_all(destination: &std::path::Path) -> (Vec<Visit>, iresiphi::model::Result<()>) {
    let mut visits = Vec::new();
    let result = iresiphi::sink::visit_bundle_rows(destination, |table, names, values| {
        visits.push((
            table.to_owned(),
            names.iter().map(|&name| name.to_owned()).collect(),
            values.to_vec(),
        ));
        Ok(())
    });
    (visits, result)
}

/// A bundle with tables `a` (two rows), `empty` (no rows) and `review` (duplicate
/// and untyped columns), each with its own CSV file.
fn multi_table_bundle() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (dir, destination, file) = typed_bundle();
    let schema_path = destination.join("schema.json");
    let mut schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&schema_path).unwrap()).unwrap();
    let count = serde_json::json!([{ "name": "count", "type": { "kind": "int64" } }]);
    schema["tables"]["a"] = serde_json::json!({ "columns": count });
    schema["tables"]["empty"] = serde_json::json!({ "columns": count });
    schema["tables"]["review"]["columns"] = serde_json::json!([
        {"name":"z", "type":{"kind":"int64"}},
        {"name":"z", "type":{"kind":"string"}},
        {"name":"a", "type":{"kind":"boolean"}},
        {"name":"missing"}
    ]);
    // Drop the run's own `_evidence` and `_reconciliation` tables.
    let review = schema["csv"]["files"]["review"].clone();
    schema["csv"]["files"] = serde_json::json!({
        "a": "table-997.csv",
        "empty": "table-998.csv",
        "review": review,
    });
    std::fs::write(schema_path, serde_json::to_vec(&schema).unwrap()).unwrap();
    std::fs::write(destination.join("table-997.csv"), "count\n+07\n-2\n").unwrap();
    std::fs::write(destination.join("table-998.csv"), "count\n").unwrap();
    std::fs::write(&file, "z,z,a,missing\n7,last,true,\\N\n8,,\\N,\\N\n").unwrap();
    (dir, destination, file)
}

fn text(kind: fn(String) -> Value, value: &str) -> Value {
    kind(value.into())
}

#[test]
fn visitor_streams_rows_in_physical_order_and_agrees_with_read_bundle() {
    let (_dir, destination, _file) = multi_table_bundle();
    let (visits, result) = visit_all(&destination);
    result.unwrap();
    let int = |v| {
        text(
            |value| Value::Int64 {
                value: value.into(),
            },
            v,
        )
    };
    let string = |v| {
        text(
            |value| Value::String {
                value: value.into(),
            },
            v,
        )
    };
    let review = ["z", "z", "a", "missing"].map(String::from).to_vec();
    assert_eq!(
        visits,
        [
            ("a".into(), vec!["count".into()], vec![int("+07")]),
            ("a".into(), vec!["count".into()], vec![int("-2")]),
            (
                "review".into(),
                review.clone(),
                vec![
                    int("7"),
                    string("last"),
                    Value::Boolean { value: true },
                    Value::Null
                ]
            ),
            (
                "review".into(),
                review,
                vec![int("8"), string(""), Value::Null, Value::Null]
            ),
        ]
    );

    // Folding the visits by name, last value wins, gives the eager rows; the
    // eager result also keeps the table the visitor never saw.
    let mut folded: BTreeMap<String, Vec<BTreeMap<String, Value>>> = BTreeMap::new();
    for (table, names, values) in visits {
        folded
            .entry(table)
            .or_default()
            .push(names.into_iter().zip(values).collect());
    }
    folded.insert("empty".into(), Vec::new());
    assert_eq!(iresiphi::sink::read_bundle(&destination).unwrap(), folded);
}

#[test]
fn visitor_error_stops_reading_and_is_returned_unchanged() {
    let (_dir, destination, _file) = multi_table_bundle();
    let mut calls = 0;
    let error = iresiphi::sink::visit_bundle_rows(&destination, |table, _, _| {
        calls += 1;
        assert_eq!(table, "a");
        Err(Error::new("CALLER_STOP", Phase::Result, "enough"))
    })
    .unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("CALLER_STOP", "enough")
    );
}

#[test]
fn visitor_sees_earlier_rows_then_the_eager_error_for_a_malformed_row() {
    let (_dir, destination, file) = multi_table_bundle();
    for (second, column, reason) in [
        ("private,last,true,\\N", "z", "int64"),
        ("8,last,private,\\N", "a", "boolean"),
        ("8,\\private,true,\\N", "z", "undoubled leading backslash"),
        (
            "8,last,true,private",
            "missing",
            "column without a declared type",
        ),
    ] {
        std::fs::write(&file, format!("z,z,a,missing\n7,last,true,\\N\n{second}\n")).unwrap();
        let eager = iresiphi::sink::read_bundle(&destination).unwrap_err();
        let (visits, result) = visit_all(&destination);
        let error = result.unwrap_err();
        assert_eq!(
            (&error.code, &error.message, &error.context),
            (&eager.code, &eager.message, &eager.context)
        );
        assert_eq!(error.code, "INVALID_BUNDLE");
        assert!(
            error.message.contains(&format!("column {column:?}")),
            "{error:?}"
        );
        assert!(error.message.contains("row 2"), "{error:?}");
        assert!(error.message.contains(reason), "{error:?}");
        assert!(!error.message.contains("private"), "{error:?}");
        // Table `a` and the first `review` row were consumed before the failure.
        let tables: Vec<_> = visits.iter().map(|(table, _, _)| table.as_str()).collect();
        assert_eq!(tables, ["a", "a", "review"]);
    }

    // A malformed later table fails after earlier tables were visited.
    std::fs::write(&file, "z,z,a\n7,last,true\n").unwrap();
    let eager = iresiphi::sink::read_bundle(&destination).unwrap_err();
    let (visits, result) = visit_all(&destination);
    let error = result.unwrap_err();
    assert_eq!((&error.code, &error.message), (&eager.code, &eager.message));
    assert!(
        error.message.contains("header mismatch in review"),
        "{error:?}"
    );
    assert_eq!(visits.len(), 2);

    // A record with the wrong field count is refused like the eager reader does.
    std::fs::write(&file, "z,z,a,missing\n7,last,true,\\N\n8,last\n").unwrap();
    let eager = iresiphi::sink::read_bundle(&destination).unwrap_err();
    let (visits, result) = visit_all(&destination);
    let error = result.unwrap_err();
    assert_eq!((&error.code, &error.message), (&eager.code, &eager.message));
    assert_eq!(visits.len(), 3);
}

#[test]
fn visitor_refuses_incomplete_bundles_before_any_row() {
    let (_dir, destination, _file) = multi_table_bundle();
    std::fs::write(destination.join("manifest.json"), br#"{"complete":false}"#).unwrap();
    let eager = iresiphi::sink::read_bundle(&destination).unwrap_err();
    let (visits, result) = visit_all(&destination);
    let error = result.unwrap_err();
    assert_eq!((&error.code, &error.message), (&eager.code, &eager.message));
    assert!(visits.is_empty());
}

/// Measures consumption of an already generated bundle, with no fixture setup
/// in the measured process. Run this test alone to get peak read RSS.
#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn council_bench_read_workload_bundle() {
    let bundle = std::env::var_os("IRESIPHI_BENCH_BUNDLE").unwrap();
    let expected_rows: usize = std::env::var("IRESIPHI_BENCH_ROWS")
        .unwrap()
        .parse()
        .unwrap();
    let start = std::time::Instant::now();
    let tables = iresiphi::sink::read_bundle(std::path::Path::new(&bundle)).unwrap();
    let rows = tables.values().map(Vec::len).sum::<usize>();
    let cells = tables.values().flatten().map(BTreeMap::len).sum::<usize>();
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(rows, expected_rows);
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    println!(
        "COUNCIL_BENCH read_workload {elapsed:.3} ms {cells} cells, peak {}",
        peak.unwrap().trim()
    );
}

/// Throughput of `read_bundle` on a large typed table (ignored; timing only).
#[test]
#[ignore]
fn council_bench_read_bundle() {
    let (_dir, destination, file) = typed_bundle();
    let mut reader = csv::Reader::from_path(&file).unwrap();
    let headers = reader.headers().unwrap().clone();
    let template: Vec<String> = reader
        .records()
        .next()
        .unwrap()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    let mut writer = csv::Writer::from_path(&file).unwrap();
    writer.write_record(&headers).unwrap();
    let rows = 200_000;
    for i in 0..rows {
        let mut row = template.clone();
        for (h, cell) in headers.iter().zip(row.iter_mut()) {
            match h {
                "count" => *cell = (i * 7 - 3).to_string(),
                "amount" => *cell = format!("{}.{:02}", i, i % 100),
                "day" => *cell = format!("20{:02}-{:02}-{:02}", i % 100, i % 12 + 1, i % 28 + 1),
                "flag" => *cell = (i % 2 == 0).to_string(),
                "empty" => *cell = format!("row-{i}"),
                _ => {}
            }
        }
        writer.write_record(&row).unwrap();
    }
    writer.flush().unwrap();
    drop(writer);
    let mut times = Vec::new();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let tables = iresiphi::sink::read_bundle(&destination).unwrap();
        times.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(tables["review"].len(), rows as usize);
    }
    let best = times.iter().cloned().fold(f64::INFINITY, f64::min);
    println!("COUNCIL_BENCH read_bundle_200k {best:.3} ms");
}

/// Extra shapes: write a bundle with the given columns (name, type JSON, cell fn) and time read_bundle.
fn council_extra_shape(
    name: &str,
    columns: &[(String, serde_json::Value)],
    rows: usize,
    cell: &dyn Fn(usize, usize) -> String,
) {
    let (_dir, destination, file) = typed_bundle();
    let schema_path = destination.join("schema.json");
    let mut schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&schema_path).unwrap()).unwrap();
    schema["tables"]["review"]["columns"] = serde_json::Value::Array(
        columns
            .iter()
            .map(|(n, t)| serde_json::json!({"name": n, "type": t}))
            .collect(),
    );
    std::fs::write(&schema_path, serde_json::to_vec(&schema).unwrap()).unwrap();
    let mut writer = csv::Writer::from_path(&file).unwrap();
    writer
        .write_record(columns.iter().map(|(n, _)| n.as_str()))
        .unwrap();
    for i in 0..rows {
        writer
            .write_record((0..columns.len()).map(|c| cell(i, c)))
            .unwrap();
    }
    writer.flush().unwrap();
    drop(writer);
    let mut times = Vec::new();
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let tables = iresiphi::sink::read_bundle(&destination).unwrap();
        times.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(tables["review"].len(), rows);
    }
    let best = times.iter().cloned().fold(f64::INFINITY, f64::min);
    println!("COUNCIL_BENCH {name} {best:.3} ms");
}

#[test]
#[ignore]
fn council_bench_read_bundle_extra() {
    let string = serde_json::json!({"kind": "string"});
    let wide: Vec<_> = (0..64)
        .map(|c| (format!("c{c:02}"), string.clone()))
        .collect();
    council_extra_shape("wide_64x20k", &wide, 20_000, &|i, c| format!("v{i}-{c}"));
    council_extra_shape(
        "narrow_int64_1m",
        &[("n".into(), serde_json::json!({"kind": "int64"}))],
        1_000_000,
        &|i, _| (i as i64 * 37 - 11).to_string(),
    );
    let dec: Vec<_> = (0..9)
        .map(|c| (format!("d{c}"), serde_json::json!({"kind": "decimal"})))
        .collect();
    council_extra_shape("decimal_heavy_9x200k", &dec, 200_000, &|i, c| {
        let scale = 10 + (c * 3) % 28;
        let digits = format!(
            "{:0>38}",
            format!(
                "{}{}",
                12345678901234567u64 + i as u64,
                "98765432109876543210"
            )
        );
        let digits = &digits[digits.len() - 30 - (i % 8)..];
        let (int, frac) = digits.split_at(digits.len() - scale.min(digits.len() - 1));
        format!("{int}.{frac}")
    });
    council_extra_shape(
        "half_null_string_200k",
        &[("s".into(), string.clone())],
        200_000,
        &|i, _| {
            if i % 2 == 0 {
                format!("shipment-{i:06}")
            } else {
                "\\N".into()
            }
        },
    );
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn council_bench_visit_workload_bundle() {
    let bundle = std::env::var_os("IRESIPHI_BENCH_BUNDLE").unwrap();
    let expected_rows: usize = std::env::var("IRESIPHI_BENCH_ROWS")
        .unwrap()
        .parse()
        .unwrap();
    let mut rows = 0;
    let mut cells = 0;
    let start = std::time::Instant::now();
    iresiphi::sink::visit_bundle_rows(std::path::Path::new(&bundle), |table, columns, values| {
        std::hint::black_box((table, columns, values));
        rows += 1;
        cells += values.len();
        Ok(())
    })
    .unwrap();
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(rows, expected_rows);
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    println!(
        "COUNCIL_BENCH visit_workload {elapsed:.3} ms {cells} cells, peak {}",
        peak.unwrap().trim()
    );
}

#[test]
fn bundle_reads_utf8_bom_before_the_header() {
    let (_dir, destination, file) = typed_bundle();
    let expected = iresiphi::sink::read_bundle(&destination).unwrap();
    let mut csv = b"\xef\xbb\xbf".to_vec();
    csv.extend(std::fs::read(&file).unwrap());
    std::fs::write(file, csv).unwrap();
    assert_eq!(iresiphi::sink::read_bundle(&destination).unwrap(), expected);

    let mut rows = Vec::new();
    iresiphi::sink::visit_bundle_rows(&destination, |table, columns, values| {
        if table == "review" {
            rows.push(
                columns
                    .iter()
                    .map(|name| (*name).to_owned())
                    .zip(values.iter().cloned())
                    .collect::<BTreeMap<_, _>>(),
            );
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(rows, expected["review"]);
}

#[test]
fn columnar_bundles_keep_null_empty_and_literal_backslash_distinct() {
    use iresiphi::sink::{BundleFormat, read_bundle};

    let (dir, recipe, bindings, policy) = fixture();
    let context = ExecutionContext::default();
    let cancel = AtomicBool::new(false);
    let csv = dir.path().join("csv");
    let baseline = context.run_bundle(&recipe, &bindings, &policy, &csv, &cancel);
    assert_eq!(baseline.status, iresiphi::RunStatus::Succeeded);
    let expected = read_bundle(&csv).unwrap();
    for (name, format) in [
        ("parquet", BundleFormat::Parquet),
        ("arrow", BundleFormat::Arrow),
    ] {
        let dest = dir.path().join(name);
        let report =
            context.run_bundle_with_format(&recipe, &bindings, &policy, &dest, format, &cancel);
        assert_eq!(
            report.status,
            iresiphi::RunStatus::Succeeded,
            "{:?}",
            report.diagnostics
        );
        assert_eq!(read_bundle(&dest).unwrap(), expected);
        let retry =
            context.run_bundle_with_format(&recipe, &bindings, &policy, &dest, format, &cancel);
        assert_eq!(retry.diagnostics[0].code, "DESTINATION_EXISTS");
        assert_eq!(read_bundle(&dest).unwrap(), expected);
    }
}
