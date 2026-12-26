//! Range keys on relationships for weight breaks and price bands, verified
//! through public seams (`Recipe`, `validate`, `validate_bound`, `explain`,
//! `explain_bound`, `ExecutionContext::run`, `run_bundle`).

use iresiphi::{
    Binding, Bindings, ExecutionContext, Limits, Policy, Recipe, explain,
    model::{Placement, Transfers, Value},
    validate,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, fs, path::Path, sync::atomic::AtomicBool};

fn recipe_from(value: Json) -> Recipe {
    Recipe::from_json(&value.to_string()).expect("valid recipe document")
}

fn weight_break_recipe(bounds: Option<&str>) -> Json {
    let mut rk = json!({
        "value": "chargeable_kg",
        "lower": "min_kg",
        "upper": "max_kg"
    });
    if let Some(b) = bounds {
        rk["bounds"] = json!(b);
    }
    json!({
        "format_version": "0.1",
        "name": "weight-breaks",
        "sources": [
            {
                "id": "lines",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "chargeable_kg": {
                            "path": "chargeable_kg",
                            "data_type": {"kind": "decimal"},
                            "nullable": true
                        },
                        "billed": {
                            "path": "billed",
                            "data_type": {"kind": "decimal"}
                        },
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "min_kg": {
                            "path": "min_kg",
                            "data_type": {"kind": "decimal"},
                            "nullable": true
                        },
                        "max_kg": {
                            "path": "max_kg",
                            "data_type": {"kind": "decimal"},
                            "nullable": true
                        },
                        "rate": {
                            "path": "rate",
                            "data_type": {"kind": "decimal"}
                        },
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "line_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["lane"],
                "to_keys": ["lane"],
                "range_keys": [rk],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "chargeable_kg", "expr": {"op": "field", "source": "lines", "field": "chargeable_kg"}},
                    {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}},
                    {"name": "billed", "expr": {"op": "field", "source": "lines", "field": "billed"}}
                ]
            }
        ]
    })
}

