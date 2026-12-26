//! A recipe is drawn as one page: how its files become outputs, and which field matches
//! which, at which level of a nested file.
use iresiphi::{
    Counts, ExecutionContext, RunReport, draw,
    model::*,
    validation::{explain, validate},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

const INVOICES: &str = r#"[{"id":"I1","on":"2026-01-05","products":[
    {"id":"P1","stores":[{"id":"S1","total":"3"},{"id":"S2","total":"4"}]},
    {"id":"P9","stores":[{"id":"S1","total":"5"}]}]}]"#;

fn typed(path: &str, kind: &str) -> Json {
    json!({"path":path,"data_type":{"kind":kind}})
}
fn through(relationship: &str, source: &str, name: &str) -> Json {
    json!({"op":"field","source":source,"field":name,"path":[relationship]})
}
fn table(id: &str, key: &str, value: &str) -> Json {
    json!({"id":id,"identity":[key],"grain":[key],"projection":{"fields":{
        key:typed(&format!("/{key}"), "string"),
        value:typed(&format!("/{value}"), "string")}}})
}
fn lookup(id: &str, to: &str, key: &str) -> Json {
    json!({"id":id,"from":"lines","to":to,"from_keys":[key],"to_keys":[key],
        "cardinality":"many_to_one"})
}
/// Lines three levels deep. Products match at level 2, and stores at level 3. The
/// invoices are read from the same file, and nothing uses the last match.
fn document() -> Json {
    json!({"format_version":"0.1","name":"levels",
        "sources":[
            {"id":"lines","identity":["invoice","product","store"],
                "grain":["invoice","product","store"],"projection":{
                "array":"",
                "each":[{"path":"/products","inherit":["invoice"]},
                    {"path":"/stores","inherit":["product"]}],
                "fields":{"invoice":typed("/id","string"),"product":typed("/id","string"),
                    "store":typed("/id","string"),"total":typed("/total","decimal")}}},
            {"id":"invoices","identity":["invoice"],"grain":["invoice"],"projection":{
                "array":"","fields":{"invoice":typed("/id","string"),"on":typed("/on","date")}}},
            table("products","product","name"),
            table("stores","store","state"),
            table("spare","store","note")],
        "relationships":[
            lookup("product_of","products","product"),
            lookup("store_of","stores","store"),
            lookup("spare_of","spare","store"),
            {"id":"invoice_lines","from":"invoices","to":"lines","from_keys":["invoice"],
                "to_keys":["invoice"],"cardinality":"one_to_many"}],
        "outputs":[
            {"id":"review","anchor":"lines","columns":[
                {"name":"name","expr":through("product_of","products","name")},
                {"name":"state","expr":through("store_of","stores","state")}]},
            {"id":"totals","anchor":"invoices","columns":[
                {"name":"total","expr":{"op":"aggregate","relationship":"invoice_lines",
                    "function":"sum","field":"total"}}]}]})
}
fn recipe(document: Json) -> Recipe {
    let recipe = serde_json::from_value(document).unwrap();
    let report = validate(&recipe);
    let failed: Vec<_> = report
        .checks
        .iter()
        .filter_map(|c| c.diagnostic.as_ref())
        .collect();
    assert!(report.valid, "{failed:?}");
    recipe
}
fn bindings(root: &Path) -> Bindings {
    let file = |id: &str, name: &str, adapter| {
        let binding = Binding {
            path: root.join(name).into(),
            adapter,
            settings: BTreeMap::new(),
        };
        (id.to_owned(), binding)
    };
    [
        file("lines", "invoices.json", Adapter::Json),
        file("invoices", "invoices.json", Adapter::Json),
        file("products", "products.csv", Adapter::Csv),
        file("stores", "stores.csv", Adapter::Csv),
        file("spare", "spare.csv", Adapter::Csv),
    ]
    .into()
}
/// What the page holds for its script to place.
fn data(page: &str) -> Json {
    let (_, rest) = page.split_once(r#"id="data">"#).unwrap();
    let (data, _) = rest.split_once("</script>").unwrap();
    serde_json::from_str(data).unwrap()
}
fn node<'a>(data: &'a Json, title: &str) -> &'a Json {
    let nodes = data["graph"]["nodes"].as_array().unwrap();
    let found = nodes.iter().find(|node| node["title"] == title);
    found.unwrap_or_else(|| panic!("no box {title}"))
}
/// Each link as the titles of the boxes it joins.
fn links(data: &Json) -> Vec<(String, String, bool)> {
    let nodes = data["graph"]["nodes"].as_array().unwrap();
    let title = |id: &Json| {
        let node = nodes.iter().find(|node| node["id"] == *id).unwrap();
        node["title"].as_str().unwrap().to_owned()
    };
    let links = data["graph"]["links"].as_array().unwrap().iter();
    links
        .map(|l| (title(&l["from"]), title(&l["to"]), l["rows"] == true))
        .collect()
}
fn has_link(data: &Json, from: &str, to: &str, rows: bool) -> bool {
    links(data).contains(&(from.into(), to.into(), rows))
}
fn run(recipe: &Recipe, root: &Path) -> RunReport {
    for (name, text) in [
        ("invoices.json", INVOICES),
        ("products.csv", "product,name\nP1,Tea\n"),
        ("stores.csv", "store,state\nS1,NSW\nS2,VIC\n"),
        ("spare.csv", "store,note\nS1,a\nS2,b\n"),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let policy: Policy =
        serde_json::from_value(json!({"allowed_read_roots":[root],"allowed_output_roots":[]}))
            .unwrap();
    let stop = AtomicBool::new(false);
    let report = ExecutionContext::default().run(recipe, &bindings(root), &policy, &stop);
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    report
}

#[test]
fn sources_of_one_file_are_one_leaf_once_the_files_are_known() {
    let recipe = recipe(document());
    let leaves = |data: &Json| {
        let nodes = data["graph"]["nodes"].as_array().unwrap().clone();
        nodes.iter().filter(|node| node["kind"] == "file").count()
    };
    let unbound = data(&draw(&recipe, None, None).unwrap());
    assert_eq!(leaves(&unbound), 5);
    let page = draw(&recipe, Some(&bindings(Path::new("/private/folder"))), None).unwrap();
    assert!(!page.contains("/private"), "a page shows no folders");
    let bound = data(&page);
    assert_eq!(leaves(&bound), 4);
    let lines = &node(&bound, "invoices.json")["lines"];
    assert_eq!(*lines, json!(["invoices: level 1", "lines: level 3"]));
}

#[test]
fn every_output_is_the_end_of_links_from_its_files() {
    let recipe = recipe(document());
    let data = data(&draw(&recipe, None, None).unwrap());
    for (from, to, rows) in [
        ("lines", "review", true),
        ("products", "product_of", false),
        ("product_of", "review", false),
        ("stores", "store_of", false),
        ("store_of", "review", false),
        ("invoices", "totals", true),
        ("lines", "invoice_lines", false),
        ("invoice_lines", "lines per invoice", false),
        ("lines per invoice", "totals", false),
    ] {
        assert!(
            has_link(&data, from, to, rows),
            "{from} to {to}: {:?}",
            links(&data)
        );
    }
    let total = &node(&data, "lines per invoice")["lines"];
    assert_eq!(*total, json!(["sum(total over invoice_lines)"]));
}

#[test]
fn a_match_no_output_uses_is_drawn_and_marked() {
    let recipe = recipe(document());
    let data = data(&draw(&recipe, None, None).unwrap());
    assert!(has_link(&data, "spare", "spare_of", false));
    assert_eq!(node(&data, "spare_of")["unused"], "No output uses this");
    assert_eq!(node(&data, "store_of")["unused"], Json::Null);
}

#[test]
fn a_match_has_the_level_of_the_nested_field_it_needs() {
    let recipe = recipe(document());
    let data = data(&draw(&recipe, Some(&bindings(Path::new("/in"))), None).unwrap());
    let joins = data["fields"]["joins"].as_array().unwrap();
    let level = |name: &str| {
        let join = joins.iter().find(|join| join["join"] == name).unwrap();
        join["level"].clone()
    };
    assert_eq!(level("product_of"), 2);
    assert_eq!(level("store_of"), 3);
    // Both ends are in one file, so it is told on that file's card.
    assert!(joins.iter().all(|join| join["join"] != "invoice_lines"));
    let cards = data["fields"]["cards"].as_array().unwrap();
    let file = cards
        .iter()
        .find(|c| c["title"] == "invoices.json")
        .unwrap();
    assert_eq!(
        file["within"],
        json!(["invoice_lines: invoices (level 1) gathers lines (level 3) by invoice"])
    );
    let titles = file["levels"].as_array().unwrap().iter();
    let titles: Vec<_> = titles.map(|level| level["title"].clone()).collect();
    assert_eq!(titles, ["top level", "products[]", "stores[]"]);
}

#[test]
fn a_run_adds_its_counts() {
    let root = tempfile::tempdir().unwrap();
    let recipe = recipe(document());
    let report = run(&recipe, root.path());
    let counts = Counts {
        manifest: &report.manifest,
        diagnostics: &report.diagnostics,
    };
    let page = draw(&recipe, Some(&bindings(root.path())), Some(counts)).unwrap();
    let data = data(&page);
    assert_eq!(
        node(&data, "invoices.json")["lines"],
        json!(["invoices: level 1, 1 row", "lines: level 3, 3 rows"])
    );
    assert_eq!(node(&data, "product_of")["warn"], "1 unmatched");
    assert_eq!(node(&data, "store_of")["warn"], Json::Null);
    let review = node(&data, "review")["lines"].as_array().unwrap();
    assert!(
        review.contains(&json!("3 rows, 1 unresolved")),
        "{review:?}"
    );

    let mut other = document();
    other["name"] = json!("another");
    let error = draw(&self::recipe(other), None, Some(counts)).unwrap_err();
    assert_eq!(error.code, "INVALID_ARGUMENT");
}

#[test]
fn a_run_belongs_to_its_recipe_whatever_the_order_of_the_populations() {
    let root = tempfile::tempdir().unwrap();
    let mut listed = document();
    let population = |id: &str| {
        json!({"id":id,"recipients":"stores",
            "period":{"field":"month","calendar":"month","values":["2026-01","2026-02"]}})
    };
    listed["required_capabilities"] = json!(["population"]);
    listed["populations"] = json!([population("b"), population("a")]);
    for id in ["a", "b"] {
        let key = |name: &str| json!({"name":name,"expr":{"op":"field","source":id,"field":name}});
        listed["outputs"].as_array_mut().unwrap().push(
            json!({"id":format!("{id}_months"),"anchor":id,"columns":[key("store"),key("month")]}),
        );
    }
    let mut sorted = listed.clone();
    sorted["populations"].as_array_mut().unwrap().reverse();
    let (listed, sorted) = (recipe(listed), recipe(sorted));
    let report = run(&listed, root.path());
    let page = |recipe| {
        let counts = Counts {
            manifest: &report.manifest,
            diagnostics: &report.diagnostics,
        };
        draw(recipe, Some(&bindings(root.path())), Some(counts)).unwrap()
    };
    let drawn = page(&listed);
    let data = data(&drawn);
    for output in ["a_months", "b_months"] {
        let lines = node(&data, output)["lines"].as_array().unwrap();
        assert!(lines.contains(&json!("4 rows, all resolved")), "{lines:?}");
    }
    assert_eq!(drawn, page(&sorted));
}

#[test]
fn names_cannot_add_markup_and_the_page_loads_nothing() {
    let name = "</script><script>alert(1)</script><img src=x onerror=alert(1)>";
    let mut changed = document();
    changed["name"] = json!(name);
    let recipe = recipe(changed);
    let page = draw(&recipe, None, None).unwrap();
    assert!(!page.contains("alert(1)</script>") && !page.contains("<img"));
    let data = data(&page);
    assert_eq!(data["name"], name);
    assert_eq!(data["hash"], recipe.hash().unwrap().as_str());
    assert!(page.contains("default-src 'none'"));
    let sinks = [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
    ];
    for sink in sinks {
        assert!(!page.contains(sink), "{sink}");
    }
}

#[test]
fn recipes_with_one_hash_have_one_page() {
    let mut reversed = document();
    for declarations in ["sources", "relationships", "outputs"] {
        reversed[declarations].as_array_mut().unwrap().reverse();
    }
    let (first, second) = (recipe(document()), recipe(reversed));
    assert_eq!(first.hash().unwrap(), second.hash().unwrap());
    let page = |recipe| draw(recipe, Some(&bindings(Path::new("/in"))), None).unwrap();
    assert_eq!(page(&first), page(&second));
}

#[test]
fn a_recipe_that_is_refused_is_not_drawn() {
    let mut broken = document();
    broken["relationships"][0]["to"] = json!("nowhere");
    let recipe: Recipe = serde_json::from_value(broken).unwrap();
    assert!(draw(&recipe, None, None).is_err());
}

#[test]
fn every_example_is_drawn_with_each_output_reached_from_a_file() {
    let mut drawn = 0;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut folders = vec![examples];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                // A `run` folder holds what someone ran, perhaps with an older version.
                let name = path.file_name().unwrap().to_string_lossy();
                if !name.starts_with("run") {
                    folders.push(path);
                }
                continue;
            }
            if path.extension().is_none_or(|e| e != "iresiphi") {
                continue;
            }
            let recipe = Recipe::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let data = data(&draw(&recipe, None, None).unwrap());
            let links = links(&data);
            for output in &recipe.outputs {
                let mut at = output.id.clone();
                // Follow the records back until nothing leads to them.
                for _ in 0..20 {
                    let Some((from, ..)) = links.iter().find(|(_, to, rows)| *rows && *to == at)
                    else {
                        break;
                    };
                    at = from.clone();
                }
                assert_eq!(node(&data, &at)["kind"], "file", "{path:?} {}", output.id);
            }
            drawn += 1;
        }
    }
    assert!(drawn >= 3, "only {drawn} examples were found");
}

#[test]
fn explain_gives_the_levels_and_the_formulas() {
    let explained = explain(&recipe(document()));
    let nodes = explained["nodes"].as_array().unwrap();
    let node = |id: &str| nodes.iter().find(|node| node["id"] == id).unwrap();
    let lines = node("source:lines");
    assert_eq!(
        lines["levels"],
        json!(["/*", "/*/products/*", "/*/products/*/stores/*"])
    );
    let levels = lines["fields"].as_array().unwrap().iter();
    let levels: Vec<_> = levels.map(|field| field["level"].clone()).collect();
    // Fields are in order of name: invoice, product, store, total.
    let store = "/*/products/*/stores/*";
    assert_eq!(levels, ["/*", "/*/products/*", store, store]);
    assert_eq!(node("source:products")["levels"], Json::Null);
    let formulas: Vec<_> = nodes.iter().filter_map(|n| n["formula"].as_str()).collect();
    for formula in ["product_of.name", "sum(total over invoice_lines)"] {
        assert!(formulas.contains(&formula), "{formulas:?}");
    }
}
