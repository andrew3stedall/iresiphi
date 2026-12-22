//! Failures that a multi-core run could reorder. Each case passes on the
//! sequential executor; an earlier attempt at several threads reported a later
//! failure, or hung. Every run has a watchdog, so a deadlock fails the test
//! instead of the suite.
#[cfg(target_os = "linux")]
use iresiphi::RunPhase;
use iresiphi::{Cancellation, ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc},
    time::Duration,
};

fn string(p: &str) -> Json {
    json!({"path":p,"data_type":{"kind":"string"}})
}
fn field(s: &str, f: &str, path: &[&str]) -> Json {
    json!({"op":"field","source":s,"field":f,"path":path})
}

struct Fx {
    dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
    policy: Policy,
}

fn policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.to_owned()],
        allowed_output_roots: vec![root.to_owned()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Problems,
        spill_directory: None,
        ..Policy::default()
    }
}

fn binding(path: PathBuf, adapter: &str, settings: Json) -> Binding {
    Binding {
        path: path.into(),
        adapter: Adapter::named(adapter).unwrap(),
        settings: serde_json::from_value(settings).unwrap(),
    }
}

fn limits(fx: &mut Fx, set: Json) {
    let mut limits = serde_json::to_value(&fx.policy.limits).unwrap();
    for (key, value) in set.as_object().unwrap() {
        limits[key] = value.clone();
    }
    fx.policy.limits = serde_json::from_value(limits).unwrap();
}

const NONE: usize = usize::MAX;

/// Lines whose `n` and `flag` are cast to Int64 and Boolean, with a rate
/// lookup. `anchor_sql` and `rates_sql` put either side in one SQLite file.
fn casting(rows: usize, bad_n: usize, bad_flag: usize, anchor_sql: bool, rates_sql: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let db = root.join("data.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE lines (id TEXT, code TEXT, n TEXT, flag TEXT);
         CREATE TABLE rates (id TEXT, code TEXT, rate TEXT);
         INSERT INTO rates VALUES ('r1','A','1.5'),('r2','B','2');
         BEGIN;",
    )
    .unwrap();
    let mut csv = String::from("id,code,n,flag\n");
    for i in 0..rows {
        let (id, code) = (format!("L{i:05}"), ["A", "B", "C"][i % 3]);
        let n = if i == bad_n {
            "x".into()
        } else {
            i.to_string()
        };
        let flag = if i == bad_flag { "maybe" } else { "true" };
        csv.push_str(&format!("{id},{code},{n},{flag}\n"));
        conn.execute(
            "INSERT INTO lines VALUES (?1,?2,?3,?4)",
            rusqlite::params![id, code, n, flag],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    drop(conn);
    std::fs::write(root.join("lines.csv"), csv).unwrap();
    std::fs::write(root.join("rates.csv"), "id,code,rate\nr1,A,1.5\nr2,B,2\n").unwrap();
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"casting lines",
            "sources":[
                {"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":string("id"),"code":string("code"),"n":string("n"),"flag":string("flag")}}},
                {"id":"rates","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":string("id"),"code":string("code"),"rate":string("rate")}}}
            ],
            "relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":["code"],
                "to_keys":["code"],"cardinality":"many_to_one"}],
            "outputs":[{"id":"cast","anchor":"lines","columns":[
                {"name":"id","expr":field("lines","id",&[])},
                {"name":"rate","expr":field("rates","rate",&["rate"])},
                {"name":"n","expr":{"op":"cast","expr":field("lines","n",&[]),"data_type":{"kind":"int64"}}},
                {"name":"flag","expr":{"op":"cast","expr":field("lines","flag",&[]),"data_type":{"kind":"boolean"}}}
            ]}]
        })
        .to_string(),
    )
    .unwrap();
    let bind = |sql: bool, name: &str| {
        if sql {
            binding(db.clone(), "sqlite", json!({"table": name}))
        } else {
            binding(root.join(format!("{name}.csv")), "csv", json!({}))
        }
    };
    let bindings = Bindings::from([
        ("lines".into(), bind(anchor_sql, "lines")),
        ("rates".into(), bind(rates_sql, "rates")),
    ]);
    Fx {
        policy: policy(&root),
        dir,
        recipe,
        bindings,
    }
}