#[test]
fn range_key_schema_canonical_json_explain_and_static_validation() {
    // 1. Default bounds serialize explicitly as half_open and round-trip with stable hash.
    let r = recipe_from(weight_break_recipe(None));
    let report = validate(&r);
    assert!(report.valid, "expected valid recipe: {report:?}");
    let canon = r.canonical_json().unwrap();
    assert!(canon.contains("\"range_keys\""));
    assert!(canon.contains("\"bounds\":\"half_open\""));
    let reopened = Recipe::from_json(&r.to_json().unwrap()).unwrap();
    assert_eq!(r.hash().unwrap(), reopened.hash().unwrap());

    // 2. Existing recipes without range_keys omit the field from canonical JSON.
    let mut without = weight_break_recipe(None);
    without["relationships"][0]
        .as_object_mut()
        .unwrap()
        .remove("range_keys");
    let plain = recipe_from(without);
    assert!(!plain.canonical_json().unwrap().contains("range_keys"));

    // 3. All four bounds variants validate cleanly.
    for bounds in ["half_open", "inclusive", "upper_inclusive", "exclusive"] {
        let r = recipe_from(weight_break_recipe(Some(bounds)));
        let report = validate(&r);
        assert!(report.valid, "bounds={bounds}: {report:?}");
    }

    // 4. Explain reports range_keys and predicate on the relationship node, and omits it when absent.
    let exp = explain(&r);
    let rel_node = exp["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "relationship:line_rate")
        .unwrap();
    let rk_nodes = rel_node["range_keys"].as_array().unwrap();
    assert_eq!(rk_nodes.len(), 1);
    assert_eq!(rk_nodes[0]["value"], "chargeable_kg");
    assert_eq!(rk_nodes[0]["lower"], "min_kg");
    assert_eq!(rk_nodes[0]["upper"], "max_kg");
    assert_eq!(rk_nodes[0]["bounds"], "half_open");
    assert!(
        rk_nodes[0]["predicate"]
            .as_str()
            .unwrap()
            .contains("min_kg <= chargeable_kg < max_kg")
    );

    let plain_exp = explain(&plain);
    let plain_node = plain_exp["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "relationship:line_rate")
        .unwrap();
    assert!(plain_node.get("range_keys").is_none());

    // 5. Range-only relationship (empty from_keys / to_keys) is valid.
    let mut range_only = weight_break_recipe(None);
    range_only["relationships"][0]["from_keys"] = json!([]);
    range_only["relationships"][0]["to_keys"] = json!([]);
    assert!(validate(&recipe_from(range_only)).valid);

    let assert_rejected = |doc: Json, expected_code: &str, label: &str| {
        let err = Recipe::from_json(&doc.to_string()).expect_err(label);
        assert_eq!(err.code, expected_code, "{label}: {err:?}");
        let raw: Recipe = serde_json::from_value(doc).expect("syntactically valid recipe");
        let report = validate(&raw);
        assert!(!report.valid, "{label}");
        assert!(
            report
                .checks
                .iter()
                .filter_map(|c| c.diagnostic.as_ref())
                .any(|d| d.code == expected_code),
            "{label}: expected {expected_code}: {report:?}"
        );
    };

    // 6. Both from_keys and range_keys empty is rejected with INVALID_RELATIONSHIP.
    let mut no_keys = weight_break_recipe(None);
    no_keys["relationships"][0]["from_keys"] = json!([]);
    no_keys["relationships"][0]["to_keys"] = json!([]);
    no_keys["relationships"][0]["range_keys"] = json!([]);
    assert_rejected(no_keys, "INVALID_RELATIONSHIP", "no keys at all");

    // 7. Non-numeric type (string / date / boolean) in range_keys is rejected with TYPE_MISMATCH.
    let mut string_range = weight_break_recipe(None);
    string_range["relationships"][0]["range_keys"] = json!([
        {"value": "lane", "lower": "lane", "upper": "lane"}
    ]);
    assert_rejected(string_range, "TYPE_MISMATCH", "string range");

    // 8. Mixing Int64 and Decimal in a range key is rejected with TYPE_MISMATCH.
    let mut mixed_num = weight_break_recipe(None);
    mixed_num["sources"][0]["projection"]["fields"]["chargeable_kg"]["data_type"] =
        json!({"kind": "int64"});
    assert_rejected(mixed_num, "TYPE_MISMATCH", "int64 vs decimal");

    // 9. Missing target bound field is rejected with MISSING_REFERENCE.
    let mut missing = weight_break_recipe(None);
    missing["relationships"][0]["range_keys"][0]["upper"] = json!("no_such_col");
    assert_rejected(missing, "MISSING_REFERENCE", "missing target bound");

    // 12. Cyclic dependency through a bridged range key is rejected with CYCLIC_DEPENDENCY.
    let cyclic = json!({
        "format_version": "0.1",
        "name": "cyclic-range",
        "sources": [
            {
                "id": "a",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "x": {"path": "x", "data_type": {"kind": "int64"}}
                }},
                "identity": ["id"], "grain": ["id"]
            },
            {
                "id": "b",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "lo": {"path": "lo", "data_type": {"kind": "int64"}},
                    "hi": {"path": "hi", "data_type": {"kind": "int64"}}
                }},
                "identity": ["id"], "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "r1",
                "from": "a",
                "to": "b",
                "from_keys": [],
                "to_keys": [],
                "range_keys": [{"value": "r2.lo", "lower": "lo", "upper": "hi"}],
                "cardinality": "many_to_one"
            },
            {
                "id": "r2",
                "from": "a",
                "to": "b",
                "from_keys": [],
                "to_keys": [],
                "range_keys": [{"value": "r1.lo", "lower": "lo", "upper": "hi"}],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [{
            "id": "out",
            "anchor": "a",
            "columns": [{"name": "id", "expr": {"op": "field", "source": "a", "field": "id"}}]
        }]
    });
    assert_rejected(cyclic, "CYCLIC_DEPENDENCY", "cyclic bridged range key");

    // 13. Allocation `via` relationship with range_keys is rejected with INVALID_ALLOCATION.
    let alloc_via_range = json!({
        "format_version": "0.1",
        "name": "alloc-via-range",
        "required_capabilities": ["population", "allocation"],
        "sources": [
            {
                "id": "cust",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "region": {"path": "region", "data_type": {"kind": "string"}},
                    "w": {"path": "w", "data_type": {"kind": "int64"}}
                }},
                "identity": ["id"], "grain": ["id"]
            },
            {
                "id": "budget",
                "projection": {"fields": {
                    "region": {"path": "region", "data_type": {"kind": "string"}},
                    "lo": {"path": "lo", "data_type": {"kind": "int64"}},
                    "hi": {"path": "hi", "data_type": {"kind": "int64"}},
                    "total": {"path": "total", "data_type": {"kind": "decimal"}}
                }},
                "identity": ["region"], "grain": ["region"]
            }
        ],
        "populations": [{
            "id": "cm",
            "recipients": "cust",
            "period": {"field": "month", "calendar": "month", "values": ["2026-01"]}
        }],
        "relationships": [{
            "id": "to_budget",
            "from": "cm",
            "to": "budget",
            "from_keys": ["region"],
            "to_keys": ["region"],
            "range_keys": [{"value": "w", "lower": "lo", "upper": "hi"}],
            "cardinality": "many_to_one"
        }],
        "features": [],
        "outputs": [{
            "id": "out",
            "anchor": "cm",
            "columns": [{"name": "id", "expr": {"op": "field", "source": "cm", "field": "id"}}],
            "allocations": [{
                "name": "share",
                "quantity": {"source": "budget", "field": "total"},
                "partition": ["region"],
                "via": "to_budget",
                "weight": {"op": "field", "source": "cm", "field": "w"},
                "scale": 2,
                "residual": "largest_remainder"
            }]
        }]
    });
    assert_rejected(
        alloc_via_range,
        "INVALID_ALLOCATION",
        "allocation via range key",
    );
}

