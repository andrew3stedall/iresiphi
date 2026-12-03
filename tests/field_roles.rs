//! Issue #55: field roles (`amount`, `quantity`, `identifier`) so reconciliation
//! totals and currency rules distinguish monetary amounts from physical
//! quantities and numeric identifiers, through public seams only.
use iresiphi::{
    ExecutionContext, RunReport,
    model::*,
    validation::{explain, validate},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

fn load(doc: &Json) -> Result<Recipe> {
    Recipe::from_json(&doc.to_string())
}

fn static_code(doc: &Json) -> String {
    let recipe = match load(doc) {
        Ok(recipe) => recipe,
        Err(err) => return err.code,
    };
    let report = validate(&recipe);
    report
        .checks
        .into_iter()
        .find_map(|c| c.diagnostic.map(|d| d.code))
        .unwrap_or_else(|| "valid".into())
}

fn freight_doc() -> Json {
    json!({
        "format_version": "0.1",
        "name": "freight invoice",
        "sources": [
            {
                "id": "invoice",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "order_ref": {
                            "path": "order_ref",
                            "data_type": {"kind": "decimal", "precision": 18, "scale": 0},
                            "role": "identifier"
                        },
                        "chargeable_kg": {
                            "path": "chargeable_kg",
                            "data_type": {"kind": "decimal", "precision": 12, "scale": 3},
                            "role": "quantity"
                        },
                        "amount": {
                            "path": "amount",
                            "data_type": {"kind": "decimal", "precision": 18, "scale": 2},
                            "role": "amount"
                        },
                        "rate_code": {"path": "rate_code", "data_type": {"kind": "string"}}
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
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "rate": {
                            "path": "rate",
                            "data_type": {"kind": "decimal", "precision": 14, "scale": 6},
                            "role": "amount"
                        }
                    }
                }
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
        "outputs": [
            {
                "id": "review",
                "anchor": "invoice",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "invoice", "field": "id"}},
                    {"name": "order_ref", "expr": {"op": "field", "source": "invoice", "field": "order_ref"}},
                    {"name": "chargeable_kg", "expr": {"op": "field", "source": "invoice", "field": "chargeable_kg"}},
                    {"name": "amount", "expr": {"op": "field", "source": "invoice", "field": "amount"}},
                    {
                        "name": "expected",
                        "expr": {
                            "op": "quantize",
                            "precision": 18,
                            "scale": 2,
                            "rounding": "half_even",
                            "expr": {
                                "op": "multiply",
                                "left": {"op": "field", "source": "invoice", "field": "chargeable_kg"},
                                "right": {"op": "field", "source": "rates", "field": "rate", "path": ["invoice_rate"]}
                            }
                        }
                    },
                    {
                        "name": "variance",
                        "expr": {
                            "op": "subtract",
                            "left": {"op": "field", "source": "invoice", "field": "amount"},
                            "right": {
                                "op": "quantize",
                                "precision": 18,
                                "scale": 2,
                                "rounding": "half_even",
                                "expr": {
                                    "op": "multiply",
                                    "left": {"op": "field", "source": "invoice", "field": "chargeable_kg"},
                                    "right": {"op": "field", "source": "rates", "field": "rate", "path": ["invoice_rate"]}
                                }
                            }
                        }
                    }
                ]
            }
        ]
    })
}

