//! Declared business-key uniqueness checks on sources, verified through public
//! seams (`Recipe`, `validate`, `validate_bound`, `explain`, `explain_bound`,
//! `ExecutionContext::run`, `run_bundle`).

use iresiphi::{
    Binding, Bindings, ExecutionContext, Limits, Policy, Recipe, explain,
    model::{Evidence, Placement, Transfers, Value},
    validate,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, fs, path::Path, sync::atomic::AtomicBool};

fn recipe_from(value: Json) -> Recipe {
    Recipe::from_json(&value.to_string()).expect("valid recipe document")
}

fn invoice_unique_recipe(unique: Json) -> Json {
    json!({
        "format_version": "0.1",
        "name": "duplicate-shipment-review",
        "sources": [
            {
                "id": "invoice",
                "projection": {
                    "fields": {
                        "line_id": {"path": "line_id", "data_type": {"kind": "string"}},
                        "shipment_id": {"path": "shipment_id", "data_type": {"kind": "string"}, "nullable": true},
                        "charge_type": {"path": "charge_type", "data_type": {"kind": "string"}, "nullable": true},
                        "rate_code": {"path": "rate_code", "data_type": {"kind": "string"}},
                        "billed": {"path": "billed", "data_type": {"kind": "decimal"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["line_id"],
                "grain": ["line_id"],
                "unique": unique
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "code": {"path": "code", "data_type": {"kind": "string"}},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["code"],
                "grain": ["code"]
            }
        ],
        "relationships": [
            {
                "id": "invoice_rate",
                "from": "invoice",
                "to": "rates",
                "from_keys": ["rate_code"],
                "to_keys": ["code"],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "invoice",
                "columns": [
                    {"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}},
                    {"name": "shipment_id", "expr": {"op": "field", "source": "invoice", "field": "shipment_id"}},
                    {"name": "billed", "expr": {"op": "field", "source": "invoice", "field": "billed"}},
                    {"name": "expected", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["invoice_rate"]}},
                    {
                        "name": "variance",
                        "expr": {
                            "op": "subtract",
                            "left": {"op": "field", "source": "invoice", "field": "billed"},
                            "right": {"op": "field", "source": "rates", "field": "rate", "path": ["invoice_rate"]}
                        }
                    }
                ]
            }
        ]
    })
}

fn first_error_code(report: &iresiphi::validation::Report) -> Option<String> {
    report
        .checks
        .iter()
        .find_map(|c| c.diagnostic.as_ref().map(|d| d.code.clone()))
}

// ---------------------------------------------------------------------------
// Model, canonical JSON compatibility, static validation, explain.

#[test]
fn empty_unique_is_omitted_from_canonical_json_and_preserves_hash() {
    let mut without = invoice_unique_recipe(json!([]));
    without["sources"][0]
        .as_object_mut()
        .unwrap()
        .remove("unique");
    let with_empty = invoice_unique_recipe(json!([]));

    let r_without = recipe_from(without);
    let r_empty = recipe_from(with_empty);

    assert_eq!(
        r_without.canonical_json().unwrap(),
        r_empty.canonical_json().unwrap()
    );
    assert_eq!(r_without.hash().unwrap(), r_empty.hash().unwrap());
    assert!(
        !r_without.canonical_json().unwrap().contains("\"unique\""),
        "empty unique must be omitted from canonical JSON"
    );
}

#[test]
fn declared_unique_round_trips_and_changes_recipe_hash() {
    let mut without = invoice_unique_recipe(json!([]));
    without["sources"][0]
        .as_object_mut()
        .unwrap()
        .remove("unique");
    let with_unique =
        invoice_unique_recipe(json!([{"id": "shipment_once", "keys": ["shipment_id"]}]));

    let r_without = recipe_from(without);
    let r_unique = recipe_from(with_unique);
    assert_ne!(r_without.hash().unwrap(), r_unique.hash().unwrap());

    let reopened = Recipe::from_json(&r_unique.to_json().unwrap()).unwrap();
    assert_eq!(r_unique.hash().unwrap(), reopened.hash().unwrap());
    assert!(validate(&reopened).valid);
}

#[test]
fn static_validation_rejects_invalid_unique_declarations() {
    let assert_rejected = |doc: Json, expected_code: &str, label: &str| {
        let err = Recipe::from_json(&doc.to_string()).expect_err(label);
        assert_eq!(err.code, expected_code, "{label}: {err:?}");
        let raw: Recipe = serde_json::from_value(doc).expect("syntactically valid recipe");
        let report = validate(&raw);
        assert!(!report.valid, "{label}: expected invalid report");
        assert_eq!(
            first_error_code(&report).as_deref(),
            Some(expected_code),
            "{label}: {report:?}"
        );
    };

    assert_rejected(
        invoice_unique_recipe(json!([{"id": "", "keys": ["shipment_id"]}])),
        "DUPLICATE_ID",
        "empty unique check id",
    );
    assert_rejected(
        invoice_unique_recipe(json!([
            {"id": "shipment_once", "keys": ["shipment_id"]},
            {"id": "shipment_once", "keys": ["shipment_id", "charge_type"]}
        ])),
        "DUPLICATE_ID",
        "duplicate unique check id on same source",
    );
    assert_rejected(
        invoice_unique_recipe(json!([{"id": "shipment_once", "keys": []}])),
        "INVALID_UNIQUE_KEY",
        "empty key list",
    );
    assert_rejected(
        invoice_unique_recipe(
            json!([{"id": "shipment_once", "keys": ["shipment_id", "shipment_id"]}]),
        ),
        "INVALID_UNIQUE_KEY",
        "duplicate field inside unique keys",
    );
    assert_rejected(
        invoice_unique_recipe(json!([{"id": "shipment_once", "keys": ["no_such_field"]}])),
        "MISSING_REFERENCE",
        "unknown field in unique keys",
    );
}

#[test]
fn static_validation_allows_nullable_composite_and_multi_source_unique_checks() {
    let mut doc = invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]},
        {"id": "shipment_charge", "keys": ["shipment_id", "charge_type"]}
    ]));
    // Same check ID on a different source is distinct because subjects are source-scoped.
    doc["sources"][1]["unique"] = json!([{"id": "shipment_once", "keys": ["code"]}]);
    let r = recipe_from(doc);
    let report = validate(&r);
    assert!(report.valid, "expected valid report: {report:?}");
}

