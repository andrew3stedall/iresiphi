//! Behavioral tests for the settled numeric and currency scope decision:
//! the library captures only strings and decimals (plus Int64/Date/Boolean),
//! does not distinguish decimal roles, and treats currency as an ordinary field
//! in raw data rather than a library concept.
use iresiphi::{
    Binding, Bindings, ExecutionContext, Limits, Policy, Recipe,
    model::{Adapter, Error, Value},
};
use serde_json::json;
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

fn csv_bindings(root: &Path, files: &[(&str, &str)]) -> (Bindings, Policy) {
    let mut bindings = Bindings::new();
    for (id, content) in files {
        let path = root.join(format!("{id}.csv"));
        std::fs::write(&path, content).unwrap();
        bindings.insert(
            (*id).into(),
            Binding {
                path: path.into(),
                adapter: Adapter::Csv,
                settings: BTreeMap::new(),
            },
        );
    }
    let policy = Policy {
        allowed_read_roots: vec![root.to_path_buf()],
        allowed_output_roots: vec![root.to_path_buf()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Default::default(),
        spill_directory: None,
        ..Policy::default()
    };
    (bindings, policy)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Int64 { value }
        | Value::Date { value }
        | Value::Timestamp { value } => value.to_string(),
        Value::Boolean { value } => value.to_string(),
        Value::Null => "null".into(),
    }
}

#[test]
fn field_role_attribute_is_rejected_from_recipe_format() {
    let doc = json!({
        "format_version": "0.1",
        "name": "legacy role rejected",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "billed": {
                        "path": "billed",
                        "data_type": {"kind": "decimal"},
                        "role": "amount"
                    }
                }
            }
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                {"name": "billed", "expr": {"op": "field", "source": "lines", "field": "billed"}}
            ]
        }]
    });
    let err: Error = Recipe::from_json(&doc.to_string())
        .expect_err("`role` is removed from recipe format 0.1 and must be rejected");
    assert_eq!(err.code, "INVALID_RECIPE");
}

#[test]
fn any_decimals_can_be_added_multiplied_compared_and_summed() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[(
            "lines",
            "id,weight_kg,amount,numeric_ref\n\
             L1,10.500,100.00,1001\n\
             L2,20.250,50.00,1002\n",
        )],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "arbitrary decimal operations",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "weight_kg": {"path": "weight_kg", "data_type": {"kind": "decimal"}},
                    "amount": {"path": "amount", "data_type": {"kind": "decimal"}},
                    "numeric_ref": {"path": "numeric_ref", "data_type": {"kind": "decimal"}}
                }
            }
        }],
        "outputs": [
            {
                "id": "detail",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "weight_kg", "expr": {"op": "field", "source": "lines", "field": "weight_kg"}},
                    {"name": "amount", "expr": {"op": "field", "source": "lines", "field": "amount"}},
                    {"name": "numeric_ref", "expr": {"op": "field", "source": "lines", "field": "numeric_ref"}},
                    {"name": "weight_plus_amount", "expr": {
                        "op": "add",
                        "left": {"op": "field", "source": "lines", "field": "weight_kg"},
                        "right": {"op": "field", "source": "lines", "field": "amount"}
                    }},
                    {"name": "amount_squared", "expr": {
                        "op": "multiply",
                        "left": {"op": "field", "source": "lines", "field": "amount"},
                        "right": {"op": "field", "source": "lines", "field": "amount"}
                    }},
                    {"name": "weight_gt_amount", "expr": {
                        "op": "less",
                        "left": {"op": "field", "source": "lines", "field": "amount"},
                        "right": {"op": "field", "source": "lines", "field": "weight_kg"}
                    }}
                ]
            },
            {
                "id": "totals",
                "anchor": "lines",
                "columns": [
                    {"name": "weight_plus_amount", "expr": {
                        "op": "add",
                        "left": {"op": "field", "source": "lines", "field": "weight_kg"},
                        "right": {"op": "field", "source": "lines", "field": "amount"}
                    }}
                ],
                "aggregates": [
                    {"name": "sum_combined", "function": "sum", "expr": {"op": "field", "source": "totals", "field": "weight_plus_amount"}},
                    {"name": "sum_ref", "function": "sum", "expr": {"op": "field", "source": "lines", "field": "numeric_ref"}}
                ]
            }
        ]
    });
    let recipe = Recipe::from_json(&doc.to_string()).expect("recipe loads");
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    let rows = &report.tables["detail"];
    let l1 = rows
        .iter()
        .find(|r| value_text(&r["id"]) == "L1")
        .expect("L1");
    assert_eq!(value_text(&l1["weight_plus_amount"]), "110.500");
    assert_eq!(value_text(&l1["amount_squared"]), "10000.0000");
    assert_eq!(value_text(&l1["weight_gt_amount"]), "false");

    let sum_row = &report.tables["totals"][0];
    assert_eq!(value_text(&sum_row["sum_combined"]), "180.750");
    assert_eq!(value_text(&sum_row["sum_ref"]), "2003");
}