/// The first diagnostic as `status code subject | message`, or a hang.
fn run_with(fx: Fx, control: impl Cancellation + Send + 'static) -> String {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let report = ExecutionContext::default().run_bundle(
            &fx.recipe,
            &fx.bindings,
            &fx.policy,
            &fx.dir.path().join("bundle"),
            &control,
        );
        let _ = send.send(describe(&report));
    });
    receive
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|_| "HANG: no result in 60 s".into())
}
fn run(fx: Fx) -> String {
    run_with(fx, AtomicBool::new(false))
}
fn describe(report: &RunReport) -> String {
    match report.diagnostics.first() {
        Some(d) if report.status.as_str() == "failed" => format!(
            "failed {} {} | {}",
            d.code,
            d.subject.as_deref().unwrap_or("-"),
            d.message
        ),
        _ => report.status.to_string(),
    }
}

fn same_file(rows: usize, batch_rows: usize) -> Fx {
    let mut fx = casting(rows, NONE, NONE, true, true);
    fx.policy.placement = Placement::PreferSource;
    limits(
        &mut fx,
        json!({"target_bytes": 0, "batch_rows": batch_rows}),
    );
    fx
}

#[test]
fn a_streamed_sqlite_anchor_beside_a_target_queried_in_the_same_file_completes() {
    assert_eq!(run(same_file(10, 4)), "succeeded_with_unresolved");
    assert_eq!(run(same_file(3000, 700)), "succeeded_with_unresolved");
    assert_eq!(run(same_file(3000, 8192)), "succeeded_with_unresolved");
}

#[test]
fn the_first_failing_batch_of_a_sqlite_anchor_decides_the_error() {
    for (anchor_sql, rates_sql) in [(true, false), (true, true), (false, true)] {
        let mut fx = casting(400, 10, 69, anchor_sql, rates_sql);
        fx.policy.placement = Placement::PreferSource;
        limits(&mut fx, json!({"batch_rows": 64}));
        let out = run(fx);
        assert!(
            out.starts_with("failed INVALID_CAST output:cast/column:n "),
            "{anchor_sql} {rates_sql}: {out}"
        );
    }
}

#[test]
fn an_output_budget_spent_before_a_bad_line_wins() {
    let mut fx = casting(2000, 60, NONE, false, false);
    limits(&mut fx, json!({"output_bytes": 3000}));
    let out = run(fx);
    assert!(out.starts_with("failed RESOURCE_LIMIT "), "{out}");
}

/// Cuts the spill file of the rates target at the record keyed `marker` when
/// the run enters its join phase, so fetching that record fails later.
#[cfg(target_os = "linux")]
struct CutSpill {
    flag: AtomicBool,
    marker: String,
}
#[cfg(target_os = "linux")]
impl Cancellation for CutSpill {
    fn flag(&self) -> &AtomicBool {
        &self.flag
    }
    fn entered(&self, phase: RunPhase) {
        if phase != RunPhase::Join {
            return;
        }
        let mut cut = 0;
        for entry in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
            let Ok(target) = std::fs::read_link(entry.path()) else {
                continue;
            };
            if !target.to_string_lossy().contains("iresiphi-spill-") {
                continue;
            }
            let data = std::fs::read(entry.path()).unwrap();
            let marker = self.marker.as_bytes();
            let Some(at) = data.windows(marker.len()).position(|w| w == marker) else {
                continue;
            };
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(entry.path())
                .unwrap();
            file.set_len(at as u64).unwrap();
            cut += 1;
        }
        assert!(cut > 0, "no spill file to cut");
    }
}

