//! One recipe that reconciles invoices with a rate card, read from CSV, from JSON and from one PDF:
//! the rows of the tables have the labels of the invoice around them. The recipe is the same for
//! all three, and so are its results.
//!
//! `tests/fixtures/pdf_invoices.pdf` and `pdf_invoices.parity.json` are made here, with
//! `IRESIPHI_BLESS=1 cargo test --features pdf --test pdf_reconcile`. `tests/python_pdf.py` and
//! `bindings/node/test/pdf.test.js` read them too.
#![cfg(feature = "pdf")]
#[path = "support/pdf_tables.rs"]
mod drawn;
#[path = "support/pdf.rs"]
mod support;
use iresiphi::model::*;
use iresiphi::sink::read_bundle;
use iresiphi::validation::{DataChecks, explain_bound, validate_bound};
use iresiphi::{ExecutionContext, RunReport, RunStatus, inspect};
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use support::{HELVETICA, at, pages};

const HEADERS: &str = "invoice,date,total
INV-7,2026-12-31,1258.50
INV-8,2027-01-01,30.00
";
const LINES: &str = "invoice,date,line,item,quantity,amount
INV-7,2026-12-31,1,BOLT,100,1250.00
INV-7,2026-12-31,2,WASHER,10,5.50
INV-7,2026-12-31,3,GLUE,1,3.00
INV-8,2027-01-01,1,BOLT,2,26.00
INV-8,2027-01-01,2,WASHER,8,4.00
";
const RATES: &str = "item,valid_from,valid_to,rate
BOLT,2026-01-01,2026-12-31,12.50
BOLT,2027-01-01,,13.00
WASHER,2026-01-01,,0.50
";

/// The texts of one page: the labels above the table, its rows, and what is below.
fn page(labels: &[[&str; 2]], rows: &[[&str; 4]], below: &[(i32, i32, &str)]) -> String {
    let mut content = drawn::texts(below);
    for (down, [label, value]) in (60..).step_by(16).zip(labels) {
        content += &(at(350, down, label) + &at(460, down, value));
    }
    let names = [["No.", "Item code", "Qty", "Line total"]];
    let rows = || names.iter().chain(rows);
    let downs = (0..=rows().count()).map(|at| 200.0 + 20.0 * at as f64);
    content += &drawn::grid(
        &[50.0, 100.0, 250.0, 350.0, 450.0],
        &downs.collect::<Vec<_>>(),
    );
    for (down, row) in (214..).step_by(20).zip(rows()) {
        for (x, text) in [55, 105, 255, 355].into_iter().zip(row) {
            content += &at(x, down, text);
        }
    }
    content
}

fn number(invoice: &str) -> [&str; 2] {
    ["Invoice number", invoice]
}

/// Two invoices. The table of the first goes over two pages, and only the last of these has what
/// is due.
fn invoices() -> Vec<String> {
    let first = [number("INV-7"), ["Invoice date:", "31/12/2026"]];
    let second = [number("INV-8"), ["Invoice date:", "01/01/2027"]];
    vec![
        page(
            &first,
            &[
                ["1", "BOLT", "100", "1,250.00"],
                ["2", "WASHER", "10", "5.50"],
            ],
            &[],
        ),
        page(
            &first[..1],
            &[["3", "GLUE", "1", "3.00"]],
            &[(50, 300, "Total due"), (460, 300, "1,258.50")],
        ),
        page(
            &second,
            &[["1", "BOLT", "2", "26.00"], ["2", "WASHER", "8", "4.00"]],
            &[(50, 300, "Total due"), (460, 300, "30.00")],
        ),
    ]
}

fn file(contents: &[String]) -> Vec<u8> {
    let all: Vec<_> = contents.iter().map(|page| ("", page.as_str())).collect();
    pages(HELVETICA, &all, &[])
}