#[test]
fn field_roles_roundtrip_and_validate_against_field_types() {
    let doc = freight_doc();
    let recipe = load(&doc).expect("valid roles load");
    assert_eq!(static_code(&doc), "valid");
    let reloaded = Recipe::from_json(&recipe.to_json().unwrap()).unwrap();
    assert_eq!(reloaded.hash().unwrap(), recipe.hash().unwrap());

    // Explain surfaces declared roles and omits undeclared ones.
    let plan = explain(&recipe);
    let scan = plan["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "source:invoice")
        .unwrap();
    let field_node = |name: &str| {
        scan["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == format!("source:invoice/field:{name}"))
            .unwrap()
    };
    assert_eq!(field_node("amount")["role"], "amount");
    assert_eq!(field_node("chargeable_kg")["role"], "quantity");
    assert_eq!(field_node("order_ref")["role"], "identifier");
    assert!(field_node("id").get("role").is_none());

    // Unknown role is rejected at parse time.
    let mut bad_role = doc.clone();
    bad_role["sources"][0]["projection"]["fields"]["chargeable_kg"]["role"] = json!("weight");
    assert_eq!(load(&bad_role).unwrap_err().code, "INVALID_RECIPE");

    // Role compatibility with data_type:
    // - amount requires decimal (not int64/string/date/boolean)
    let mut int_amount = doc.clone();
    int_amount["sources"][0]["projection"]["fields"]["pieces"] = json!({
        "path": "pieces",
        "data_type": {"kind": "int64"},
        "role": "amount"
    });
    assert_eq!(static_code(&int_amount), "TYPE_MISMATCH");

    // - quantity allows decimal or int64, not string
    let mut int_qty = doc.clone();
    int_qty["sources"][0]["projection"]["fields"]["pieces"] = json!({
        "path": "pieces",
        "data_type": {"kind": "int64"},
        "role": "quantity"
    });
    assert_eq!(static_code(&int_qty), "valid");
    let mut str_qty = doc.clone();
    str_qty["sources"][0]["projection"]["fields"]["pieces"] = json!({
        "path": "pieces",
        "data_type": {"kind": "string"},
        "role": "quantity"
    });
    assert_eq!(static_code(&str_qty), "TYPE_MISMATCH");

    // - identifier allows decimal, int64, or string, not boolean/date
    let mut int_id = doc.clone();
    int_id["sources"][0]["projection"]["fields"]["ship_id"] = json!({
        "path": "ship_id",
        "data_type": {"kind": "int64"},
        "role": "identifier"
    });
    assert_eq!(static_code(&int_id), "valid");
    let mut date_id = doc.clone();
    date_id["sources"][0]["projection"]["fields"]["ship_date"] = json!({
        "path": "ship_date",
        "data_type": {"kind": "date"},
        "role": "identifier"
    });
    assert_eq!(static_code(&date_id), "TYPE_MISMATCH");

    // Omitting role keeps canonical JSON without a "role" key.
    let mut plain = doc.clone();
    for name in ["order_ref", "chargeable_kg", "amount"] {
        plain["sources"][0]["projection"]["fields"][name]
            .as_object_mut()
            .unwrap()
            .remove("role");
    }
    plain["sources"][1]["projection"]["fields"]["rate"]
        .as_object_mut()
        .unwrap()
        .remove("role");
    let plain_recipe = load(&plain).unwrap();
    assert!(!plain_recipe.canonical_json().unwrap().contains("\"role\""));
}

#[test]
fn expression_role_inference_governs_arithmetic_comparisons_and_aggregates() {
    let base = freight_doc();
    let mut doc = base.clone();
    // Add a second quantity (pieces) so we can test quantity * quantity.
    doc["sources"][0]["projection"]["fields"]["pieces"] = json!({
        "path": "pieces",
        "data_type": {"kind": "decimal", "precision": 10, "scale": 2},
        "role": "quantity"
    });
    doc["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .extend([
            // quantity * quantity -> quantity (allowed)
            json!({
                "name": "total_kg",
                "expr": {
                    "op": "multiply",
                    "left": {"op": "field", "source": "invoice", "field": "chargeable_kg"},
                    "right": {"op": "field", "source": "invoice", "field": "pieces"}
                }
            }),
            // amount * quantity -> amount
            json!({
                "name": "scaled_amount",
                "expr": {
                    "op": "multiply",
                    "left": {"op": "field", "source": "invoice", "field": "amount"},
                    "right": {"op": "field", "source": "invoice", "field": "pieces"}
                }
            }),
            // quantity * literal -> quantity
            json!({
                "name": "chargeable_lb",
                "expr": {
                    "op": "multiply",
                    "left": {"op": "field", "source": "invoice", "field": "chargeable_kg"},
                    "right": {"op": "literal", "value": {"kind": "decimal", "value": "2.20462", "precision": 6, "scale": 5}}
                }
            }),
            // identifier == literal -> boolean (allowed)
            json!({
                "name": "is_first_order",
                "expr": {
                    "op": "equal",
                    "left": {"op": "field", "source": "invoice", "field": "order_ref"},
                    "right": {"op": "literal", "value": {"kind": "decimal", "value": "1001", "precision": 18, "scale": 0}}
                }
            }),
            // coalesce(identifier, literal) -> identifier
            json!({
                "name": "order_ref_or_zero",
                "expr": {
                    "op": "coalesce",
                    "values": [
                        {"op": "field", "source": "invoice", "field": "order_ref"},
                        {"op": "literal", "value": {"kind": "decimal", "value": "0", "precision": 18, "scale": 0}}
                    ]
                }
            }),
        ]);
    assert_eq!(static_code(&doc), "valid");
    let schema = iresiphi::validation::output_schema(&load(&doc).unwrap());
    let col_role = |name: &str| {
        schema["review"]["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
            .get("value_role")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    assert_eq!(col_role("amount").as_deref(), Some("amount"));
    assert_eq!(col_role("expected").as_deref(), Some("amount"));
    assert_eq!(col_role("variance").as_deref(), Some("amount"));
    assert_eq!(col_role("scaled_amount").as_deref(), Some("amount"));
    assert_eq!(col_role("chargeable_kg").as_deref(), Some("quantity"));
    assert_eq!(col_role("total_kg").as_deref(), Some("quantity"));
    assert_eq!(col_role("chargeable_lb").as_deref(), Some("quantity"));
    assert_eq!(col_role("order_ref").as_deref(), Some("identifier"));
    assert_eq!(col_role("order_ref_or_zero").as_deref(), Some("identifier"));
    assert_eq!(col_role("id"), None);

    // Rejected role combinations:
    let with_col = |expr: Json| {
        let mut d = base.clone();
        d["outputs"][0]["columns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "bad", "expr": expr}));
        static_code(&d)
    };
    let amount = json!({"op": "field", "source": "invoice", "field": "amount"});
    let rate = json!({"op": "field", "source": "rates", "field": "rate", "path": ["invoice_rate"]});
    let qty = json!({"op": "field", "source": "invoice", "field": "chargeable_kg"});
    let id_col = json!({"op": "field", "source": "invoice", "field": "order_ref"});
    let one = json!({"op": "literal", "value": {"kind": "decimal", "value": "1", "precision": 18, "scale": 0}});

    // amount * amount is rejected
    assert_eq!(
        with_col(json!({"op": "multiply", "left": amount, "right": rate})),
        "TYPE_MISMATCH"
    );
    // amount + quantity, amount - quantity, amount < quantity are rejected
    assert_eq!(
        with_col(json!({"op": "add", "left": amount, "right": qty})),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(json!({"op": "subtract", "left": amount, "right": qty})),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(json!({"op": "less", "left": amount, "right": qty})),
        "TYPE_MISMATCH"
    );
    // identifier in arithmetic, quantize, or compared with amount/quantity is rejected
    assert_eq!(
        with_col(json!({"op": "add", "left": id_col, "right": one})),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(json!({"op": "multiply", "left": id_col, "right": one})),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(
            json!({"op": "quantize", "expr": id_col, "precision": 18, "scale": 0, "rounding": "half_even"})
        ),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(json!({"op": "equal", "left": id_col, "right": amount})),
        "TYPE_MISMATCH"
    );
    assert_eq!(
        with_col(json!({"op": "equal", "left": id_col, "right": qty})),
        "TYPE_MISMATCH"
    );
    // case/coalesce mixing amount and quantity is rejected
    assert_eq!(
        with_col(
            json!({"op": "case", "condition": {"op": "literal", "value": {"kind": "boolean", "value": true}}, "then": amount, "otherwise": qty})
        ),
        "TYPE_MISMATCH"
    );

    // Grouped sum over an identifier is rejected.
    let mut grouped = base.clone();
    grouped["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "currency", "expr": {"op": "field", "source": "invoice", "field": "currency"}}));
    grouped["outputs"][0]["group_by"] = json!(["currency"]);
    grouped["outputs"][0]["aggregates"] = json!([
        {"name": "sum_ids", "function": "sum", "expr": {"op": "field", "source": "invoice", "field": "order_ref"}}
    ]);
    assert_eq!(static_code(&grouped), "TYPE_MISMATCH");
}

fn run_csv(doc: &Json, files: &[(&str, &str)]) -> (tempfile::TempDir, RunReport) {
    let dir = tempfile::tempdir().unwrap();
    let mut bindings = BTreeMap::new();
    for (name, content) in files {
        let path = dir.path().join(format!("{name}.csv"));
        std::fs::write(&path, content).unwrap();
        bindings.insert(
            (*name).to_string(),
            Binding {
                path,
                adapter: "csv".into(),
                settings: BTreeMap::new(),
            },
        );
    }
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Problems,
    };
    let recipe = load(doc).unwrap();
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    (dir, report)
}

#[test]
fn currency_rules_apply_to_amounts_only_and_ignore_quantities_and_identifiers() {
    let mut doc = freight_doc();
    // Add a shipments source that declares its own currency (different from invoice's),
    // plus a quantity weight_kg and an identifier ref_id.
    doc["sources"].as_array_mut().unwrap().push(json!({
        "id": "shipments",
        "identity": ["id"],
        "grain": ["id"],
        "projection": {
            "fields": {
                "id": {"path": "id", "data_type": {"kind": "string"}},
                "currency": {"path": "currency", "data_type": {"kind": "string"}, "nullable": true},
                "ref_id": {"path": "ref_id", "data_type": {"kind": "decimal", "precision": 18, "scale": 0}, "role": "identifier"},
                "weight_kg": {"path": "weight_kg", "data_type": {"kind": "decimal", "precision": 12, "scale": 3}, "role": "quantity"}
            }
        }
    }));
    doc["relationships"].as_array_mut().unwrap().push(json!({
        "id": "invoice_shipment",
        "from": "invoice",
        "to": "shipments",
        "from_keys": ["id"],
        "to_keys": ["id"],
        "cardinality": "many_to_one"
    }));
    doc["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({
                "name": "weight_diff",
                "expr": {
                    "op": "subtract",
                    "left": {"op": "field", "source": "invoice", "field": "chargeable_kg"},
                    "right": {"op": "field", "source": "shipments", "field": "weight_kg", "path": ["invoice_shipment"]}
                }
            }),
            json!({
                "name": "ref_matches",
                "expr": {
                    "op": "equal",
                    "left": {"op": "field", "source": "invoice", "field": "order_ref"},
                    "right": {"op": "field", "source": "shipments", "field": "ref_id", "path": ["invoice_shipment"]}
                }
            }),
        ]);

    // Shipment has currency AUD (different from invoice USD) and null currency on row 2.
    // Neither quantity subtraction nor identifier comparison fails with MIXED_CURRENCY.
    let (_dir, report) = run_csv(
        &doc,
        &[
            (
                "invoice",
                "id,currency,order_ref,chargeable_kg,amount,rate_code\nL1,USD,1001,10.500,52.50,R1\nL2,USD,1002,4.000,20.00,R1\n",
            ),
            ("rates", "code,currency,rate\nR1,USD,5.000000\n"),
            (
                "shipments",
                "id,currency,ref_id,weight_kg\nL1,AUD,1001,10.000\nL2,\\N,1002,4.000\n",
            ),
        ],
    );
    assert_eq!(report.status, "succeeded", "{:?}", report.diagnostics);
    let l1 = report.tables["review"]
        .iter()
        .find(|r| r["id"] == Value::String { value: "L1".into() })
        .unwrap();
    assert_eq!(
        l1["weight_diff"],
        Value::Decimal {
            value: "0.500".into(),
            precision: 13,
            scale: 3,
        }
    );
    assert_eq!(l1["ref_matches"], Value::Boolean { value: true });

    // Amounts still fail with MIXED_CURRENCY when rate currency differs from invoice currency
    // (quantity * amount carries the amount's currency).
    let (_dir, mixed) = run_csv(
        &doc,
        &[
            (
                "invoice",
                "id,currency,order_ref,chargeable_kg,amount,rate_code\nL1,USD,1001,10.500,52.50,R1\n",
            ),
            ("rates", "code,currency,rate\nR1,EUR,5.000000\n"),
            (
                "shipments",
                "id,currency,ref_id,weight_kg\nL1,AUD,1001,10.000\n",
            ),
        ],
    );
    assert_eq!(mixed.status, "failed");
    assert_eq!(mixed.diagnostics[0].code, "MIXED_CURRENCY");

    // Known-currency requirement still applies to amounts when rate currency is null.
    let mut nullable_rate_curr = doc.clone();
    nullable_rate_curr["sources"][1]["projection"]["fields"]["currency"]["nullable"] = json!(true);
    let (_dir, missing_curr) = run_csv(
        &nullable_rate_curr,
        &[
            (
                "invoice",
                "id,currency,order_ref,chargeable_kg,amount,rate_code\nL1,USD,1001,10.500,52.50,R1\n",
            ),
            ("rates", "code,currency,rate\nR1,\\N,5.000000\n"),
            (
                "shipments",
                "id,currency,ref_id,weight_kg\nL1,AUD,1001,10.000\n",
            ),
        ],
    );
    assert_eq!(missing_curr.status, "failed");
    assert_eq!(missing_curr.diagnostics[0].code, "MIXED_CURRENCY");

    // Known-currency requirement applies even to standalone `quantity * rate` when rate currency is null.
    let mut expected_only = nullable_rate_curr.clone();
    expected_only["outputs"][0]["columns"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c["name"] != "variance");
    let (_dir, missing_in_mul) = run_csv(
        &expected_only,
        &[
            (
                "invoice",
                "id,currency,order_ref,chargeable_kg,amount,rate_code\nL1,USD,1001,10.500,52.50,R1\n",
            ),
            ("rates", "code,currency,rate\nR1,\\N,5.000000\n"),
            (
                "shipments",
                "id,currency,ref_id,weight_kg\nL1,AUD,1001,10.000\n",
            ),
        ],
    );
    assert_eq!(missing_in_mul.status, "failed");
    assert_eq!(missing_in_mul.diagnostics[0].code, "MIXED_CURRENCY");
}

#[test]
fn detail_and_grouped_quantity_aggregates_do_not_trigger_currency_rules() {
    let base = json!({
        "format_version": "0.1",
        "name": "detail quantities",
        "sources": [
            {
                "id": "orders",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "customer": {"path": "customer", "data_type": {"kind": "string"}}
                    }
                }
            },
            {
                "id": "parcels",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "order_id": {"path": "order_id", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "kg": {"path": "kg", "data_type": {"kind": "decimal", "precision": 12, "scale": 3}, "role": "quantity"},
                        "fee": {"path": "fee", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}, "role": "amount"}
                    }
                }
            }
        ],
        "relationships": [
            {
                "id": "order_parcels",
                "from": "orders",
                "to": "parcels",
                "from_keys": ["id"],
                "to_keys": ["order_id"],
                "cardinality": "one_to_many"
            }
        ],
        "outputs": [
            {
                "id": "summary",
                "anchor": "orders",
                "columns": [
                    {"name": "customer", "expr": {"op": "field", "source": "orders", "field": "customer"}}
                ],
                "group_by": ["customer"],
                "aggregates": [
                    {
                        "name": "total_kg",
                        "function": "sum",
                        "expr": {"op": "aggregate", "relationship": "order_parcels", "function": "sum", "field": "kg"}
                    }
                ]
            }
        ]
    });

    // Anchor `orders` declares no currency, while `parcels` declares currency.
    // Summing `parcels.kg` (role: quantity) succeeds even when parcels have mixed currencies!
    assert_eq!(static_code(&base), "valid");
    let (_dir, report) = run_csv(
        &base,
        &[
            ("orders", "id,customer\nO1,Acme\n"),
            (
                "parcels",
                "id,order_id,currency,kg,fee\nP1,O1,USD,2.500,10.00\nP2,O1,EUR,3.250,15.00\n",
            ),
        ],
    );
    assert_eq!(report.status, "succeeded", "{:?}", report.diagnostics);
    assert_eq!(
        report.tables["summary"][0]["total_kg"],
        Value::Decimal {
            value: "5.750".into(),
            precision: 38,
            scale: 3,
        }
    );

    // Summing `parcels.fee` (role: amount) still fails statically with GRAIN_VIOLATION
    // because the anchor declares no currency.
    let mut fee_doc = base.clone();
    fee_doc["outputs"][0]["aggregates"][0]["expr"]["field"] = json!("fee");
    assert_eq!(static_code(&fee_doc), "GRAIN_VIOLATION");
}