/// 1,200 JSON lines with a spilled rate per line; line 0 fails its cast and
/// the spilled rate of line 700 cannot be read.
#[cfg(target_os = "linux")]
fn spilled(batch_rows: usize) -> (Fx, CutSpill) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let lines: Vec<Json> = (0..1200)
        .map(|i| {
            json!({"id": format!("L{i:05}"), "code": format!("K{i:05}"),
                   "n": if i == 0 { "x".to_owned() } else { i.to_string() }})
        })
        .collect();
    std::fs::write(root.join("lines.json"), serde_json::to_vec(&lines).unwrap()).unwrap();
    let mut rates = String::from("id,code,rate\n");
    for i in 0..1200 {
        rates.push_str(&format!("r{i:05},K{i:05},{}.5\n", i % 7));
    }
    std::fs::write(root.join("rates.csv"), rates).unwrap();
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"spilled rates",
            "sources":[
                {"id":"lines","identity":["id"],"grain":["id"],"projection":{"array":"","fields":{
                    "id":string("/id"),"code":string("/code"),"n":string("/n")}}},
                {"id":"rates","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":string("id"),"code":string("code"),
                    "rate":{"path":"rate","data_type":{"kind":"decimal"}}}}}
            ],
            "relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":["code"],
                "to_keys":["code"],"cardinality":"many_to_one"}],
            "outputs":[{"id":"cast","anchor":"lines","columns":[
                {"name":"id","expr":field("lines","id",&[])},
                {"name":"rate","expr":field("rates","rate",&["rate"])},
                {"name":"n","expr":{"op":"cast","expr":field("lines","n",&[]),"data_type":{"kind":"int64"}}}
            ]}]
        })
        .to_string(),
    )
    .unwrap();
    let bindings = Bindings::from([
        (
            "lines".into(),
            binding(root.join("lines.json"), "json", json!({})),
        ),
        (
            "rates".into(),
            binding(root.join("rates.csv"), "csv", json!({})),
        ),
    ]);
    let mut fx = Fx {
        policy: policy(&root),
        dir,
        recipe,
        bindings,
    };
    limits(
        &mut fx,
        json!({"batch_rows": batch_rows, "target_bytes": 4096}),
    );
    let cut = CutSpill {
        flag: AtomicBool::new(false),
        marker: "K00700".into(),
    };
    (fx, cut)
}

#[test]
#[cfg(target_os = "linux")]
fn a_failed_read_of_spilled_records_outranks_earlier_lines_of_its_batch() {
    // One batch: the sequential run reads every spilled rate of the batch
    // before its first line.
    let (fx, cut) = spilled(1024);
    let out = run_with(fx, cut);
    assert!(
        out.starts_with(
            "failed RESOURCE_LIMIT - | temporary file for a source over limits.target_bytes"
        ),
        "{out}"
    );
    // Line 0's batch reads fine; its cast fails before line 700's batch.
    let (fx, cut) = spilled(512);
    let out = run_with(fx, cut);
    assert!(
        out.starts_with("failed INVALID_CAST output:cast/column:n "),
        "{out}"
    );
}