/// The two invoices as JSON documents.
fn documents() -> [String; 2] {
    let rows = |text: &str| -> Vec<Vec<String>> {
        let rows = text.lines().skip(1);
        rows.map(|row| row.split(',').map(str::to_owned).collect())
            .collect()
    };
    let lines = rows(LINES);
    let of = |header: &Vec<String>| {
        let own = lines.iter().filter(|line| line[0] == header[0]);
        let own = own.map(|line| {
            json!({"line": line[2].parse::<i64>().unwrap(), "item": line[3],
                "quantity": line[4], "amount": line[5]})
        });
        let document = json!({"invoice": header[0], "date": header[1], "total": header[2],
            "lines": own.collect::<Vec<_>>()});
        document.to_string()
    };
    let headers = rows(HEADERS);
    [of(&headers[0]), of(&headers[1])]
}

fn field(path: &str, kind: &str, header: bool) -> Json {
    json!({"path": path, "data_type": {"kind": kind}, "nullable": path == "valid_to", "header": header})
}

fn read(source: &str, name: &str, path: &[&str]) -> Json {
    json!({"op": "field", "source": source, "field": name, "path": path})
}

/// Each line with what it should cost, and each invoice with what its lines cost together.
fn document() -> Json {
    let expected = json!({"op": "multiply", "left": read("lines", "quantity", &[]),
        "right": read("rates", "rate", &["lines_rates"])});
    let mut columns: Vec<_> = ["invoice", "line", "date", "item", "amount"]
        .map(|name| json!({"name": name, "expr": read("lines", name, &[])}))
        .into();
    columns.push(json!({"name": "expected", "expr": expected}));
    columns.push(json!({"name": "difference", "expr": {"op": "subtract",
        "left": read("lines", "amount", &[]), "right": expected}}));
    columns.push(json!({"name": "total", "expr": read("headers", "total", &["lines_headers"])}));
    json!({
        "format_version": "0.1", "name": "invoices",
        "sources": [
            {"id": "headers", "identity": ["invoice"], "grain": ["invoice"], "projection": {"fields": {
                "invoice": field("/invoice", "string", false), "date": field("/date", "date", false),
                "total": field("/total", "decimal", false)}}},
            {"id": "lines", "identity": ["invoice", "line"], "grain": ["invoice", "line"],
                "projection": {"array": "/lines", "fields": {
                    "invoice": field("/invoice", "string", true), "date": field("/date", "date", true),
                    "line": field("/line", "int64", false), "item": field("/item", "string", false),
                    "quantity": field("/quantity", "decimal", false),
                    "amount": field("/amount", "decimal", false)}}},
            {"id": "rates", "identity": ["item", "valid_from"], "grain": ["item", "valid_from"],
                "projection": {"fields": {
                    "item": field("item", "string", false), "valid_from": field("valid_from", "date", false),
                    "valid_to": field("valid_to", "date", false), "rate": field("rate", "decimal", false)}}}
        ],
        "relationships": [
            {"id": "lines_headers", "from": "lines", "to": "headers", "cardinality": "many_to_one",
                "from_keys": ["invoice"], "to_keys": ["invoice"]},
            {"id": "lines_rates", "from": "lines", "to": "rates", "cardinality": "many_to_one",
                "from_keys": ["item"], "to_keys": ["item"], "range_keys": [{"bounds": "inclusive",
                    "lower": "valid_from", "upper": "valid_to", "value": "date"}]}
        ],
        "outputs": [
            {"id": "by_invoice", "anchor": "lines", "group_by": ["invoice"], "columns": columns,
                "aggregates": [
                    {"name": "billed", "function": "sum", "expr": read("by_invoice", "amount", &[])},
                    {"name": "due", "function": "min", "context": true,
                        "expr": read("by_invoice", "total", &[])}]},
            {"id": "found", "anchor": "lines", "columns": columns}
        ]
    })
}

fn recipe() -> Recipe {
    support::recipe(document())
}

/// The files of the test in one folder, with the bindings of the recipe to them.
struct Case {
    dir: tempfile::TempDir,
    pdf: Vec<u8>,
}