#[test]
fn explain_exposes_declared_unique_checks_and_omits_when_absent() {
    let r = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id", "charge_type"]}
    ])));
    let plan = explain(&r);
    let nodes = plan["nodes"].as_array().unwrap();
    let invoice = nodes.iter().find(|n| n["id"] == "source:invoice").unwrap();
    let rates = nodes.iter().find(|n| n["id"] == "source:rates").unwrap();

    assert_eq!(
        invoice["unique"],
        json!([{
            "id": "source:invoice/unique:shipment_once",
            "name": "shipment_once",
            "keys": ["shipment_id", "charge_type"],
            "null_policy": "nulls_distinct"
        }])
    );
    assert!(
        rates.get("unique").is_none(),
        "sources without unique checks should not emit a unique key in explain"
    );
}

// ---------------------------------------------------------------------------
// Runtime uniqueness detection, per-line status/reason, evidence,
// reconciliation totals, manifest check_results, and diagnostics.

fn csv_binding(path: &Path) -> Binding {
    Binding {
        path: path.to_path_buf().into(),
        adapter: iresiphi::model::Adapter::Csv,
        settings: BTreeMap::new(),
    }
}

fn default_policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.to_path_buf()],
        allowed_output_roots: vec![root.to_path_buf()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Placement::Local,
        transfers: Transfers::None,
        evidence: Evidence::Problems,
        ..Policy::default()
    }
}

fn str_val<'a>(row: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a str> {
    match row.get(key) {
        Some(Value::String { value }) => Some(value.as_str()),
        Some(Value::Decimal { value, .. }) => Some(value.as_str()),
        Some(Value::Int64 { value }) => Some(value.as_str()),
        Some(Value::Null) | None => None,
        other => panic!("unexpected value for {key}: {other:?}"),
    }
}

#[test]
fn duplicate_shipment_flags_clashing_lines_with_evidence_without_failing_run() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,FREIGHT,R1,100.00,AUD\n\
         L2,SHP-2,FREIGHT,R2,50.00,AUD\n\
         L3,SHP-2,FREIGHT,R2,50.00,AUD\n\
         L4,SHP-3,FREIGHT,R_MISSING,75.00,AUD\n",
    )
    .unwrap();
    fs::write(
        &rates_path,
        "code,rate,currency\n\
         R1,100.00,AUD\n\
         R2,50.00,AUD\n",
    )
    .unwrap();

    let recipe = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]}
    ])));
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let policy = default_policy(dir.path());
    let cancel = AtomicBool::new(false);

    let report = ExecutionContext::default().run(&recipe, &bindings, &policy, &cancel);
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");

    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();
    assert_eq!(rows.len(), 4);

    // L1 is clean and fully resolved.
    assert_eq!(str_val(rows["L1"], "_status"), Some("matched"));
    assert_eq!(str_val(rows["L1"], "_reason"), None);
    assert_eq!(str_val(rows["L1"], "expected"), Some("100.00"));
    assert_eq!(str_val(rows["L1"], "variance"), Some("0.00"));

    // L2 and L3 both clash on SHP-2: flagged duplicate, keep their matched expected/variance.
    for id in ["L2", "L3"] {
        assert_eq!(str_val(rows[id], "_status"), Some("duplicate"));
        assert_eq!(
            str_val(rows[id], "_reason"),
            Some("shipment_once duplicate: shares key with 1 other record")
        );
        assert_eq!(str_val(rows[id], "expected"), Some("50.00"));
        assert_eq!(str_val(rows[id], "variance"), Some("0.00"));
    }

    // L4 has an unmatched rate and is not a duplicate.
    assert_eq!(str_val(rows["L4"], "_status"), Some("unmatched"));
    assert_eq!(str_val(rows["L4"], "expected"), None);

    // Default evidence: problems -> L2, L3, L4 recorded (not L1).
    assert_eq!(report.evidence.len(), 3);
    let ev_by_loc: BTreeMap<&str, &Json> = report
        .evidence
        .iter()
        .map(|e| (e["source"]["location"].as_str().unwrap(), e))
        .collect();
    assert!(
        !ev_by_loc.contains_key("record:2"),
        "clean L1 omitted under problems evidence"
    );

    // Each clashing line links the group, which is recorded once with its records.
    let link = json!([{"check": "shipment_once", "group": 1, "group_size": 2}]);
    assert_eq!(ev_by_loc["record:3"]["duplicates"], link);
    assert_eq!(ev_by_loc["record:4"]["duplicates"], link);
    assert_eq!(
        report.evidence_of("duplicate").unwrap(),
        [json!({
            "check": "shipment_once",
            "group": 1,
            "group_size": 2,
            "key": {"shipment_id": "SHP-2"},
            "keys": ["shipment_id"],
            "records": [
                {"identity": {"line_id": "L2"}, "reference": ev_by_loc["record:3"]["source"]},
                {"identity": {"line_id": "L3"}, "reference": ev_by_loc["record:4"]["source"]},
            ],
            "source": "invoice",
        })]
    );
    assert_eq!(report.manifest["evidence"]["duplicate_rows"], 1);
    assert_eq!(report.evidence_count("duplicate").unwrap(), 1);

    // L4 (record:5) has no duplicates section.
    assert!(ev_by_loc["record:5"].get("duplicates").is_none());

    // Reconciliation totals quarantine L2 and L3 out of comparable and into unresolved.
    let billed = &report.manifest["totals"]["by_output"]["review"]["columns"]["billed"];
    assert_eq!(billed["population"], "275.00");
    assert_eq!(billed["comparable"], "100.00");
    assert_eq!(billed["unresolved"], "175.00");
    assert_eq!(report.manifest["resolved_rows"], 1);
    assert_eq!(report.manifest["unresolved_rows"], 3);
    assert_eq!(report.manifest["counts"]["review"]["duplicate_rows"], 2);
    assert_eq!(report.manifest["reconciliation"]["status"], "partial");

    // Check results include source.uniqueness.
    let checks = report.manifest["check_results"].as_array().unwrap();
    let uniq_check = checks
        .iter()
        .find(|c| c["id"] == "source.uniqueness")
        .expect("source.uniqueness in check_results");
    assert_eq!(uniq_check["status"], "passed");

    // Warning diagnostic emitted without raw values by default.
    let dup_diag = report
        .diagnostics
        .iter()
        .find(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .expect("DUPLICATE_BUSINESS_KEY warning");
    assert_eq!(dup_diag.severity.as_str(), "warning");
    assert_eq!(
        dup_diag.subject.as_deref(),
        Some("source:invoice/unique:shipment_once")
    );
    assert_eq!(dup_diag.check.as_deref(), Some("source.uniqueness"));
    assert_eq!(dup_diag.affected_outputs, vec!["review"]);
    assert_eq!(dup_diag.affected_count, Some(2));
    assert_eq!(dup_diag.count_status.as_str(), "exact");
    assert_eq!(dup_diag.samples.len(), 2);
    assert_eq!(dup_diag.samples[0].location, "record:3");
    assert_eq!(dup_diag.samples[1].location, "record:4");
    assert!(dup_diag.values.is_none());

    // With diagnostic_values opted in, offending key values are included.
    let mut with_values = policy.clone();
    with_values.diagnostic_values = true;
    let report_v = ExecutionContext::default().run(&recipe, &bindings, &with_values, &cancel);
    let diag_v = report_v
        .diagnostics
        .iter()
        .find(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .unwrap();
    assert_eq!(
        diag_v.values,
        Some(vec![
            json!({"shipment_id": "SHP-2"}),
            json!({"shipment_id": "SHP-2"})
        ])
    );
}

#[test]
fn clean_invoice_with_declared_unique_key_succeeds_with_zero_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,FREIGHT,R1,100.00,AUD\n\
         L2,SHP-2,FREIGHT,R2,50.00,AUD\n",
    )
    .unwrap();
    fs::write(
        &rates_path,
        "code,rate,currency\n\
         R1,100.00,AUD\n\
         R2,50.00,AUD\n",
    )
    .unwrap();

    let recipe = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]}
    ])));
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let policy = default_policy(dir.path());
    let cancel = AtomicBool::new(false);

    let report = ExecutionContext::default().run(&recipe, &bindings, &policy, &cancel);
    assert_eq!(report.status.as_str(), "succeeded");
    assert!(report.diagnostics.is_empty());
    assert!(report.evidence.is_empty());
    assert_eq!(report.manifest["resolved_rows"], 2);
    assert_eq!(report.manifest["unresolved_rows"], 0);
    assert_eq!(report.manifest["counts"]["review"]["duplicate_rows"], 0);
    let checks = report.manifest["check_results"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["id"] == "source.uniqueness" && c["status"] == "passed")
    );
}