/// A one-sheet workbook of inline strings.
fn workbook(path: &Path, sheet: &str, rows: usize, prefix: &str) {
    use std::io::Write;
    let mut data = String::from(
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>id</t></is></c><c r="B1" t="inlineStr"><is><t>v</t></is></c></row>"#,
    );
    for i in 0..rows {
        let r = i + 2;
        data.push_str(&format!(
            r#"<row r="{r}"><c r="A{r}" t="inlineStr"><is><t>{prefix}{i:05}</t></is></c><c r="B{r}" t="inlineStr"><is><t>value {i} of {prefix}</t></is></c></row>"#
        ));
    }
    let parts = [
        ("[Content_Types].xml", r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#.to_owned()),
        ("_rels/.rels", r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_owned()),
        ("xl/workbook.xml", format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="{sheet}" sheetId="1" r:id="rId1"/></sheets></workbook>"#)),
        ("xl/_rels/workbook.xml.rels", r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#.to_owned()),
        ("xl/worksheets/sheet1.xml", format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{data}</sheetData></worksheet>"#)),
    ];
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, content) in parts {
        zip.start_file(name, options).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn expanded(path: &Path) -> usize {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().size() as usize)
        .sum()
}

#[test]
fn workbook_expansion_spent_across_workbooks_outranks_a_missing_sheet() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    workbook(&root.join("w1.xlsx"), "S1", 2500, "A");
    workbook(&root.join("w2.xlsx"), "S2", 2500, "B");
    let largest = expanded(&root.join("w1.xlsx")).max(expanded(&root.join("w2.xlsx")));
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"two workbooks",
            "sources":[
                {"id":"w1","identity":["id"],"grain":["id"],"projection":{"fields":{"id":string("id"),"v":string("v")}}},
                {"id":"w2","identity":["id"],"grain":["id"],"projection":{"fields":{"id":string("id"),"v":string("v")}}}
            ],
            "outputs":[
                {"id":"o1","anchor":"w1","columns":[{"name":"id","expr":field("w1","id",&[])}]},
                {"id":"o2","anchor":"w2","columns":[{"name":"id","expr":field("w2","id",&[])}]}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let bindings = Bindings::from([
        (
            "w1".into(),
            binding(
                root.join("w1.xlsx"),
                "xlsx",
                json!({"sheet":"S1","header_row":1}),
            ),
        ),
        (
            "w2".into(),
            binding(
                root.join("w2.xlsx"),
                "xlsx",
                json!({"sheet":"MISSING","header_row":1}),
            ),
        ),
    ]);
    let mut fx = Fx {
        policy: policy(&root),
        dir,
        recipe,
        bindings,
    };
    // Either workbook fits; both together do not.
    limits(&mut fx, json!({"xlsx_bytes": largest + 1024}));
    let out = run(fx);
    assert!(out.starts_with("failed RESOURCE_LIMIT source:w2 "), "{out}");
}

/// 200 customers allocated one area target by a cast weight; customer 50's
/// weight is not a decimal.
fn allocating(bad: Option<usize>) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let mut customers = String::from("id,area,w\n");
    for i in 0..200 {
        let w = if Some(i) == bad { "not_dec" } else { "1" };
        customers.push_str(&format!("C{i:04},North,{w}\n"));
    }
    std::fs::write(root.join("customers.csv"), customers).unwrap();
    std::fs::write(
        root.join("targets.csv"),
        "area,month,goal\nNorth,2026-01,1000.00\n",
    )
    .unwrap();
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"allocated goal",
            "required_capabilities":["population","allocation"],
            "sources":[
                {"id":"customers","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":string("id"),"area":string("area"),"w":string("w")}}},
                {"id":"targets","identity":["area","month"],"grain":["area","month"],"projection":{"fields":{
                    "area":string("area"),"month":string("month"),
                    "goal":{"path":"goal","data_type":{"kind":"decimal"}}}}}
            ],
            "populations":[{"id":"members","recipients":"customers",
                "period":{"field":"month","calendar":"month","from":{"source":"targets","field":"month"}}}],
            "relationships":[{"id":"area_target","from":"members","to":"targets",
                "from_keys":["area","month"],"to_keys":["area","month"],"cardinality":"many_to_one"}],
            "outputs":[{"id":"out","anchor":"members",
                "allocations":[{"name":"share","quantity":{"source":"targets","field":"goal"},
                    "partition":["area","month"],"via":"area_target",
                    "weight":{"op":"cast","expr":field("members","w",&[]),"data_type":{"kind":"decimal"}},
                    "scale":2,"residual":"largest_remainder"}],
                "columns":[
                    {"name":"id","expr":field("members","id",&[])},
                    {"name":"month","expr":field("members","month",&[])}
                ]}]
        })
        .to_string(),
    )
    .unwrap();
    let bindings = Bindings::from([
        (
            "customers".into(),
            binding(root.join("customers.csv"), "csv", json!({})),
        ),
        (
            "targets".into(),
            binding(root.join("targets.csv"), "csv", json!({})),
        ),
    ]);
    Fx {
        policy: policy(&root),
        dir,
        recipe,
        bindings,
    }
}

