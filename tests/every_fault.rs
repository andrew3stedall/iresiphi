//! A recipe with several mistakes is refused with all of them at once, and what only
//! follows from one of them is not listed.
use iresiphi::{
    model::*,
    validation::{CheckStatus, validate},
};
use serde_json::{Value as Json, json};

fn field(source: &str, name: &str) -> Json {
    json!({"op":"field","source":source,"field":name})
}
fn looked_up(name: &str) -> Json {
    json!({"op":"field","source":"rates","field":name,"path":["rate"]})
}
fn text(value: &str) -> Json {
    json!({"op":"literal","value":{"kind":"string","value":value}})
}
fn add(left: Json, right: Json) -> Json {
    json!({"op":"add","left":left,"right":right})
}
fn source(id: &str, fields: &[(&str, &str)]) -> Json {
    let fields: serde_json::Map<_, _> = fields
        .iter()
        .map(|(name, kind)| {
            let field = json!({"path":name,"data_type":{"kind":kind}});
            ((*name).to_owned(), field)
        })
        .collect();
    let key = fields.keys().next().unwrap().clone();
    json!({"id":id,"identity":[key],"grain":[key],"projection":{"fields":fields}})
}

/// Lines that look up a rate, and the groups of those lines.
fn document() -> Json {
    let fields = [
        ("id", "string"),
        ("quantity", "decimal"),
        ("sold", "date"),
        ("supplier", "string"),
    ];
    let rates = [("a", "string"), ("rate", "decimal"), ("region", "string")];
    json!({
        "format_version":"0.1",
        "name":"faults",
        "sources":[source("lines", &fields), source("rates", &rates)],
        "relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":["supplier"],"to_keys":["a"],"cardinality":"many_to_one"}],
        "features":[{"id":"charge","expr":{"op":"multiply","left":field("lines","quantity"),"right":looked_up("rate")}}],
        "outputs":[
            {"id":"review","anchor":"lines","columns":[
                {"name":"id","expr":field("lines","id")},
                {"name":"charge","expr":{"op":"feature","id":"charge"}},
                {"name":"region","expr":looked_up("region")},
            ]},
            {"id":"regions","anchor":"review","group_by":["region"],
             "columns":[{"name":"region","expr":field("review","region")}],
             "aggregates":[
                {"name":"total","function":"sum","expr":field("review","charge")},
                {"name":"lines","function":"count_records","expr":field("review","id")},
             ],
             "computed":[{"name":"double","expr":add(field("regions","total"),field("regions","total"))}]},
        ]
    })
}

/// `document` with each pointer's value replaced, in order.
fn with(mut document: Json, changes: &[(&str, Json)]) -> Json {
    for (pointer, value) in changes {
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        match document.pointer_mut(parent).expect(parent) {
            Json::Array(items) if key == "-" => items.push(value.clone()),
            Json::Array(items) => items[key.parse::<usize>().unwrap()] = value.clone(),
            parent => parent[key] = value.clone(),
        }
    }
    document
}

/// The code, subject and message of each fault, in the order they are listed.
fn faults(document: &Json) -> Vec<String> {
    let first = Recipe::from_json(&document.to_string()).expect_err("it has a fault");
    let mut first = first.completed();
    let others = std::mem::take(&mut first.others);
    std::iter::once(first)
        .chain(others)
        .map(|fault| {
            assert!(fault.others.is_empty(), "only the first lists others");
            assert!(fault.remediation.is_some() && fault.check.is_some());
            let subject = fault.subject.map_or(String::new(), |s| format!(" {s}"));
            format!("{}{subject}: {}", fault.code, fault.message)
        })
        .collect()
}
fn assert_faults(changes: &[(&str, Json)], expected: &[&str]) {
    assert_eq!(faults(&with(document(), changes)), expected);
}

#[test]
fn independent_mistakes_are_all_listed() {
    assert!(Recipe::from_json(&document().to_string()).is_ok());
    assert_faults(
        &[
            ("/sources/0/grain", json!(["nope"])),
            ("/relationships/0/from_keys", json!(["quantity"])),
            ("/features/0/expr/right", text("x")),
            ("/outputs/1/computed/0/expr/left", field("regions", "nope")),
        ],
        &[
            "MISSING_REFERENCE source:lines: field lines.nope",
            "TYPE_MISMATCH relationship:rate: relationship keys require equal types",
            "TYPE_MISMATCH feature:charge: arithmetic requires same numeric domains",
            "GRAIN_VIOLATION output:regions/computed:double: nope is not a group key or measure of grouped output regions",
        ],
    );
    // Two in one expression.
    assert_faults(
        &[(
            "/features/0/expr",
            add(field("lines", "amount"), field("lines", "price")),
        )],
        &[
            "MISSING_REFERENCE feature:charge: field lines.amount",
            "MISSING_REFERENCE feature:charge: field lines.price",
        ],
    );
}