// ---------------------------------------------------------------------------
// Groups of 3+, composite keys, null keys, decimal/int64 normalization,
// multiple checks, combined lookup + duplicate, filters, grouped outputs,
// bundles, and full bound validation.

#[test]
fn group_of_three_is_recorded_once_with_plural_reason_and_read_order() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-X,FREIGHT,R1,10.00,AUD\n\
         L2,SHP-X,FREIGHT,R1,10.00,AUD\n\
         L3,SHP-X,FREIGHT,R1,10.00,AUD\n",
    )
    .unwrap();
    fs::write(&rates_path, "code,rate,currency\nR1,10.00,AUD\n").unwrap();

    let recipe = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]}
    ])));
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(report.evidence.len(), 3);

    for row in &report.tables["review"] {
        assert_eq!(str_val(row, "_status"), Some("duplicate"));
        assert_eq!(
            str_val(row, "_reason"),
            Some("shipment_once duplicate: shares key with 2 other records")
        );
    }

    for record in &report.evidence {
        assert_eq!(
            record["duplicates"],
            json!([{"check": "shipment_once", "group": 1, "group_size": 3}])
        );
    }
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["group_size"], 3);
    assert_eq!(members(&groups[0]), ["L1", "L2", "L3"]);
}

#[test]
fn composite_key_distinguishes_charge_types_and_null_keys_never_clash() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,FREIGHT,R1,100.00,AUD\n\
         L2,SHP-1,FUEL,R1,15.00,AUD\n\
         L3,SHP-2,FREIGHT,R1,80.00,AUD\n\
         L4,SHP-2,FREIGHT,R1,80.00,AUD\n\
         L5,\\N,FEE,R1,5.00,AUD\n\
         L6,\\N,FEE,R1,5.00,AUD\n\
         L7,SHP-3,\\N,R1,7.00,AUD\n\
         L8,SHP-3,\\N,R1,7.00,AUD\n",
    )
    .unwrap();
    fs::write(&rates_path, "code,rate,currency\nR1,10.00,AUD\n").unwrap();

    let recipe = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_charge", "keys": ["shipment_id", "charge_type"]}
    ])));
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();

    // SHP-1 FREIGHT vs FUEL: distinct composite keys -> clean.
    assert_eq!(str_val(rows["L1"], "_status"), Some("matched"));
    assert_eq!(str_val(rows["L2"], "_status"), Some("matched"));
    // SHP-2 FREIGHT repeated -> duplicate.
    assert_eq!(str_val(rows["L3"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["L4"], "_status"), Some("duplicate"));
    // Null shipment_id or null charge_type -> never clash with other nulls.
    for id in ["L5", "L6", "L7", "L8"] {
        assert_eq!(
            str_val(rows[id], "_status"),
            Some("matched"),
            "null key {id} should not clash"
        );
    }
    assert_eq!(report.manifest["counts"]["review"]["duplicate_rows"], 2);
}

