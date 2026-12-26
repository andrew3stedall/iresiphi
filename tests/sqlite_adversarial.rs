//! Attempts to break the promise that placement never changes a result: under
//! source placement, output rows, values, evidence records and output counts
//! are the same as under local placement, and anything that cannot be pushed
//! with the same semantics stays local (or is PLACEMENT_INFEASIBLE under
//! require_source).
//!
//! Regression coverage for placement safety and its disclosed validation scope.
use iresiphi::{
    ExecutionContext, RunReport,
    model::*,
    validation::{DataChecks, validate_bound},
};
use serde_json::{Value as Json, json};
use std::{path::Path, sync::atomic::AtomicBool};

const ORDERS_DDL: &str = "CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT, open INTEGER, flag INTEGER)";
/// Orders 1 and 3 are open; 2 and 4 are closed. Flag is a nullable Boolean.
const ORDERS: &str = "INSERT INTO orders VALUES
    (1,'A','2026-01-05','60.00',1,1),
    (2,'A','2026-01-20','40.00',0,NULL),
    (3,'B','2026-01-11','200.00',1,0),
    (4,'C','2026-02-08','120.50',0,1)";
const CUSTOMERS: &str = "CustNo,SalesArea\nA,North\nB,North\nC,South\n";

fn column(path: &str, kind: &str, nullable: bool) -> Json {
    json!({"path":path,"data_type":{"kind":kind},"nullable":nullable})
}
fn field(name: &str) -> Json {
    json!({"op":"field","source":"orders","field":name})
}
fn literal(kind: &str, value: Json) -> Json {
    json!({"op":"literal","value":{"kind":kind,"value":value}})
}
fn op(name: &str, left: Json, right: Json) -> Json {
    json!({"op":name,"left":left,"right":right})
}
fn not(expr: Json) -> Json {
    json!({"op":"not","expr":expr})
}
fn is_null(expr: Json) -> Json {
    json!({"op":"is_null","expr":expr})
}
fn named(name: &str, expr: Json) -> Json {
    json!({"name":name,"expr":expr})
}

fn orders_source() -> Json {
    json!({"id":"orders","identity":["order_no"],"grain":["order_no"],"projection":{"fields":{
        "order_no":column("order_no","int64",false),
        "cust":column("cust","string",true),
        "booked":column("booked","date",true),
        "net":{"path":"net","data_type":{"kind":"decimal"}},
        "open":column("open","boolean",false),
        "flag":column("flag","boolean",true)}}})
}

/// Orders anchored output with the customer's area looked up through `cardinality`.
fn recipe_doc(eligibility: Json, cardinality: &str) -> Json {
    json!({
        "format_version":"0.1",
        "name":"open orders",
        "sources":[
            orders_source(),
            {"id":"customers","identity":["CustNo"],"grain":["CustNo"],"projection":{"fields":{
                "CustNo":column("CustNo","string",false),"SalesArea":column("SalesArea","string",false)}}},
        ],
        "relationships":[{"id":"order_customer","from":"orders","to":"customers",
            "from_keys":["cust"],"to_keys":["CustNo"],"cardinality":cardinality}],
        "outputs":[{"id":"open_orders","anchor":"orders","eligibility":eligibility,"columns":[
            named("order_no", field("order_no")),
            named("net", field("net")),
            named("area", json!({"op":"field","source":"customers","field":"SalesArea","path":["order_customer"]})),
        ]}],
    })
}

struct Fixture {
    dir: tempfile::TempDir,
    doc: Json,
    bindings: Bindings,
    policy: Policy,
}

fn database(path: &Path, statements: &[&str]) {
    let conn = rusqlite::Connection::open(path).unwrap();
    for statement in statements {
        conn.execute_batch(statement).unwrap();
    }
}

fn binding(path: &Path, adapter: &str, settings: Json) -> Binding {
    Binding {
        path: path.into(),
        adapter: Adapter::named(adapter).unwrap(),
        settings: serde_json::from_value(settings).unwrap(),
    }
}

