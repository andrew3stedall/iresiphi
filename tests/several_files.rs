//! One source read from several files, as though they were one, with each record's file
//! kept in its evidence.
#[path = "support/workbook.rs"]
#[allow(dead_code)]
mod workbook_support;
use iresiphi::{
    Counts, ExecutionContext, RunReport, draw,
    model::*,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

/// `lines` of sales, each with a shop that a lookup finds in `shops`.
struct Sales {
    root: PathBuf,
    _dir: tempfile::TempDir,
    recipe: Json,
    bindings: Bindings,
    policy: Policy,
}

const SHOPS: &str = "id,area\nS0,North\nS1,South\nS2,East\n";

fn source(id: &str, fields: &[(&str, &str)]) -> Json {
    let fields: serde_json::Map<_, _> = fields
        .iter()
        .map(|(name, kind)| {
            (
                name.to_string(),
                json!({"path": name, "data_type": {"kind": kind}}),
            )
        })
        .collect();
    json!({"id": id, "identity": ["id"], "grain": ["id"], "projection": {"fields": fields}})
}

impl Sales {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let own = |name: &str| json!({"name": name, "expr": {"op": "field", "source": "lines", "field": name}});
        let mut sales = Self {
            recipe: json!({"format_version": "0.1", "name": "sales", "sources": [
                    source("lines", &[("id", "string"), ("shop", "string"), ("amount", "decimal")]),
                    source("shops", &[("id", "string"), ("area", "string")])],
                "relationships": [{"id": "at", "from": "lines", "to": "shops", "from_keys": ["shop"],
                    "to_keys": ["id"], "cardinality": "many_to_one"}],
                "outputs": [{"id": "review", "anchor": "lines", "columns": [own("id"), own("amount"),
                    {"name": "area", "expr": {"op": "field", "source": "shops", "field": "area", "path": ["at"]}}]}]}),
            bindings: Bindings::new(),
            policy: serde_json::from_value(json!({"allowed_read_roots": [root],
                "allowed_output_roots": [root], "evidence": "full"}))
            .unwrap(),
            root,
            _dir: dir,
        };
        sales.bind("shops", "csv", json!({}), &[SHOPS]);
        sales
    }
    /// Write each text to a file of its own, and bind the source to all of them.
    fn bind(&mut self, source: &str, adapter: &str, settings: Json, files: &[impl AsRef<[u8]>]) {
        let files = files.iter().enumerate();
        let paths: Vec<_> = files
            .map(|(n, contents)| {
                let path = self.root.join(format!("{source}-{}.{adapter}", n + 1));
                std::fs::write(&path, contents).unwrap();
                path
            })
            .collect();
        let binding = json!({"path": paths, "adapter": adapter, "settings": settings});
        self.bindings
            .insert(source.into(), serde_json::from_value(binding).unwrap());
    }
    fn lines(files: &[&str]) -> Self {
        let mut sales = Self::new();
        sales.bind("lines", "csv", json!({}), files);
        sales
    }
    fn recipe(&self) -> Recipe {
        Recipe::from_json(&self.recipe.to_string()).unwrap()
    }
    fn run(&self) -> RunReport {
        let cancel = AtomicBool::new(false);
        ExecutionContext::default().run(&self.recipe(), &self.bindings, &self.policy, &cancel)
    }
    fn succeeds(&self) -> RunReport {
        let report = self.run();
        let status = report.status.as_str();
        assert_eq!(status, "succeeded", "{:?}", report.diagnostics);
        report
    }
    fn error(&self) -> Error {
        let mut report = self.run();
        assert_eq!(report.status.as_str(), "failed");
        report.diagnostics.remove(0)
    }
    /// The error found without reading any record.
    fn schema_error(&self) -> Option<Error> {
        let report = validate_bound(
            &self.recipe(),
            &self.bindings,
            &self.policy,
            DataChecks::None,
        );
        report.checks.into_iter().find_map(|check| check.diagnostic)
    }
}