#[test]
fn currency_is_an_ordinary_field_in_expressions_grouping_and_detail_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[
            (
                "lines",
                "id,currency,billed\n\
                 L1,AUD,100.00\n\
                 L2,USD,50.00\n\
                 L3,\\N,25.00\n",
            ),
            (
                "rates",
                "id,currency,rate\n\
                 L1,USD,90.00\n\
                 L2,EUR,40.00\n\
                 L3,GBP,20.00\n",
            ),
            (
                "details",
                "id,line_id,currency,amount\n\
                 D1,L1,AUD,10.00\n\
                 D2,L1,USD,15.00\n",
            ),
        ],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "currency ordinary field",
        "sources": [
            {
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}, "nullable": true},
                        "billed": {"path": "billed", "data_type": {"kind": "decimal"}}
                    }
                }
            },
            {
                "id": "rates",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}}
                    }
                }
            },
            {
                "id": "details",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "line_id": {"path": "line_id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "amount": {"path": "amount", "data_type": {"kind": "decimal"}}
                    }
                }
            }
        ],
        "relationships": [
            {
                "id": "line_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["id"],
                "to_keys": ["id"],
                "cardinality": "many_to_one"
            },
            {
                "id": "line_details",
                "from": "lines",
                "to": "details",
                "from_keys": ["id"],
                "to_keys": ["line_id"],
                "cardinality": "one_to_many"
            }
        ],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "diff", "expr": {
                        "op": "subtract",
                        "left": {"op": "field", "source": "lines", "field": "billed"},
                        "right": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}
                    }},
                    {"name": "detail_sum", "expr": {
                        "op": "aggregate",
                        "relationship": "line_details",
                        "function": "sum",
                        "field": "amount"
                    }}
                ]
            },
            {
                "id": "grand_total",
                "anchor": "lines",
                "columns": [],
                "aggregates": [
                    {"name": "total_billed", "function": "sum", "expr": {"op": "field", "source": "lines", "field": "billed"}}
                ]
            }
        ]
    });
    let recipe =
        Recipe::from_json(&doc.to_string()).expect("recipe valid without currency grouping");
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    let l1 = report.tables["review"]
        .iter()
        .find(|r| value_text(&r["id"]) == "L1")
        .unwrap();
    assert_eq!(value_text(&l1["diff"]), "10.00");
    assert_eq!(value_text(&l1["detail_sum"]), "25.00");
    assert_eq!(
        value_text(&report.tables["grand_total"][0]["total_billed"]),
        "175.00"
    );
}