fn csv_binding(dir: &Path, name: &str, contents: &str) -> Binding {
    let path = dir.join(format!("{name}.csv"));
    fs::write(&path, contents).unwrap();
    Binding {
        path: path.into(),
        adapter: iresiphi::model::Adapter::Csv,
        settings: BTreeMap::new(),
    }
}

fn test_policy(dir: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![dir.to_path_buf()],
        allowed_output_roots: vec![dir.to_path_buf()],
        limits: Limits::default(),
        diagnostic_values: true,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Default::default(),
        ..Policy::default()
    }
}

fn run_mem(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> iresiphi::RunReport {
    ExecutionContext::default().run(recipe, bindings, policy, &AtomicBool::new(false))
}

fn row_by_id<'a>(
    report: &'a iresiphi::RunReport,
    table: &str,
    id: &str,
) -> &'a BTreeMap<String, Value> {
    report.tables[table]
        .iter()
        .find(|row| row.get("id") == Some(&Value::String { value: id.into() }))
        .unwrap_or_else(|| panic!("missing row {id} in {table}"))
}

fn str_val(v: &Value) -> Option<&str> {
    match v {
        Value::String { value } => Some(value.as_str()),
        Value::Decimal { value, .. } => Some(value.as_str()),
        Value::Int64 { value } => Some(value.as_str()),
        Value::Null => None,
        other => panic!("unexpected value {other:?}"),
    }
}

#[test]
fn half_open_decimal_weight_breaks_handle_boundaries_open_bounds_gaps_and_nulls() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(weight_break_recipe(None));
    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines",
            "id,lane,chargeable_kg,billed,currency\n\
             L_low,SYD-MEL,10.250,50.00,AUD\n\
             L_exact45,SYD-MEL,45.000,120.00,AUD\n\
             L_mid,SYD-MEL,72.500,180.00,AUD\n\
             L_open_top,SYD-MEL,250.000,400.00,AUD\n\
             L_gap,SYD-MEL,-1.000,10.00,AUD\n\
             L_null_wt,SYD-MEL,\\N,15.00,AUD\n\
             L_bad_lane,BNE-PER,50.000,90.00,AUD\n\
             L_open_low,OPEN-LO,-5.500,25.00,AUD\n\
             L_unbounded_ok,FLAT,999.000,30.00,AUD\n\
             L_unbounded_null,FLAT,\\N,30.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "id,lane,min_kg,max_kg,rate,currency\n\
             R1,SYD-MEL,0,45,3.5000,AUD\n\
             R2,SYD-MEL,45,100,2.8000,AUD\n\
             R3,SYD-MEL,100,\\N,2.1000,AUD\n\
             R4,OPEN-LO,\\N,0,4.0000,AUD\n\
             R5,FLAT,\\N,\\N,1.5000,AUD\n",
        ),
    );
    let policy = test_policy(dir.path());
    let report = run_mem(&recipe, &bindings, &policy);
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );

    // Matched lines
    for (id, expected_rate) in [
        ("L_low", "3.5000"),
        ("L_exact45", "2.8000"),
        ("L_mid", "2.8000"),
        ("L_open_top", "2.1000"),
        ("L_open_low", "4.0000"),
        ("L_unbounded_ok", "1.5000"),
    ] {
        let row = row_by_id(&report, "review", id);
        assert_eq!(str_val(&row["_status"]), Some("matched"), "{id}: {row:?}");
        assert_eq!(str_val(&row["rate"]), Some(expected_rate), "{id}: {row:?}");
    }

    // Unmatched: gap (value below all bands)
    let gap = row_by_id(&report, "review", "L_gap");
    assert_eq!(str_val(&gap["_status"]), Some("unmatched"));
    assert_eq!(gap["rate"], Value::Null);
    assert!(
        str_val(&gap["_reason"]).unwrap().contains("chargeable_kg"),
        "expected range reason: {:?}",
        gap["_reason"]
    );

    // Unmatched: null range value (including against unbounded row R5!)
    for id in ["L_null_wt", "L_unbounded_null"] {
        let row = row_by_id(&report, "review", id);
        assert_eq!(str_val(&row["_status"]), Some("unmatched"), "{id}");
        assert_eq!(row["rate"], Value::Null, "{id}");
        assert!(
            str_val(&row["_reason"]).unwrap().contains("null"),
            "{id}: {:?}",
            row["_reason"]
        );
    }

    // Unmatched: no equal exact key
    let bad_lane = row_by_id(&report, "review", "L_bad_lane");
    assert_eq!(str_val(&bad_lane["_status"]), Some("unmatched"));
    assert!(
        str_val(&bad_lane["_reason"])
            .unwrap()
            .contains("no candidate with an equal key"),
        "{:?}",
        bad_lane["_reason"]
    );

    // Diagnostic warning counts all 4 unmatched lines and includes range key values.
    let warn = report
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_UNMATCHED")
        .expect("LOOKUP_UNMATCHED warning");
    assert_eq!(warn.affected_count, Some(4));
    assert!(
        warn.values
            .as_ref()
            .unwrap()
            .iter()
            .any(|v| v.get("chargeable_kg").is_some()),
        "diagnostic values should include range key: {:?}",
        warn.values
    );
}

