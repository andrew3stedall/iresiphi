//! Invoice review from files to results: lookups, details, grouping and validation.
#[path = "support/invoice.rs"]
mod invoice;
#[path = "support/workbook.rs"]
mod workbook_support;
use invoice::text;
use iresiphi::{ExecutionContext, model::*};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

fn fixture(root: &std::path::Path) -> (Recipe, Bindings, Policy) {
    let (mut recipe, bindings, policy) = invoice::fixture(root);
    // Lookup dependencies determine execution order.
    recipe.relationships.reverse();
    (recipe, bindings, policy)
}

#[test]
fn two_supplier_review_preserves_unresolved_lines_and_component_fanout() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let rows: Vec<_> = report.tables.values().flatten().collect();
    assert_eq!(rows.len(), 3);
    let a = rows
        .iter()
        .find(|r| text(&r["supplier"]) == "A" && text(&r["id"]) == "1")
        .unwrap();
    assert_eq!(text(&a["billed"]), "110");
    assert_eq!(text(&a["expected"]), "100.00");
    assert_eq!(text(&a["variance"]), "10.00");
    let b = rows.iter().find(|r| text(&r["supplier"]) == "B").unwrap();
    assert_eq!(text(&b["expected"]), "45.00");
    assert_eq!(text(&b["variance"]), "5.00");
    let unknown = rows
        .iter()
        .find(|r| text(&r["supplier"]) == "A" && text(&r["id"]) == "2")
        .unwrap();
    assert_eq!(unknown["expected"], Value::Null);
    assert_eq!(unknown["variance"], Value::Null);
    assert_eq!(text(&unknown["billed"]), "20");
    assert_eq!(report.evidence.len(), 3);
    let full: i64 = rows
        .iter()
        .map(|r| text(&r["billed"]).parse::<i64>().unwrap())
        .sum();
    assert_eq!(full, 180);
    let comparable: Vec<_> = rows
        .iter()
        .filter(|r| r["expected"] != Value::Null)
        .collect();
    for (column, expected) in [("billed", 160), ("expected", 14500), ("variance", 1500)] {
        let sum: i64 = comparable
            .iter()
            .map(|r| text(&r[column]).replace('.', "").parse::<i64>().unwrap())
            .sum();
        assert_eq!(sum, expected);
    }
}
#[test]
fn currency_safe_grouping_retains_owned_totals_and_filters_after_sum() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, bindings, policy) = fixture(root.path());
    let out = &mut recipe.outputs[0];
    out.columns.push(Column {
        name: "currency".into(),
        expr: Expr::Field {
            source: "a".into(),
            field: "currency".into(),
            path: vec![],
        },
    });
    out.group_by = vec!["currency".into()];
    out.aggregates = vec![GroupAggregate {
        order_statistic: None,
        name: "total".into(),
        function: AggregateFunction::Sum,
        expr: Expr::Field {
            source: "a".into(),
            field: "billed".into(),
            path: vec![],
        },
        filter: None,
        context: false,
        per_line: false,
        hidden: false,
    }];
    out.filter = Some(Expr::Less {
        left: Box::new(Expr::Literal {
            value: Value::Decimal {
                value: "120.00".into(),
            },
        }),
        right: Box::new(Expr::Field {
            source: "a_review".into(),
            field: "total".into(),
            path: vec![],
        }),
    });
    assert!(
        iresiphi::validate(&recipe).valid,
        "{:?}",
        iresiphi::validate(&recipe)
    );
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.tables["a_review"].len(), 1);
    assert_eq!(text(&report.tables["a_review"][0]["total"]), "130");
}
#[test]
fn summing_broadcast_rates_is_rejected_while_grouping_without_currency_is_allowed() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, _, _) = fixture(root.path());
    recipe.outputs[0].aggregates = vec![GroupAggregate {
        order_statistic: None,
        name: "wrong".into(),
        function: AggregateFunction::Sum,
        expr: Expr::Field {
            source: "rates".into(),
            field: "rate".into(),
            path: vec!["a_rate".into()],
        },
        filter: None,
        context: false,
        per_line: false,
        hidden: false,
    }];
    assert!(!iresiphi::validate(&recipe).valid);
    recipe.outputs[0].aggregates[0].expr = Expr::Field {
        source: "a".into(),
        field: "billed".into(),
        path: vec![],
    };
    assert!(iresiphi::validate(&recipe).valid);
}
#[test]
fn independent_details_have_separate_aggregates_with_empty_and_null_semantics() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, mut bindings, policy) = fixture(root.path());
    let mut other = recipe
        .sources
        .iter()
        .find(|s| s.id == "components")
        .unwrap()
        .clone();
    other.id = "other_components".into();
    other.projection.fields.get_mut("amount").unwrap().nullable = true;
    recipe.sources.push(other);
    std::fs::write(
        root.path().join("other.csv"),
        "id,supplier,invoice,line,amount\no1,A,A1,1,\\N\no2,A,A1,1,\\N\n",
    )
    .unwrap();
    bindings.insert(
        "other_components".into(),
        Binding {
            path: root.path().join("other.csv").into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        },
    );
    recipe.relationships.push(Relationship {
        id: "other_detail".into(),
        from: "a".into(),
        to: "other_components".into(),
        from_keys: vec!["supplier".into(), "invoice".into(), "id".into()],
        to_keys: vec!["supplier".into(), "invoice".into(), "line".into()],
        cardinality: Cardinality::OneToMany,
        validity: None,
        strict: false,
        period: None,
        range_keys: vec![],
    });
    for (name, relationship, function, field) in [
        ("components_sum", "a_components", "sum", Some("amount")),
        ("components_count", "a_components", "count_records", None),
        ("other_sum", "other_detail", "sum", Some("amount")),
        (
            "other_nonnull",
            "other_detail",
            "count_non_null",
            Some("amount"),
        ),
        ("other_count", "other_detail", "count_records", None),
    ] {
        recipe.outputs[0].columns.push(Column {
            name: name.into(),
            expr: Expr::Aggregate {
                order_statistic: None,
                expr: None,
                relationship: relationship.into(),
                function: AggregateFunction::named(function).unwrap(),
                field: field.map(str::to_owned),
                filter: None,
            },
        });
    }
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let populated = &report.tables["a_review"][0];
    assert_eq!(text(&populated["components_sum"]), "6");
    assert_eq!(text(&populated["components_count"]), "3");
    assert_eq!(populated["other_sum"], Value::Null);
    assert_eq!(text(&populated["other_nonnull"]), "0");
    assert_eq!(text(&populated["other_count"]), "2");
    assert_eq!(text(&populated["billed"]), "110");
    let empty = &report.tables["a_review"][1];
    assert_eq!(empty["components_sum"], Value::Null);
    assert_eq!(text(&empty["components_count"]), "0");
    assert_eq!(empty["other_sum"], Value::Null);
}