#[test]
fn allocation_ignores_currency_and_omits_by_currency_summary() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[
            (
                "customers",
                "id,region,weight,currency\nA,N,1,AUD\nB,N,3,EUR\n",
            ),
            (
                "targets",
                "region,month,goal,currency\nN,2026-01,100.00,USD\n",
            ),
        ],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "allocation without currency rules",
        "required_capabilities": ["population", "allocation"],
        "sources": [
            {
                "id": "customers",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "weight": {"path": "weight", "data_type": {"kind": "int64"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                }
            },
            {
                "id": "targets",
                "identity": ["region", "month"],
                "grain": ["region", "month"],
                "projection": {
                    "fields": {
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "month": {"path": "month", "data_type": {"kind": "string"}},
                        "goal": {"path": "goal", "data_type": {"kind": "decimal"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                }
            }
        ],
        "populations": [{
            "id": "pop",
            "recipients": "customers",
            "period": {"field": "month", "calendar": "month", "values": ["2026-01"]}
        }],
        "relationships": [{
            "id": "to_target",
            "from": "pop",
            "to": "targets",
            "from_keys": ["region", "month"],
            "to_keys": ["region", "month"],
            "cardinality": "many_to_one"
        }],
        "outputs": [{
            "id": "alloc",
            "anchor": "pop",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "pop", "field": "id"}}
            ],
            "allocations": [{
                "name": "share",
                "quantity": {"source": "targets", "field": "goal"},
                "partition": ["region", "month"],
                "via": "to_target",
                "weight": {"op": "field", "source": "pop", "field": "weight"},
                "scale": 2,
                "residual": "largest_remainder"
            }]
        }]
    });
    let recipe = Recipe::from_json(&doc.to_string())
        .expect("population output does not require keeping a currency column");
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    let summary = &report.manifest["allocations"]["alloc"]["share"];
    assert_eq!(summary["source_total"], "100.00");
    assert_eq!(summary["assigned_total"], "100.00");
    assert_eq!(summary["residual_total"], "0.00");
    assert!(
        summary.get("by_currency").is_none(),
        "allocation summary must not contain by_currency: {summary}"
    );
}