#[test]
fn inclusive_upper_inclusive_and_exclusive_bounds_and_overlapping_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let policy = test_policy(dir.path());

    // 1. Inclusive: [0, 45] and [45, 100] overlap at 45 -> ambiguous; singleton [200, 200] valid & matches 200.
    let inc_recipe = recipe_from(weight_break_recipe(Some("inclusive")));
    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines_inc",
            "id,lane,chargeable_kg,billed,currency\n\
             L_boundary,SYD-MEL,45.000,100.00,AUD\n\
             L_singleton,SYD-MEL,200.000,500.00,AUD\n\
             L_ok,SYD-MEL,100.000,250.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates_inc",
            "id,lane,min_kg,max_kg,rate,currency\n\
             R1,SYD-MEL,0,45,3.5000,AUD\n\
             R2,SYD-MEL,45,100,2.8000,AUD\n\
             R3,SYD-MEL,200,200,1.9000,AUD\n",
        ),
    );
    let report = run_mem(&inc_recipe, &bindings, &policy);
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    let amb = row_by_id(&report, "review", "L_boundary");
    assert_eq!(str_val(&amb["_status"]), Some("ambiguous"));
    assert_eq!(amb["rate"], Value::Null);
    assert!(
        str_val(&amb["_reason"])
            .unwrap()
            .contains("2 qualified candidates")
    );
    assert_eq!(report.candidate_evidence.len(), 2);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "LOOKUP_AMBIGUOUS" && d.affected_count == Some(1))
    );
    assert_eq!(
        str_val(&row_by_id(&report, "review", "L_singleton")["rate"]),
        Some("1.9000")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "review", "L_ok")["rate"]),
        Some("2.8000")
    );

    // 2. Strict relationship turns overlapping range into CARDINALITY_VIOLATION error.
    let mut strict_doc = weight_break_recipe(Some("inclusive"));
    strict_doc["relationships"][0]["strict"] = json!(true);
    let strict_report = run_mem(&recipe_from(strict_doc), &bindings, &policy);
    assert_eq!(strict_report.status.as_str(), "failed");
    assert!(strict_report.tables.is_empty());
    assert!(
        strict_report
            .diagnostics
            .iter()
            .any(|d| d.code == "CARDINALITY_VIOLATION")
    );

    // 3. Upper-inclusive: (0, 45] and (45, 100] -> 0 unmatched, 45 -> R1, 45.001 -> R2, 100 -> R2.
    let ui_recipe = recipe_from(weight_break_recipe(Some("upper_inclusive")));
    let mut ui_bindings = Bindings::new();
    ui_bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines_ui",
            "id,lane,chargeable_kg,billed,currency\n\
             L_zero,SYD-MEL,0.000,10.00,AUD\n\
             L_45,SYD-MEL,45.000,100.00,AUD\n\
             L_45_plus,SYD-MEL,45.001,100.00,AUD\n\
             L_100,SYD-MEL,100.000,200.00,AUD\n",
        ),
    );
    ui_bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates_ui",
            "id,lane,min_kg,max_kg,rate,currency\n\
             R1,SYD-MEL,0,45,3.5000,AUD\n\
             R2,SYD-MEL,45,100,2.8000,AUD\n",
        ),
    );
    let ui_report = run_mem(&ui_recipe, &ui_bindings, &policy);
    assert_eq!(
        str_val(&row_by_id(&ui_report, "review", "L_zero")["_status"]),
        Some("unmatched")
    );
    assert_eq!(
        str_val(&row_by_id(&ui_report, "review", "L_45")["rate"]),
        Some("3.5000")
    );
    assert_eq!(
        str_val(&row_by_id(&ui_report, "review", "L_45_plus")["rate"]),
        Some("2.8000")
    );
    assert_eq!(
        str_val(&row_by_id(&ui_report, "review", "L_100")["rate"]),
        Some("2.8000")
    );

    // 4. Exclusive: (0, 45) -> 0 and 45 unmatched, 20 matched.
    let ex_recipe = recipe_from(weight_break_recipe(Some("exclusive")));
    let mut ex_bindings = Bindings::new();
    ex_bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines_ex",
            "id,lane,chargeable_kg,billed,currency\n\
             L_zero,SYD-MEL,0.000,10.00,AUD\n\
             L_20,SYD-MEL,20.000,50.00,AUD\n\
             L_45,SYD-MEL,45.000,100.00,AUD\n",
        ),
    );
    ex_bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates_ex",
            "id,lane,min_kg,max_kg,rate,currency\n\
             R1,SYD-MEL,0,45,3.5000,AUD\n",
        ),
    );
    let ex_report = run_mem(&ex_recipe, &ex_bindings, &policy);
    assert_eq!(
        str_val(&row_by_id(&ex_report, "review", "L_zero")["_status"]),
        Some("unmatched")
    );
    assert_eq!(
        str_val(&row_by_id(&ex_report, "review", "L_20")["rate"]),
        Some("3.5000")
    );
    assert_eq!(
        str_val(&row_by_id(&ex_report, "review", "L_45")["_status"]),
        Some("unmatched")
    );
}