#[test]
fn decimal_and_int64_unique_keys_normalize_canonical_values() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    fs::write(
        &inv_path,
        "line_id,ref_no,weight_key\n\
         L1,+007,10.5\n\
         L2,7,10.50\n\
         L3,8,10.50\n",
    )
    .unwrap();

    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "numeric-unique-keys",
        "sources": [{
            "id": "invoice",
            "projection": {
                "fields": {
                    "line_id": {"path": "line_id", "data_type": {"kind": "string"}},
                    "ref_no": {"path": "ref_no", "data_type": {"kind": "int64"}},
                    "weight_key": {"path": "weight_key", "data_type": {"kind": "decimal"}}
                }
            },
            "identity": ["line_id"],
            "grain": ["line_id"],
            "unique": [
                {"id": "ref_weight", "keys": ["ref_no", "weight_key"]}
            ]
        }],
        "relationships": [],
        "features": [],
        "outputs": [{
            "id": "review",
            "anchor": "invoice",
            "columns": [
                {"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}}
            ]
        }]
    }));
    let bindings = Bindings::from([("invoice".into(), csv_binding(&inv_path))]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();
    assert_eq!(str_val(rows["L1"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["L2"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["L3"], "_status"), Some("matched"));

    // The key is as the group's first record has it, written as an identity is.
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0]["key"],
        json!({"ref_no": "7", "weight_key": "10.5"})
    );
}

#[test]
fn multiple_unique_checks_and_combined_lookup_failure_report_all_reasons_and_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,AWB-1,R_MISS,100.00,AUD\n\
         L2,SHP-1,AWB-1,R1,100.00,AUD\n\
         L3,SHP-2,AWB-1,R1,50.00,AUD\n",
    )
    .unwrap();
    fs::write(&rates_path, "code,rate,currency\nR1,100.00,AUD\n").unwrap();

    // Two unique checks: shipment_once on shipment_id (L1, L2) and waybill_once on charge_type (L1, L2, L3).
    let recipe = recipe_from(invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]},
        {"id": "waybill_once", "keys": ["charge_type"]}
    ])));
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");

    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();

    // L1 has unmatched rate AND clashes on both shipment_once and waybill_once.
    assert_eq!(str_val(rows["L1"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["L1"], "expected"), None);
    let reason = str_val(rows["L1"], "_reason").unwrap();
    assert!(reason.contains("invoice_rate unmatched"), "reason={reason}");
    assert!(
        reason.contains("shipment_once duplicate: shares key with 1 other record"),
        "reason={reason}"
    );
    assert!(
        reason.contains("waybill_once duplicate: shares key with 2 other records"),
        "reason={reason}"
    );

    let ev_l1 = report
        .evidence
        .iter()
        .find(|e| e["source"]["location"] == "record:2")
        .unwrap();
    let dups = ev_l1["duplicates"].as_array().unwrap();
    assert_eq!(
        dups,
        &[
            json!({"check": "shipment_once", "group": 1, "group_size": 2}),
            json!({"check": "waybill_once", "group": 2, "group_size": 3}),
        ]
    );
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["check"], "shipment_once");
    assert_eq!(members(&groups[0]), ["L1", "L2"]);
    assert_eq!(groups[1]["check"], "waybill_once");
    assert_eq!(members(&groups[1]), ["L1", "L2", "L3"]);
    assert!(!ev_l1["relationships"].as_array().unwrap().is_empty());

    // Two separate DUPLICATE_BUSINESS_KEY warnings, one per declared check.
    let dup_diags: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .collect();
    assert_eq!(dup_diags.len(), 2);
    assert_eq!(
        dup_diags[0].subject.as_deref(),
        Some("source:invoice/unique:shipment_once")
    );
    assert_eq!(dup_diags[0].affected_count, Some(2));
    assert_eq!(
        dup_diags[1].subject.as_deref(),
        Some("source:invoice/unique:waybill_once")
    );
    assert_eq!(dup_diags[1].affected_count, Some(3));
}