impl Case {
    fn new(pdf: Vec<u8>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let case = Self { dir, pdf };
        let [first, second] = documents();
        let texts = [
            ("headers.csv", HEADERS),
            ("lines.csv", LINES),
            ("rates.csv", RATES),
            ("1.json", &first),
            ("2.json", &second),
        ];
        for (name, text) in texts {
            std::fs::write(case.path(name), text).unwrap();
        }
        std::fs::write(case.path("invoices.pdf"), &case.pdf).unwrap();
        case
    }

    fn of(contents: &[String]) -> Self {
        Self::new(file(contents))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn binding(&self, names: &[&str], adapter: &str, settings: Json) -> Binding {
        let paths: Vec<_> = names.iter().map(|name| self.path(name)).collect();
        Binding {
            path: paths.try_into().unwrap(),
            adapter: Adapter::named(adapter).unwrap(),
            settings: serde_json::from_value(settings).unwrap(),
        }
    }

    fn bindings(&self, headers: Binding, lines: Binding) -> Bindings {
        let rates = self.binding(&["rates.csv"], "csv", json!({}));
        [("headers", headers), ("lines", lines), ("rates", rates)]
            .map(|(id, binding)| (id.to_owned(), binding))
            .into()
    }

    fn csv(&self) -> Bindings {
        let csv = |name| self.binding(&[name], "csv", json!({}));
        self.bindings(csv("headers.csv"), csv("lines.csv"))
    }

    fn json(&self) -> Bindings {
        let json = || self.binding(&["1.json", "2.json"], "json", json!({}));
        self.bindings(json(), json())
    }

    fn pdf(&self) -> Bindings {
        let of = |settings| self.binding(&["invoices.pdf"], "pdf", settings);
        self.bindings(of(of_headers()), of(of_lines()))
    }

    /// The bindings to the PDF, with another setting of the lines. None takes it away.
    fn with(&self, key: &str, value: impl Into<Option<Json>>) -> Bindings {
        let mut bindings = self.pdf();
        let settings = &mut bindings.get_mut("lines").unwrap().settings;
        match value.into() {
            Some(value) => settings.insert(key.into(), value),
            None => settings.remove(key),
        };
        bindings
    }

    fn policy(&self) -> Policy {
        let root = self.path("");
        Policy {
            allowed_read_roots: vec![root.clone()],
            allowed_output_roots: vec![root],
            evidence: Evidence::Full,
            ..Policy::default()
        }
    }

    fn run(&self, recipe: &Recipe, bindings: &Bindings) -> RunReport {
        support::run(recipe, bindings, &self.policy())
    }

    fn error(&self, recipe: &Recipe, bindings: &Bindings) -> Error {
        let report = self.run(recipe, bindings);
        assert_eq!(report.status, RunStatus::Failed);
        report.diagnostics[0].clone()
    }
}

fn of_headers() -> Json {
    json!({
        "mode": "document", "ocr": "never", "field_bboxes": true, "units": "points",
        "labels": {"invoice": {"text": "Invoice number"}, "date": {"text": "Invoice date"},
            "total": {"text": "Total due", "box": [300, 420, -2, 14]}},
        "starts_at": "invoice", "date_format": "DD/MM/YYYY", "number_format": {"thousands": ","},
    })
}

fn of_lines() -> Json {
    json!({
        "mode": "table", "ocr": "never", "field_bboxes": true, "units": "points",
        "labels": {"invoice": {"text": "Invoice number"}, "date": {"text": "Invoice date"}},
        "starts_at": "invoice", "continuation": "repeated_header",
        "columns": {"line": "No.", "item": "Item code", "quantity": "Qty", "amount": "Line total"},
        "date_format": "DD/MM/YYYY", "number_format": {"thousands": ","},
    })
}

/// The values of these columns, with `-` for one without.
fn values(report: &RunReport, output: &str, names: &[&str]) -> Vec<Vec<String>> {
    assert!(
        report.status != RunStatus::Failed,
        "{:?}",
        report.diagnostics
    );
    let rows = report.tables[output].iter().map(|row| {
        let row = json!(row);
        let text = |name: &&str| row[*name]["value"].as_str().unwrap_or("-").to_owned();
        names.iter().map(text).collect()
    });
    rows.collect()
}

#[test]
fn csv_json_and_pdf_give_the_same() {
    let (case, recipe) = (Case::of(&invoices()), recipe());
    let reports = [case.csv(), case.json(), case.pdf()].map(|own| case.run(&recipe, &own));
    let [csv, json, pdf] = &reports;
    let columns = [
        "invoice",
        "line",
        "date",
        "item",
        "expected",
        "difference",
        "total",
        "_status",
    ];
    let wanted = [
        [
            "INV-7",
            "1",
            "2026-12-31",
            "BOLT",
            "1250.00",
            "0.00",
            "1258.50",
            "matched",
        ],
        [
            "INV-7",
            "2",
            "2026-12-31",
            "WASHER",
            "5.00",
            "0.50",
            "1258.50",
            "matched",
        ],
        [
            "INV-7",
            "3",
            "2026-12-31",
            "GLUE",
            "-",
            "-",
            "1258.50",
            "unmatched",
        ],
        [
            "INV-8",
            "1",
            "2027-01-01",
            "BOLT",
            "26.00",
            "0.00",
            "30.00",
            "matched",
        ],
        [
            "INV-8",
            "2",
            "2027-01-01",
            "WASHER",
            "4.00",
            "0.00",
            "30.00",
            "matched",
        ],
    ];
    assert_eq!(values(pdf, "found", &columns), wanted);
    let billed = values(pdf, "by_invoice", &["invoice", "billed", "due"]);
    assert_eq!(
        billed,
        [["INV-7", "1258.50", "1258.50"], ["INV-8", "30.00", "30.00"]]
    );
    for other in [csv, json] {
        assert_eq!(other.status, RunStatus::SucceededWithUnresolved);
        assert_eq!(other.tables, pdf.tables);
        assert_eq!(other.manifest["recipe_hash"], pdf.manifest["recipe_hash"]);
        assert_eq!(
            other.manifest["output_schema"],
            pdf.manifest["output_schema"]
        );
    }
    assert_eq!(pdf.manifest["recipe_hash"], json!(recipe.hash().unwrap()));
    let sources = &pdf.manifest["sources"];
    assert_eq!(sources["headers"]["shared_read"], json!(["lines"]));
    let tables = &sources["lines"]["tables"];
    assert_eq!(
        [&tables["documents"], &tables["documents_without_rows"]],
        [2, 0]
    );
    assert_eq!(tables["continued_parts"], 1);
    assert_eq!(sources["lines"]["labels"]["invoice"]["found"], 3);
}

/// The evidence of the line of an output, by its position.
fn line_of(evidence: &[Json], at: usize) -> &Json {
    let of_lines = evidence.iter().filter(|record| record["output"] == "found");
    of_lines.clone().nth(at).unwrap()
}

#[test]
fn evidence_says_where_each_line_and_its_labels_are() {
    let (case, recipe) = (Case::of(&invoices()), recipe());
    let report = case.run(&recipe, &case.pdf());
    // On the second page the invoice number is there again, and the date only on the first.
    for (at, location, pages) in [
        (0, "page:1 table:1 row:2", [1, 1, 1]),
        (2, "page:2 table:1 row:2", [2, 1, 2]),
        (3, "page:3 table:1 row:2", [3, 3, 3]),
    ] {
        let line = line_of(&report.evidence, at);
        assert_eq!(line["source"]["location"], location);
        let places = &line["field_locations"];
        let of = |name: &str| {
            assert_eq!(places[name].as_array().unwrap().len(), 1, "{name}");
            places[name][0]["page"].clone()
        };
        assert_eq!(["invoice", "date", "amount"].map(of), pages);
    }
    let unresolved = line_of(&report.evidence, 2);
    assert_eq!(unresolved["status"], "unmatched");
    let amount = &unresolved["field_locations"]["amount"][0]["bbox"];
    assert_eq!(amount, &json!(["350.00", "220.00", "450.00", "240.00"]));
    let number = &unresolved["field_locations"]["invoice"][0]["bbox"];
    assert_eq!([&number[0], &number[3]], ["460.00", "62.48"]);
}

#[test]
fn a_bundle_keeps_the_places() {
    let (case, recipe) = (Case::of(&invoices()), recipe());
    let memory = case.run(&recipe, &case.pdf());
    let folder = case.path("bundle");
    let never = AtomicBool::new(false);
    let report = ExecutionContext::default().run_bundle(
        &recipe,
        &case.pdf(),
        &case.policy(),
        &folder,
        &never,
    );
    assert!(report.diagnostics.iter().all(|each| each.code != "BUNDLE"));
    let tables = read_bundle(&folder).unwrap();
    for output in ["found", "by_invoice"] {
        assert_eq!(json!(tables[output]), json!(memory.tables[output]));
    }
    let kept = tables["_evidence"].iter().map(|row| {
        let Value::String { value } = &row["record_json"] else {
            panic!("{row:?}");
        };
        serde_json::from_str(value).unwrap()
    });
    let kept: Vec<Json> = kept.collect();
    assert_eq!(kept.len(), memory.evidence.len());
    for (kept, own) in kept.iter().zip(&memory.evidence) {
        assert!(own["field_locations"]["invoice"][0]["page"].is_u64());
        for name in ["output", "status", "field_locations"] {
            assert_eq!(kept[name], own[name]);
        }
        assert_eq!(kept["source"]["location"], own["source"]["location"]);
        // The invoice that a line finds has its places too, and a record of the rate card none.
        let found = kept["relationships"].as_array().unwrap();
        let found = found
            .iter()
            .flat_map(|each| each["candidates"].as_array().unwrap());
        for candidate in found {
            let is_of_pdf = candidate["reference"]["source"] == "headers";
            assert_eq!(candidate["field_locations"]["total"].is_array(), is_of_pdf);
        }
    }
}
/// The recipe with the lines as a flat file has them, which does not say that some repeat, and
/// with what is due on each line. With `adds`, that is added up.
fn flat(adds: bool) -> Recipe {
    let mut document = document();
    let projection = &mut document["sources"][1]["projection"];
    projection["array"] = Json::Null;
    for name in ["invoice", "date"] {
        projection["fields"][name]["header"] = json!(false);
    }
    projection["fields"]["due"] = field("/due", "decimal", false);
    if adds {
        let output = &mut document["outputs"][0];
        output["aggregates"] = json!([
            {"name": "due", "function": "sum", "expr": read("lines", "due", &[])}]);
    }
    support::recipe(document)
}

/// The labels of the lines with what is due.
fn with_due() -> Json {
    json!({"invoice": {"text": "Invoice number"}, "date": {"text": "Invoice date"},
        "due": {"text": "Total due", "box": [300, 420, -2, 14]}})
}

#[test]
fn a_label_that_repeats_is_not_added_up() {
    let case = Case::of(&invoices());
    let with_due = case.with("labels", with_due());
    let mut csv = case.csv();
    let (first, others) = LINES.split_once('\n').unwrap();
    let due = others.lines().map(|line| {
        let due = if line.starts_with("INV-7") {
            "1258.50"
        } else {
            "30.00"
        };
        format!("{line},{due}\n")
    });
    let text = format!("{first},due\n{}", due.collect::<String>());
    std::fs::write(case.path("due.csv"), text).unwrap();
    csv.insert("lines".into(), case.binding(&["due.csv"], "csv", json!({})));

    // The binding says it where the recipe does not, and changes neither the recipe nor its rows.
    let recipe = flat(false);
    let (of_csv, of_pdf) = (case.run(&recipe, &csv), case.run(&recipe, &with_due));
    assert_eq!(of_csv.status, RunStatus::SucceededWithUnresolved);
    assert_eq!(of_csv.tables, of_pdf.tables);
    for report in [&of_csv, &of_pdf] {
        assert_eq!(
            report.manifest["recipe_hash"],
            json!(recipe.hash().unwrap())
        );
    }

    let adds = flat(true);
    let error = case.error(&adds, &with_due);
    assert_eq!(error.code, "GRAIN_VIOLATION");
    assert!(error.message.contains("lines.due"), "{}", error.message);
    let policy = case.policy();
    for checks in [DataChecks::None, DataChecks::Full] {
        let report = validate_bound(&adds, &with_due, &policy, checks);
        assert_eq!(report.error().unwrap().code, "GRAIN_VIOLATION");
    }
    let explained = explain_bound(&adds, &with_due, &policy);
    assert_eq!(explained["bound"]["feasible"], false);
    assert_eq!(explained["bound"]["diagnostic"]["code"], "GRAIN_VIOLATION");

    // A recipe that says it itself is refused before any file is known.
    let mut document = document();
    document["sources"][1]["projection"]["fields"]["due"] = field("/due", "decimal", true);
    document["outputs"][0]["aggregates"] =
        json!([{"name": "due", "function": "sum", "expr": read("lines", "due", &[])}]);
    let error = Recipe::from_json(&document.to_string()).unwrap_err();
    assert_eq!(error.code, "GRAIN_VIOLATION");
}

fn refused(contents: &[String], message: &str) {
    let case = Case::of(contents);
    let error = case.error(&recipe(), &case.pdf());
    assert_eq!(error.code, "INVALID_PDF", "{}", error.message);
    assert!(error.message.contains(message), "{}", error.message);
}

#[test]
fn rows_of_another_document_are_not_taken() {
    // The end of the first table is above the number of the second invoice.
    let mut contents = invoices();
    let last = contents.remove(1);
    contents[0] += &drawn::texts(&[(50, 700, "Total due"), (460, 700, "1,258.50")]);
    let end = drawn::grid(&[50.0, 100.0, 250.0, 350.0, 450.0], &[10.0, 30.0, 50.0])
        + &drawn::texts(&[
            (55, 24, "No."),
            (105, 24, "Item code"),
            (255, 24, "Qty"),
            (355, 24, "Line total"),
            (55, 44, "3"),
            (105, 44, "GLUE"),
            (255, 44, "1"),
            (355, 44, "3.00"),
        ]);
    let mixed = [contents[0].clone(), end.clone() + &contents[1]];
    refused(&mixed, "page 2: table 1: a table is above the label");
    // Also when the table of the second one is on a later page.
    let labels = [number("INV-8"), ["Invoice date:", "01/01/2027"]];
    let only =
        end + &labels_of(&labels) + &drawn::texts(&[(50, 700, "Total due"), (460, 700, "30.00")]);
    refused(
        &[contents[0].clone(), only],
        "page 2: table 1: a table is above the label",
    );
    drop(last);
}

fn labels_of(labels: &[[&str; 2]]) -> String {
    let labels = (60..).step_by(16).zip(labels);
    labels
        .map(|(down, [label, value])| at(350, down, label) + &at(460, down, value))
        .collect()
}

#[test]
fn labels_can_be_below_the_table() {
    let foot = |number, due, rows: &[[&str; 4]]| {
        let below = [
            (50, 700, "Invoice number"),
            (200, 700, number),
            (50, 720, "Invoice date:"),
            (200, 720, "31/12/2026"),
            (50, 740, "Total due"),
            (460, 740, due),
        ];
        page(&[], rows, &below)
    };
    let case = Case::of(&[
        foot("INV-7", "5.00", &[["1", "BOLT", "1", "5.00"]]),
        foot("INV-8", "6.00", &[["1", "BOLT", "1", "6.00"]]),
    ]);
    let report = case.run(&recipe(), &case.pdf());
    let rows = values(&report, "found", &["invoice", "amount", "total"]);
    assert_eq!(rows, [["INV-7", "5.00", "5.00"], ["INV-8", "6.00", "6.00"]]);
}

#[test]
fn a_label_has_to_be_there_and_clear() {
    // Without the date, no row can have one.
    let mut contents = invoices();
    contents[2] = page(&[number("INV-8")], &[["1", "BOLT", "2", "26.00"]], &[]);
    let case = Case::of(&contents);
    let mut bindings = case.csv();
    bindings.insert("lines".into(), case.pdf()["lines"].clone());
    let error = case.error(&recipe(), &bindings);
    assert_eq!(error.code, "NULL_REQUIRED");
    assert!(
        error
            .remediation
            .unwrap()
            .contains("No page has the label date")
    );

    // All invoices count as one unless the binding says where another starts.
    let case = Case::of(&invoices());
    let mut bindings = case.with("starts_at", None);
    bindings.insert("headers".into(), case.csv()["headers"].clone());
    let error = case.error(&recipe(), &bindings);
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error.message.starts_with("page 3: label"),
        "{}",
        error.message
    );
}