#[test]
fn agreeing_candidates_ignore_unread_currency_and_respect_read_currency() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[
            ("lines", "id,sku\nL1,S1\n"),
            (
                "rates",
                "id,sku,rate,currency\nR1,S1,50.00,AUD\nR2,S1,50.00,USD\n",
            ),
        ],
    );
    let base = |read_currency: bool| {
        let mut columns = vec![
            json!({"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}}),
            json!({"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}}),
        ];
        if read_currency {
            columns.push(json!({"name": "rate_ccy", "expr": {"op": "field", "source": "rates", "field": "currency", "path": ["line_rate"]}}));
        }
        json!({
            "format_version": "0.1",
            "name": "agreeing candidates currency",
            "sources": [
                {
                    "id": "lines",
                    "identity": ["id"],
                    "grain": ["id"],
                    "projection": {
                        "fields": {
                            "id": {"path": "id", "data_type": {"kind": "string"}},
                            "sku": {"path": "sku", "data_type": {"kind": "string"}}
                        }
                    }
                },
                {
                    "id": "rates",
                    "identity": ["id"],
                    "grain": ["id"],
                    "projection": {
                        "fields": {
                            "id": {"path": "id", "data_type": {"kind": "string"}},
                            "sku": {"path": "sku", "data_type": {"kind": "string"}},
                            "rate": {"path": "rate", "data_type": {"kind": "decimal"}},
                            "currency": {"path": "currency", "data_type": {"kind": "string"}}
                        }
                    }
                }
            ],
            "relationships": [{
                "id": "line_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["sku"],
                "to_keys": ["sku"],
                "cardinality": "many_to_one"
            }],
            "outputs": [{
                "id": "review",
                "anchor": "lines",
                "columns": columns
            }]
        })
    };

    // When currency is NOT read by the recipe, candidates that agree on rate resolve.
    let unread = Recipe::from_json(&base(false).to_string()).unwrap();
    let report =
        ExecutionContext::default().run(&unread, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(
        value_text(&report.tables["review"][0]["_status"]),
        "matched"
    );
    assert_eq!(value_text(&report.tables["review"][0]["rate"]), "50.00");

    // When currency IS read by the recipe, differing currencies stay ambiguous.
    let read = Recipe::from_json(&base(true).to_string()).unwrap();
    let report =
        ExecutionContext::default().run(&read, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(
        value_text(&report.tables["review"][0]["_status"]),
        "ambiguous"
    );
}

#[test]
fn reconciliation_and_manifest_totals_cover_all_decimal_columns_without_currency() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[
            (
                "lines",
                "id,currency,weight_kg,billed,code\n\
                 L1,AUD,10.500,100.00,R1\n\
                 L2,USD,5.250,50.00,MISSING\n",
            ),
            ("rates", "code,rate\nR1,10.00\n"),
        ],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "reconciliation without currency",
        "sources": [
            {
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "weight_kg": {"path": "weight_kg", "data_type": {"kind": "decimal"}},
                        "billed": {"path": "billed", "data_type": {"kind": "decimal"}},
                        "code": {"path": "code", "data_type": {"kind": "string"}}
                    }
                }
            },
            {
                "id": "rates",
                "identity": ["code"],
                "grain": ["code"],
                "projection": {
                    "fields": {
                        "code": {"path": "code", "data_type": {"kind": "string"}},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}}
                    }
                }
            }
        ],
        "relationships": [{
            "id": "line_rate",
            "from": "lines",
            "to": "rates",
            "from_keys": ["code"],
            "to_keys": ["code"],
            "cardinality": "many_to_one"
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                {"name": "currency", "expr": {"op": "field", "source": "lines", "field": "currency"}},
                {"name": "weight_kg", "expr": {"op": "field", "source": "lines", "field": "weight_kg"}},
                {"name": "billed", "expr": {"op": "field", "source": "lines", "field": "billed"}},
                {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}}
            ]
        }]
    });
    let recipe = Recipe::from_json(&doc.to_string()).unwrap();
    let bundle = dir.path().join("bundle");
    let report = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");

    // Manifest totals have no currency nesting and no `quantities` section.
    assert!(report.manifest["totals"].get("quantities").is_none());
    let review = &report.manifest["totals"]["by_output"]["review"];
    assert_eq!(review["rows"]["population"], 2);
    assert_eq!(review["rows"]["resolved"], 1);
    assert_eq!(review["rows"]["unresolved"], 1);
    assert_eq!(review["columns"]["weight_kg"]["population"], "15.750");
    assert_eq!(review["columns"]["weight_kg"]["comparable"], "10.500");
    assert_eq!(review["columns"]["weight_kg"]["unresolved"], "5.250");
    assert_eq!(review["columns"]["billed"]["population"], "150.00");
    assert_eq!(review["columns"]["billed"]["comparable"], "100.00");
    assert_eq!(review["columns"]["billed"]["unresolved"], "50.00");
    assert_eq!(
        review["columns"]["rate"]["population"],
        serde_json::Value::Null
    );
    assert_eq!(review["columns"]["rate"]["comparable"], "10.00");
    assert_eq!(review["columns"]["rate"]["null_rows"], 1);

    let combined = &report.manifest["totals"]["combined"];
    assert_eq!(combined["columns"]["weight_kg"]["population"], "15.750");
    assert_eq!(combined["columns"]["billed"]["population"], "150.00");

    // Bundle `_reconciliation` drops the `currency` column and totals every decimal column.
    let schema: serde_json::Value =
        serde_json::from_slice(&std::fs::read(bundle.join("schema.json")).unwrap()).unwrap();
    let recon_cols: Vec<&str> = schema["tables"]["_reconciliation"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(
        !recon_cols.contains(&"currency"),
        "_reconciliation must not have a currency column: {recon_cols:?}"
    );
    assert_eq!(
        recon_cols,
        [
            "scope",
            "column",
            "population_rows",
            "resolved_rows",
            "unresolved_rows",
            "null_rows",
            "population_total",
            "comparable_total",
            "unresolved_total"
        ]
    );
    let tables = iresiphi::sink::read_bundle(&bundle).unwrap();
    let recon = &tables["_reconciliation"];
    let weight_row = recon
        .iter()
        .find(|r| value_text(&r["scope"]) == "review" && value_text(&r["column"]) == "weight_kg")
        .expect("review weight_kg reconciliation row");
    assert!(!weight_row.contains_key("currency"));
    assert_eq!(value_text(&weight_row["population_total"]), "15.750");
    assert_eq!(value_text(&weight_row["comparable_total"]), "10.500");
    assert_eq!(value_text(&weight_row["unresolved_total"]), "5.250");
    let billed_row = recon
        .iter()
        .find(|r| value_text(&r["scope"]) == "combined" && value_text(&r["column"]) == "billed")
        .expect("combined billed reconciliation row");
    assert_eq!(value_text(&billed_row["population_total"]), "150.00");
}