#[test]
fn output_filter_grouped_output_bundle_and_bound_validation_handle_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,FREIGHT,R1,100.00,AUD\n\
         L2,SHP-2,FREIGHT,R2,50.00,AUD\n\
         L3,SHP-2,FREIGHT,R2,50.00,AUD\n",
    )
    .unwrap();
    fs::write(
        &rates_path,
        "code,rate,currency\nR1,100.00,AUD\nR2,50.00,AUD\n",
    )
    .unwrap();

    let mut doc = invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]}
    ]));
    // Add an exceptions-only output filtered on _status == "duplicate" and a grouped summary.
    doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "duplicates_only",
        "anchor": "invoice",
        "columns": [
            {"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}},
            {"name": "shipment_id", "expr": {"op": "field", "source": "invoice", "field": "shipment_id"}},
            {"name": "billed", "expr": {"op": "field", "source": "invoice", "field": "billed"}}
        ],
        "filter": {
            "op": "equal",
            "left": {"op": "field", "source": "duplicates_only", "field": "_status"},
            "right": {"op": "literal", "value": {"kind": "string", "value": "duplicate"}}
        }
    }));
    doc["outputs"].as_array_mut().unwrap().push(json!({
        "id": "by_currency",
        "anchor": "invoice",
        "columns": [
            {"name": "currency", "expr": {"op": "field", "source": "invoice", "field": "currency"}},
            {"name": "billed", "expr": {"op": "field", "source": "invoice", "field": "billed"}}
        ],
        "group_by": ["currency"],
        "aggregates": [
            {
                "name": "clean_billed",
                "function": "sum",
                "expr": {"op": "field", "source": "by_currency", "field": "billed"},
                "filter": {
                    "op": "equal",
                    "left": {"op": "field", "source": "by_currency", "field": "_status"},
                    "right": {"op": "literal", "value": {"kind": "string", "value": "matched"}}
                }
            },
            {
                "name": "duplicate_count",
                "function": "count_records",
                "expr": {"op": "field", "source": "by_currency", "field": "billed"},
                "filter": {
                    "op": "equal",
                    "left": {"op": "field", "source": "by_currency", "field": "_status"},
                    "right": {"op": "literal", "value": {"kind": "string", "value": "duplicate"}}
                }
            }
        ]
    }));

    let recipe = recipe_from(doc);
    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let policy = default_policy(dir.path());
    let cancel = AtomicBool::new(false);

    // Full bound validation succeeds because duplicate business keys are per-line flags, not failures.
    let bound = validate_bound(&recipe, &bindings, &policy, DataChecks::Full);
    assert!(bound.valid, "bound validation should succeed: {bound:?}");

    // Memory run: verify filtered and grouped outputs.
    let report = ExecutionContext::default().run(&recipe, &bindings, &policy, &cancel);
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(report.tables["duplicates_only"].len(), 2);
    assert!(
        report.tables["duplicates_only"]
            .iter()
            .all(|r| str_val(r, "_status") == Some("duplicate"))
    );
    assert_eq!(report.tables["by_currency"].len(), 1);
    let grp = &report.tables["by_currency"][0];
    assert_eq!(str_val(grp, "_status"), Some("unresolved"));
    assert_eq!(str_val(grp, "clean_billed"), Some("100.00"));
    assert_eq!(str_val(grp, "duplicate_count"), Some("2"));
    assert_eq!(
        report.manifest["counts"]["by_currency"]["duplicate_rows"],
        2
    );

    // Bundle run: verify read_bundle reproduces status, evidence duplicates, and reconciliation.
    let bundle_dir = dir.path().join("bundle");
    let b_report =
        ExecutionContext::default().run_bundle(&recipe, &bindings, &policy, &bundle_dir, &cancel);
    assert_eq!(b_report.status.as_str(), "succeeded_with_unresolved");
    let loaded = iresiphi::sink::read_bundle(&bundle_dir).unwrap();
    assert_eq!(loaded["duplicates_only"].len(), 2);
    let ev_rows = &loaded["_evidence"];
    assert!(!ev_rows.is_empty());
    let dup_ev_records: Vec<Json> = ev_rows
        .iter()
        .map(|r| serde_json::from_str(str_val(r, "record_json").unwrap()).unwrap())
        .filter(|e: &Json| e["output"] == "review")
        .collect();
    assert_eq!(dup_ev_records.len(), 2);
    assert!(dup_ev_records.iter().all(|e| e["status"] == "duplicate"));
    assert!(dup_ev_records.iter().all(
        |e| e["duplicates"] == json!([{"check": "shipment_once", "group": 1, "group_size": 2}])
    ));

    // Three outputs read the source, and the group is written once.
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(members(&groups[0]), ["L2", "L3"]);
    let written: Vec<Json> = loaded["_duplicate_evidence"]
        .iter()
        .map(|r| serde_json::from_str(str_val(r, "record_json").unwrap()).unwrap())
        .collect();
    assert_eq!(written, groups);
    assert_eq!(b_report.manifest["evidence"]["duplicate_rows"], 1);
    let error = b_report.evidence_of("duplicate").unwrap_err();
    assert_eq!(error.code, "OUTPUT_WRITTEN");
    assert_eq!(error.subject.as_deref(), Some("output:_duplicate_evidence"));
}

// ---------------------------------------------------------------------------
// Streamed anchors, spilled sources, populations, and SQLite placement.

#[test]
fn unique_keys_hold_with_a_line_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("invoice.csv");
    let rates_path = dir.path().join("rates.csv");
    fs::write(
        &inv_path,
        "line_id,shipment_id,charge_type,rate_code,billed,currency\n\
         L1,SHP-1,FREIGHT,R1,100.00,AUD\n\
         L2,SHP-2,FREIGHT,R2,50.00,AUD\n\
         L3,SHP-2,FREIGHT,R2,50.00,AUD\n",
    )
    .unwrap();
    fs::write(
        &rates_path,
        "code,rate,currency\n\
         R1,100.00,AUD\n\
         R2,50.00,AUD\n\
         R3,50.00,AUD\n",
    )
    .unwrap();

    // Put unique checks on BOTH the streamed anchor (invoice) AND the spilled target (rates).
    let mut doc = invoice_unique_recipe(json!([
        {"id": "shipment_once", "keys": ["shipment_id"]}
    ]));
    doc["sources"][1]["unique"] = json!([{"id": "rate_once", "keys": ["rate"]}]);
    let recipe = recipe_from(doc);

    let bindings = Bindings::from([
        ("invoice".into(), csv_binding(&inv_path)),
        ("rates".into(), csv_binding(&rates_path)),
    ]);
    let mut policy = default_policy(dir.path());
    policy.limits.batch_rows = 1;

    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");

    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();
    assert_eq!(str_val(rows["L1"], "_status"), Some("matched"));
    assert_eq!(str_val(rows["L2"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["L3"], "_status"), Some("duplicate"));

    // Both anchor and spilled-target DUPLICATE_BUSINESS_KEY warnings emitted.
    let subjects: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .filter_map(|d| d.subject.as_deref())
        .collect();
    assert_eq!(
        subjects,
        vec![
            "source:invoice/unique:shipment_once",
            "source:rates/unique:rate_once"
        ]
    );

    // No output is anchored on rates; its group is recorded too, after invoice's.
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["source"], "invoice");
    assert_eq!(members(&groups[0]), ["L2", "L3"]);
    assert_eq!(groups[1]["source"], "rates");
    assert_eq!(groups[1]["group"], 2);
    let codes: Vec<&Json> = groups[1]["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| &record["identity"]["code"])
        .collect();
    assert_eq!(codes, ["R2", "R3"]);
}