#[test]
fn what_follows_from_a_mistake_is_not_listed() {
    // A column, a measure and a computed column rely on the feature.
    assert_faults(
        &[("/features/0/expr/right", text("x"))],
        &["TYPE_MISMATCH feature:charge: arithmetic requires same numeric domains"],
    );
    // The output that reads `review` relies on its anchor.
    assert_faults(
        &[("/outputs/0/anchor", json!("line"))],
        &["MISSING_REFERENCE output:review: source line"],
    );
    // A wrong source has neither the field nor a path to it.
    assert_faults(
        &[("/outputs/0/columns/0/expr/source", json!("rates"))],
        &["MISSING_REFERENCE output:review/column:id: field rates.id"],
    );
    // A filter reads the column.
    let region = json!({"op":"equal","left":field("review","region"),"right":text("north")});
    assert_faults(
        &[
            ("/outputs/0/columns/2/expr", field("rates", "region")),
            ("/outputs/0/filter", region),
        ],
        &["INVALID_PATH output:review/column:region: nonlocal field requires named path"],
    );
}

#[test]
fn a_name_that_is_not_declared_is_listed_once_with_its_places() {
    let column = |n: usize| json!({"name":format!("c{n}"),"expr":field("lines", "qty")});
    let columns: Vec<_> = (0..8)
        .map(|n| ("/outputs/0/columns/-", column(n)))
        .collect();
    assert_faults(
        &columns[..2],
        &[
            "MISSING_REFERENCE output:review/column:c0: field lines.qty; also at output:review/column:c1",
        ],
    );
    let found = faults(&with(document(), &columns));
    assert_eq!(found.len(), 1);
    assert!(
        found[0].ends_with("output:review/column:c5 and 2 more"),
        "{found:?}"
    );
    // So is a feature that does not fit where it is used.
    let again = json!({"name":"again","expr":{"op":"feature","id":"charge"}});
    assert_faults(
        &[
            ("/features/0/expr/right", field("rates", "rate")),
            ("/outputs/0/columns/-", again),
        ],
        &[
            "INVALID_PATH output:review/column:charge: nonlocal field requires named path; also at output:review/column:again",
        ],
    );
}

#[test]
fn a_cycle_is_listed_once() {
    assert_faults(
        &[
            (
                "/features/0/expr",
                add(json!({"op":"feature","id":"b"}), text("x")),
            ),
            (
                "/features/-",
                json!({"id":"b","expr":{"op":"feature","id":"charge"}}),
            ),
            ("/outputs/1/group_by", json!(["area"])),
        ],
        &[
            "CYCLIC_DEPENDENCY feature:charge: charge",
            "MISSING_REFERENCE output:regions: group column area",
        ],
    );
    assert_faults(
        &[
            ("/outputs/0/anchor", json!("regions")),
            ("/relationships/0/to_keys", json!(["b"])),
        ],
        &[
            "DEPENDENCY_CYCLE output:review: outputs summarise each other in a cycle: review reads regions reads review",
            "MISSING_REFERENCE relationship:rate: field rates.b",
        ],
    );
}

#[test]
fn parts_that_cannot_be_read_do_not_hide_the_rest() {
    assert_faults(
        &[
            (
                "/sources/0/projection/fields/quantity/data_type",
                json!("decimal"),
            ),
            ("/outputs/0/columns/0/expr", json!({"op":"rank"})),
            ("/outputs/1/aggregates/0/function", json!("average")),
            ("/outputs/1/computed/0/expr/right", json!(2)),
            ("/outputs/1/group_by", json!(["area"])),
        ],
        &[
            "UNSUPPORTED_OPERATION: operation rank at /outputs/0/columns/0/expr is deferred in format 0.1",
            "UNSUPPORTED_OPERATION: aggregate function average at /outputs/1/aggregates/0 is not supported in format 0.1; use one of count_records, count_non_null, count_distinct, sum, min, max, median, percentile; write an average as a sum divided by count_non_null, with the scale it keeps",
            "INVALID_RECIPE: sources[\"lines\"].projection.fields[\"quantity\"].data_type: expected a data type, found the string \"decimal\"",
            "INVALID_RECIPE: outputs[\"regions\"].computed[\"double\"].expr.right: expected an expression, found the number 2",
            "MISSING_REFERENCE output:regions: group column area",
        ],
    );
    // What relies on the relationship is left out, and only that.
    assert_faults(
        &[
            ("/relationships/0/cardinality", json!("n:1")),
            ("/outputs/0/columns/0/expr/field", json!("number")),
        ],
        &[
            "INVALID_RECIPE: relationships[\"rate\"]: unknown variant `n:1`, expected one of `one_to_one`, `many_to_one`, `one_to_many`",
            "MISSING_REFERENCE output:review/column:id: field lines.number",
        ],
    );
    // The operands of date arithmetic are found too.
    let moved = json!({"op":"add_days","expr":field("lines","sold"),"days":7});
    assert_faults(
        &[("/outputs/0/columns/0/expr", moved)],
        &[
            "INVALID_RECIPE: outputs[\"review\"].columns[\"id\"].expr.days: expected an expression, found the number 7",
        ],
    );
    // Without the name of a declaration, what refers to it cannot be told apart.
    let unnamed = json!({"expr":field("lines", "quantity")});
    assert_faults(
        &[
            ("/features/0", unnamed),
            ("/outputs/1/group_by", json!(["area"])),
        ],
        &["INVALID_RECIPE: features[0]: missing field `id`"],
    );
}