#[test]
fn an_invoice_without_rows_is_counted() {
    let mut contents = invoices();
    let labels = [number("INV-9"), ["Invoice date:", "02/01/2027"]];
    contents
        .push(labels_of(&labels) + &drawn::texts(&[(50, 300, "Total due"), (460, 300, "0.00")]));
    let case = Case::of(&contents);
    let report = case.run(&recipe(), &case.pdf());
    assert_eq!(values(&report, "found", &["line"]).len(), 5);
    let tables = &report.manifest["sources"]["lines"]["tables"];
    assert_eq!(
        [&tables["documents"], &tables["documents_without_rows"]],
        [3, 1]
    );
}

#[test]
fn a_part_of_the_page_is_that_of_the_table() {
    let case = Case::of(&invoices());
    let whole = case.run(&recipe(), &case.pdf());
    let part = case.run(&recipe(), &case.with("crop", json!([0, 190, 612, 792])));
    assert_eq!(part.tables, whole.tables);
}

#[test]
fn settings_are_checked() {
    let case = Case::of(&invoices());
    let refused = |bindings: &Bindings, code: &str, message: &str| {
        let error = case.error(&recipe(), bindings);
        assert_eq!(error.code, code, "{}", error.message);
        assert!(error.message.contains(message), "{}", error.message);
    };
    for (key, value, message) in [
        (
            "labels",
            json!({"buyer": "right"}),
            "labels has buyer, which no field reads",
        ),
        (
            "labels",
            json!({"page": "right"}),
            "page is the place of a record",
        ),
        ("starts_at", json!(1), "starts_at must be a label"),
        (
            "columns",
            json!({"price": "Price"}),
            "columns has price, which no field reads",
        ),
        (
            "columns",
            json!({"invoice": "No."}),
            "columns has invoice, which no field reads",
        ),
        (
            "columns",
            json!({"line": " No."}),
            "how the table writes the name of line",
        ),
        (
            "columns",
            json!({"line": 1}),
            "how the table writes the name of line",
        ),
    ] {
        refused(&case.with(key, value), "INVALID_BINDING", message);
    }
    refused(
        &case.with(
            "columns",
            json!({"line": "No.", "item": "Code", "quantity": "Qty", "amount": "Line total"}),
        ),
        "INVALID_PROJECTION",
        "does not have Code",
    );
    for mode in ["words", "document"] {
        let message = "columns is only for mode";
        refused(&case.with("mode", json!(mode)), "INVALID_BINDING", message);
    }
    // What is said again as the default is the same.
    let mut said = case.with("header_row", json!(1));
    let labels = json!({"invoice": {"text": "Invoice number", "direction": "right"}, "date": {"text": "Invoice date"}});
    said.get_mut("lines")
        .unwrap()
        .settings
        .insert("labels".into(), labels);
    let own = case.run(&recipe(), &case.pdf());
    assert_eq!(case.run(&recipe(), &said).tables, own.tables);
}