#[test]
fn range_only_int64_lookup_and_combined_validity_with_range_keys() {
    let dir = tempfile::tempdir().unwrap();
    let policy = test_policy(dir.path());

    // Pure range-only Int64 lookup (empty from_keys/to_keys) with negative values and overlapping band.
    let doc = json!({
        "format_version": "0.1",
        "name": "int-bands",
        "sources": [
            {
                "id": "shipments",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "temp_c": {"path": "temp_c", "data_type": {"kind": "int64"}},
                        "ship_date": {"path": "ship_date", "data_type": {"kind": "date"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "bands",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "min_c": {"path": "min_c", "data_type": {"kind": "int64"}, "nullable": true},
                        "max_c": {"path": "max_c", "data_type": {"kind": "int64"}, "nullable": true},
                        "valid_from": {"path": "valid_from", "data_type": {"kind": "date"}},
                        "valid_to": {"path": "valid_to", "data_type": {"kind": "date"}, "nullable": true},
                        "tier": {"path": "tier", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "temp_band",
                "from": "shipments",
                "to": "bands",
                "from_keys": [],
                "to_keys": [],
                "range_keys": [{"value": "temp_c", "lower": "min_c", "upper": "max_c", "bounds": "half_open"}],
                "validity": {"date": "ship_date", "valid_from": "valid_from", "valid_to": "valid_to"},
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "out",
                "anchor": "shipments",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "shipments", "field": "id"}},
                    {"name": "tier", "expr": {"op": "field", "source": "bands", "field": "tier", "path": ["temp_band"]}}
                ]
            }
        ]
    });
    let recipe = recipe_from(doc);
    let mut bindings = Bindings::new();
    bindings.insert(
        "shipments".into(),
        csv_binding(
            dir.path(),
            "shipments",
            "id,temp_c,ship_date\n\
             S_frozen,-18,2026-03-15\n\
             S_chilled,2,2026-03-15\n\
             S_expired,-18,2025-12-31\n\
             S_out_of_range,50,2026-03-15\n\
             S_overlap,10,2026-07-01\n",
        ),
    );
    bindings.insert(
        "bands".into(),
        csv_binding(
            dir.path(),
            "bands",
            "id,min_c,max_c,valid_from,valid_to,tier\n\
             B1,-30,0,2026-01-01,2026-07-01,frozen_h1\n\
             B2,0,15,2026-01-01,2026-07-01,chilled_h1\n\
             B3,0,20,2026-07-01,\\N,chilled_h2_a\n\
             B4,5,25,2026-07-01,\\N,chilled_h2_b\n",
        ),
    );
    let report = run_mem(&recipe, &bindings, &policy);
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(
        str_val(&row_by_id(&report, "out", "S_frozen")["tier"]),
        Some("frozen_h1")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "S_chilled")["tier"]),
        Some("chilled_h1")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "S_expired")["_status"]),
        Some("unmatched")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "S_out_of_range")["_status"]),
        Some("unmatched")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "S_overlap")["_status"]),
        Some("ambiguous")
    );
}