#[test]
fn allocating_a_quantity_does_not_require_recipient_currency() {
    let doc = json!({
        "format_version": "0.1",
        "name": "allocate tonnes",
        "required_capabilities": ["population", "allocation"],
        "sources": [
            {
                "id": "sites",
                "identity": ["site"],
                "grain": ["site"],
                "projection": {
                    "fields": {
                        "site": {"path": "site", "data_type": {"kind": "string"}},
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "share": {"path": "share", "data_type": {"kind": "int64"}, "role": "quantity"}
                    }
                }
            },
            {
                "id": "quotas",
                "identity": ["region", "period"],
                "grain": ["region", "period"],
                "projection": {
                    "fields": {
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "period": {"path": "period", "data_type": {"kind": "string"}},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "tonnes": {"path": "tonnes", "data_type": {"kind": "decimal", "precision": 12, "scale": 2}, "role": "quantity"},
                        "budget": {"path": "budget", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}, "role": "amount"}
                    }
                }
            }
        ],
        "populations": [
            {
                "id": "site_month",
                "recipients": "sites",
                "period": {"field": "month", "calendar": "month", "values": ["2026-01"]}
            }
        ],
        "relationships": [
            {
                "id": "site_quota",
                "from": "site_month",
                "to": "quotas",
                "from_keys": ["region", "month"],
                "to_keys": ["region", "period"],
                "cardinality": "many_to_one"
            }
        ],
        "outputs": [
            {
                "id": "alloc",
                "anchor": "site_month",
                "columns": [
                    {"name": "site", "expr": {"op": "field", "source": "site_month", "field": "site"}},
                    {"name": "month", "expr": {"op": "field", "source": "site_month", "field": "month"}}
                ],
                "allocations": [
                    {
                        "name": "allocated_tonnes",
                        "quantity": {"source": "quotas", "field": "tonnes"},
                        "partition": ["region", "period"],
                        "via": "site_quota",
                        "weight": {"op": "field", "source": "site_month", "field": "share"},
                        "precision": 12,
                        "scale": 2,
                        "residual": "largest_remainder"
                    }
                ]
            }
        ]
    });

    // `quotas` declares currency, but `tonnes` has role `quantity`, so recipients without currency succeed.
    assert_eq!(static_code(&doc), "valid");
    let (_dir, report) = run_csv(
        &doc,
        &[
            ("sites", "site,region,share\nS1,North,1\nS2,North,3\n"),
            (
                "quotas",
                "region,period,currency,tonnes,budget\nNorth,2026-01,USD,100.00,5000.00\n",
            ),
        ],
    );
    assert_eq!(report.status, "succeeded", "{:?}", report.diagnostics);

    // Allocating `quotas.budget` (role: amount) still requires recipient currency.
    let mut amount_alloc = doc.clone();
    amount_alloc["outputs"][0]["allocations"][0]["quantity"]["field"] = json!("budget");
    assert_eq!(static_code(&amount_alloc), "GRAIN_VIOLATION");
}