#[test]
fn population_recipient_and_period_source_unique_checks_run() {
    let dir = tempfile::tempdir().unwrap();
    let customers_path = dir.path().join("customers.csv");
    let periods_path = dir.path().join("periods.csv");
    fs::write(
        &customers_path,
        "id,tax_id\n\
         C1,TAX-1\n\
         C2,TAX-2\n\
         C3,TAX-2\n",
    )
    .unwrap();
    fs::write(
        &periods_path,
        "id,month\n\
         P1,2026-01\n\
         P2,2026-01\n",
    )
    .unwrap();

    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "pop-unique",
        "required_capabilities": ["population"],
        "sources": [
            {
                "id": "customers",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "tax_id": {"path": "tax_id", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"],
                "unique": [{"id": "tax_once", "keys": ["tax_id"]}]
            },
            {
                "id": "periods",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "month": {"path": "month", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"],
                "unique": [{"id": "month_once", "keys": ["month"]}]
            }
        ],
        "populations": [
            {
                "id": "customer_month",
                "recipients": "customers",
                "period": {
                    "field": "month",
                    "calendar": "month",
                    "from": {"source": "periods", "field": "month"}
                }
            }
        ],
        "relationships": [],
        "features": [],
        "outputs": [
            {
                "id": "members",
                "anchor": "customer_month",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "customer_month", "field": "id"}},
                    {"name": "month", "expr": {"op": "field", "source": "customer_month", "field": "month"}}
                ]
            }
        ]
    }));

    let bindings = Bindings::from([
        ("customers".into(), csv_binding(&customers_path)),
        ("periods".into(), csv_binding(&periods_path)),
    ]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");

    let rows: BTreeMap<String, &BTreeMap<String, Value>> = report.tables["members"]
        .iter()
        .map(|r| (str_val(r, "id").unwrap().to_owned(), r))
        .collect();
    assert_eq!(str_val(rows["C1"], "_status"), Some("matched"));
    assert_eq!(str_val(rows["C2"], "_status"), Some("duplicate"));
    assert_eq!(str_val(rows["C3"], "_status"), Some("duplicate"));
    assert_eq!(report.manifest["counts"]["members"]["duplicate_rows"], 2);

    // Period-only source declaring unique must still be checked (not skipped by period_sources).
    let subjects: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .filter_map(|d| d.subject.as_deref())
        .collect();
    assert_eq!(
        subjects,
        vec![
            "source:customers/unique:tax_once",
            "source:periods/unique:month_once"
        ]
    );
}

#[test]
fn every_member_line_of_a_recipient_links_the_recipient_group() {
    let dir = tempfile::tempdir().unwrap();
    let customers = dir.path().join("customers.csv");
    fs::write(&customers, "id,tax_id\nC1,TAX-1\nC2,TAX-2\nC3,TAX-2\n").unwrap();
    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "pop-unique-months",
        "required_capabilities": ["population"],
        "sources": [{
            "id": "customers",
            "projection": {"fields": {
                "id": {"path": "id", "data_type": {"kind": "string"}},
                "tax_id": {"path": "tax_id", "data_type": {"kind": "string"}}
            }},
            "identity": ["id"],
            "grain": ["id"],
            "unique": [{"id": "tax_once", "keys": ["tax_id"]}]
        }],
        "populations": [{
            "id": "customer_month",
            "recipients": "customers",
            "period": {"field": "month", "calendar": "month", "values": ["2026-01", "2026-02"]}
        }],
        "relationships": [],
        "features": [],
        "outputs": [{
            "id": "members",
            "anchor": "customer_month",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "customer_month", "field": "id"}}
            ]
        }]
    }));
    let bindings = Bindings::from([("customers".into(), csv_binding(&customers))]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &default_policy(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["source"], "customers");
    assert_eq!(groups[0]["group_size"], 2);
    assert_eq!(groups[0]["records"][0]["identity"], json!({"id": "C2"}));
    assert_eq!(groups[0]["records"][1]["identity"], json!({"id": "C3"}));
    assert_eq!(report.evidence.len(), 4);
    for record in &report.evidence {
        assert_eq!(
            record["duplicates"],
            json!([{"check": "tax_once", "group": 1, "group_size": 2}])
        );
    }
}

/// The line IDs of a duplicate evidence record's members, in order.
fn members(group: &Json) -> Vec<&str> {
    let records = group["records"].as_array().unwrap();
    records
        .iter()
        .map(|record| record["identity"]["line_id"].as_str().unwrap())
        .collect()
}

/// The invoice recipe over `lines` (`line_id,shipment_id` pairs), each with a rate.
struct Invoice {
    dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
}

impl Invoice {
    fn new<'l>(unique: Json, lines: impl IntoIterator<Item = (String, &'l str)>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let invoice = dir.path().join("invoice.csv");
        let rates = dir.path().join("rates.csv");
        let mut text = "line_id,shipment_id,charge_type,rate_code,billed,currency\n".to_owned();
        for (line, shipment) in lines {
            text += &format!("{line},{shipment},FREIGHT,R1,10.00,AUD\n");
        }
        fs::write(&invoice, text).unwrap();
        fs::write(&rates, "code,rate,currency\nR1,10.00,AUD\n").unwrap();
        Self {
            recipe: recipe_from(invoice_unique_recipe(unique)),
            bindings: Bindings::from([
                ("invoice".into(), csv_binding(&invoice)),
                ("rates".into(), csv_binding(&rates)),
            ]),
            dir,
        }
    }

    fn run(&self, policy: &Policy) -> iresiphi::RunReport {
        ExecutionContext::default().run(
            &self.recipe,
            &self.bindings,
            policy,
            &AtomicBool::new(false),
        )
    }

    fn policy(&self) -> Policy {
        default_policy(self.dir.path())
    }
}

