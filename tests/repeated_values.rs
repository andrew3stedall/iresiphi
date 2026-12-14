//! A value read from an outer level of a JSON file repeats on every row below it, so
//! it may be read there but not added up.
use iresiphi::{
    ExecutionContext, RunReport,
    model::*,
    validation::{explain, output_schema, validate},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

// The invoice total is 100. It has two products and three sales.
const INVOICES: &str = r#"[{"id":"I1","total":"100","products":[
    {"id":"P1","rate":"10","sales":[{"id":"S1","quantity":"1"},{"id":"S2","quantity":"2"}]},
    {"id":"P2","rate":"70","sales":[{"id":"S3","quantity":"1"}]}]}]"#;
const DOCUMENT: &str =
    r#"{"total":"100","lines":[{"id":"1","amount":"60"},{"id":"2","amount":"40"}]}"#;

fn typed(path: &str, kind: &str) -> Json {
    json!({"path":path,"data_type":{"kind":kind}})
}
fn own(source: &str, name: &str) -> Json {
    json!({"op":"field","source":source,"field":name})
}
fn times(left: Json, right: Json) -> Json {
    json!({"op":"multiply","left":left,"right":right})
}
fn measure(name: &str, function: &str, expr: Json) -> Json {
    json!({"name":name,"function":function,"expr":expr})
}
/// The sales, with the invoice's and the product's fields repeated on each.
fn sales() -> Json {
    json!({"id":"sales","identity":["sale"],"grain":["sale"],"projection":{
        "array":"",
        "each":[
            {"path":"/products","inherit":["invoice","total"]},
            {"path":"/sales","inherit":["product","rate"]}],
        "fields":{
            "invoice":typed("/id","string"),"total":typed("/total","decimal"),
            "product":typed("/id","string"),"rate":typed("/rate","decimal"),
            "sale":typed("/id","string"),"quantity":typed("/quantity","decimal")}}})
}
fn invoices() -> Json {
    json!({"id":"invoices","identity":["invoice"],"grain":["invoice"],"projection":{
        "array":"",
        "fields":{"invoice":typed("/id","string"),"total":typed("/total","decimal")}}})
}
/// `measures` of `anchor` for each of its `key`.
fn grouped(id: &str, anchor: &str, key: &str, measures: Vec<Json>) -> Json {
    json!({"id":id,"anchor":anchor,"group_by":[key],
        "columns":[{"name":key,"expr":own(anchor, key)}],"aggregates":measures})
}
fn recipe(sources: &[Json], relationships: &[Json], outputs: &[Json]) -> Recipe {
    let document = json!({"format_version":"0.1","name":"repeated","sources":sources,
        "relationships":relationships,"outputs":outputs});
    serde_json::from_value(document).unwrap()
}
fn by_invoice(measures: Vec<Json>) -> Recipe {
    recipe(
        &[sales()],
        &[],
        &[grouped("by_invoice", "sales", "invoice", measures)],
    )
}
/// An output of one `column` for each invoice, read from the sales in it.
fn over_sales(column: Json) -> Recipe {
    let joined = json!({"id":"invoice_sales","from":"invoices","to":"sales",
        "from_keys":["invoice"],"to_keys":["invoice"],"cardinality":"one_to_many"});
    let output = json!({"id":"review","anchor":"invoices",
        "columns":[{"name":"value","expr":column}]});
    recipe(&[invoices(), sales()], &[joined], &[output])
}
fn refusal(recipe: &Recipe) -> Error {
    let report = validate(recipe);
    let error = report.checks.into_iter().find_map(|check| check.diagnostic);
    error.expect("the recipe is refused").completed()
}
/// Refused before any file is read, with a message that names `field`.
fn assert_refused(recipe: &Recipe, field: &str) {
    let error = refusal(recipe);
    assert_eq!(error.code, "GRAIN_VIOLATION");
    assert!(error.message.contains(field), "{}", error.message);
    let remedy = error.remediation.unwrap();
    assert!(
        remedy.contains("one row per record of that level"),
        "{remedy}"
    );
}
fn run(recipe: &Recipe, content: &str) -> RunReport {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data.json");
    std::fs::write(&path, content).unwrap();
    let bindings: Bindings = recipe
        .sources
        .iter()
        .map(|source| {
            let binding = Binding {
                path: path.clone().into(),
                adapter: Adapter::Json,
                settings: BTreeMap::new(),
            };
            (source.id.clone(), binding)
        })
        .collect();
    let policy: Policy = serde_json::from_value(
        json!({"allowed_read_roots":[root.path()],"allowed_output_roots":[]}),
    )
    .unwrap();
    let report =
        ExecutionContext::default().run(recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    report
}
fn value(report: &RunReport, output: &str, column: &str) -> String {
    let row = report.tables[output].iter().next().unwrap();
    match &row[column] {
        Value::String { value } | Value::Decimal { value } | Value::Int64 { value } => {
            value.to_string()
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_group_cannot_sum_a_value_from_an_outer_level() {
    for field in ["total", "rate"] {
        let summed = by_invoice(vec![measure("summed", "sum", own("sales", field))]);
        assert_refused(&summed, &format!("sales.{field}"));
    }
}

#[test]
fn a_group_cannot_sum_a_value_from_the_document_header() {
    let mut total = typed("/total", "decimal");
    total["header"] = json!(true);
    let lines = json!({"id":"lines","identity":["id"],"grain":["id"],"projection":{"array":"/lines",
        "fields":{"id":typed("/id","string"),"amount":typed("/amount","decimal"),"total":total}}});
    let of = |field: &str| {
        let everything = json!({"op":"literal","value":{"kind":"string","value":"all"}});
        let output = json!({"id":"o","anchor":"lines","group_by":["k"],
            "columns":[{"name":"k","expr":everything}],
            "aggregates":[measure("summed", "sum", own("lines", field))]});
        recipe(std::slice::from_ref(&lines), &[], &[output])
    };
    assert_refused(&of("total"), "lines.total");
    assert_eq!(value(&run(&of("amount"), DOCUMENT), "o", "summed"), "100");
}

#[test]
fn a_total_of_detail_records_cannot_sum_a_value_from_an_outer_level() {
    let reduce = |input: Json| {
        let mut sum = json!({"op":"aggregate","relationship":"invoice_sales","function":"sum"});
        sum.as_object_mut()
            .unwrap()
            .extend(input.as_object().unwrap().clone());
        over_sales(sum)
    };
    assert_refused(&reduce(json!({"field":"total"})), "sales.total");
    assert_refused(
        &reduce(json!({"expr":own("sales", "total")})),
        "sales.total",
    );
    // Each sale owns its quantity, and so what it costs at the product's rate.
    let cost = reduce(json!({"expr":times(own("sales", "quantity"), own("sales", "rate"))}));
    assert_eq!(value(&run(&cost, INVOICES), "review", "value"), "100");
}

#[test]
fn a_value_the_row_owns_can_be_scaled_by_a_repeated_one_and_summed() {
    let cost = times(own("sales", "quantity"), own("sales", "rate"));
    let summed = by_invoice(vec![measure("cost", "sum", cost)]);
    assert_eq!(value(&run(&summed, INVOICES), "by_invoice", "cost"), "100");
    // Adding the repeated value to an owned one repeats it all the same.
    let added = json!({"op":"add","left":own("sales", "quantity"),"right":own("sales", "total")});
    assert_refused(
        &by_invoice(vec![measure("added", "sum", added)]),
        "sales.total",
    );
}

#[test]
fn the_extremes_and_counts_of_a_repeated_value_are_unchanged() {
    let report = run(
        &by_invoice(vec![
            measure("least", "min", own("sales", "rate")),
            measure("most", "max", own("sales", "rate")),
            measure("filled", "count_non_null", own("sales", "rate")),
        ]),
        INVOICES,
    );
    assert_eq!(value(&report, "by_invoice", "least"), "10");
    assert_eq!(value(&report, "by_invoice", "most"), "70");
    assert_eq!(value(&report, "by_invoice", "filled"), "3");
}

#[test]
fn a_repeated_value_stays_repeated_in_a_later_output() {
    let lines = json!({"id":"lines","anchor":"sales","columns":[
        {"name":"invoice","expr":own("sales", "invoice")},
        {"name":"renamed","expr":own("sales", "total")}]});
    let sum = grouped(
        "summed",
        "lines",
        "invoice",
        vec![measure("t", "sum", own("lines", "renamed"))],
    );
    assert_refused(&recipe(&[sales()], &[], &[lines, sum]), "lines.renamed");

    // As a group key, and as the largest of a group.
    let mut by_product = grouped(
        "by_product",
        "sales",
        "product",
        vec![measure("largest", "max", own("sales", "total"))],
    );
    by_product["group_by"] = json!(["product", "invoice", "key"]);
    by_product["columns"].as_array_mut().unwrap().extend([
        json!({"name":"invoice","expr":own("sales", "invoice")}),
        json!({"name":"key","expr":own("sales", "total")}),
    ]);
    for field in ["largest", "key"] {
        let again = grouped(
            "again",
            "by_product",
            "invoice",
            vec![measure("t", "sum", own("by_product", field))],
        );
        let recipe = recipe(&[sales()], &[], &[by_product.clone(), again]);
        assert_refused(&recipe, &format!("by_product.{field}"));
    }
}

#[test]
fn the_schema_and_the_explanation_say_which_values_repeat() {
    let columns: Vec<_> = ["total", "rate", "quantity"]
        .map(|name| json!({"name":name,"expr":own("sales", name)}))
        .into();
    let recipe = recipe(
        &[sales()],
        &[],
        &[json!({"id":"lines","anchor":"sales","columns":columns})],
    );
    let schema = &output_schema(&recipe)["lines"]["columns"];
    let explained = explain(&recipe);
    for (index, (name, ownership)) in [
        ("total", "repeated"),
        ("rate", "repeated"),
        ("quantity", "owned"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(schema[index]["ownership"], ownership);
        let node = explained["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("output:lines/column:{name}"))
            .unwrap();
        assert_eq!(node["measure_origins"][0]["transition"], ownership);
    }
}

#[test]
fn a_repeated_value_of_a_recipient_is_left_out_of_the_population_totals() {
    let recipe: Recipe = serde_json::from_value(json!({
        "format_version":"0.1","name":"repeated","required_capabilities":["population"],
        "sources":[sales(), {"id":"months","identity":["month"],"grain":["month"],
            "projection":{"fields":{"month":typed("month","string")}}}],
        "populations":[{"id":"sale_month","recipients":"sales",
            "period":{"field":"month","calendar":"month","from":{"source":"months","field":"month"}}}],
        "outputs":[{"id":"members","anchor":"sale_month","columns":[
            {"name":"total","expr":own("sale_month", "total")},
            {"name":"quantity","expr":own("sale_month", "quantity")}]}]}))
    .unwrap();
    assert!(validate(&recipe).valid);
    let columns = &output_schema(&recipe)["members"]["columns"];
    assert_eq!(columns[0]["additive"], false);
    assert_eq!(columns[1]["additive"], true);
}