// ---------------------------------------------------------------------------
// Precisionless exact decimals (settled product decision)

#[test]
fn decimal_declaration_rejects_legacy_precision_and_scale_keys() {
    // Field data_type with precision/scale must be rejected.
    let doc = json!({
        "format_version": "0.1",
        "name": "legacy decimal rejected",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "billed": {"path": "billed", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}}
                }
            }
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                {"name": "billed", "expr": {"op": "field", "source": "lines", "field": "billed"}}
            ]
        }]
    });
    assert_eq!(
        Recipe::from_json(&doc.to_string()).unwrap_err().code,
        "INVALID_RECIPE"
    );

    // Literal with precision/scale must be rejected.
    let lit_doc = json!({
        "format_version": "0.1",
        "name": "legacy literal rejected",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {"fields": {"id": {"path": "id", "data_type": {"kind": "string"}}}}
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "x", "expr": {"op": "literal", "value": {"kind": "decimal", "value": "1.50", "precision": 10, "scale": 2}}}
            ]
        }]
    });
    assert_eq!(
        Recipe::from_json(&lit_doc.to_string()).unwrap_err().code,
        "INVALID_RECIPE"
    );

    // Quantize with precision must be rejected.
    let quant_doc = json!({
        "format_version": "0.1",
        "name": "legacy quantize rejected",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "x": {"path": "x", "data_type": {"kind": "decimal"}}
                }
            }
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "q", "expr": {
                    "op": "quantize",
                    "expr": {"op": "field", "source": "lines", "field": "x"},
                    "precision": 18,
                    "scale": 2,
                    "rounding": "half_even"
                }}
            ]
        }]
    });
    assert_eq!(
        Recipe::from_json(&quant_doc.to_string()).unwrap_err().code,
        "INVALID_RECIPE"
    );
}