fn shipment_once() -> Json {
    json!([{"id": "shipment_once", "keys": ["shipment_id"]}])
}

fn lines<const N: usize>(shipments: [&str; N]) -> impl Iterator<Item = (String, &str)> {
    let numbered = shipments.into_iter().enumerate();
    numbered.map(|(i, shipment)| (format!("L{}", i + 1), shipment))
}

#[test]
fn two_thousand_clashing_lines_succeed_under_default_limits() {
    let clashing = (1..=2000).map(|i| (format!("L{i}"), "TBC"));
    let mut invoice = Invoice::new(shipment_once(), clashing);
    // Only the check is measured, so nothing is looked up.
    let mut document: Json = serde_json::from_str(&invoice.recipe.to_json().unwrap()).unwrap();
    document["sources"].as_array_mut().unwrap().truncate(1);
    document["relationships"] = json!([]);
    document["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let fields = document["sources"][0]["projection"]["fields"]
        .as_object_mut()
        .unwrap();
    fields.retain(|name, _| name == "line_id" || name == "shipment_id");
    invoice.recipe = recipe_from(document);
    invoice.bindings.remove("rates");
    let report = invoice.run(&invoice.policy());
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["group_size"], 2000);
    assert_eq!(members(&groups[0]).len(), 2000);
    assert_eq!(report.evidence.len(), 2000);
    let retained = report.manifest["retained_result_bytes"].as_u64().unwrap();
    assert!(retained < 3_000_000, "{retained} bytes");
}

#[test]
fn groups_are_numbered_by_their_first_record() {
    let shipments = lines(["SHP-9", "SHP-2", "SHP-2", "SHP-1", "SHP-9"]);
    let invoice = Invoice::new(shipment_once(), shipments);
    let report = invoice.run(&invoice.policy());
    let groups = report.evidence_of("duplicate").unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["group"], 1);
    assert_eq!(groups[0]["key"], json!({"shipment_id": "SHP-9"}));
    assert_eq!(members(&groups[0]), ["L1", "L5"]);
    assert_eq!(groups[1]["group"], 2);
    assert_eq!(groups[1]["key"], json!({"shipment_id": "SHP-2"}));
    assert_eq!(members(&groups[1]), ["L2", "L3"]);
}

#[test]
fn every_evidence_level_records_the_same_groups() {
    let invoice = Invoice::new(shipment_once(), lines(["SHP-1", "SHP-2", "SHP-2"]));
    let groups = [Evidence::Problems, Evidence::Full, Evidence::FullCompact].map(|evidence| {
        let policy = Policy {
            evidence,
            ..invoice.policy()
        };
        let report = invoice.run(&policy);
        report.evidence_of("duplicate").unwrap().to_vec()
    });
    assert_eq!(groups[0].len(), 1);
    assert_eq!(groups[0], groups[1]);
    assert_eq!(groups[0], groups[2]);
}

#[test]
fn without_a_clash_there_is_no_group_and_no_table() {
    let invoice = Invoice::new(shipment_once(), lines(["SHP-1", "SHP-2"]));
    let policy = invoice.policy();
    let report = invoice.run(&policy);
    assert!(report.evidence_of("duplicate").unwrap().is_empty());
    assert_eq!(report.manifest["evidence"]["duplicate_rows"], 0);

    let bundle = invoice.dir.path().join("bundle");
    let cancel = AtomicBool::new(false);
    let context = ExecutionContext::default();
    let report = context.run_bundle(
        &invoice.recipe,
        &invoice.bindings,
        &policy,
        &bundle,
        &cancel,
    );
    assert_eq!(report.manifest["evidence"]["duplicate_rows"], 0);
    let tables = iresiphi::sink::read_bundle(&bundle).unwrap();
    assert!(!tables.contains_key("_duplicate_evidence"));
}

#[test]
fn without_a_unique_check_the_manifest_does_not_count_groups() {
    let invoice = Invoice::new(json!([]), lines(["SHP-1", "SHP-1"]));
    let report = invoice.run(&invoice.policy());
    assert!(report.evidence_of("duplicate").unwrap().is_empty());
    let evidence = report.manifest["evidence"].as_object().unwrap();
    assert!(!evidence.contains_key("duplicate_rows"));
    let error = report.evidence_of("bogus").unwrap_err();
    assert_eq!(error.code, "INVALID_ARGUMENT");
    assert!(
        error
            .message
            .contains("primary, candidate, detail, allocation or duplicate"),
        "{}",
        error.message
    );
}

#[test]
fn a_group_counts_toward_the_byte_budget_and_not_toward_candidate_pairs() {
    let clashing = (1..=2000).map(|i| (format!("L{i}"), "TBC"));
    let invoice = Invoice::new(shipment_once(), clashing);
    let bundle = invoice.dir.path().join("bundle");
    let mut policy = invoice.policy();
    policy.limits.output_bytes = 100_000;
    let cancel = AtomicBool::new(false);
    let context = ExecutionContext::default();
    let report = context.run_bundle(
        &invoice.recipe,
        &invoice.bindings,
        &policy,
        &bundle,
        &cancel,
    );
    assert_eq!(report.status.as_str(), "failed");
    assert_eq!(report.diagnostics[0].code, "RESOURCE_LIMIT");
    assert!(!bundle.exists());

    // Two lines with a candidate each use up the limit; the group adds nothing to it.
    let invoice = Invoice::new(shipment_once(), lines(["TBC", "TBC"]));
    let mut policy = invoice.policy();
    policy.limits.candidate_pairs = 2;
    let report = invoice.run(&policy);
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(report.evidence_of("duplicate").unwrap().len(), 1);
}