/// Many invoices, each over `each` pages with one row.
fn many(invoices: usize, each: usize) -> Vec<String> {
    let mut all = Vec::new();
    for at in 0..invoices * each {
        let (invoice, line) = (format!("INV-{}", at / each), (at % each + 1).to_string());
        let labels = [number(&invoice), ["Invoice date:", "31/12/2026"]];
        let below = [(50, 300, "Total due"), (460, 300, "1.00")];
        all.push(page(&labels, &[[&line, "WASHER", "2", "1.00"]], &below));
    }
    all
}

#[test]
fn many_pages_give_the_same_on_every_thread() {
    for (invoices, each) in [(60, 1), (3, 20), (1, 60)] {
        let case = Case::of(&many(invoices, each));
        let report = case.run(&recipe(), &case.pdf());
        let rows = values(&report, "found", &["invoice", "line"]);
        let wanted =
            (0..60).map(|at| vec![format!("INV-{}", at / each), (at % each + 1).to_string()]);
        assert_eq!(rows, wanted.collect::<Vec<_>>());
        // Each row has the place of the number on its own page, and no more.
        for (at, record) in report.evidence.iter().take(60).enumerate() {
            let places = record["field_locations"]["invoice"].as_array().unwrap();
            assert_eq!((places.len(), &places[0]["page"]), (1, &json!(at + 1)));
        }
    }
}