#[test]
fn mixed_scale_csv_reads_exact_computes_full_precision_sums_and_roundtrips_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[(
            "lines",
            "id,weight,rate,bonus\n\
             L1,1.25,3.125,10.50\n\
             L2,2,4.5,0.1234\n\
             L3,0.500,10.00,1\n",
        )],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "mixed scale exact decimals",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "weight": {"path": "weight", "data_type": {"kind": "decimal"}},
                    "rate": {"path": "rate", "data_type": {"kind": "decimal"}},
                    "bonus": {"path": "bonus", "data_type": {"kind": "decimal"}}
                }
            }
        }],
        "outputs": [
            {
                "id": "detail",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "weight", "expr": {"op": "field", "source": "lines", "field": "weight"}},
                    {"name": "rate", "expr": {"op": "field", "source": "lines", "field": "rate"}},
                    {"name": "bonus", "expr": {"op": "field", "source": "lines", "field": "bonus"}},
                    {"name": "product", "expr": {
                        "op": "multiply",
                        "left": {"op": "field", "source": "lines", "field": "weight"},
                        "right": {"op": "field", "source": "lines", "field": "rate"}
                    }},
                    {"name": "product_2dp", "expr": {
                        "op": "quantize",
                        "expr": {
                            "op": "multiply",
                            "left": {"op": "field", "source": "lines", "field": "weight"},
                            "right": {"op": "field", "source": "lines", "field": "rate"}
                        },
                        "scale": 2,
                        "rounding": "half_even"
                    }},
                    {"name": "plus_bonus", "expr": {
                        "op": "add",
                        "left": {"op": "field", "source": "lines", "field": "weight"},
                        "right": {"op": "field", "source": "lines", "field": "bonus"}
                    }},
                    {"name": "selected", "expr": {
                        "op": "case",
                        "condition": {
                            "op": "equal",
                            "left": {"op": "field", "source": "lines", "field": "id"},
                            "right": {"op": "literal", "value": {"kind": "string", "value": "L1"}}
                        },
                        "then": {"op": "field", "source": "lines", "field": "weight"},
                        "otherwise": {"op": "field", "source": "lines", "field": "bonus"}
                    }}
                ]
            },
            {
                "id": "summary",
                "anchor": "lines",
                "columns": [],
                "aggregates": [
                    {"name": "total_bonus", "function": "sum", "expr": {"op": "field", "source": "lines", "field": "bonus"}},
                    {"name": "total_product", "function": "sum", "expr": {
                        "op": "multiply",
                        "left": {"op": "field", "source": "lines", "field": "weight"},
                        "right": {"op": "field", "source": "lines", "field": "rate"}
                    }}
                ]
            }
        ]
    });
    let recipe = Recipe::from_json(&doc.to_string()).expect("precisionless recipe loads");
    let mem = ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(mem.status.as_str(), "succeeded", "{:?}", mem.diagnostics);

    let detail = &mem.tables["detail"];
    let row = |id: &str| {
        detail
            .iter()
            .find(|r| value_text(&r["id"]) == id)
            .expect(id)
    };
    // Exact written digits and trailing zeros preserved per value.
    assert_eq!(value_text(&row("L1")["weight"]), "1.25");
    assert_eq!(value_text(&row("L2")["weight"]), "2");
    assert_eq!(value_text(&row("L3")["weight"]), "0.500");
    assert_eq!(value_text(&row("L1")["bonus"]), "10.50");
    assert_eq!(value_text(&row("L2")["bonus"]), "0.1234");
    assert_eq!(value_text(&row("L3")["bonus"]), "1");

    // Multiply keeps full product scale.
    assert_eq!(value_text(&row("L1")["product"]), "3.90625");
    assert_eq!(value_text(&row("L2")["product"]), "9.0");
    assert_eq!(value_text(&row("L3")["product"]), "5.00000");
    assert_eq!(value_text(&row("L1")["product_2dp"]), "3.91");

    // Add uses the larger input scale.
    assert_eq!(value_text(&row("L1")["plus_bonus"]), "11.75");
    assert_eq!(value_text(&row("L2")["plus_bonus"]), "2.1234");
    assert_eq!(value_text(&row("L3")["plus_bonus"]), "1.500");

    // Case combines any decimals without widening or rescaling.
    assert_eq!(value_text(&row("L1")["selected"]), "1.25");
    assert_eq!(value_text(&row("L2")["selected"]), "0.1234");
    assert_eq!(value_text(&row("L3")["selected"]), "1");

    // Grouped sum across mixed scales uses the max scale and stays exact.
    let summary = &mem.tables["summary"][0];
    assert_eq!(value_text(&summary["total_bonus"]), "11.6234");
    assert_eq!(value_text(&summary["total_product"]), "17.90625");

    // Manifest review totals across mixed scales are exact.
    let totals = &mem.manifest["totals"]["by_output"]["detail"]["columns"];
    assert_eq!(totals["bonus"]["population"], "11.6234");
    assert_eq!(totals["product"]["population"], "17.90625");

    // Bundle round-trip is exact.
    let bundle = dir.path().join("bundle");
    let bundled = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(
        bundled.status.as_str(),
        "succeeded",
        "{:?}",
        bundled.diagnostics
    );
    let read_back = iresiphi::sink::read_bundle(&bundle).unwrap();
    assert_eq!(read_back["detail"], mem.tables["detail"]);
    assert_eq!(read_back["summary"], mem.tables["summary"]);
}