#[test]
fn another_version_is_the_only_fault_listed() {
    assert_faults(
        &[("/format_version", json!("0.2")), ("/outputs", json!(1))],
        &[
            "UNSUPPORTED_VERSION: format_version \"0.2\" is not accepted; this build reads exactly \"0.1\"",
        ],
    );
}

#[test]
fn a_report_has_the_faults_of_each_check_and_says_what_was_left_out() {
    let mut recipe = Recipe::from_json(&document().to_string()).unwrap();
    recipe.sources[0].identity = vec!["nope".into()];
    recipe.sources[0].grain = vec!["none".into()];
    recipe.features[0].expr = serde_json::from_value(text("x")).unwrap();
    recipe.outputs[0].columns[0].expr =
        serde_json::from_value(add(field("lines", "id"), text("x"))).unwrap();
    let report = validate(&recipe);
    assert!(!report.valid);
    let check = |id: &str| report.checks.iter().find(|c| c.id == id).unwrap();
    let listed = |id: &str| {
        let first = check(id).diagnostic.as_ref().unwrap();
        1 + first.others.len()
    };
    assert_eq!(check("format").status, CheckStatus::Passed);
    assert_eq!(check("sources").status, CheckStatus::Failed);
    assert_eq!(listed("sources"), 2);
    assert_eq!(check("relationships").status, CheckStatus::Passed);
    assert_eq!(check("expressions").status, CheckStatus::Failed);
    // The sum of the text that `charge` now is, and the sum in `id`.
    assert_eq!(listed("expressions"), 2);
    // The columns with a fault were not followed, so this check is not complete.
    let outputs = check("outputs");
    assert_eq!(outputs.status, CheckStatus::NotRun);
    assert!(outputs.coverage.starts_with("incomplete"), "{outputs:?}");
    let all = report.error().unwrap();
    assert_eq!(1 + all.others.len(), 4);
}

#[test]
fn populations_and_allocations_are_checked_with_the_rest() {
    let example = include_str!("../examples/customer_month.iresiphi");
    let example: Json = serde_json::from_str(example).unwrap();
    let wrong = with(
        example.clone(),
        &[
            ("/required_capabilities", json!(["population"])),
            ("/relationships/1/to_keys/0", json!("Area")),
            ("/outputs/0/allocations/0/quantity/field", json!("Period")),
            ("/outputs/0/allocations/0/scale", json!(39)),
        ],
    );
    assert_eq!(
        faults(&wrong),
        [
            "UNDECLARED_CAPABILITY required_capabilities: the recipe declares allocations; add \"allocation\" to required_capabilities",
            "MISSING_REFERENCE relationship:region_target: field targets.Area",
            "TYPE_MISMATCH output:customer_targets/allocation:allocated_target: allocation allocated_target quantity targets.Period must be a decimal",
            "INVALID_TYPE output:customer_targets/allocation:allocated_target: decimal scale must be at most 38",
        ]
    );
    // Members have the fields of their recipients, so one that is missing is listed once.
    let mut wrong = example;
    let recipients = wrong["sources"].as_array_mut().unwrap();
    let customers = recipients.iter_mut().find(|s| s["id"] == "customers");
    let fields = &mut customers.unwrap()["projection"]["fields"];
    fields.as_object_mut().unwrap().remove("CustNo").unwrap();
    assert_eq!(
        faults(&wrong),
        ["MISSING_REFERENCE source:customers: field customers.CustNo"]
    );
}