#[test]
fn retained_bytes_spent_by_early_allocation_entries_outrank_a_later_bad_weight() {
    // Measure what the sources retain and what one entry adds.
    let clean = allocating(None);
    let report = ExecutionContext::default().run(
        &clean.recipe,
        &clean.bindings,
        &clean.policy,
        &AtomicBool::new(false),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let entry = report.manifest["allocations"]["out"]["share"]["entry_bytes"]
        .as_u64()
        .unwrap() as usize
        / 200;
    let past_sources = |retained: usize| {
        let mut fx = allocating(None);
        limits(&mut fx, json!({"retained_bytes": retained}));
        let report = ExecutionContext::default().run(
            &fx.recipe,
            &fx.bindings,
            &fx.policy,
            &AtomicBool::new(false),
        );
        report.status.as_str() != "failed" || report.diagnostics[0].phase.as_str() != "source"
    };
    let (mut low, mut high) = (0usize, 1 << 20);
    while low < high {
        let mid = (low + high) / 2;
        if past_sources(mid) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    // Room for about five entries, in one batch with the bad weight.
    let mut fx = allocating(Some(50));
    limits(
        &mut fx,
        json!({"retained_bytes": low + entry.max(1) * 5, "batch_rows": 200}),
    );
    let out = run(fx);
    assert!(
        out.starts_with("failed RESOURCE_LIMIT output:out/allocation:share "),
        "{out}"
    );
}

/// `count` lines whose group and context value come from `line`, summarised by group.
fn grouped(count: usize, line: impl Fn(usize) -> (String, String)) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let mut csv = String::from("id,g,v\n");
    for i in 0..count {
        let (group, value) = line(i);
        csv.push_str(&format!("L{i},{group},{value}\n"));
    }
    std::fs::write(root.join("lines.csv"), csv).unwrap();
    let recipe = Recipe::from_json(
        &json!({
            "format_version":"0.1","name":"grouped lines","relationships":[],
            "sources":[{"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                "id":string("id"),"g":string("g"),
                "v":{"path":"v","data_type":{"kind":"string"},"nullable":true}}}}],
            "outputs":[{"id":"o","anchor":"lines","group_by":["g"],
                "columns":[{"name":"g","expr":field("lines","g",&[])}],
                "aggregates":[
                    {"name":"v","function":"max","context":true,"expr":field("lines","v",&[])},
                    {"name":"n","function":"count_records","expr":field("lines","id",&[])}
                ]}]
        })
        .to_string(),
    )
    .unwrap();
    Fx {
        policy: policy(&root),
        bindings: Bindings::from([(
            "lines".into(),
            binding(
                root.join("lines.csv"),
                "csv",
                json!({"null_tokens": ["NULL"]}),
            ),
        )]),
        dir,
        recipe,
    }
}

#[test]
fn the_first_failing_group_decides_the_error() {
    // The first bad group is much the largest, so a later one is reduced sooner.
    let fx = grouped(40_000, |i| match i % 40 {
        0 => ("g2".into(), (i % 3).to_string()),
        1 => ("g3".into(), (i % 5).to_string()),
        2..30 => ("g1".into(), (i % 2).to_string()),
        _ => ("g0".into(), "same".into()),
    });
    let out = run(fx);
    assert!(
        out.starts_with("failed CONTEXT_NOT_CONSTANT ")
            && out.contains("2 different values in one group of 28000 lines"),
        "{out}"
    );
}

#[test]
fn groups_shared_out_to_workers_come_back_in_key_order_with_their_nulls_counted() {
    let count = 20_000;
    let fx = grouped(count, |i| {
        let group = (count - i) % 1000;
        let value = if i < 3000 { "NULL" } else { "v" };
        (format!("g{group:04}"), value.into())
    });
    let report = ExecutionContext::default().run(
        &fx.recipe,
        &fx.bindings,
        &fx.policy,
        &AtomicBool::new(false),
    );
    assert_ne!(report.status.as_str(), "failed", "{:?}", report.diagnostics);
    let rows: Vec<_> = report.tables["o"]
        .iter()
        .map(|row| (row["g"].clone(), row["n"].clone()))
        .collect();
    let expected: Vec<_> = (0..1000)
        .map(|n| {
            let group = Value::String {
                value: format!("g{n:04}").into(),
            };
            (group, Value::Int64 { value: "20".into() })
        })
        .collect();
    assert_eq!(rows, expected);
    let counts = &report.manifest["counts"]["o"];
    assert_eq!(counts["group_rows"], 1000);
    assert_eq!(counts["aggregate_null_inputs"]["v"], 3000);
}