fn fixture_doc(doc: Json, statements: &[&str]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let orders = dir.path().join("sales.db");
    database(&orders, statements);
    let customers = dir.path().join("customers.csv");
    std::fs::write(&customers, CUSTOMERS).unwrap();
    let mut bindings = Bindings::new();
    bindings.insert(
        "orders".into(),
        binding(&orders, "sqlite", json!({"table":"orders"})),
    );
    bindings.insert("customers".into(), binding(&customers, "csv", json!({})));
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Placement::Local,
        transfers: Default::default(),
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    Fixture {
        dir,
        doc,
        bindings,
        policy,
    }
}

fn fixture(eligibility: Json, statements: &[&str]) -> Fixture {
    fixture_doc(recipe_doc(eligibility, "many_to_one"), statements)
}

impl Fixture {
    fn recipe(&self) -> Recipe {
        serde_json::from_value(self.doc.clone()).unwrap()
    }
    fn run_with(&mut self, placement: Placement) -> RunReport {
        self.policy.placement = placement;
        ExecutionContext::default().run(
            &self.recipe(),
            &self.bindings,
            &self.policy,
            &AtomicBool::new(false),
        )
    }
}

/// A generated column named `rowid` does not appear in `pragma_table_info`, so
/// the reader takes `rowid` to be the real rowid. The query then reads, orders
/// and references records by the generated value (contract "SQLite source" 4).
#[test]
fn a_generated_column_named_rowid_does_not_replace_the_record_reference() {
    let mut f = fixture(
        field("open"),
        &[
            "CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT, open INTEGER, flag INTEGER, rowid INTEGER GENERATED ALWAYS AS (100 - order_no) VIRTUAL)",
            ORDERS,
        ],
    );
    let report = f.run_with(Placement::Local);
    assert!(
        report.status.as_str().starts_with("succeeded"),
        "{:?}",
        report.diagnostics
    );
    // Regression: the records are referenced and ordered by the generated value
    // (rowid:97 for order 3, then rowid:99 for order 1).
    let evidence = serde_json::to_string(&report.evidence).unwrap();
    assert!(evidence.contains("\"rowid:1\""), "{evidence}");
    assert!(!evidence.contains("rowid:99"), "{evidence}");
}

/// Before the iterative preflight, about 40 nested `not` could overflow a
/// 2 MiB debug thread stack and abort a Python or Node host process.
/// Deep expressions must now return a validation failure safely.
/// Run in a child process so the abort does not take the test binary down.
#[test]
fn a_deeply_nested_recipe_fails_validation_without_aborting_the_process() {
    const CHILD: &str = "IRESIPHI_ADVERSARIAL_DEPTH_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut deep = field("open");
        for _ in 0..60 {
            deep = not(deep);
        }
        let recipe: Recipe =
            big_stack(move || serde_json::from_value(recipe_doc(deep, "many_to_one")).unwrap());
        // 2 MiB is the default stack of a thread spawned by Rust.
        let valid = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || iresiphi::validate(&recipe).valid)
            .unwrap()
            .join()
            .unwrap();
        assert!(
            !valid,
            "deep expression must be rejected before recursive validation"
        );
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_deeply_nested_recipe_fails_validation_without_aborting_the_process",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "validation aborted the process: {:?}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stderr)
    );
}

/// Run `f` on a thread with a large stack, so a deep predicate reaches the
/// placement code instead of overflowing in static validation (see above).
fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn leading_slash_is_part_of_a_sqlite_column_name() {
    let mut doc = recipe_doc(field("open"), "many_to_one");
    doc["sources"][0]["projection"]["fields"]["open"]["path"] = json!("/open");
    let mut f = fixture_doc(
        doc,
        &[
            "CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT, \"/open\" INTEGER, flag INTEGER)",
            ORDERS,
        ],
    );
    let local = f.run_with(Placement::Local);
    assert!(
        local.status.as_str().starts_with("succeeded"),
        "{:?}",
        local.diagnostics
    );
    assert_eq!(local.tables["open_orders"].len(), 2);
}

