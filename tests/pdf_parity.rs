//! The Rust part of the check that a PDF gives the same in Rust, Python and Node.
//!
//! `tests/fixtures/pdf_words.pdf` is made here, and what a recipe reads from it is kept in
//! `tests/fixtures/pdf_words.parity.json`. `tests/python_pdf.py` and
//! `bindings/node/test/pdf.test.js` read the same file and compare with the same results.
//! `pdf_inspect.pdf` and `pdf_inspect.parity.json` are the same for what `inspect` says of a file.
//! `pdf_tables.pdf` and `pdf_tables.parity.json` are the same for its tables, with merged cells.
//! `pdf_text_tables.pdf` and `pdf_text_tables.parity.json` are the same for a table without lines.
//! `pdf_long_tables.pdf` and `pdf_long_tables.parity.json` are the same for one over three pages.
//! `pdf_documents.pdf` and `pdf_documents.parity.json` are the same for two invoices in one file,
//! whose labels and tables are read as two sources.
//! Make these files again with `IRESIPHI_BLESS=1 cargo test --features pdf --test pdf_parity`.
#![cfg(feature = "pdf")]
#[path = "support/pdf_tables.rs"]
mod drawn;
#[path = "support/pdf.rs"]
mod support;
use iresiphi::model::*;
use iresiphi::{RunReport, inspect};
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use support::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Two pages. `Freight` is on both, so looking it up by its text finds two words.
fn document() -> Vec<u8> {
    let first = [at(72, 72, "Invoice INV-7"), at(72, 100, "Freight 12.50")];
    let second = [at(72, 72, "Freight 1.10"), at(300, 72, "caf\u{e9}")];
    let (first, second) = (first.concat(), second.concat());
    pages(HELVETICA, &[("", &first), ("", &second)], &[])
}