#[test]
fn invalid_and_empty_range_intervals_fail_run_and_full_validation() {
    for (label, bounds, bad_row) in [
        (
            "inverted_half_open",
            "half_open",
            "R_bad,UNUSED,100,45,1.0000,AUD",
        ),
        (
            "empty_half_open",
            "half_open",
            "R_bad,UNUSED,45,45,1.0000,AUD",
        ),
        (
            "empty_upper_inclusive",
            "upper_inclusive",
            "R_bad,UNUSED,45,45,1.0000,AUD",
        ),
        (
            "empty_exclusive",
            "exclusive",
            "R_bad,UNUSED,45,45,1.0000,AUD",
        ),
        (
            "inverted_inclusive",
            "inclusive",
            "R_bad,UNUSED,100,45,1.0000,AUD",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let recipe = recipe_from(weight_break_recipe(Some(bounds)));
        let mut bindings = Bindings::new();
        bindings.insert(
            "lines".into(),
            csv_binding(
                dir.path(),
                "lines",
                "id,lane,chargeable_kg,billed,currency\nL1,SYD-MEL,20.000,50.00,AUD\n",
            ),
        );
        // The malformed row is on an UNUSED lane: the whole target table must still be checked.
        bindings.insert(
            "rates".into(),
            csv_binding(
                dir.path(),
                "rates",
                &format!(
                    "id,lane,min_kg,max_kg,rate,currency\n\
                     R1,SYD-MEL,0,45,3.5000,AUD\n\
                     {bad_row}\n"
                ),
            ),
        );
        let policy = test_policy(dir.path());
        let report = run_mem(&recipe, &bindings, &policy);
        assert_eq!(report.status.as_str(), "failed", "{label}");
        assert!(report.tables.is_empty(), "{label}");
        let d = report
            .diagnostics
            .iter()
            .find(|d| d.code == "INVALID_INTERVAL")
            .unwrap_or_else(|| {
                panic!(
                    "{label}: expected INVALID_INTERVAL: {:?}",
                    report.diagnostics
                )
            });
        assert_eq!(d.subject.as_deref(), Some("source:rates"), "{label}");
        assert_eq!(d.check.as_deref(), Some("data.rate_validity"), "{label}");
        assert_eq!(d.affected_count, Some(1), "{label}");
        assert_eq!(d.samples[0].location, "record:3", "{label}");

        let full = validate_bound(&recipe, &bindings, &policy, DataChecks::Full);
        assert!(!full.valid, "{label}");
        let rv = full
            .checks
            .iter()
            .find(|c| c.id == "data.rate_validity")
            .unwrap();
        assert_eq!(rv.status.as_str(), "failed", "{label}");
    }
}

#[test]
fn bridged_range_key_inherits_upstream_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let doc = json!({
        "format_version": "0.1",
        "name": "bridged-weight-break",
        "sources": [
            {
                "id": "lines",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "products",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}},
                        "std_kg": {"path": "std_kg", "data_type": {"kind": "decimal"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "min_kg": {"path": "min_kg", "data_type": {"kind": "decimal"}},
                        "max_kg": {"path": "max_kg", "data_type": {"kind": "decimal"}, "nullable": true},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "line_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["lane"],
                "to_keys": ["lane"],
                "range_keys": [{"value": "sku_map.std_kg", "lower": "min_kg", "upper": "max_kg"}],
                "cardinality": "many_to_one"
            },
            {
                "id": "sku_map",
                "from": "lines",
                "to": "products",
                "from_keys": ["sku"],
                "to_keys": ["sku"],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}}
                ]
            }
        ]
    });
    let recipe = recipe_from(doc);

    // Explain records bridge dependency in depends_on.
    let exp = explain(&recipe);
    let rel_node = exp["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "relationship:line_rate")
        .unwrap();
    let deps: Vec<&str> = rel_node["depends_on"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(deps.contains(&"relationship:sku_map"), "deps={deps:?}");

    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines",
            "id,lane,sku\nL_ok,MEL,SKU1\nL_amb,MEL,SKU_DUP\nL_miss,MEL,SKU_NONE\n",
        ),
    );
    bindings.insert(
        "products".into(),
        csv_binding(
            dir.path(),
            "products",
            "id,sku,std_kg\nP1,SKU1,60.00\nP2,SKU_DUP,20.00\nP3,SKU_DUP,80.00\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "id,lane,min_kg,max_kg,rate\nR1,MEL,0,45,10.00\nR2,MEL,45,100,8.00\nR3,MEL,100,\\N,6.00\n",
        ),
    );

    for batch_rows in [8192, 1] {
        let mut policy = test_policy(dir.path());
        policy.limits.batch_rows = batch_rows;
        let report = run_mem(&recipe, &bindings, &policy);
        assert_eq!(
            report.status.as_str(),
            "succeeded_with_unresolved",
            "batch_rows={batch_rows}"
        );
        assert_eq!(
            str_val(&row_by_id(&report, "review", "L_ok")["rate"]),
            Some("8.00")
        );
        let amb = row_by_id(&report, "review", "L_amb");
        assert_eq!(str_val(&amb["_status"]), Some("ambiguous"));
        assert!(str_val(&amb["_reason"]).unwrap().contains("sku_map"));
        assert_eq!(amb["rate"], Value::Null);
        let miss = row_by_id(&report, "review", "L_miss");
        assert_eq!(str_val(&miss["_status"]), Some("unmatched"));
        assert!(str_val(&miss["_reason"]).unwrap().contains("sku_map"));
        // Upstream candidate evidence for sku_map is captured for L_amb.
        assert_eq!(
            report
                .candidate_evidence
                .iter()
                .filter(|e| e["relationship"] == "sku_map")
                .count(),
            2
        );
        // line_rate must not double-count inherited unresolved lines as fresh warnings.
        assert!(
            !report
                .diagnostics
                .iter()
                .any(|d| d.subject.as_deref() == Some("relationship:line_rate")),
            "inherited failures should not emit duplicate line_rate warnings: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn multiple_range_keys_and_high_precision_decimal_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let doc = json!({
        "format_version": "0.1",
        "name": "multi-range-and-wide-decimal",
        "sources": [
            {
                "id": "lines",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "weight": {"path": "weight", "data_type": {"kind": "decimal"}},
                        "distance_km": {"path": "distance_km", "data_type": {"kind": "int64"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "tariffs",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "min_w": {"path": "min_w", "data_type": {"kind": "decimal"}},
                        "max_w": {"path": "max_w", "data_type": {"kind": "decimal"}, "nullable": true},
                        "min_km": {"path": "min_km", "data_type": {"kind": "int64"}},
                        "max_km": {"path": "max_km", "data_type": {"kind": "int64"}, "nullable": true},
                        "code": {"path": "code", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "tariff",
                "from": "lines",
                "to": "tariffs",
                "from_keys": [],
                "to_keys": [],
                "range_keys": [
                    {"value": "weight", "lower": "min_w", "upper": "max_w", "bounds": "half_open"},
                    {"value": "distance_km", "lower": "min_km", "upper": "max_km", "bounds": "inclusive"}
                ],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "out",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "code", "expr": {"op": "field", "source": "tariffs", "field": "code", "path": ["tariff"]}}
                ]
            }
        ]
    });
    let recipe = recipe_from(doc);
    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines",
            "id,weight,distance_km\n\
             L1,100.50,250\n\
             L2,100.50,500\n\
             L3,100.50,501\n",
        ),
    );
    bindings.insert(
        "tariffs".into(),
        csv_binding(
            dir.path(),
            "tariffs",
            "id,min_w,max_w,min_km,max_km,code\n\
             T1,100.000000000000,200.000000000000,0,500,LIGHT_SHORT\n\
             T2,100.000000000000,200.000000000000,501,\\N,LIGHT_LONG\n",
        ),
    );
    let policy = test_policy(dir.path());
    let report = run_mem(&recipe, &bindings, &policy);
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "L1")["code"]),
        Some("LIGHT_SHORT")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "L2")["code"]),
        Some("LIGHT_SHORT")
    );
    assert_eq!(
        str_val(&row_by_id(&report, "out", "L3")["code"]),
        Some("LIGHT_LONG")
    );
}