#[test]
fn sqlite_placement_keeps_sources_with_unique_checks_local_so_results_match() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("freight.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE invoice (line_id TEXT, shipment_id TEXT, region TEXT, rate_code TEXT);
         CREATE TABLE rates (code TEXT, rate_group TEXT);
         INSERT INTO invoice VALUES ('L1', 'SHP-1', 'NSW', 'R1');
         INSERT INTO invoice VALUES ('L2', 'SHP-2', 'NSW', 'R1');
         INSERT INTO invoice VALUES ('L3', 'SHP-2', 'VIC', 'R1');
         INSERT INTO rates VALUES ('R1', 'G1');
         INSERT INTO rates VALUES ('R2', 'G1');",
    )
    .unwrap();

    // Anchor eligibility selects NSW only; L3 is in VIC but shares SHP-2 with L2!
    // Target rates has R2 (unused by NSW) sharing rate_group G1 with R1!
    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "sqlite-unique",
        "sources": [
            {
                "id": "invoice",
                "projection": {
                    "fields": {
                        "line_id": {"path": "line_id", "data_type": {"kind": "string"}},
                        "shipment_id": {"path": "shipment_id", "data_type": {"kind": "string"}},
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "rate_code": {"path": "rate_code", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["line_id"],
                "grain": ["line_id"],
                "unique": [{"id": "shipment_once", "keys": ["shipment_id"]}]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "code": {"path": "code", "data_type": {"kind": "string"}},
                        "rate_group": {"path": "rate_group", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["code"],
                "grain": ["code"],
                "unique": [{"id": "group_once", "keys": ["rate_group"]}]
            }
        ],
        "relationships": [
            {
                "id": "inv_rate",
                "from": "invoice",
                "to": "rates",
                "from_keys": ["rate_code"],
                "to_keys": ["code"],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "invoice",
                "eligibility": {
                    "op": "equal",
                    "left": {"op": "field", "source": "invoice", "field": "region"},
                    "right": {"op": "literal", "value": {"kind": "string", "value": "NSW"}}
                },
                "columns": [
                    {"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}},
                    {"name": "rate_group", "expr": {"op": "field", "source": "rates", "field": "rate_group", "path": ["inv_rate"]}}
                ]
            }
        ]
    }));

    let sqlite_binding = |table: &str| Binding {
        path: db_path.clone().into(),
        adapter: iresiphi::model::Adapter::Sqlite,
        settings: BTreeMap::from([("table".into(), json!(table))]),
    };
    let bindings = Bindings::from([
        ("invoice".into(), sqlite_binding("invoice")),
        ("rates".into(), sqlite_binding("rates")),
    ]);

    let mut local_policy = default_policy(dir.path());
    local_policy.placement = Placement::Local;
    let mut prefer_policy = default_policy(dir.path());
    prefer_policy.placement = Placement::PreferSource;
    let mut require_policy = default_policy(dir.path());
    require_policy.placement = Placement::RequireSource;

    let cancel = AtomicBool::new(false);
    let local_run = ExecutionContext::default().run(&recipe, &bindings, &local_policy, &cancel);
    let prefer_run = ExecutionContext::default().run(&recipe, &bindings, &prefer_policy, &cancel);
    let require_run = ExecutionContext::default().run(&recipe, &bindings, &require_policy, &cancel);

    // Local and PreferSource must agree identically: L2 clashes with L3 (even though L3 is VIC),
    // and rates detects R1/R2 clashing on G1 (even though R2 is unused by NSW).
    assert_eq!(local_run.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(prefer_run.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(local_run.tables["review"], prefer_run.tables["review"]);
    let rows: BTreeMap<String, &BTreeMap<String, Value>> = prefer_run.tables["review"]
        .iter()
        .map(|r| (str_val(r, "line_id").unwrap().to_owned(), r))
        .collect();
    assert_eq!(str_val(rows["L1"], "_status"), Some("matched"));
    assert_eq!(str_val(rows["L2"], "_status"), Some("duplicate"));
    let subjects: Vec<_> = prefer_run
        .diagnostics
        .iter()
        .filter(|d| d.code == "DUPLICATE_BUSINESS_KEY")
        .filter_map(|d| d.subject.as_deref())
        .collect();
    assert_eq!(
        subjects,
        vec![
            "source:invoice/unique:shipment_once",
            "source:rates/unique:group_once"
        ]
    );

    // SQLite declares no filter pushdown, so explain_bound reports local placement.
    let exp = explain_bound(&recipe, &bindings, &prefer_policy);
    let ops = exp["bound"]["placement"]["operations"].as_array().unwrap();
    assert!(
        ops.iter().all(|op| op["placement"] == "local"),
        "expected all operations local: {ops:?}"
    );
    assert_eq!(require_run.status.as_str(), "succeeded_with_unresolved");

    // For a database source that supports filter pushdown (PostgreSQL), RequireSource
    // refuses honestly rather than silently weakening uniqueness checks.
    let mut pg_bindings = bindings.clone();
    pg_bindings.insert(
        "invoice".into(),
        Binding {
            path: "postgresql://db.example.com:5432/analytics".into(),
            adapter: iresiphi::model::Adapter::Postgres,
            settings: BTreeMap::from([("table".into(), json!("invoice"))]),
        },
    );
    require_policy.allowed_database_targets = vec!["db.example.com:5432".into()];
    let pg_require =
        ExecutionContext::default().run(&recipe, &pg_bindings, &require_policy, &cancel);
    assert_eq!(pg_require.status.as_str(), "failed");
    assert_eq!(pg_require.diagnostics[0].code, "PLACEMENT_INFEASIBLE");
}