#[test]
fn reconciliation_totals_amounts_per_currency_quantities_without_currency_and_omits_identifiers() {
    let doc = freight_doc();
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, content: &str| {
        let path = dir.path().join(format!("{name}.csv"));
        std::fs::write(&path, content).unwrap();
        Binding {
            path,
            adapter: "csv".into(),
            settings: BTreeMap::new(),
        }
    };
    let bindings = BTreeMap::from([
        (
            "invoice".into(),
            write(
                "invoice",
                "id,currency,order_ref,chargeable_kg,amount,rate_code\n\
                 L1,USD,1001,10.500,52.50,R_USD\n\
                 L2,USD,1002,4.500,30.00,R_MISSING\n\
                 L3,EUR,1003,8.000,45.00,R_EUR\n",
            ),
        ),
        (
            "rates".into(),
            write(
                "rates",
                "code,currency,rate\nR_USD,USD,5.000000\nR_EUR,EUR,5.000000\n",
            ),
        ),
    ]);
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Problems,
    };
    let recipe = load(&doc).unwrap();
    let bundle = dir.path().join("bundle");
    let report = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(
        report.status, "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );

    // Manifest currency totals include amounts only (amount, expected, variance),
    // never chargeable_kg (quantity) or order_ref (identifier).
    let usd = &report.manifest["totals"]["by_output"]["review"]["USD"];
    let usd_cols = usd["columns"].as_object().unwrap();
    let mut usd_names: Vec<_> = usd_cols.keys().map(String::as_str).collect();
    usd_names.sort();
    assert_eq!(usd_names, ["amount", "expected", "variance"]);
    assert_eq!(usd_cols["amount"]["population"], "82.50");
    assert_eq!(usd_cols["amount"]["comparable"], "52.50");
    assert_eq!(usd_cols["amount"]["unresolved"], "30.00");
    assert_eq!(usd_cols["expected"]["comparable"], "52.50");
    assert_eq!(usd_cols["expected"]["population"], Json::Null);
    assert_eq!(usd_cols["expected"]["null_rows"], 1);
    assert_eq!(usd["excluded"]["order_ref"]["role"], "identifier");

    let eur_cols = report.manifest["totals"]["by_output"]["review"]["EUR"]["columns"]
        .as_object()
        .unwrap();
    assert_eq!(eur_cols["amount"]["population"], "45.00");
    assert_eq!(eur_cols["variance"]["comparable"], "5.00");
    assert!(!eur_cols.contains_key("chargeable_kg"));
    assert!(!eur_cols.contains_key("order_ref"));

    // Quantities are totalled once across all currencies under manifest.totals.quantities.
    let qty_review = &report.manifest["totals"]["quantities"]["by_output"]["review"];
    assert_eq!(
        qty_review["rows"],
        json!({"population": 3, "resolved": 2, "unresolved": 1})
    );
    let qty_cols = qty_review["columns"].as_object().unwrap();
    assert_eq!(qty_cols.len(), 1);
    assert_eq!(qty_cols["chargeable_kg"]["population"], "23.000");
    assert_eq!(qty_cols["chargeable_kg"]["comparable"], "18.500");
    assert_eq!(qty_cols["chargeable_kg"]["unresolved"], "4.500");
    assert_eq!(qty_cols["chargeable_kg"]["null_rows"], 0);
    assert_eq!(
        report.manifest["totals"]["quantities"]["combined"]["columns"]["chargeable_kg"]["population"],
        "23.000"
    );

    // Bundle _reconciliation table:
    // - amounts carry their currency ("USD", "EUR");
    // - quantities carry null currency;
    // - identifiers are absent.
    let tables = iresiphi::sink::read_bundle(&bundle).unwrap();
    let rows = &tables["_reconciliation"];
    fn str_val<'a>(row: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a str> {
        match &row[key] {
            Value::String { value } | Value::Int64 { value } => Some(value.as_str()),
            Value::Null => None,
            other => panic!("{key}: {other:?}"),
        }
    }
    assert!(
        rows.iter()
            .all(|r| str_val(r, "column") != Some("order_ref")),
        "identifier column must not appear in _reconciliation: {rows:?}"
    );
    let kg_rows: Vec<_> = rows
        .iter()
        .filter(|r| str_val(r, "column") == Some("chargeable_kg"))
        .collect();
    assert_eq!(kg_rows.len(), 2, "review and combined scopes: {kg_rows:?}");
    for kg in kg_rows {
        assert_eq!(
            str_val(kg, "currency"),
            None,
            "quantity must have null currency: {kg:?}"
        );
        assert_eq!(str_val(kg, "population_rows"), Some("3"));
        assert_eq!(str_val(kg, "resolved_rows"), Some("2"));
        assert_eq!(str_val(kg, "unresolved_rows"), Some("1"));
        assert_eq!(str_val(kg, "population_total"), Some("23.000"));
        assert_eq!(str_val(kg, "comparable_total"), Some("18.500"));
        assert_eq!(str_val(kg, "unresolved_total"), Some("4.500"));
    }
    let usd_amount = rows
        .iter()
        .find(|r| {
            str_val(r, "scope") == Some("review")
                && str_val(r, "currency") == Some("USD")
                && str_val(r, "column") == Some("amount")
        })
        .expect("USD amount row");
    assert_eq!(str_val(usd_amount, "population_total"), Some("82.50"));
    assert_eq!(str_val(usd_amount, "comparable_total"), Some("52.50"));
    assert_eq!(str_val(usd_amount, "unresolved_total"), Some("30.00"));
}

