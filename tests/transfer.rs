//! Planning tests for key transfers (`transfers: "keys"`) to remote database targets
//! (PostgreSQL) without opening any database.
use iresiphi::model::*;
use iresiphi::validation::explain_bound;
use serde_json::{Value as Json, json};

fn column(path: &str, kind: &str) -> Json {
    json!({"path": path, "data_type": {"kind": kind}})
}
fn field(name: &str) -> Json {
    json!({"op": "field", "source": "orders", "field": name})
}
fn literal(kind: &str, value: &str) -> Json {
    json!({"op": "literal", "value": {"kind": kind, "value": value}})
}
fn op(name: &str, left: Json, right: Json) -> Json {
    json!({"op": name, "left": left, "right": right})
}
fn named(name: &str, expr: Json) -> Json {
    json!({"name": name, "expr": expr})
}

fn recipe_doc() -> Json {
    json!({
        "format_version": "0.1", "name": "open orders",
        "sources": [
            {"id": "orders", "identity": ["order_no"], "grain": ["order_no"], "projection": {"fields": {
                "order_no": column("order_no", "int64"),
                "cust": {"path": "cust", "data_type": {"kind": "string"}, "nullable": true},
                "booked": {"path": "booked", "data_type": {"kind": "date"}, "nullable": true},
                "net": column("net", "decimal"),
                "open": column("open", "boolean"),
            }}},
            {"id": "customers", "identity": ["CustNo"], "grain": ["CustNo"], "projection": {"fields": {
                "CustNo": column("CustNo", "string"),
                "SalesArea": column("SalesArea", "string"),
            }}}
        ],
        "relationships": [{
            "id": "order_customer", "from": "orders", "to": "customers",
            "from_keys": ["cust"], "to_keys": ["CustNo"], "cardinality": "many_to_one"
        }],
        "outputs": [{
            "id": "open_orders", "anchor": "orders",
            "eligibility": op("and", field("open"), op("less_equal", literal("date", "2026-01-01"), field("booked"))),
            "columns": [
                named("order_no", field("order_no")),
                named("net", field("net")),
                named("area", json!({"op": "field", "source": "customers", "field": "SalesArea", "path": ["order_customer"]})),
            ]
        }]
    })
}

fn bindings_pg_target() -> Bindings {
    let mut bindings = Bindings::new();
    bindings.insert(
        "orders".into(),
        Binding {
            path: "/data/orders.csv".into(),
            adapter: Adapter::Csv,
            settings: Default::default(),
        },
    );
    bindings.insert(
        "customers".into(),
        Binding {
            path: "postgresql://db.example.com:5432/analytics".into(),
            adapter: Adapter::Postgres,
            settings: serde_json::from_value(json!({"table": "customers"})).unwrap(),
        },
    );
    bindings
}

fn policy(placement: Placement, transfers: Transfers) -> Policy {
    Policy {
        allowed_read_roots: vec!["/data".into()],
        allowed_output_roots: vec!["/data".into()],
        allowed_database_targets: vec!["db.example.com:5432".into()],
        placement,
        transfers,
        ..Policy::default()
    }
}

fn decision(explanation: &Json) -> Json {
    explanation["bound"]["placement"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["operation"] == "relationship:order_customer/target")
        .unwrap()
        .clone()
}

#[test]
fn explain_lists_postgres_transfer_without_opening_a_source() {
    let recipe: Recipe = serde_json::from_value(recipe_doc()).unwrap();
    let bindings = bindings_pg_target();

    let explained = explain_bound(
        &recipe,
        &bindings,
        &policy(Placement::PreferSource, Transfers::Keys),
    );
    assert_eq!(explained["bound"]["feasible"], true);
    let d = decision(&explained);
    assert_eq!(d["placement"], "source");
    assert_eq!(d["reduction"], "transferred_keys");
    assert_eq!(d["transfer"], "relationship:order_customer/keys");
    assert_eq!(explained["bound"]["transfers"].as_array().unwrap().len(), 1);
    assert_eq!(
        explained["bound"]["transfers"][0]["transfer"],
        "relationship:order_customer/keys"
    );

    // Without permission nothing is transferred and explain says why.
    let none = explain_bound(
        &recipe,
        &bindings,
        &policy(Placement::PreferSource, Transfers::None),
    );
    assert_eq!(none["bound"]["feasible"], true);
    assert_eq!(decision(&none)["placement"], "local");
    assert!(
        decision(&none)["reason"]
            .as_str()
            .unwrap()
            .contains("transfers: keys")
    );
    assert!(none["bound"]["transfers"].as_array().unwrap().is_empty());

    // Local placement transfers nothing even when permitted.
    let local = explain_bound(
        &recipe,
        &bindings,
        &policy(Placement::Local, Transfers::Keys),
    );
    assert_eq!(decision(&local)["placement"], "local");
    assert!(local["bound"]["transfers"].as_array().unwrap().is_empty());
}

#[test]
fn target_with_another_use_or_calculated_key_is_never_transferred() {
    let mut doc = recipe_doc();
    doc["relationships"][0]["from_keys"] = json!([{"op": "trim", "expr": field("cust")}]);
    let recipe: Recipe = serde_json::from_value(doc).unwrap();
    let bindings = bindings_pg_target();

    let prefer = explain_bound(
        &recipe,
        &bindings,
        &policy(Placement::PreferSource, Transfers::Keys),
    );
    assert_eq!(prefer["bound"]["feasible"], true);
    assert_eq!(decision(&prefer)["placement"], "local");

    let require = explain_bound(
        &recipe,
        &bindings,
        &policy(Placement::RequireSource, Transfers::Keys),
    );
    assert_eq!(require["bound"]["feasible"], false);
    assert_eq!(
        require["bound"]["diagnostic"]["code"],
        "PLACEMENT_INFEASIBLE"
    );
}

#[test]
fn transfers_are_policy_and_never_change_the_recipe() {
    let policy: Policy = serde_json::from_value(json!({
        "allowed_read_roots": ["/data"], "allowed_output_roots": []
    }))
    .unwrap();
    assert_eq!(policy.transfers, Transfers::None);
    let policy: Policy = serde_json::from_value(json!({
        "allowed_read_roots": ["/data"], "allowed_output_roots": [], "transfers": "keys"
    }))
    .unwrap();
    assert_eq!(policy.transfers, Transfers::Keys);
    assert!(
        serde_json::from_value::<Policy>(json!({
            "allowed_read_roots": ["/data"], "allowed_output_roots": [], "transfers": "rows"
        }))
        .is_err()
    );
}