/// 200 lines and 200 rates share one lane, so the index may have to hold 40,000 pairs
/// of 32 bytes. A small engine budget must refuse the join.
#[test]
fn a_range_lookup_reports_when_its_pairs_exceed_the_engine_budget() {
    let wide = "12345678901234567890123456789012345678";
    for (kind, scale, widest, bounds) in [
        ("int64", "", "", "half_open"),
        ("int64", "", "", "inclusive"),
        ("decimal", ".5", "", "upper_inclusive"),
        // Too wide for one engine type beside a fraction of 30 digits.
        (
            "decimal",
            ".000000000000000000000000000005",
            wide,
            "exclusive",
        ),
    ] {
        let mut recipe = weight_break_recipe(Some(bounds));
        recipe["sources"][0]["projection"]["fields"]["chargeable_kg"]["data_type"]["kind"] =
            json!(kind);
        for bound in ["min_kg", "max_kg"] {
            recipe["sources"][1]["projection"]["fields"][bound]["data_type"]["kind"] = json!(kind);
        }
        let mut lines = String::from("id,lane,chargeable_kg,billed,currency\n");
        let mut rates = String::from("id,lane,min_kg,max_kg,rate,currency\n");
        for i in 0..200 {
            // Some weights are on a bound, some between bounds and some past the last.
            let weight = i * 11;
            lines += &format!("l{i},A,{weight}{scale},1,USD\n");
            let (low, high) = (i * 10, (i + 1) * 10);
            let high = if i == 199 && !widest.is_empty() {
                widest.to_string()
            } else {
                format!("{high}{scale}")
            };
            rates += &format!("r{i},A,{low}{scale},{high},{i},USD\n");
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bindings = Bindings::from([
            ("lines".into(), csv_binding(&root, "lines", &lines)),
            ("rates".into(), csv_binding(&root, "rates", &rates)),
        ]);
        let recipe = recipe_from(recipe);
        let mut policy = test_policy(&root);
        let by_index = run_mem(&recipe, &bindings, &policy);
        policy.limits.engine_bytes = 256 << 10;
        let by_engine = run_mem(&recipe, &bindings, &policy);
        assert!(
            by_index.status.as_str().starts_with("succeeded"),
            "{:?}",
            by_index.diagnostics
        );
        assert_eq!(by_engine.status.as_str(), "failed", "{kind} {bounds}");
        assert_eq!(
            by_engine.diagnostics[0].code, "RESOURCE_LIMIT",
            "{kind} {bounds}"
        );
    }
}

#[test]
fn sqlite_placement_keeps_range_qualified_target_local_and_validates_all_intervals() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("freight.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE lines (id TEXT, lane TEXT, kg INTEGER);
         CREATE TABLE rates (id TEXT, lane TEXT, min_kg INTEGER, max_kg INTEGER, rate TEXT);
         INSERT INTO lines VALUES ('L1', 'SYD', 50);
         INSERT INTO rates VALUES ('R1', 'SYD', 0, 100, '10.00');
         INSERT INTO rates VALUES ('R_BAD', 'UNUSED', 200, 100, '5.00');",
    )
    .unwrap();
    drop(conn);

    let doc = json!({
        "format_version": "0.1",
        "name": "sqlite-range",
        "sources": [
            {
                "id": "lines",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "kg": {"path": "kg", "data_type": {"kind": "int64"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "min_kg": {"path": "min_kg", "data_type": {"kind": "int64"}},
                        "max_kg": {"path": "max_kg", "data_type": {"kind": "int64"}, "nullable": true},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "line_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["lane"],
                "to_keys": ["lane"],
                "range_keys": [{"value": "kg", "lower": "min_kg", "upper": "max_kg"}],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}}
                ]
            }
        ]
    });
    let recipe = recipe_from(doc);
    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        Binding {
            path: db_path.clone().into(),
            adapter: iresiphi::model::Adapter::Sqlite,
            settings: BTreeMap::from([("table".into(), json!("lines"))]),
        },
    );
    bindings.insert(
        "rates".into(),
        Binding {
            path: db_path.into(),
            adapter: iresiphi::model::Adapter::Sqlite,
            settings: BTreeMap::from([("table".into(), json!("rates"))]),
        },
    );

    // prefer_source and require_source read SQLite whole, so the unused bad interval is still caught.
    let mut prefer = test_policy(dir.path());
    prefer.placement = Placement::PreferSource;
    prefer.transfers = Transfers::Keys;
    let report = run_mem(&recipe, &bindings, &prefer);
    assert_eq!(report.status.as_str(), "failed");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "INVALID_INTERVAL"),
        "unused bad interval in sqlite must still be caught: {:?}",
        report.diagnostics
    );

    // For a PostgreSQL target, explain_bound must keep a range-key target local and
    // require_source with transfers: keys must fail planning with PLACEMENT_INFEASIBLE.
    let mut pg_bindings = bindings.clone();
    pg_bindings.insert(
        "rates".into(),
        Binding {
            path: "postgresql://db.example.com:5432/analytics".into(),
            adapter: iresiphi::model::Adapter::Postgres,
            settings: BTreeMap::from([("table".into(), json!("rates"))]),
        },
    );
    prefer.allowed_database_targets = vec!["db.example.com:5432".into()];
    let exp = explain_bound(&recipe, &pg_bindings, &prefer);
    let decision = exp["bound"]["placement"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["operation"] == "relationship:line_rate/target")
        .expect("target placement decision");
    assert_eq!(decision["placement"], "local", "decision={decision:?}");

    let mut require = prefer.clone();
    require.placement = Placement::RequireSource;
    let req_report = run_mem(&recipe, &pg_bindings, &require);
    assert_eq!(req_report.status.as_str(), "failed");
    assert!(
        req_report
            .diagnostics
            .iter()
            .any(|d| d.code == "PLACEMENT_INFEASIBLE"),
        "expected PLACEMENT_INFEASIBLE: {:?}",
        req_report.diagnostics
    );
}