/// Every word with all that is known of it, and the page of the word with the same text.
fn words() -> Recipe {
    let column = |name: &str| json!({"name":name,"expr":{"op":"field","source":"words","field":name,"path":[]}});
    let names = [
        "page",
        "block_id",
        "line_id",
        "word_id",
        "text",
        "x0",
        "y0",
        "x1",
        "y1",
        "confidence",
        "origin",
    ];
    let mut columns: Vec<Json> = names.map(column).into();
    columns.push(json!({"name":"same_text_on",
        "expr":{"op":"field","source":"others","field":"page","path":["same_text"]}}));
    let others = json!({
        "page": field("page", "int64", false),
        "word_id": field("word_id", "int64", false),
        "text": field("text", "string", false),
    });
    recipe(json!({
        "format_version":"0.1","name":"words of a PDF",
        "sources":[
            {"id":"words","projection":{"fields":word_fields()},
                "identity":["page","word_id"],"grain":["page","word_id"]},
            {"id":"others","projection":{"fields":others},
                "identity":["page","word_id"],"grain":["page","word_id"]}],
        "relationships":[{"id":"same_text","from":"words","to":"others",
            "from_keys":["text"],"to_keys":["text"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"words_found","anchor":"words","columns":columns}]
    }))
}

/// What each record of `file` is in another mode, with a recipe that reads all of it.
fn of_mode(file: &Path, mode: &str) -> Json {
    let case = Case::new(&std::fs::read(file).unwrap()).mode(mode);
    let mut recipe: Json = serde_json::from_str(&case.recipe.canonical_json().unwrap()).unwrap();
    let fields = recipe["sources"][0]["projection"]["fields"].as_object();
    let columns = fields.unwrap().keys().map(
        |name| json!({"name":name,"expr":{"op":"field","source":"words","field":name,"path":[]}}),
    );
    recipe["outputs"][0]["columns"] = columns.collect();
    let case = Case {
        recipe: support::recipe(recipe),
        ..case
    };
    let report = case.run();
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    json!({
        "canonical_json": case.recipe.canonical_json().unwrap(),
        "rows": report.tables["texts"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "primary": placed(&report.evidence, "source"),
    })
}

/// What a run says of `file`, with the binding of the words as `change` leaves it.
fn read(file: &Path, change: impl FnOnce(&mut Binding)) -> RunReport {
    let mut words = binding(file);
    change(&mut words);
    let bindings = Bindings::from([("words".into(), words), ("others".into(), binding(file))]);
    let policy = Policy {
        allowed_read_roots: vec![file.parent().unwrap().into()],
        evidence: Evidence::Full,
        ..Policy::default()
    };
    run(&self::words(), &bindings, &policy)
}

/// The parts of evidence that do not depend on where the file is.
fn placed(records: &[Json], reference: &str) -> Json {
    let placed = |record: &Json| {
        json!({
            "source": record[reference]["source"],
            "location": record[reference]["location"],
            "fingerprint": record[reference]["fingerprint"],
            "field_locations": record["field_locations"],
        })
    };
    records.iter().map(placed).collect()
}

fn failure(report: &RunReport) -> Json {
    let error = &report.diagnostics[0];
    json!({"code":error.code,"phase":error.phase,"message":error.message,"remediation":error.remediation})
}

fn parity(file: &Path) -> Json {
    let report = read(file, |_| {});
    let set = |name: &'static str, value: Json| {
        move |binding: &mut Binding| drop(binding.settings.insert(name.into(), value))
    };
    let without = read(file, set("field_bboxes", json!(false)));
    assert_eq!(report.tables, without.tables);
    assert!(without.evidence[0].get("field_locations").is_none());
    let normalized = read(file, set("units", json!("normalized")));
    let cut_off = tempfile::tempdir().unwrap();
    let cut_off_file = cut_off.path().canonicalize().unwrap().join("cut_off.pdf");
    std::fs::write(&cut_off_file, &std::fs::read(file).unwrap()[..CUT_OFF_AT]).unwrap();
    let recipe = words();
    let diagnostics = report.diagnostics.iter().map(|each| {
        json!({"code":each.code,"severity":each.severity,"subject":each.subject,"affected_count":each.affected_count})
    });
    json!({
        "recipe_hash": recipe.hash().unwrap(),
        "canonical_json": recipe.canonical_json().unwrap(),
        "status": report.status,
        "schema": report.manifest["output_schema"]["words_found"]["columns"],
        "rows": report.tables["words_found"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "primary": placed(&report.evidence, "source"),
        "candidate": placed(&report.candidate_evidence, "candidate"),
        "formats": report.manifest["sources"]["words"]["formats"],
        "normalized": {
            "rows": normalized.tables["words_found"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
            "field_locations": normalized.evidence[0]["field_locations"],
            "formats": normalized.manifest["sources"]["words"]["formats"],
        },
        "modes": {"lines": of_mode(file, "lines"), "blocks": of_mode(file, "blocks")},
        "diagnostics": diagnostics.collect::<Vec<_>>(),
        "cut_off_at": CUT_OFF_AT,
        "errors": {
            "ocr_auto": failure(&read(file, set("ocr", json!("auto")))),
            "ocr_left_out": failure(&read(file, |binding| drop(binding.settings.remove("ocr")))),
            "cut_off": failure(&read(&cut_off_file, |_| {})),
        },
    })
}

/// After so many bytes the file has no content of a page.
const CUT_OFF_AT: usize = 300;

/// A page of text, one that is turned and has an image too, a scan with text that a scanner
/// recognized, and a page with nothing on it.
fn document_to_inspect() -> Vec<u8> {
    let image = stream(
        "/Subtype/Image/Width 1/Height 1/BitsPerComponent 8/ColorSpace/DeviceGray",
        "a",
    );
    let drawn = "q 612 0 0 792 0 0 cm /X Do Q ";
    let text = [at(72, 72, "Invoice INV-7"), at(72, 100, "Freight 12.50")].concat();
    let both = [drawn, &at(72, 400, "Freight 1.10")].concat();
    let recognized = at(72, 72, "Freight").replace("BT", "BT 3 Tr");
    let scan = [drawn, &recognized].concat();
    let turned = "/Rotate 90/CropBox[0 100 500 792]";
    let pages = [("", &*text), (turned, &both), ("", &scan), ("", "")];
    support::pages(HELVETICA, &pages, &[image])
}

/// What `inspect` says of files in several ways, each with what it was asked.
fn inspected() -> Json {
    let policy = |diagnostic_values| Policy {
        allowed_read_roots: vec![fixture("")],
        diagnostic_values,
        ..Policy::default()
    };
    let ask = |mode: &str, files: &[&str], key: &[&str], shows_values: bool| {
        let paths: Vec<_> = files.iter().map(|name| fixture(name)).collect();
        let mut binding = binding(&paths[0]);
        binding.path = paths.try_into().unwrap();
        binding.settings.insert("mode".into(), json!(mode));
        let names: Vec<_> = key.iter().map(|name| (*name).to_owned()).collect();
        let contents = inspect(&binding, &names, &policy(shows_values)).unwrap();
        json!({"mode": mode, "files": files, "key": key, "diagnostic_values": shows_values,
            "contents": contents})
    };
    let one = "pdf_inspect.pdf";
    json!([
        ask("words", &[one], &["page", "word_id"], false),
        ask("lines", &[one], &["text"], true),
        ask(
            "blocks",
            &[one, "pdf_words.pdf"],
            &["page", "block_id"],
            false
        ),
    ])
}

#[test]
fn rust_says_of_a_file_what_python_and_node_do() {
    let (pdf, golden) = (
        fixture("pdf_inspect.pdf"),
        fixture("pdf_inspect.parity.json"),
    );
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    if bless {
        std::fs::write(&pdf, document_to_inspect()).unwrap();
    }
    assert!(
        std::fs::read(&pdf).unwrap() == document_to_inspect(),
        "the PDF changed"
    );
    let actual = inspected();
    let group = &actual[0]["contents"]["pages"]["groups"][1];
    // These do not come from the file with the results.
    assert_eq!(
        [&group["width_pt"], &group["height_pt"]],
        ["692.00", "500.00"]
    );
    assert_eq!(actual[2]["contents"]["pages"]["count"], 6);
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}

#[test]
fn rust_reads_what_python_and_node_do() {
    let (pdf, golden) = (fixture("pdf_words.pdf"), fixture("pdf_words.parity.json"));
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    if bless {
        std::fs::write(&pdf, document()).unwrap();
    }
    assert!(
        std::fs::read(&pdf).unwrap() == document(),
        "the PDF changed"
    );
    let actual = parity(&pdf);
    // These do not come from the file with the results.
    let text = |row: usize, name: &str| actual["rows"][row][name]["value"].clone();
    assert_eq!(actual["rows"].as_array().unwrap().len(), 7);
    assert_eq!([text(3, "text"), text(3, "x0")], ["12.50", "112.68"]);
    assert_eq!([text(6, "text"), text(6, "x0")], ["caf\u{e9}", "300.00"]);
    // It starts 72 points from the left of a page of 612.
    let normalized = &actual["normalized"]["rows"][0];
    let edges = ["x0", "y0", "x1", "y1"].map(|name| normalized[name]["value"].clone());
    assert_eq!(edges, ["0.117647", "0.080030", "0.179765", "0.094045"]);
    let line = &actual["modes"]["lines"]["rows"][2];
    assert_eq!(line["text"]["value"], "Freight 1.10 caf\u{e9}");
    assert_eq!(line["x1"]["value"], "322.68");
    let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
    if bless {
        std::fs::write(&golden, &written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}

/// What is read of the tables in `file`, with the settings that the others write in their own way.
fn of_tables(file: &Path) -> Json {
    let fields = [
        ("Order", "string", false),
        ("Price / Unit", "decimal", false),
        ("Price / Total", "decimal", false),
    ];
    let mut case = drawn::Tables::new(b"", &[])
        .typed(&fields)
        .setting("units", json!("points"))
        .setting("field_bboxes", json!(true))
        .setting("header_rows", json!(2))
        .setting("repeated_columns", json!(["Order"]))
        .setting("leave_out", json!({"Order": {"starts_with": "Subtotal"}}))
        .setting("pages", json!([1, "2-"]))
        .setting("crop", json!([0, 0, "612.0", 700]))
        .setting("vertical_strategy", json!("lines_strict"))
        .setting("snap_tolerance", json!("2.5"))
        .setting("number_format", json!({"thousands": ","}));
    case.binding.path = vec![file.to_owned()].try_into().unwrap();
    case.policy.allowed_read_roots = vec![file.parent().unwrap().into()];
    let recipe = case.recipe();
    let report = case.run();
    let found = |case: &drawn::Tables| case.inspect(&["page", "table", "row"]);
    let contents = found(&case);
    let settings = json!(case.binding.settings);
    let not_there = case.setting("table_index", json!(2));
    json!({
        "canonical_json": recipe.canonical_json().unwrap(),
        "settings": settings,
        "rows": report.tables["out"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "primary": placed(&report.evidence, "source"),
        "source": {
            "formats": report.manifest["sources"]["rows"]["formats"],
            "tables": report.manifest["sources"]["rows"]["tables"],
            "left_out": report.manifest["sources"]["rows"]["left_out"],
        },
        "contents": contents,
        "table_index_2": failure(&not_there.run()),
    })
}

#[test]
fn rust_reads_the_tables_that_python_and_node_do() {
    let (pdf, golden) = (fixture("pdf_tables.pdf"), fixture("pdf_tables.parity.json"));
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    let other = drawn::grid(&[50.0, 150.0, 250.0], &[100.0, 120.0, 140.0]) + &at(55, 114, "Note");
    let (first, second) = (
        drawn::merged_content(),
        drawn::merged_content() + "1 0 0 1 0 -300 cm " + &other,
    );
    let document = pages(HELVETICA, &[("", &first), ("", &second)], &[]);
    if bless {
        std::fs::write(&pdf, &document).unwrap();
    }
    assert!(std::fs::read(&pdf).unwrap() == document, "the PDF changed");
    let actual = of_tables(&pdf);
    // These do not come from the file with the results.
    let texts = |row: &Json| ["f0", "f1", "f2"].map(|name| row[name]["value"].clone());
    let rows: Vec<_> = actual["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(texts)
        .collect();
    let once = [["A1", "2.00", "10.00"], ["A1", "1.00", "5.00"]];
    assert_eq!(json!(rows), json!([once, once].concat()));
    assert_eq!(
        actual["source"]["tables"],
        json!({"read": 2, "passed_over": 1})
    );
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}

/// An invoice whose table has no lines: one order for two rows, one text over two lines, a line
/// with the total and one below the table.
fn spaced_content() -> String {
    let texts = [
        (50, 40, "Example Pty Ltd"),
        (50, 100, "Order"),
        (110, 100, "Description"),
        (300, 100, "Qty"),
        (360, 100, "Amount"),
        (50, 120, "A1"),
        (110, 120, "Hex bolt M8"),
        (300, 120, "4"),
        (360, 120, "1,250.50"),
        (110, 132, "zinc plated"),
        (110, 152, "Washer"),
        (300, 152, "12"),
        (360, 152, "3.00"),
        (50, 172, "B2"),
        (110, 172, "Wall anchor"),
        (300, 172, "7"),
        (360, 172, "10.00"),
        (300, 192, "Total"),
        (360, 192, "1,263.50"),
        (50, 300, "Pay within 30 days"),
    ];
    texts.map(|(x, down, text)| at(x, down, text)).concat()
}

#[test]
fn rust_reads_the_table_without_lines_that_python_and_node_do() {
    let (pdf, golden) = (
        fixture("pdf_text_tables.pdf"),
        fixture("pdf_text_tables.parity.json"),
    );
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    let document = pages(HELVETICA, &[("", &spaced_content())], &[]);
    if bless {
        std::fs::write(&pdf, &document).unwrap();
    }
    assert!(std::fs::read(&pdf).unwrap() == document, "the PDF changed");
    let fields = [
        ("Order", "string", false),
        ("Description", "string", false),
        ("Amount", "decimal", false),
    ];
    let case = || {
        let mut case = drawn::Tables::new(b"", &[])
            .typed(&fields)
            .setting("units", json!("points"))
            .setting("field_bboxes", json!(true))
            .setting("vertical_strategy", json!("text"))
            .setting("horizontal_strategy", json!("text"))
            .setting("repeated_columns", json!(["Order"]))
            .setting("leave_out", json!({"Description": ""}))
            .setting("number_format", json!({"thousands": ","}));
        case.binding.path = vec![pdf.clone()].try_into().unwrap();
        case.policy.allowed_read_roots = vec![fixture("")];
        case
    };
    let not_wrapped = failure(&case().run());
    let case = case().setting("wrapped_columns", json!(["Description"]));
    let report = case.run();
    let manifest = &report.manifest["sources"]["rows"];
    let actual = json!({
        "canonical_json": case.recipe().canonical_json().unwrap(),
        "settings": case.binding.settings,
        "rows": report.tables["out"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "primary": placed(&report.evidence, "source"),
        "source": {
            "formats": manifest["formats"],
            "tables": manifest["tables"],
            "left_out": manifest["left_out"],
        },
        "contents": case.inspect(&[]),
        "not_wrapped": not_wrapped,
    });
    // These do not come from the file with the results.
    let texts = |row: &Json| ["f0", "f1", "f2"].map(|name| row[name]["value"].clone());
    let rows: Vec<_> = actual["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(texts)
        .collect();
    let wanted = [
        ["A1", "Hex bolt M8 zinc plated", "1250.50"],
        ["A1", "Washer", "3.00"],
        ["B2", "Wall anchor", "10.00"],
    ];
    assert_eq!(json!(rows), json!(wanted));
    assert_eq!(actual["source"]["left_out"], 1);
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}

/// An order list over three pages. The names of its columns are not on the last one, a page break
/// goes through a row, and one order has rows on two pages.
fn long_contents() -> [String; 3] {
    let table = |rows: &[[&str; 3]]| {
        let bottom = 100.0 + 20.0 * rows.len() as f64;
        let mut content = drawn::level(100.0, 50.0, 450.0) + &drawn::level(bottom, 50.0, 450.0);
        content.extend([50.0, 150.0, 350.0, 450.0].map(|x| drawn::upright(x, 100.0, bottom)));
        for (at, row) in rows.iter().enumerate().skip(1) {
            // A cell with an order goes down to the next one, or to the end of the page.
            let goes_on = row[0].is_empty() && rows[at - 1][0] != "Order";
            let left = if goes_on { 150.0 } else { 50.0 };
            content += &drawn::level(100.0 + 20.0 * at as f64, left, 450.0);
        }
        for (down, row) in (114..).step_by(20).zip(rows) {
            let texts = [55, 155, 355].into_iter().zip(row);
            let texts = texts.filter(|(_, text)| !text.is_empty());
            content.extend(texts.map(|(x, text)| at(x, down, text)));
        }
        content
    };
    let names = ["Order", "Item", "Amount"];
    [
        table(&[
            names,
            ["A1", "Hex bolt M8", "4.00"],
            ["", "Threaded rod", "1,250.50"],
            ["Carried forward", "", "1,254.50"],
        ]),
        table(&[
            names,
            ["", "zinc plated", ""],
            ["", "Washer", "3.00"],
            ["B2", "Wall anchor", "10.00"],
        ]),
        table(&[
            ["", "Drill", "20.00"],
            ["Total", "", "1,287.50"],
            ["Paid", "", "0.00"],
        ]),
    ]
}

#[test]
fn rust_reads_the_table_over_several_pages_that_python_and_node_do() {
    let (pdf, golden) = (
        fixture("pdf_long_tables.pdf"),
        fixture("pdf_long_tables.parity.json"),
    );
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    let contents = long_contents();
    let document = pages(
        HELVETICA,
        &contents.each_ref().map(|page| ("", page.as_str())),
        &[],
    );
    if bless {
        std::fs::write(&pdf, &document).unwrap();
    }
    assert!(std::fs::read(&pdf).unwrap() == document, "the PDF changed");
    let fields = [
        ("Order", "string", false),
        ("Item", "string", false),
        ("Amount", "decimal", false),
    ];
    let case = |rule: &str| {
        let mut case = drawn::Tables::new(b"", &[])
            .typed(&fields)
            .setting("units", json!("points"))
            .setting("field_bboxes", json!(true))
            .setting("continuation", json!(rule))
            .setting("stop_at", json!({"Order": "Total"}))
            .setting("leave_out", json!({"Order": {"starts_with": "Carried"}}))
            .setting("repeated_columns", json!(["Order"]))
            .setting("wrapped_columns", json!(["Item"]))
            .setting("number_format", json!({"thousands": ","}));
        case.binding.path = vec![pdf.clone()].try_into().unwrap();
        case.policy.allowed_read_roots = vec![fixture("")];
        case
    };
    let by_names = failure(&case("repeated_header").run());
    let case = case("same_columns");
    let report = case.run();
    let manifest = &report.manifest["sources"]["rows"];
    let actual = json!({
        "canonical_json": case.recipe().canonical_json().unwrap(),
        "settings": case.binding.settings,
        "rows": report.tables["out"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "primary": placed(&report.evidence, "source"),
        "source": {
            "formats": manifest["formats"],
            "tables": manifest["tables"],
            "left_out": manifest["left_out"],
        },
        "contents": case.inspect(&["page", "table", "row"]),
        "repeated_header": by_names,
    });
    // These do not come from the file with the results.
    let texts = |row: &Json| ["f0", "f1", "f2"].map(|name| row[name]["value"].clone());
    let rows: Vec<_> = actual["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(texts)
        .collect();
    let wanted = [
        ["A1", "Hex bolt M8", "4.00"],
        ["A1", "Threaded rod zinc plated", "1250.50"],
        ["A1", "Washer", "3.00"],
        ["B2", "Wall anchor", "10.00"],
        ["B2", "Drill", "20.00"],
    ];
    assert_eq!(json!(rows), json!(wanted));
    let counts = &actual["source"]["tables"];
    let counts = ["continued_parts", "repeated_headers", "joined_rows"].map(|name| &counts[name]);
    assert_eq!(counts, [2, 1, 1]);
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}

/// Two invoices. The first goes over two pages, and the second has no order number.
fn invoices() -> [String; 3] {
    let table = |rows: &[[&str; 2]]| {
        let downs = (0..=rows.len()).map(|at| 200.0 + 20.0 * at as f64);
        let mut content = drawn::grid(&[50.0, 250.0, 350.0], &downs.collect::<Vec<_>>());
        for (down, row) in (214..).step_by(20).zip(rows) {
            content += &(at(55, down, row[0]) + &at(255, down, row[1]));
        }
        content
    };
    let names = ["Item", "Amount"];
    let head = [(50, 40, "Example Pty Ltd"), (350, 60, "Invoice number")];
    let first = [
        (460, 60, "INV-7"),
        (350, 76, "Invoice date:"),
        (460, 76, "31/12/2026"),
        (350, 92, "Order #: PO-9"),
        (50, 120, "Bill to"),
        (50, 136, "Jane Citizen"),
        (50, 152, "7 Long street"),
    ];
    let second = [
        (460, 60, "INV-8"),
        (350, 76, "Invoice date:"),
        (460, 76, "01/01/2027"),
        (50, 120, "Bill to"),
        (50, 136, "Hilltop Stores"),
        (50, 300, "Total due"),
        (460, 300, "10.00"),
    ];
    let last = [
        (460, 60, "INV-7"),
        (50, 300, "Total due"),
        (460, 300, "1,253.50"),
        (50, 330, "Total due within 30 days"),
    ];
    let page = |own: &[(i32, i32, &str)], rows: &[[&str; 2]]| {
        drawn::texts(&head) + &drawn::texts(own) + &table(rows)
    };
    [
        page(&first, &[names, ["Hex bolt", "1,250.50"]]),
        page(&last, &[names, ["Washer", "3.00"]]),
        page(&second, &[names, ["Wall anchor", "10.00"]]),
    ]
}

/// Each line of an invoice with what its labels say.
fn lines_with_labels() -> Recipe {
    let own = |names: &[&str]| -> serde_json::Map<String, Json> {
        let fields = names.iter();
        let fields = fields.map(|name| ((*name).to_owned(), field(name, "int64", false)));
        fields.collect()
    };
    let mut invoice = own(&["file", "page", "last_page"]);
    let labels = [
        ("number", "Invoice number", "string"),
        ("date", "Invoice date", "date"),
        ("buyer", "Bill to", "string"),
        ("order", "Order", "string"),
        ("total", "Total due", "decimal"),
    ];
    for (name, label, kind) in labels {
        invoice.insert(name.into(), field(label, kind, name == "order"));
    }
    let mut line = own(&["file", "page", "table", "row"]);
    line.insert("item".into(), field("Item", "string", false));
    line.insert("amount".into(), field("Amount", "decimal", false));
    let column = |name: &str, source: &str, path: &[&str]| json!({"name": name, "expr": {"op":"field","source":source,"field":name,"path":path}});
    let of_invoice = labels.map(|(name, ..)| column(name, "invoices", &["lines_invoices"]));
    let of_line = ["item", "amount"].map(|name| column(name, "lines", &[]));
    let columns: Vec<_> = of_invoice.into_iter().chain(of_line).collect();
    let row = ["file", "page", "table", "row"];
    recipe(json!({
        "format_version":"0.1","name":"documents",
        "sources":[
            {"id":"invoices","projection":{"fields":invoice},"identity":["file","page"],"grain":["file","page"]},
            {"id":"lines","projection":{"fields":line},"identity":row,"grain":row}
        ],
        "relationships":[{"id":"lines_invoices","from":"lines","to":"invoices","from_keys":["file"],
            "to_keys":["file"],"cardinality":"many_to_one","range_keys":[
                {"bounds":"inclusive","lower":"page","upper":"last_page","value":"page"}]}],
        "outputs":[{"id":"found","anchor":"lines","columns":columns}]
    }))
}

#[test]
fn rust_reads_the_documents_that_python_and_node_do() {
    let (pdf, golden) = (
        fixture("pdf_documents.pdf"),
        fixture("pdf_documents.parity.json"),
    );
    let bless = std::env::var_os("IRESIPHI_BLESS").is_some();
    let contents = invoices();
    let document = pages(
        HELVETICA,
        &contents.each_ref().map(|page| ("", page.as_str())),
        &[],
    );
    if bless {
        std::fs::write(&pdf, &document).unwrap();
    }
    assert!(std::fs::read(&pdf).unwrap() == document, "the PDF changed");
    let bound = |settings: Json| Binding {
        settings: serde_json::from_value(settings).unwrap(),
        ..binding(&pdf)
    };
    let labels = json!({
        "Bill to": {"direction": "below", "lines": 2, "stop_at": "7"},
        "Total due": {"box": [300, "420.5", -2, 14], "value_regex": "[0-9,.]+"},
    });
    let documents = bound(json!({
        "mode": "document", "ocr": "never", "field_bboxes": true, "units": "points",
        "labels": labels, "starts_at": "Invoice number", "outside_bbox": [40, 195, 360, 245],
        "date_format": "DD/MM/YYYY", "number_format": {"thousands": ","},
    }));
    let table = bound(json!({
        "mode": "table", "ocr": "never", "number_format": {"thousands": ","},
    }));
    let policy = Policy {
        allowed_read_roots: vec![fixture("")],
        evidence: Evidence::Full,
        ..Policy::default()
    };
    let recipe = lines_with_labels();
    let bindings = |documents: &Binding| {
        Bindings::from([
            ("invoices".into(), documents.clone()),
            ("lines".into(), table.clone()),
        ])
    };
    let report = run(&recipe, &bindings(&documents), &policy);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    let mut one = documents.clone();
    one.settings.remove("starts_at");
    let one = failure(&run(&recipe, &bindings(&one), &policy));
    let manifest = &report.manifest["sources"]["invoices"];
    let look = |has_values: bool| {
        let policy = Policy {
            diagnostic_values: has_values,
            ..policy.clone()
        };
        inspect(&documents, &["file".into(), "page".into()], &policy).unwrap()
    };
    let actual = json!({
        "canonical_json": recipe.canonical_json().unwrap(),
        "settings": documents.settings,
        "rows": report.tables["found"].iter().map(|row| json!(row)).collect::<Vec<_>>(),
        "candidate": placed(&report.candidate_evidence, "candidate"),
        "source": {"formats": manifest["formats"], "labels": manifest["labels"]},
        "contents": look(false),
        "contents_with_values": look(true),
        "without_starts_at": one,
    });
    // These do not come from the file with the results.
    let names = [
        "number", "date", "buyer", "order", "total", "item", "amount",
    ];
    let texts = |row: &Json| names.map(|name| row[name]["value"].clone());
    let rows: Vec<_> = actual["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(texts)
        .collect();
    let wanted = json!([
        [
            "INV-7",
            "2026-12-31",
            "Jane Citizen",
            "PO-9",
            "1253.50",
            "Hex bolt",
            "1250.50"
        ],
        [
            "INV-7",
            "2026-12-31",
            "Jane Citizen",
            "PO-9",
            "1253.50",
            "Washer",
            "3.00"
        ],
        [
            "INV-8",
            "2027-01-01",
            "Hilltop Stores",
            null,
            "10.00",
            "Wall anchor",
            "10.00"
        ],
    ]);
    assert_eq!(json!(rows), wanted);
    if bless {
        let written = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&golden, written).unwrap();
    }
    let golden: Json = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
    assert_eq!(actual, golden);
}