#[test]
fn infeasible_explain_preserves_the_required_policy_on_each_decision() {
    let predicate = op("less", literal("decimal", json!("50.00")), field("net"));
    // A well-formed decimal literal, so this checks placement rather than syntax.
    let mut doc = recipe_doc(predicate, "many_to_one");
    doc["outputs"][0]["eligibility"]["left"]["value"] = json!({"kind":"decimal","value":"50.00"});
    let mut f = fixture_doc(doc, &[ORDERS_DDL, ORDERS]);
    f.bindings.insert(
        "orders".into(),
        Binding {
            path: "postgresql://db.example.com:5432/analytics".into(),
            adapter: Adapter::Postgres,
            settings: serde_json::from_value(json!({"table": "orders"})).unwrap(),
        },
    );
    f.policy.allowed_database_targets = vec!["db.example.com:5432".into()];
    f.policy.placement = Placement::RequireSource;
    let explained = iresiphi::validation::explain_bound(&f.recipe(), &f.bindings, &f.policy);
    assert_eq!(explained["bound"]["feasible"], false);
    assert_eq!(
        explained["bound"]["diagnostic"]["code"],
        "PLACEMENT_INFEASIBLE"
    );
    assert_eq!(
        explained["bound"]["placement"]["operations"][0]["policy"],
        "require_source"
    );
    assert_eq!(f.policy.placement, Placement::RequireSource);
}

#[test]
fn the_static_depth_boundary_is_safe_on_a_two_mib_stack() {
    let recipe = big_stack(|| {
        let mut expr = field("open");
        for _ in 0..18 {
            expr = not(expr);
        }
        serde_json::from_value::<Recipe>(recipe_doc(expr, "many_to_one")).unwrap()
    });
    let report = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || iresiphi::validate(&recipe))
        .unwrap()
        .join()
        .unwrap();
    assert!(report.valid, "{:?}", report.checks);
}

#[test]
fn an_expression_of_the_greatest_depth_runs_on_a_two_mib_stack() {
    let day = |expr: Json| json!({"op":"add_days","expr":expr,"days":literal("int64", json!("0"))});
    let cases: [(Json, &dyn Fn(Json) -> Json); 3] = [
        (field("open"), &|expr| op("and", expr, field("open"))),
        (field("cust"), &|expr| json!({"op":"trim","expr":expr})),
        (field("booked"), &day),
    ];
    for (start, wrap) in cases {
        let deepest = (0..18).fold(start, |expr, _| wrap(expr));
        let mut doc = recipe_doc(field("open"), "many_to_one");
        doc["outputs"][0]["columns"]
            .as_array_mut()
            .unwrap()
            .push(named("deep", deepest));
        let mut f = fixture_doc(doc, &[ORDERS_DDL, ORDERS]);
        let report = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || f.run_with(Placement::Local))
            .unwrap()
            .join()
            .unwrap();
        assert!(
            report.status.as_str().starts_with("succeeded"),
            "{:?}",
            report.diagnostics
        );
        assert_eq!(report.tables["open_orders"].len(), 2);
    }
}

#[test]
fn feature_references_cannot_bypass_the_static_depth_guard() {
    let mut doc = recipe_doc(json!({"op":"feature","id":"f0"}), "many_to_one");
    doc["features"] =
        json!((0..24).map(|i| json!({"id":format!("f{i}"),"expr":
        if i == 23 {field("open")} else {json!({"op":"feature","id":format!("f{}",i+1)})}
    })).collect::<Vec<_>>());
    let recipe: Recipe = serde_json::from_value(doc).unwrap();
    let report = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || iresiphi::validate(&recipe))
        .unwrap()
        .join()
        .unwrap();
    assert!(!report.valid);
    assert_eq!(
        report.checks[0].diagnostic.as_ref().unwrap().code,
        "EXPRESSION_DEPTH"
    );
}