fn locations(report: &RunReport) -> Vec<String> {
    let evidence = json!(report.evidence);
    let primary = evidence.as_array().unwrap().iter();
    primary
        .map(|line| line["source"]["location"].as_str().unwrap().to_owned())
        .collect()
}

fn column(report: &RunReport, output: &str, name: &str) -> Vec<String> {
    let rows = json!(report.tables[output]);
    let value = |row: &Json| match &row[name]["value"] {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    };
    rows.as_array().unwrap().iter().map(value).collect()
}

const JANUARY: &str = "id,shop,amount\nA1,S1,1.50\nA2,S2,2.50\n";
/// Its columns are in another order.
const FEBRUARY: &str = "amount,note,id,shop\n3.50,x,B1,S0\n";

#[test]
fn the_records_of_every_file_are_read_in_order_and_shown_before_and_after() {
    let sales = Sales::lines(&[JANUARY, FEBRUARY]);
    let recipe = sales.recipe();
    let explained = explain_bound(&recipe, &sales.bindings, &sales.policy);
    assert_eq!(explained["bound"]["feasible"], true);
    assert_eq!(explained["bound"]["reads"][0]["files"], 2);
    assert!(explained["bound"]["reads"][1].get("files").is_none());

    let report = sales.succeeds();
    assert_eq!(column(&report, "review", "id"), ["A1", "A2", "B1"]);
    assert_eq!(
        column(&report, "review", "area"),
        ["South", "East", "North"]
    );
    assert_eq!(
        locations(&report),
        ["file:1 record:2", "file:1 record:3", "file:2 record:2"]
    );
    let hash = |text: &str| -> String {
        let digest = Sha256::digest(text.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let hashes = [hash(JANUARY), hash(FEBRUARY)];
    let read = json!(report.manifest["sources"]["lines"]);
    assert_eq!(
        read["files"],
        json!([
            {"fingerprint": hashes[0], "bytes_read": JANUARY.len(), "rows": 2},
            {"fingerprint": hashes[1], "bytes_read": FEBRUARY.len(), "rows": 1},
        ])
    );
    assert_eq!(read["fingerprint"], hash(&hashes.concat()));
    assert_eq!(read["rows"], 3);
    assert_eq!(read["bytes_read"], JANUARY.len() + FEBRUARY.len());
    let evidence = json!(report.evidence);
    for (line, file) in [(0, 0), (1, 0), (2, 1)] {
        let reference = &evidence[line]["source"];
        assert_eq!(reference["fingerprint"], hashes[file]);
        assert_eq!(reference["binding"], read["binding"]);
    }

    let run = Counts {
        manifest: &json!(report.manifest),
        diagnostics: &report.diagnostics,
    };
    for run in [None, Some(run)] {
        let drawing = draw(&recipe, Some(&sales.bindings), run).unwrap();
        assert!(drawing.contains("lines-1.csv and 1 more"));
        assert!(drawing.contains("[\"Files\",\"lines-1.csv, lines-2.csv\"]"));
    }

    let other_order = Sales::lines(&[FEBRUARY, JANUARY]).succeeds();
    assert_eq!(column(&other_order, "review", "id"), ["B1", "A1", "A2"]);
}

#[test]
fn a_list_of_one_file_is_that_file() {
    let mut sales = Sales::lines(&[JANUARY]);
    let listed = sales.succeeds();
    let path = sales.bindings["lines"].path.first().clone();
    sales.bindings.get_mut("lines").unwrap().path = path.into();
    let named = sales.succeeds();
    assert_eq!(json!(listed.evidence), json!(named.evidence));
    assert_eq!(locations(&listed), ["record:2", "record:3"]);
    let read = |report: &RunReport| report.manifest["sources"]["lines"]["binding"].clone();
    assert_eq!(read(&listed), read(&named));
    assert!(listed.manifest["sources"]["lines"].get("files").is_none());
}

/// Files large and small, read whole, again in batches, and from disk, give what one file
/// with the same records gives.
#[test]
fn several_files_give_the_rows_of_one() {
    let mut one = String::from("id,shop,amount,note\n");
    let mut many = Vec::new();
    for records in [4000, 3, 0, 3500, 700] {
        let mut file = String::from("id,shop,amount,note\n");
        for _ in 0..records {
            let n = one.len();
            let note = "n".repeat(80);
            let record = format!("L{n},S{},{}.25,{note}\n", n % 3, n % 1000);
            one += &record;
            file += &record;
        }
        many.push(file);
    }
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    let shops = [
        "id,area\nS0,North\n",
        "id,area\nS1,South\nS2,East\n",
        "id,area\nS3,West\n",
    ];
    let one_shops = "id,area\nS0,North\nS1,South\nS2,East\nS3,West\n";
    let expected = {
        let mut sales = Sales::lines(&[one.as_str()]);
        sales.bind("shops", "csv", json!({}), &[one_shops]);
        sales.succeeds()
    };
    let mut sales = Sales::lines(&many);
    sales.bind("shops", "csv", json!({}), &shops);
    let whole = sales.succeeds();
    assert_eq!(whole.tables, expected.tables);
    let found = locations(&whole);
    assert_eq!(found.len(), 8203);
    assert_eq!(found[4000], "file:2 record:2");
    assert_eq!(found[8202], "file:5 record:701");

    sales.policy.limits.batch_rows = 700;
    let again = sales.succeeds();
    assert_eq!(again.tables, whole.tables);
    assert_eq!(json!(again.evidence), json!(whole.evidence));
}

/// The `n`th of many small files, with records that differ from those of the others.
fn small_file(n: usize, records: usize) -> String {
    let mut file = String::from("id,shop,amount\n");
    for record in 0..records {
        file += &format!("F{n}R{record},S{},{record}.25\n", (n + record) % 3);
    }
    file
}

fn small_files() -> Vec<String> {
    // Of different lengths, so that they do not finish in the order they start.
    (0..60).map(|n| small_file(n, 1 + n * 37 % 211)).collect()
}

/// Files read at the same time, each on a thread of its own, give what one file gives:
/// held whole, streamed in batches, and spilled.
#[test]
fn many_small_files_give_the_rows_of_one() {
    let many = small_files();
    assert!(many.iter().map(String::len).sum::<usize>() > 64 << 10);
    let mut one = String::from("id,shop,amount\n");
    many.iter()
        .for_each(|file| one += file.split_once('\n').unwrap().1);
    let shops: Vec<_> = (0..60)
        .map(|n| format!("id,area\nS{n},{}\n", format!("area {n} ").repeat(300)))
        .collect();
    let mut one_shops = String::from("id,area\n");
    shops
        .iter()
        .for_each(|file| one_shops += file.split_once('\n').unwrap().1);
    let mut single = Sales::lines(&[&one]);
    single.bind("shops", "csv", json!({}), &[one_shops]);
    let expected = single.succeeds();

    let mut sales = Sales::new();
    sales.bind("lines", "csv", json!({}), &many);
    sales.bind("shops", "csv", json!({}), &shops);
    let whole = sales.succeeds();
    assert_eq!(whole.tables, expected.tables);
    let places = many.iter().enumerate().flat_map(|(n, file)| {
        (2..=file.lines().count()).map(move |line| format!("file:{} record:{line}", n + 1))
    });
    assert_eq!(locations(&whole), places.collect::<Vec<_>>());
    let files = &whole.manifest["sources"]["lines"]["files"];
    for (n, file) in many.iter().enumerate() {
        assert_eq!(files[n]["rows"], file.lines().count() - 1);
        assert_eq!(files[n]["bytes_read"], file.len());
        let digest = Sha256::digest(file.as_bytes());
        let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(files[n]["fingerprint"], digest);
    }

    sales.policy.limits.batch_rows = 130;
    let again = sales.succeeds();
    assert_eq!(again.tables, whole.tables);
    assert_eq!(json!(again.evidence), json!(whole.evidence));
}

/// Whatever a thread meets first, the error is that of the first file with one.
#[test]
fn of_many_broken_files_the_first_is_reported() {
    let mut many = small_files();
    many[41] = "id,shop\nB1,S0\n".into();
    let mut sales = Sales::new();
    let mut message = |many: &[String]| {
        sales.bind("lines", "csv", json!({}), many);
        sales.error().message
    };
    let missing = "file 42 of 60: declared CSV column amount is not present in the source";
    assert!(message(&many).starts_with(missing));
    // A file before it, with a value that does not fit or a record that is cut short.
    many[17] += "B2,S0,many\n";
    assert!(message(&many).starts_with("file 18, record "));
    many[17] = "id,shop,amount\nB1\n".into();
    assert!(message(&many).starts_with("file 18 of 60: record 2 has 1 fields"));

    let mut sales = Sales::new();
    sales.bind("lines", "csv", json!({}), &small_files());
    std::fs::write(sales.root.join("lines-50.csv"), small_file(3, 2)).unwrap();
    let error = sales.error();
    assert_eq!(error.code, "DUPLICATE_IDENTITY");
    let places: Vec<_> = error.samples.iter().map(|r| r.location.as_str()).collect();
    assert_eq!(places[..2], ["file:4 record:2", "file:50 record:2"]);
}

#[test]
fn limits_count_many_files_as_they_count_a_few() {
    let many = small_files();
    let records: usize = many.iter().map(|file| file.lines().count() - 1).sum();
    let bytes: usize = many.iter().map(String::len).sum();
    let mut sales = Sales::new();
    sales.bind("lines", "csv", json!({}), &many);
    sales.policy.limits.anchor_rows = records - 1;
    assert_eq!(sales.error().code, "RESOURCE_LIMIT");
    sales.policy.limits.anchor_rows = records;
    sales.policy.limits.input_bytes = bytes + SHOPS.len() - 1;
    assert_eq!(sales.error().code, "RESOURCE_LIMIT");
    sales.policy.limits.input_bytes = bytes + SHOPS.len();
    sales.succeeds();
}

/// Records of files that several threads read keep their order.
#[test]
fn a_large_lookup_source_keeps_its_order() {
    let file = |name: &str, shops: usize| {
        let shop = |n: usize| format!("{name}{n},{}\n", format!("area {n} ").repeat(220));
        format!("id,area\n{}", (0..shops).map(shop).collect::<String>())
    };
    let area = "area 7 ".repeat(220);
    let mut sales = Sales::lines(&[&format!("id,shop,amount\nA1,{area},1.00\n")]);
    sales.recipe["relationships"][0]["to_keys"] = json!(["area"]);
    let (first, second) = (file("S", 200), file("T", 150));
    assert!(second.len() > 256 << 10, "read on several threads");
    sales.bind("shops", "csv", json!({}), &[first, second]);
    // Each file has a shop in the area, and they are found in the order of the files.
    let evidence = json!(sales.run().evidence);
    let found = evidence[0]["relationships"][0]["agreed_references"].as_array();
    let found: Vec<_> = found.unwrap().iter().map(|r| &r["location"]).collect();
    assert_eq!(found, ["file:1 record:9", "file:2 record:9"]);
}

#[test]
fn an_identity_is_one_record_of_all_the_files() {
    let again = "id,shop,amount\nA2,S0,9.00\n";
    let error = Sales::lines(&[JANUARY, again]).error();
    assert_eq!(error.code, "DUPLICATE_IDENTITY");
    let places: Vec<_> = error.samples.iter().map(|r| r.location.as_str()).collect();
    assert_eq!(places, ["file:1 record:3", "file:2 record:2"]);
}

#[test]
fn an_error_names_the_file_it_is_in() {
    let cases = [
        (
            "id,shop\nB1,S0\n",
            "file 2 of 2: declared CSV column amount is not present in the source",
        ),
        ("id,shop,amount\nB1\n", "file 2 of 2: record 2 has 1 fields"),
        ("id,shop,amount\nB1,S0,many\n", "file 2, record 2, "),
    ];
    for (file, expected) in cases {
        let error = Sales::lines(&[JANUARY, file]).error();
        assert!(error.message.starts_with(expected), "{}", error.message);
        assert_eq!(error.subject.as_deref(), Some("source:lines"));
    }
    // Found by looking at the headers only, too.
    let sales = Sales::lines(&[JANUARY, "id,shop\nB1,S0\n"]);
    let error = sales.schema_error().unwrap();
    assert!(
        error.message.starts_with("file 2 of 2: "),
        "{}",
        error.message
    );
    assert!(Sales::lines(&[JANUARY, FEBRUARY]).schema_error().is_none());

    let sales = Sales::lines(&[JANUARY, FEBRUARY]);
    std::fs::remove_file(sales.root.join("lines-2.csv")).unwrap();
    let error = sales.error();
    assert_eq!(error.code, "SOURCE_ACCESS");
    assert_eq!(error.message, "file 2 of 2: the bound file does not exist");

    let mut sales = Sales::lines(&[FEBRUARY, JANUARY]);
    sales.policy.limits.file_bytes = JANUARY.len() - 1;
    sales.bind("shops", "csv", json!({}), &["id,area\nS0,N\n"]);
    let error = sales.error();
    assert_eq!(error.code, "RESOURCE_LIMIT");
    assert!(
        error.message.starts_with("file 2 of 2: "),
        "{}",
        error.message
    );
}

#[test]
fn limits_count_all_the_files() {
    let mut sales = Sales::lines(&[JANUARY, FEBRUARY]);
    sales.policy.limits.anchor_rows = 2;
    assert_eq!(sales.error().code, "RESOURCE_LIMIT");
    sales.policy.limits.anchor_rows = 3;
    sales.succeeds();
    sales.policy.limits.input_bytes = JANUARY.len() + FEBRUARY.len() + SHOPS.len() - 1;
    assert_eq!(sales.error().code, "RESOURCE_LIMIT");
}

/// The sources are read at the same time and then counted one file after another, so the
/// first file for which there is no room is named, whichever limit it is beyond.
#[test]
fn a_shared_limit_names_the_first_file_beyond_it() {
    let line = |n: usize| format!("{{\"id\":\"L{n}\",\"shop\":\"S0\",\"amount\":\"{n}\"}}\n");
    let lines = [line(1), line(2), line(3)];
    let mut sales = Sales::new();
    sales.bind("lines", "ndjson", json!({}), &lines);
    let size = lines[0].len();
    for (room, message, subject) in [
        (size - 1, "file 1 of 3: ", "source:lines"),
        (2 * size - 1, "file 2 of 3: ", "source:lines"),
        (3 * size - 1, "file 3 of 3: ", "source:lines"),
        (3 * size, "", "source:shops"),
    ] {
        sales.policy.limits.input_bytes = room;
        let error = sales.error();
        assert_eq!(error.code, "RESOURCE_LIMIT");
        let expected = format!("{message}aggregate encoded input bytes");
        assert_eq!(error.message, expected, "{room}");
        assert_eq!(error.subject.as_deref(), Some(subject));
    }
    sales.policy.limits.input_bytes = 3 * size + SHOPS.len();
    sales.succeeds();
}

#[test]
fn a_list_that_cannot_be_read_as_one_source_is_refused() {
    let binding =
        |path: Json| serde_json::from_value::<Binding>(json!({"path": path, "adapter": "csv"}));
    let empty = binding(json!([])).unwrap_err().to_string();
    assert!(empty.contains("the list of files is empty"), "{empty}");
    let number = binding(json!(1)).unwrap_err().to_string();
    assert!(number.contains("a file, or a list of files"), "{number}");

    let mut sales = Sales::lines(&[JANUARY, FEBRUARY]);
    let mut paths: Vec<_> = sales.bindings["lines"].path.iter().cloned().collect();
    paths.push(paths[0].clone());
    sales.bindings.get_mut("lines").unwrap().path = paths.try_into().unwrap();
    for error in [sales.error(), sales.schema_error().unwrap()] {
        assert_eq!(error.code, "INVALID_BINDING");
        assert!(
            error.message.contains("file 3 is file 1 again"),
            "{}",
            error.message
        );
    }

    let mut sales = Sales::new();
    sales.bind("lines", "sqlite", json!({"table": "lines"}), &["", ""]);
    let error = sales.error();
    assert_eq!(error.code, "INVALID_BINDING");
    assert!(error.message.contains("one database"), "{}", error.message);
}

#[test]
fn settings_are_those_of_every_file() {
    let mut sales = Sales::new();
    let settings = json!({"header_row": 2, "leave_out": {"id": "Total"}});
    let january = format!("Sales\n{JANUARY}Total,,4.00\n");
    let february = "February\nid,shop,amount\nB1,S0,3.50\nTotal,,1.00\nTotal,,2.50\n";
    sales.bind("lines", "csv", settings, &[january.as_str(), february]);
    let report = sales.succeeds();
    let read = &report.manifest["sources"]["lines"];
    assert_eq!((&read["rows"], &read["left_out"]), (&json!(3), &json!(3)));
    let files = read["files"].as_array().unwrap();
    let left_out: Vec<_> = files.iter().map(|file| &file["left_out"]).collect();
    assert_eq!(left_out, [1, 2]);
    assert_eq!(
        locations(&report),
        ["file:1 record:3", "file:1 record:4", "file:2 record:3"]
    );
}

#[test]
fn workbooks_and_lines_of_json_can_be_several_too() {
    let mut sales = Sales::new();
    let lines = [
        "{\"id\":\"A1\",\"shop\":\"S1\",\"amount\":1.50}\n",
        "{\"id\":\"B1\",\"shop\":\"S0\",\"amount\":2.50}\n{\"id\":\"B2\",\"shop\":\"S0\",\"amount\":3.50}\n",
    ];
    sales.bind("lines", "ndjson", json!({}), &lines);
    let report = sales.succeeds();
    assert_eq!(
        column(&report, "review", "amount"),
        ["1.50", "2.50", "3.50"]
    );
    assert_eq!(
        locations(&report),
        ["file:1 line:1", "file:2 line:1", "file:2 line:2"]
    );

    // A workbook with one record, x of supplier A.
    let first = workbook_support::workbook_bytes(
        r#"<c r="B2" t="inlineStr"><is><t>7.00</t></is></c>"#,
        false,
    );
    let second = workbook_support::sheet_xml(
        None,
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>id</t></is></c><c r="B1" t="inlineStr"><is><t>amount</t></is></c><c r="C1" t="inlineStr"><is><t>supplier</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>y</t></is></c><c r="B2" t="inlineStr"><is><t>8.00</t></is></c><c r="C2" t="inlineStr"><is><t>B</t></is></c></row>"#,
    );
    let second = workbook_support::package(&workbook_support::workbook_parts(&second, false));
    let mut sales = Sales::new();
    sales.recipe["sources"][0]["projection"]["fields"]["shop"]["path"] = json!("supplier");
    sales.bind("shops", "csv", json!({}), &["id,area\nA,North\nB,South\n"]);
    let settings = json!({"sheet": "Review", "header_row": 1});
    sales.bind("lines", "xlsx", settings, &[first, second]);
    let report = sales.succeeds();
    assert_eq!(column(&report, "review", "amount"), ["7.00", "8.00"]);
    assert_eq!(column(&report, "review", "area"), ["North", "South"]);
    assert_eq!(locations(&report), ["file:1 Review!2", "file:2 Review!2"]);
}

/// Every level of a nested JSON file can be a source. Each is bound to the same files, and
/// each file is read once.
#[test]
fn levels_of_the_same_nested_files_are_read_together() {
    let invoices = |prefix: &str, count: usize| {
        let invoice = |n: usize| {
            let id = format!("{prefix}{n}");
            json!({"id": id, "lines": [{"id": format!("{id}-1"), "amount": "1.50"}, {"id": format!("{id}-2"), "amount": "2.00"}]})
        };
        json!({"invoices": (0..count).map(invoice).collect::<Vec<_>>()}).to_string()
    };
    let text = |path: &str, kind: &str| json!({"path": path, "data_type": {"kind": kind}});
    let field = |source: &str, name: &str| json!({"name": name, "expr": {"op": "field", "source": source, "field": name}});
    let mut sales = Sales::new();
    sales.bindings.clear();
    sales.recipe = json!({"format_version": "0.1", "name": "nested", "sources": [
            {"id": "invoices", "identity": ["id"], "grain": ["id"], "projection": {"array": "/invoices",
                "fields": {"id": text("/id", "string")}}},
            {"id": "lines", "identity": ["id"], "grain": ["id"], "projection": {"array": "/invoices",
                "each": [{"path": "/lines", "inherit": ["invoice"]}],
                "fields": {"id": text("/id", "string"), "amount": text("/amount", "decimal"),
                    "invoice": text("/id", "string")}}}],
        "relationships": [],
        "outputs": [
            {"id": "by_invoice", "anchor": "invoices", "columns": [field("invoices", "id")]},
            {"id": "by_line", "anchor": "lines", "columns": [field("lines", "id"), field("lines", "invoice")]}]});
    let files = [invoices("A", 2), invoices("B", 1)];
    sales.bind("invoices", "json", json!({}), &files);
    let same = sales.bindings["invoices"].clone();
    sales.bindings.insert("lines".into(), same);
    let report = sales.succeeds();
    assert_eq!(column(&report, "by_invoice", "id"), ["A0", "A1", "B0"]);
    assert_eq!(
        column(&report, "by_line", "invoice"),
        ["A0", "A0", "A1", "A1", "B0", "B0"]
    );
    assert!(locations(&report).contains(&"file:2 /invoices/0/lines/1".to_owned()));
    let sources = &report.manifest["sources"];
    let size: usize = files.iter().map(String::len).sum();
    assert_eq!(sources["lines"]["bytes_read"], size);
    assert_eq!(sources["invoices"]["bytes_read"], 0);
    assert_eq!(sources["invoices"]["shared_read"], json!(["lines"]));
    assert!(sales.schema_error().is_none());

    // One of them may read more files than the other.
    let first = sales.bindings["lines"].path.first().clone();
    sales.bindings.get_mut("lines").unwrap().path = first.into();
    let report = sales.succeeds();
    assert_eq!(column(&report, "by_invoice", "id"), ["A0", "A1", "B0"]);
    assert_eq!(column(&report, "by_line", "id").len(), 4);
    assert_eq!(
        report.manifest["sources"]["invoices"]["bytes_read"],
        files[1].len()
    );

    // A broken second file is named whichever source it is read for.
    std::fs::write(sales.root.join("invoices-2.json"), "{\"invoices\": [").unwrap();
    let same = sales.bindings["invoices"].clone();
    sales.bindings.insert("lines".into(), same);
    let error = sales.error();
    assert!(
        error.message.starts_with("file 2 of 2: "),
        "{}",
        error.message
    );
}

/// A document that is one record is found by its file alone.
#[test]
fn a_document_for_each_record() {
    let mut sales = Sales::new();
    for field in ["id", "shop", "amount"] {
        sales.recipe["sources"][0]["projection"]["fields"][field]["path"] =
            json!(format!("/{field}"));
    }
    let document =
        |id: &str, amount: &str| json!({"id": id, "shop": "S1", "amount": amount}).to_string();
    let files = [document("A1", "1.50"), document("A2", "2.50")];
    sales.bind("lines", "json", json!({}), &files);
    let report = sales.succeeds();
    assert_eq!(column(&report, "review", "id"), ["A1", "A2"]);
    assert_eq!(locations(&report), ["file:1", "file:2"]);
    let files = [document("A1", "1.50"), document("A2", "x")];
    sales.bind("lines", "json", json!({}), &files);
    let error = sales.error();
    assert!(error.message.starts_with("file 2, "), "{}", error.message);
}
