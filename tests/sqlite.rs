//! A SQLite database source and source-side placement of an output's anchor
//! eligibility, through the public validate/explain/run seam. The contract is
//! in docs/spec/slice-3.md.
use iresiphi::{
    ExecutionContext, RunReport,
    model::*,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const ORDERS_DDL: &str =
    "CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT, open INTEGER)";
const ORDERS: &str = "INSERT INTO orders VALUES
    (1,'A','2026-01-05','60.00',1),
    (2,'A','2026-01-20','40.00',0),
    (3,'B','2026-01-11','200.00',1),
    (4,'C','2026-02-08','120.50',1),
    (5,'Z','2026-02-09','10.00',1),
    (6,'B','2025-12-31','75.25',1)";
const ORDERS_CSV: &str = "order_no,cust,booked,net,open\n1,A,2026-01-05,60.00,true\n2,A,2026-01-20,40.00,false\n3,B,2026-01-11,200.00,true\n4,C,2026-02-08,120.50,true\n5,Z,2026-02-09,10.00,true\n6,B,2025-12-31,75.25,true\n";
const CUSTOMERS: &str = "CustNo,SalesArea\nA,North\nB,North\nC,South\n";

fn column(path: &str, kind: &str) -> Json {
    json!({"path":path,"data_type":{"kind":kind}})
}
fn field(name: &str) -> Json {
    json!({"op":"field","source":"orders","field":name})
}
fn literal(kind: &str, value: &str) -> Json {
    json!({"op":"literal","value":{"kind":kind,"value":value}})
}
fn op(name: &str, left: Json, right: Json) -> Json {
    json!({"op":name,"left":left,"right":right})
}
fn not(expr: Json) -> Json {
    json!({"op":"not","expr":expr})
}
fn named(name: &str, expr: Json) -> Json {
    json!({"name":name,"expr":expr})
}

/// Open orders booked from 2026-01-01.
fn open_from_january() -> Json {
    op(
        "and",
        field("open"),
        op("less_equal", literal("date", "2026-01-01"), field("booked")),
    )
}

fn recipe_doc(eligibility: Json) -> Json {
    json!({
        "format_version":"0.1",
        "name":"open orders",
        "sources":[
            {"id":"orders","identity":["order_no"],"grain":["order_no"],"projection":{"fields":{
                "order_no":column("order_no","int64"),
                "cust":{"path":"cust","data_type":{"kind":"string"},"nullable":true},
                "booked":{"path":"booked","data_type":{"kind":"date"},"nullable":true},
                "net":{"path":"net","data_type":{"kind":"decimal"}},
                "open":column("open","boolean")}}},
            {"id":"customers","identity":["CustNo"],"grain":["CustNo"],"projection":{"fields":{
                "CustNo":column("CustNo","string"),"SalesArea":column("SalesArea","string")}}},
        ],
        "relationships":[{"id":"order_customer","from":"orders","to":"customers",
            "from_keys":["cust"],"to_keys":["CustNo"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"open_orders","anchor":"orders","eligibility":eligibility,"columns":[
            named("order_no", field("order_no")),
            named("currency", literal("string", "AUD")),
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

/// Orders in a SQLite table built by `statements`, customers in a CSV file.
fn fixture_with(eligibility: Json, statements: &[&str]) -> Fixture {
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
        doc: recipe_doc(eligibility),
        bindings,
        policy,
    }
}

fn fixture() -> Fixture {
    fixture_with(open_from_january(), &[ORDERS_DDL, ORDERS])
}

#[test]
fn generated_column_json_errors_do_not_echo_source_paths() {
    for (path, expr, reason) in [
        (
            "SECRET-PATH",
            "json_extract('{}', net_path)",
            "bad JSON path",
        ),
        (
            "$.SECRET-PATH",
            r#"json_array_insert('{"SECRET-PATH":1}', net_path, 2)"#,
            "not an array element",
        ),
    ] {
        let fx = fixture_with(
            open_from_january(),
            &[
                "CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net_path TEXT, open INTEGER)",
                &format!("INSERT INTO orders VALUES (1, 'A', '2026-01-05', '{path}', 1)"),
                &format!("ALTER TABLE orders ADD COLUMN net TEXT AS ({expr}) VIRTUAL"),
            ],
        );
        let error = fx.failure();
        assert_eq!(error.code, "INVALID_SQLITE", "{error:?}");
        assert!(error.message.contains(reason), "{error:?}");
        assert!(!error.message.contains("SECRET-PATH"), "{error:?}");
    }
}

/// A small file can say to make a huge value, which must stop before SQLite makes it. A long
/// record that the file does hold is still read.
#[test]
fn a_value_that_a_generated_column_makes_has_a_limit() {
    let with = |generated: &str| {
        let table = format!(
            "CREATE TABLE orders (order_no INTEGER, booked TEXT, net TEXT, open INTEGER, scan BLOB, cust TEXT AS ({generated}) VIRTUAL)"
        );
        let mut fx = fixture_with(
            open_from_january(),
            &[
                &table,
                "INSERT INTO orders VALUES (1, '2026-01-05', '60.00', 1, zeroblob(4000000))",
            ],
        );
        fx.policy.limits.field_bytes = 100;
        fx
    };
    assert_eq!(with("'A'").succeeded().tables["open_orders"].len(), 1);
    for generated in [
        "CAST(length(zeroblob(900000000)) AS TEXT)",
        "printf('%.*c', 900000000, 'x')",
        "hex(zeroblob(400000000))",
    ] {
        let fx = with(generated);
        assert_eq!(fx.failure().code, "RESOURCE_LIMIT", "{generated}");
        let error = iresiphi::inspect(&fx.bindings["orders"], &[], &fx.policy).unwrap_err();
        assert_eq!(error.code, "RESOURCE_LIMIT", "{generated}");
    }
}

impl Fixture {
    fn recipe(&self) -> Recipe {
        serde_json::from_value(self.doc.clone()).unwrap()
    }
    fn placed(mut self, placement: Placement) -> Self {
        self.policy.placement = placement;
        self
    }
    fn run(&self) -> RunReport {
        ExecutionContext::default().run(
            &self.recipe(),
            &self.bindings,
            &self.policy,
            &AtomicBool::new(false),
        )
    }
    fn succeeded(&self) -> RunReport {
        let report = self.run();
        assert!(
            report.status.as_str().starts_with("succeeded"),
            "{} {:?}",
            report.status,
            report.diagnostics
        );
        report
    }
    fn failure(&self) -> Error {
        let report = self.run();
        assert_eq!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
        assert!(report.tables.is_empty(), "failed runs publish no tables");
        report.diagnostics[0].clone()
    }
    fn explain(&self) -> Json {
        explain_bound(&self.recipe(), &self.bindings, &self.policy)
    }
}

fn text(v: &Value) -> Option<&str> {
    match v {
        Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Int64 { value }
        | Value::Date { value } => Some(value),
        Value::Null => None,
        other => panic!("expected scalar text, got {other:?}"),
    }
}

/// `(order_no, net, area, status)` of every output row, in output order.
fn rows(report: &RunReport) -> Vec<(String, String, Option<String>, String)> {
    report.tables["open_orders"]
        .iter()
        .map(|r| {
            (
                text(&r["order_no"]).unwrap().to_string(),
                text(&r["net"]).unwrap().to_string(),
                text(&r["area"]).map(str::to_string),
                text(&r["_status"]).unwrap().to_string(),
            )
        })
        .collect()
}

fn unmatched_warnings(report: &RunReport) -> u64 {
    report
        .diagnostics
        .iter()
        .filter(|d| d.code == "LOOKUP_UNMATCHED")
        .map(|d| d.affected_count.unwrap_or(0))
        .sum()
}

#[test]
fn a_sqlite_table_joins_a_csv_lookup_under_local_placement() {
    let f = fixture();
    assert!(iresiphi::validate(&f.recipe()).valid);
    let report = f.succeeded();
    let expected: Vec<(String, String, Option<String>, String)> = [
        ("1", "60.00", Some("North"), "matched"),
        ("3", "200.00", Some("North"), "matched"),
        ("4", "120.50", Some("South"), "matched"),
        ("5", "10.00", None, "unmatched"),
    ]
    .into_iter()
    .map(|(o, n, a, s)| (o.into(), n.into(), a.map(str::to_string), s.into()))
    .collect();
    assert_eq!(rows(&report), expected);
    let counts = &report.manifest["counts"]["open_orders"];
    assert_eq!(counts["source_rows"], 6, "{}", report.manifest);
    assert_eq!(counts["eligible_rows"], 4);
    assert_eq!(counts["output_rows"], 4);
    let read = &report.manifest["sources"]["orders"];
    assert_eq!(read["adapter"], "sqlite");
    assert_eq!(read["rows"], 6);
    assert_eq!(read["scanned_rows"], Json::Null, "nothing was planned");
    assert_eq!(read["placement"], Json::Null);
    assert_eq!(read["capabilities"]["pushdown"], false);
    assert_eq!(read["capabilities"]["snapshot"], "bytes_read");
    assert_eq!(
        report.manifest["sources"]["customers"]["capabilities"]["pushdown"],
        false
    );
    // References name the record by rowid, and the raw evidence is the stored value.
    let evidence = serde_json::to_string(&report.evidence).unwrap();
    assert!(evidence.contains("rowid:5"), "{evidence}");
}

#[test]
fn the_same_recipe_reads_orders_from_csv_with_the_same_result() {
    let sqlite = fixture().succeeded();
    let mut f = fixture();
    let path = f.dir.path().join("orders.csv");
    std::fs::write(&path, ORDERS_CSV).unwrap();
    f.bindings
        .insert("orders".into(), binding(&path, "csv", json!({})));
    let csv = f.succeeded();
    assert_eq!(rows(&sqlite), rows(&csv));
    assert_eq!(
        sqlite.manifest["counts"]["open_orders"],
        csv.manifest["counts"]["open_orders"]
    );
}

#[test]
fn a_file_source_is_not_bound_by_require_source() {
    let mut f = fixture().placed(Placement::RequireSource);
    let path = f.dir.path().join("orders.csv");
    std::fs::write(&path, ORDERS_CSV).unwrap();
    f.bindings
        .insert("orders".into(), binding(&path, "csv", json!({})));
    let operation = f.explain()["bound"]["placement"]["operations"][0].clone();
    assert_eq!(operation["placement"], "local");
    assert!(operation["reason"].as_str().unwrap().contains("csv"));
    assert_eq!(f.succeeded().tables["open_orders"].len(), 4);
}

#[test]
fn values_convert_by_storage_class_and_never_through_a_float() {
    // An INTEGER is an exact decimal; text is parsed as decimal text.
    let f = fixture_with(
        field("open"),
        &[
            ORDERS_DDL,
            "INSERT INTO orders VALUES (1,'A','2026-01-05',60,1),(2,'B','2026-01-06','0.10',1)",
        ],
    );
    let nets: Vec<_> = rows(&f.succeeded()).into_iter().map(|r| r.1).collect();
    assert_eq!(nets, ["60", "0.10"]);

    for (bad, code, message) in [
        (
            "(1,'A','2026-01-05',60.5,1)",
            "INVALID_VALUE",
            "field net: expected a decimal number such as 12.50, not a REAL, which is not exact",
        ), // REAL decimal
        (
            "(1,'A','2026-01-05',x'3630',1)",
            "INVALID_VALUE",
            "field net: expected a decimal number such as 12.50, not a BLOB",
        ), // BLOB
        (
            "('1','A','2026-01-05','60.00',1)",
            "INVALID_VALUE",
            "field order_no: expected a whole number, not TEXT",
        ), // TEXT in an int64 field
        (
            "(1,7,'2026-01-05','60.00',1)",
            "INVALID_VALUE",
            "field cust: expected text, not an INTEGER",
        ), // INTEGER in a string field
        (
            "(1,'A','2026-01-05','60.00',2)",
            "INVALID_VALUE",
            "field open: expected true or false, not an INTEGER",
        ), // Boolean other than 0 or 1
        (
            "(1,'A','05/01/2026','60.00',1)",
            "INVALID_VALUE",
            "field booked: expected a date written YYYY-MM-DD",
        ), // not an ISO date
        (
            "(1,'A','2026-01-05','sixty',1)",
            "INVALID_DECIMAL",
            "field net: expected a decimal number such as 12.50",
        ),
        (
            "(1,'A','2026-01-05',NULL,1)",
            "NULL_REQUIRED",
            "field net: the value is missing, and the field is not nullable",
        ),
    ] {
        for placement in [Placement::Local, Placement::PreferSource] {
            let insert = format!(
                "INSERT INTO orders VALUES {bad},(8,'A','2026-01-05','1.00',1),(9,'A','2026-01-05','1.00',1)"
            );
            // Untyped columns have no affinity, so each value keeps its storage class.
            let untyped = "CREATE TABLE orders (order_no, cust, booked, net, open)";
            let error = fixture_with(field("open"), &[untyped, &insert])
                .placed(placement)
                .failure();
            assert_eq!(error.code, code, "{bad} {placement:?}");
            assert_eq!(error.message, format!("rowid 1, {message}"), "{bad}");
            assert_eq!(error.affected_count, Some(1), "{bad}");
            assert_eq!(error.samples[0].location, "rowid:1", "{bad}");
            assert_eq!(error.subject.as_deref(), Some("source:orders"));
        }
    }
}

#[test]
fn a_binding_names_one_ordinary_table_with_the_declared_columns() {
    let cases: Vec<(Vec<&str>, Json, &str)> = vec![
        (
            vec![ORDERS_DDL],
            json!({"table":"missing"}),
            "INVALID_BINDING",
        ),
        (
            vec![ORDERS_DDL],
            json!({"table":"ORDERS"}),
            "INVALID_BINDING",
        ),
        (vec![ORDERS_DDL], json!({}), "INVALID_BINDING"),
        (
            vec![ORDERS_DDL],
            json!({"table":"orders","query":"select 1"}),
            "INVALID_BINDING",
        ),
        (
            vec![ORDERS_DDL, "CREATE VIEW v AS SELECT * FROM orders"],
            json!({"table":"v"}),
            "INVALID_BINDING",
        ),
        (
            vec![
                "CREATE TABLE orders (order_no INTEGER PRIMARY KEY, cust TEXT, booked TEXT, net TEXT, open INTEGER) WITHOUT ROWID",
            ],
            json!({"table":"orders"}),
            "INVALID_BINDING",
        ),
        (
            vec!["CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT)"],
            json!({"table":"orders"}),
            "INVALID_PROJECTION",
        ),
    ];
    for (statements, settings, code) in cases {
        let mut f = fixture_with(open_from_january(), &statements);
        let path = f.bindings["orders"].path.first().clone();
        f.bindings
            .insert("orders".into(), binding(&path, "sqlite", settings.clone()));
        assert_eq!(f.failure().code, code, "{settings}");
        // Schema inspection finds the same problem without reading a record.
        let report = validate_bound(&f.recipe(), &f.bindings, &f.policy, DataChecks::None);
        let diagnostic = report
            .checks
            .iter()
            .find_map(|c| c.diagnostic.as_ref())
            .unwrap_or_else(|| panic!("{settings} validated"));
        assert_eq!(diagnostic.code, code, "{settings}");
    }
    let f = fixture();
    assert!(validate_bound(&f.recipe(), &f.bindings, &f.policy, DataChecks::None).valid);
    assert!(validate_bound(&f.recipe(), &f.bindings, &f.policy, DataChecks::Full).valid);
}

#[test]
fn a_file_that_is_not_a_database_is_rejected() {
    let f = fixture();
    std::fs::write(&f.bindings["orders"].path.first(), "order_no,cust\n1,A\n").unwrap();
    assert_eq!(f.failure().code, "INVALID_SQLITE");
    std::fs::write(&f.bindings["orders"].path.first(), "").unwrap();
    assert_eq!(f.failure().code, "INVALID_SQLITE");
}

#[test]
fn the_read_policy_applies_to_a_database_file() {
    let mut f = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("sales.db");
    database(&path, &[ORDERS_DDL, ORDERS]);
    f.bindings.insert(
        "orders".into(),
        binding(&path, "sqlite", json!({"table":"orders"})),
    );
    assert_eq!(f.failure().code, "POLICY_DENIED");
}

#[test]
fn placement_is_policy_and_defaults_to_local() {
    let policy: Policy = serde_json::from_value(json!({
        "allowed_read_roots":["/data"],"allowed_output_roots":[]
    }))
    .unwrap();
    assert_eq!(policy.placement, Placement::Local);
    let policy: Policy = serde_json::from_value(json!({
        "allowed_read_roots":["/data"],"allowed_output_roots":[],"placement":"prefer_source"
    }))
    .unwrap();
    assert_eq!(policy.placement, Placement::PreferSource);
    assert!(
        serde_json::from_value::<Policy>(json!({
            "allowed_read_roots":["/data"],"allowed_output_roots":[],"placement":"remote"
        }))
        .is_err()
    );
    let _ = BTreeMap::<String, String>::new();
}

/// Requests cancellation from another thread `after` the run enters parsing.
struct CancelDuringParse {
    flag: std::sync::Arc<AtomicBool>,
    after: std::time::Duration,
}
impl iresiphi::Cancellation for CancelDuringParse {
    fn flag(&self) -> &AtomicBool {
        &self.flag
    }
    fn entered(&self, phase: iresiphi::RunPhase) {
        if phase == iresiphi::RunPhase::Parse {
            let (flag, after) = (self.flag.clone(), self.after);
            std::thread::spawn(move || {
                std::thread::sleep(after);
                flag.store(true, std::sync::atomic::Ordering::Release);
            });
        }
    }
}

#[test]
fn a_run_cancelled_during_a_sqlite_scan_reports_cancelled() {
    // Enough records that the scan, not the file read, takes the run's time.
    const RECORDS: usize = 200_000;
    let many = format!(
        "WITH RECURSIVE n(i) AS (SELECT 7 UNION ALL SELECT i + 1 FROM n WHERE i < {})
         INSERT INTO orders SELECT i, 'A', '2026-01-05', '1.00', 1 FROM n",
        RECORDS + 6
    );
    // Only SQLite reads texts in UTF-16. A run reads others itself, in too little time to
    // be cancelled meanwhile.
    let ways = [(Placement::Local, "PRAGMA encoding = 'UTF-16le'")];
    for (placement, encoding) in ways {
        let statements = [encoding, ORDERS_DDL, ORDERS, &many];
        let mut f = fixture_with(open_from_january(), &statements).placed(placement);
        f.policy.limits.anchor_rows = RECORDS + 10;
        f.policy.limits.retained_bytes = 1 << 30;
        f.policy.limits.output_bytes = 1 << 30;
        let cancel = CancelDuringParse {
            flag: Default::default(),
            after: std::time::Duration::from_millis(200),
        };
        let started = std::time::Instant::now();
        let report = ExecutionContext::default().run(&f.recipe(), &f.bindings, &f.policy, &cancel);
        let latency = started.elapsed();
        assert_eq!(
            report.status.as_str(),
            "cancelled",
            "{placement:?} {:?}",
            report.diagnostics
        );
        assert!(
            report.tables.is_empty(),
            "a cancelled run publishes nothing"
        );
        let error = &report.diagnostics[0];
        assert_eq!(error.code, "CANCELLED", "{placement:?}");
        assert_eq!(error.phase.as_str(), "source", "{placement:?}");
        assert_eq!(
            error.subject.as_deref(),
            Some("source:orders"),
            "{placement:?}"
        );
        assert_eq!(report.manifest["checks"]["data"], "incomplete");
        eprintln!("cancel during {placement:?} sqlite scan: run returned after {latency:?}");
    }
}

/// The fixture's orders in a database whose text encoding is UTF-16le. Customer
/// "Ā" (U+0100) sorts after "B" in UTF-8 but before it in UTF-16le bytes.
fn utf16_fixture(eligibility: Json) -> Fixture {
    fixture_with(
        eligibility,
        &[
            "PRAGMA encoding = 'UTF-16le'",
            ORDERS_DDL,
            ORDERS,
            "INSERT INTO orders VALUES (7,'Ā','2026-03-01','5.00',1)",
        ],
    )
}

#[test]
fn a_utf16_database_is_read_locally_with_the_same_result() {
    let encoding: String = rusqlite::Connection::open(
        utf16_fixture(field("open")).bindings["orders"]
            .path
            .first()
            .clone(),
    )
    .unwrap()
    .query_row("PRAGMA encoding", [], |r| r.get(0))
    .unwrap();
    assert_eq!(encoding, "UTF-16le");
    // Local placement decodes UTF-16 text exactly.
    let local = utf16_fixture(open_from_january()).succeeded();
    let utf8 = fixture_with(
        open_from_january(),
        &[
            ORDERS_DDL,
            ORDERS,
            "INSERT INTO orders VALUES (7,'Ā','2026-03-01','5.00',1)",
        ],
    )
    .succeeded();
    assert_eq!(local.tables, utf8.tables);
    assert_eq!(rows(&local)[4].0, "7");
    assert_eq!(local.manifest["sources"]["orders"]["placement"], Json::Null);

    // A text comparison whose bytewise order differs between the encodings.
    let after_b = op("less", literal("string", "B"), field("cust"));
    let mut f = utf16_fixture(after_b.clone());
    let local = f.succeeded();
    let kept: Vec<_> = rows(&local).into_iter().map(|r| r.0).collect();
    assert_eq!(kept, ["4", "5", "7"], "C, Z and Ā sort after B");
}

// Both bindings use one independently admitted SQLite snapshot.
fn colocated_fixture() -> Fixture {
    let mut f = fixture();
    database(
        &f.bindings["orders"].path.first(),
        &[
            "INSERT INTO orders VALUES (7,'D','2025-11-02','30.00',1)",
            "CREATE TABLE customers (CustNo TEXT, SalesArea TEXT, Since TEXT)",
            "INSERT INTO customers VALUES ('A','North','2020-01-01'),('B','North',NULL),('C','South','2021-06-30'),('D','West','2022-02-02'),('E','East','2023-03-03')",
        ],
    );
    let path = f.bindings["orders"].path.first().clone();
    f.bindings.insert(
        "customers".into(),
        binding(&path, "sqlite", json!({"table":"customers"})),
    );
    f.doc["sources"][1]["projection"]["fields"]["Since"] =
        json!({"path":"Since","data_type":{"kind":"date"},"nullable":true});
    f
}

#[test]
fn shared_snapshot_acceptance_and_reversed_declarations() {
    for reverse in [false, true] {
        let mut f = colocated_fixture();
        if reverse {
            f.doc["sources"].as_array_mut().unwrap().reverse();
        }
        let size = std::fs::metadata(&f.bindings["orders"].path.first())
            .unwrap()
            .len() as usize;
        f.policy.limits.input_bytes = size;
        let local = f.succeeded();
        assert_eq!(local.manifest["sources"]["orders"]["rows"], 7);
        assert_eq!(local.manifest["sources"]["customers"]["rows"], 5);
        assert_eq!(
            local.manifest["sources"]["orders"]["shared_read"],
            json!(["customers"])
        );
        assert_eq!(
            local.manifest["sources"]["customers"]["shared_read"],
            json!(["orders"])
        );
        assert_eq!(
            local.manifest["sources"]["customers"]["fingerprint"],
            local.manifest["sources"]["orders"]["fingerprint"]
        );
    }
}

/// The file that SQLite keeps the old pages of `database` in while it writes.
fn journal(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push("-journal");
    name.into()
}

/// A database with enough orders that a change to all of them does not wait in the cache of
/// `writer`, which holds little, but is in the file before it is committed.
fn many_orders() -> (Fixture, PathBuf, rusqlite::Connection) {
    let fx = fixture_with(
        open_from_january(),
        &[
            ORDERS_DDL,
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<5000)
             INSERT INTO orders SELECT x, 'A', '2026-01-05', '10.00', 1 FROM n",
        ],
    );
    let path = fx.bindings["orders"].path.first().to_owned();
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("PRAGMA cache_size = 5").unwrap();
    (fx, path, writer)
}

const NEW_PRICES: &str = "BEGIN; UPDATE orders SET net = '99.00'";

/// How many output rows have each price.
fn prices(fx: &Fixture) -> BTreeMap<String, usize> {
    let mut prices = BTreeMap::new();
    for (_, net, ..) in rows(&fx.succeeded()) {
        *prices.entry(net).or_default() += 1;
    }
    prices
}

/// Expect a run, both kinds of bound validation, and an inspection to refuse the database.
fn is_refused(fx: &Fixture) {
    let error = fx.failure();
    assert_eq!(error.code, "INVALID_SQLITE", "{error:?}");
    assert_eq!(error.subject.as_deref(), Some("source:orders"));
    assert!(error.message.contains("journal"), "{error:?}");
    for checks in [DataChecks::None, DataChecks::Full] {
        assert!(!validate_bound(&fx.recipe(), &fx.bindings, &fx.policy, checks).valid);
    }
    let inspected = iresiphi::inspect(&fx.bindings["orders"], &[], &fx.policy);
    assert_eq!(inspected.unwrap_err().code, "INVALID_SQLITE");
}

#[test]
fn a_database_that_is_being_written_is_refused_until_the_write_ends() {
    let (mut fx, path, writer) = many_orders();
    let old = BTreeMap::from([("10.00".to_owned(), 5000)]);
    writer.execute_batch(NEW_PRICES).unwrap();
    is_refused(&fx);
    // Also where the policy allows no other file than the database.
    let roots = std::mem::replace(&mut fx.policy.allowed_read_roots, vec![path]);
    let customers = fx.bindings["customers"].path.first().to_owned();
    fx.policy.allowed_read_roots.push(customers);
    is_refused(&fx);
    fx.policy.allowed_read_roots = roots;
    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(prices(&fx), old);
    writer.execute_batch(NEW_PRICES).unwrap();
    writer.execute_batch("COMMIT").unwrap();
    assert_eq!(prices(&fx), BTreeMap::from([("99.00".to_owned(), 5000)]));
}

#[test]
fn a_change_that_is_not_in_the_file_yet_does_not_stop_a_run() {
    let (fx, path, writer) = many_orders();
    writer
        .execute_batch("BEGIN; UPDATE orders SET net = '99.00' WHERE order_no = 1")
        .unwrap();
    assert!(journal(&path).exists());
    assert_eq!(prices(&fx), BTreeMap::from([("10.00".to_owned(), 5000)]));
}

#[test]
fn a_database_whose_writer_stopped_halfway_is_refused_until_sqlite_repairs_it() {
    let (fx, path, writer) = many_orders();
    writer.execute_batch(NEW_PRICES).unwrap();
    // What a writer leaves behind that stops here.
    let left = [path.clone(), journal(&path)].map(|file| {
        let bytes = std::fs::read(&file).unwrap();
        (file, bytes)
    });
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    for (file, bytes) in left {
        std::fs::write(file, bytes).unwrap();
    }
    is_refused(&fx);
    // Any query makes SQLite put the old pages back.
    let repaired = rusqlite::Connection::open(&path).unwrap();
    let count = "SELECT count(*) FROM orders WHERE net = '10.00'";
    let count: i64 = repaired.query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(count, 5000);
    drop(repaired);
    assert_eq!(prices(&fx), BTreeMap::from([("10.00".to_owned(), 5000)]));
}

#[test]
fn a_journal_that_a_finished_write_left_behind_does_not_stop_a_run() {
    for (mode, is_empty) in [("PERSIST", false), ("TRUNCATE", true)] {
        let (fx, path, writer) = many_orders();
        writer
            .execute_batch(&format!("PRAGMA journal_mode = {mode}"))
            .unwrap();
        writer.execute_batch(NEW_PRICES).unwrap();
        is_refused(&fx);
        writer.execute_batch("COMMIT").unwrap();
        let left = std::fs::metadata(journal(&path)).unwrap().len();
        assert_eq!(left == 0, is_empty, "{mode}");
        assert_eq!(prices(&fx), BTreeMap::from([("99.00".to_owned(), 5000)]));
        assert!(iresiphi::inspect(&fx.bindings["orders"], &[], &fx.policy).is_ok());
    }
}

#[test]
fn a_database_in_wal_mode_is_refused_by_name_and_a_copy_of_it_is_read() {
    let (mut fx, path, writer) = many_orders();
    writer
        .execute_batch("PRAGMA journal_mode = WAL; UPDATE orders SET net = '99.00'")
        .unwrap();
    let error = fx.failure();
    assert_eq!(error.code, "INVALID_SQLITE");
    assert!(error.message.contains("WAL"), "{error:?}");
    let copy = path.with_file_name("copy.db");
    let into = format!("VACUUM INTO '{}'", copy.display());
    writer.execute_batch(&into).unwrap();
    fx.bindings.get_mut("orders").unwrap().path = (&copy).into();
    assert_eq!(prices(&fx), BTreeMap::from([("99.00".to_owned(), 5000)]));
}