#[test]
fn population_output_excludes_identifiers_and_totals_allocated_quantities_without_currency() {
    let doc = json!({
        "format_version": "0.1",
        "name": "allocate tonnes",
        "required_capabilities": ["population", "allocation"],
        "sources": [
            {
                "id": "sites",
                "identity": ["site"],
                "grain": ["site"],
                "projection": {
                    "fields": {
                        "site": {"path": "site", "data_type": {"kind": "string"}},
                        "site_num": {"path": "site_num", "data_type": {"kind": "int64"}, "role": "identifier"},
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "share": {"path": "share", "data_type": {"kind": "int64"}, "role": "quantity"}
                    }
                }
            },
            {
                "id": "quotas",
                "identity": ["region", "period"],
                "grain": ["region", "period"],
                "projection": {
                    "fields": {
                        "region": {"path": "region", "data_type": {"kind": "string"}},
                        "period": {"path": "period", "data_type": {"kind": "string"}},
                        "tonnes": {"path": "tonnes", "data_type": {"kind": "decimal", "precision": 12, "scale": 2}, "role": "quantity"}
                    }
                }
            }
        ],
        "populations": [
            {
                "id": "site_month",
                "recipients": "sites",
                "period": {"field": "month", "calendar": "month", "values": ["2026-01"]}
            }
        ],
        "relationships": [
            {
                "id": "site_quota",
                "from": "site_month",
                "to": "quotas",
                "from_keys": ["region", "month"],
                "to_keys": ["region", "period"],
                "cardinality": "many_to_one"
            }
        ],
        "outputs": [
            {
                "id": "alloc",
                "anchor": "site_month",
                "columns": [
                    {"name": "site", "expr": {"op": "field", "source": "site_month", "field": "site"}},
                    {"name": "site_num", "expr": {"op": "field", "source": "site_month", "field": "site_num"}},
                    {"name": "month", "expr": {"op": "field", "source": "site_month", "field": "month"}}
                ],
                "allocations": [
                    {
                        "name": "allocated_tonnes",
                        "quantity": {"source": "quotas", "field": "tonnes"},
                        "partition": ["region", "period"],
                        "via": "site_quota",
                        "weight": {"op": "field", "source": "site_month", "field": "share"},
                        "precision": 12,
                        "scale": 2,
                        "residual": "largest_remainder"
                    }
                ]
            }
        ]
    });
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, content: &str| {
        let path = dir.path().join(format!("{name}.csv"));
        std::fs::write(&path, content).unwrap();
        Binding {
            path,
            adapter: "csv".into(),
            settings: BTreeMap::new(),
        }
    };
    let bindings = BTreeMap::from([
        (
            "sites".into(),
            write(
                "sites",
                "site,site_num,region,share\nS1,101,North,1\nS2,102,North,3\n",
            ),
        ),
        (
            "quotas".into(),
            write("quotas", "region,period,tonnes\nNorth,2026-01,100.00\n"),
        ),
    ]);
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Problems,
    };
    let bundle = dir.path().join("bundle");
    let report = ExecutionContext::default().run_bundle(
        &load(&doc).unwrap(),
        &bindings,
        &policy,
        &bundle,
        &AtomicBool::new(false),
    );
    assert_eq!(report.status, "succeeded", "{:?}", report.diagnostics);
    // Schema marks identifier non-additive.
    let site_num_schema = report.manifest["schema"]["alloc"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "site_num")
        .unwrap();
    assert_eq!(site_num_schema["additive"], false);
    assert_eq!(site_num_schema["value_role"], "identifier");
    // Identifier is excluded, allocated quantity is in quantities with allocation summary.
    let undeclared = &report.manifest["totals"]["by_output"]["alloc"]["undeclared"];
    assert_eq!(undeclared["excluded"]["site_num"]["role"], "identifier");
    assert!(undeclared["columns"].as_object().unwrap().is_empty());
    let qty_alloc = &report.manifest["totals"]["quantities"]["by_output"]["alloc"]["columns"]["allocated_tonnes"];
    assert_eq!(qty_alloc["population"], "100.00");
    assert_eq!(qty_alloc["allocation"]["source_total"], "100.00");
    assert_eq!(qty_alloc["allocation"]["conserved"], true);

    let tables = iresiphi::sink::read_bundle(&bundle).unwrap();
    let recon = &tables["_reconciliation"];
    assert_eq!(recon.len(), 1);
    assert_eq!(
        recon[0]["column"],
        Value::String {
            value: "allocated_tonnes".into()
        }
    );
    assert_eq!(recon[0]["currency"], Value::Null);
    assert_eq!(
        recon[0]["population_total"],
        Value::String {
            value: "100.00".into()
        }
    );
}