#[test]
fn decimal_overflow_past_38_digits_fails_with_named_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    // 1. Source value with 39 digits fails with PRECISION_OVERFLOW naming the field.
    let big39 = "9".repeat(39);
    let (bindings, policy) =
        csv_bindings(dir.path(), &[("lines", &format!("id,amt\nL1,{big39}\n"))]);
    let doc = json!({
        "format_version": "0.1",
        "name": "input overflow",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "amt": {"path": "amt", "data_type": {"kind": "decimal"}}
                }
            }
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [{"name": "amt", "expr": {"op": "field", "source": "lines", "field": "amt"}}]
        }]
    });
    let recipe = Recipe::from_json(&doc.to_string()).unwrap();
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status.as_str(), "failed");
    let err = &report.diagnostics[0];
    assert_eq!(err.code, "PRECISION_OVERFLOW", "{err:?}");
    assert!(
        err.message.contains("amt"),
        "expected field name in diagnostic message: {}",
        err.message
    );

    // 2. Arithmetic overflow past 38 digits fails with ARITHMETIC_OVERFLOW naming the expression/column.
    let big20 = "9".repeat(20);
    let (bindings2, policy2) = csv_bindings(
        dir.path(),
        &[("lines", &format!("id,a,b\nL1,{big20},{big20}\n"))],
    );
    let doc2 = json!({
        "format_version": "0.1",
        "name": "mul overflow",
        "sources": [{
            "id": "lines",
            "identity": ["id"],
            "grain": ["id"],
            "projection": {
                "fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "a": {"path": "a", "data_type": {"kind": "decimal"}},
                    "b": {"path": "b", "data_type": {"kind": "decimal"}}
                }
            }
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [{
                "name": "huge_product",
                "expr": {
                    "op": "multiply",
                    "left": {"op": "field", "source": "lines", "field": "a"},
                    "right": {"op": "field", "source": "lines", "field": "b"}
                }
            }]
        }]
    });
    let recipe2 = Recipe::from_json(&doc2.to_string()).unwrap();
    let report2 =
        ExecutionContext::default().run(&recipe2, &bindings2, &policy2, &AtomicBool::new(false));
    assert_eq!(report2.status.as_str(), "failed");
    let err2 = &report2.diagnostics[0];
    assert_eq!(err2.code, "ARITHMETIC_OVERFLOW", "{err2:?}");
    assert_eq!(
        err2.subject.as_deref(),
        Some("output:review/column:huge_product")
    );
    assert!(
        err2.message.contains("huge_product"),
        "expected column name in diagnostic message: {}",
        err2.message
    );
}

#[test]
fn decimal_keys_join_and_check_uniqueness_by_exact_value_across_scales() {
    let dir = tempfile::tempdir().unwrap();
    let (bindings, policy) = csv_bindings(
        dir.path(),
        &[
            ("lines", "id,k\nL1,10.5\nL2,10.50\n"),
            ("rates", "id,k,rate\nR1,10.500,99.95\n"),
        ],
    );
    let doc = json!({
        "format_version": "0.1",
        "name": "decimal value equality keys",
        "sources": [
            {
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "unique": [{"id": "uniq_k", "keys": ["k"]}],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "k": {"path": "k", "data_type": {"kind": "decimal"}}
                    }
                }
            },
            {
                "id": "rates",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "k": {"path": "k", "data_type": {"kind": "decimal"}},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal"}}
                    }
                }
            }
        ],
        "relationships": [{
            "id": "line_rate",
            "from": "lines",
            "to": "rates",
            "from_keys": ["k"],
            "to_keys": ["k"],
            "cardinality": "many_to_one"
        }],
        "outputs": [{
            "id": "review",
            "anchor": "lines",
            "columns": [
                {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]}}
            ]
        }]
    });
    let recipe = Recipe::from_json(&doc.to_string()).unwrap();
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    for row in &report.tables["review"] {
        // Both 10.5 and 10.50 join R1 (10.500) by exact value...
        assert_eq!(value_text(&row["rate"]), "99.95");
        // ...and clash under the unique check on `k`.
        assert_eq!(value_text(&row["_status"]), "duplicate");
    }
}