#[test]
fn limits_hold_for_rows_that_wait() {
    let case = Case::of(&many(1, 60));
    let run = |change: &dyn Fn(&mut Limits)| {
        let mut policy = case.policy();
        change(&mut policy.limits);
        support::run(&recipe(), &case.pdf(), &policy)
    };
    let failed = |report: RunReport, message: &str| {
        assert_eq!(report.diagnostics[0].code, "RESOURCE_LIMIT");
        let text = &report.diagnostics[0].message;
        assert!(text.contains(message), "{text}");
    };
    assert_ne!(
        run(&|limits| limits.anchor_rows = 60).status,
        RunStatus::Failed
    );
    failed(run(&|limits| limits.anchor_rows = 59), "row count");
    failed(run(&|limits| limits.retained_bytes = 10_000), "retained");
}

#[test]
fn inspect_says_where_labels_are_shown() {
    let case = Case::of(&invoices());
    let contents = inspect(&case.pdf()["lines"], &[], &case.policy()).unwrap();
    let codes: Vec<_> = contents.tables[0]
        .notes
        .iter()
        .map(|note| note.code)
        .collect();
    assert!(codes.contains(&"LABELS_NOT_SHOWN"), "{codes:?}");
}

#[test]
fn rust_reconciles_what_python_and_node_do() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let (pdf, golden) = (
        folder.join("pdf_invoices.pdf"),
        folder.join("pdf_invoices.parity.json"),
    );
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    let bytes = file(&invoices());
    if bless {
        std::fs::write(&pdf, &bytes).unwrap();
    }
    assert!(std::fs::read(&pdf).unwrap() == bytes, "the PDF changed");
    let (case, recipe) = (Case::new(bytes), recipe());
    let report = case.run(&recipe, &case.pdf());
    let rows =
        |output: &str| -> Json { report.tables[output].iter().map(|row| json!(row)).collect() };
    let placed = |record: &Json| {
        json!({"output": record["output"], "status": record["status"],
            "location": record["source"]["location"], "field_locations": record["field_locations"]})
    };
    let refused = case.error(&flat(true), &case.with("labels", with_due()));
    let [first, second] = documents();
    let sources = &report.manifest["sources"];
    let actual = json!({
        "canonical_json": recipe.canonical_json().unwrap(),
        "recipe_hash": recipe.hash().unwrap(),
        "files": {"headers.csv": HEADERS, "lines.csv": LINES, "rates.csv": RATES,
            "1.json": first, "2.json": second},
        "settings": {"headers": of_headers(), "lines": of_lines()},
        "rows": {"found": rows("found"), "by_invoice": rows("by_invoice")},
        "evidence": report.evidence.iter().map(placed).collect::<Vec<_>>(),
        "lines": {"tables": sources["lines"]["tables"], "labels": sources["lines"]["labels"]},
        "shared_read": sources["headers"]["shared_read"],
        "adds_up": {
            "canonical_json": flat(true).canonical_json().unwrap(),
            "labels": with_due(),
            "error": {"code": refused.code, "message": refused.message, "remediation": refused.remediation},
        },
    });
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}