/// A decimal field refuses a number written with an exponent in every kind of file, and
/// says how to write it. The same number written out is read.
#[test]
fn a_number_with_an_exponent_is_refused_from_every_kind_of_file() {
    let recipe = Recipe::from_json(
        &json!({
            "format_version": "0.1",
            "name": "exponents",
            "sources": [{
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "amt": {"path": "amt", "data_type": {"kind": "decimal"}}
                }}
            }],
            "outputs": [{"id": "review", "anchor": "lines", "columns": [
                {"name": "amt", "expr": {"op": "field", "source": "lines", "field": "amt"}}
            ]}]
        })
        .to_string(),
    )
    .unwrap();
    let mut json_recipe = recipe.clone();
    let projection = &mut json_recipe.sources[0].projection;
    projection.array = Some(String::new());
    for (name, field) in &mut projection.fields {
        field.path = format!("/{name}");
    }
    let run = |kind: &str, number: &str| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("lines");
        let mut settings = BTreeMap::new();
        let adapter = match kind {
            "csv" => {
                std::fs::write(&path, format!("id,amt\nL1,{number}\n")).unwrap();
                Adapter::Csv
            }
            "json number" => {
                std::fs::write(&path, format!(r#"[{{"id":"L1","amt":{number}}}]"#)).unwrap();
                Adapter::Json
            }
            "json text" => {
                std::fs::write(&path, format!(r#"[{{"id":"L1","amt":"{number}"}}]"#)).unwrap();
                Adapter::Json
            }
            _ => {
                rusqlite::Connection::open(&path)
                    .unwrap()
                    .execute_batch(&format!(
                        "CREATE TABLE lines (id TEXT, amt TEXT); INSERT INTO lines VALUES ('L1','{number}');"
                    ))
                    .unwrap();
                settings.insert("table".into(), json!("lines"));
                Adapter::Sqlite
            }
        };
        let file = Binding {
            path: path.into(),
            adapter,
            settings,
        };
        let policy: Policy = serde_json::from_value(
            json!({"allowed_read_roots": [root], "allowed_output_roots": []}),
        )
        .unwrap();
        let recipe = if adapter == Adapter::Json {
            &json_recipe
        } else {
            &recipe
        };
        let bindings = Bindings::from([("lines".to_string(), file)]);
        ExecutionContext::default().run(recipe, &bindings, &policy, &AtomicBool::new(false))
    };
    for kind in ["csv", "json number", "json text", "sqlite text"] {
        for number in ["1.5E2", "1e5", "-2.50e-1", "0e0", "1e400"] {
            let report = run(kind, number);
            assert_eq!(report.status.as_str(), "failed", "{kind} {number}");
            let error = &report.diagnostics[0];
            assert_eq!(error.code, "INVALID_DECIMAL", "{kind} {number}");
            assert!(
                error.message.ends_with(
                    "field amt: expected a decimal number such as 12.50, not a number with an exponent"
                ),
                "{kind} {number}: {}",
                error.message
            );
            assert_eq!(
                error.remediation.as_deref(),
                Some("Write every digit of the number in the file, such as 150 in place of 1.5E2.")
            );
        }
        let report = run(kind, "150");
        assert_eq!(
            value_text(&report.tables["review"][0]["amt"]),
            "150",
            "{kind}"
        );
    }
    // What is no number at all is not said to have an exponent.
    for text in ["ten", "+-5e0", "1e", "e5", "1e5x"] {
        let error = &run("csv", text).diagnostics[0];
        assert_eq!(error.code, "INVALID_DECIMAL", "{text}");
        assert!(!error.message.contains("exponent"), "{}", error.message);
        assert!(!error.message.contains(text), "{}", error.message);
    }
}
