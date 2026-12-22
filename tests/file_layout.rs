//! Files with text above their header, another encoding, or rows that are not records,
//! read as their binding declares.
#[path = "support/workbook.rs"]
#[allow(dead_code)]
mod workbook_support;
use iresiphi::{
    Counts, ExecutionContext, RunReport, draw,
    model::*,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use std::sync::atomic::AtomicBool;
use workbook_support::{package, sheet_xml, workbook_parts};

/// One file of one source named `lines`, which an output shows.
struct One {
    dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
    policy: Policy,
}

impl One {
    fn new(adapter: &str, contents: &[u8], settings: Json) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let column = |path: &str, kind: &str| json!({"path":path,"data_type":{"kind":kind}});
        let field =
            |name: &str| json!({"name":name,"expr":{"op":"field","source":"lines","field":name}});
        let recipe = json!({"format_version":"0.1","name":"layout","sources":[
                {"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
                    "id":column("Invoice","string"),"shop":column("Shop","string"),
                    "amount":column("Amount","decimal")}}}],
            "relationships":[],
            "outputs":[{"id":"review","anchor":"lines","columns":[field("id"),field("shop"),field("amount")]}]});
        let mut one = Self {
            recipe: Recipe::from_json(&recipe.to_string()).unwrap(),
            bindings: Bindings::new(),
            policy: Policy {
                allowed_read_roots: vec![root.clone()],
                allowed_output_roots: vec![root.clone()],
                limits: Limits::default(),
                diagnostic_values: false,
                placement: Default::default(),
                transfers: Default::default(),
                evidence: Evidence::Full,
                spill_directory: None,
                ..Policy::default()
            },
            dir,
        };
        one.bind(adapter, contents, settings);
        one
    }
    fn csv(text: &str, settings: Json) -> Self {
        Self::new("csv", text.as_bytes(), settings)
    }
    fn bind(&mut self, adapter: &str, contents: &[u8], settings: Json) {
        let path = self.dir.path().canonicalize().unwrap().join("lines.file");
        std::fs::write(&path, contents).unwrap();
        let binding = Binding {
            path: path.into(),
            adapter: Adapter::named(adapter).unwrap(),
            settings: serde_json::from_value(settings).unwrap(),
        };
        self.bindings.insert("lines".into(), binding);
    }
    fn run(&self) -> RunReport {
        let cancel = AtomicBool::new(false);
        ExecutionContext::default().run(&self.recipe, &self.bindings, &self.policy, &cancel)
    }
    /// The manifest's entry of the file, and the run's report.
    fn read(&self) -> (Json, RunReport) {
        let report = self.run();
        assert_eq!(
            report.status.as_str(),
            "succeeded",
            "{:?}",
            report.diagnostics
        );
        (json!(report.manifest["sources"]["lines"]), report)
    }
    fn rows(&self) -> Json {
        rows(&self.read().1)
    }
    fn error(&self) -> Error {
        let mut report = self.run();
        assert_eq!(report.status.as_str(), "failed");
        report.diagnostics.remove(0)
    }
    /// The error found by looking at the header only.
    fn schema_error(&self) -> Option<Error> {
        let report = validate_bound(&self.recipe, &self.bindings, &self.policy, DataChecks::None);
        report.checks.into_iter().find_map(|check| check.diagnostic)
    }
}

/// The values of each record, without the columns every output has.
fn rows(report: &RunReport) -> Json {
    let row = |row: &Json| json!(["id", "shop", "amount"].map(|name| &row[name]["value"]));
    let table = json!(report.tables["review"]);
    table.as_array().unwrap().iter().map(row).collect()
}

const PLAIN: &str = "Invoice,Shop,Amount\nA1,Café,1.50\nA2,Zoë,2.50\n";

fn plain() -> Json {
    json!([["A1", "Café", "1.50"], ["A2", "Zoë", "2.50"]])
}

#[test]
fn the_column_names_can_be_on_a_later_line() {
    let file = format!("Sales \"by shop\"\r\n\nPrinted, 1 December,,,\n{PLAIN}");
    let one = One::csv(&file, json!({"header_row": 4}));
    let (read, report) = one.read();
    assert_eq!(rows(&report), plain());
    assert_eq!(read["formats"], json!({"header_row": 4}));
    assert!(one.schema_error().is_none());
    // A record is found in the file by its line.
    let evidence = json!(report.evidence).to_string();
    assert!(evidence.contains("\"record:5\"") && evidence.contains("\"record:6\""));
    assert!(!evidence.contains("\"record:4\""));

    let bom = One::csv(&format!("\u{feff}Sales\n{PLAIN}"), json!({"header_row": 2}));
    assert_eq!(bom.rows(), plain());

    let titled = |title: &str, settings| One::csv(&format!("{title}\n{PLAIN}"), settings);
    for (title, code) in [("Sales", "INVALID_PROJECTION"), ("Sales,,", "INVALID_CSV")] {
        let one = titled(title, json!({}));
        for error in [one.error(), one.schema_error().unwrap()] {
            assert_eq!(error.code, code);
            assert!(error.remediation.unwrap().contains("header_row"));
        }
    }
    let error = titled("Sales", json!({"header_row": 9})).error();
    assert_eq!(
        error.message,
        "the file ends before line 9, where header_row says the column names are"
    );
    for row in [json!(0), json!(-1), json!("2"), json!(1.5)] {
        assert_eq!(
            titled("Sales", json!({"header_row": row})).error().code,
            "INVALID_BINDING"
        );
    }
}

#[test]
fn text_can_be_in_another_encoding() {
    let utf16 = format!("\u{feff}{PLAIN}");
    let utf16: Vec<u8> = utf16.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let windows: Vec<u8> = PLAIN.chars().map(|c| c as u8).collect();
    for (encoding, name, file) in [
        ("windows-1252", "windows-1252", &windows),
        ("latin1", "windows-1252", &windows),
        ("utf-16", "UTF-16", &utf16),
    ] {
        let one = One::new("csv", file, json!({"encoding": encoding}));
        assert!(one.schema_error().is_none());
        let (read, report) = one.read();
        assert_eq!(rows(&report), plain(), "{encoding}");
        assert_eq!(read["formats"], json!({"encoding": name}));
        // What was read is the file itself, not the text it became.
        assert_eq!(read["bytes_read"], file.len());

        // The mark of a UTF-16 file says what it is, but it is still not guessed.
        let hint = match name {
            "UTF-16" => "Declare the encoding as \"utf-16le\"",
            _ => "encoding \"windows-1252\"",
        };
        let error = One::new("csv", file, json!({})).error();
        assert_eq!(error.code, "INVALID_CSV");
        assert!(error.remediation.unwrap().contains(hint));
    }
    let wrong = One::csv(
        &format!("\u{feff}{PLAIN}"),
        json!({"encoding": "windows-1252"}),
    );
    assert!(wrong.error().message.contains("the mark of a UTF-8 file"));
    assert!(wrong.schema_error().is_some());
    let unknown = One::csv(PLAIN, json!({"encoding": "ansi"}));
    assert_eq!(unknown.schema_error().unwrap().code, "INVALID_BINDING");
    // The text may not outgrow what a file may hold.
    let mut long = One::new("csv", &windows, json!({"encoding": "windows-1252"}));
    long.policy.limits.file_bytes = windows.len();
    assert_eq!(long.error().code, "RESOURCE_LIMIT");
    // A position after conversion is not one in the file.
    let broken = One::csv(
        "Invoice,Shop,Amount\nA1,\"x\n",
        json!({"encoding": "windows-1252"}),
    );
    assert!(broken.error().message.ends_with("of its text as UTF-8"));
}

#[test]
fn rows_that_are_not_records_are_left_out_and_counted() {
    let file = format!(
        "{PLAIN}Total,,4.00\n\n,,\nTotal,only two cells\nPrinted on 1 December\nA3,Total,3.00\n"
    );
    let rules = json!({"Invoice": {"equals": ["Total", ""], "starts_with": "Printed on "}});
    let one = One::csv(&file, json!({"leave_out": rules}));
    let (read, report) = one.read();
    let mut expected = plain();
    expected
        .as_array_mut()
        .unwrap()
        .push(json!(["A3", "Total", "3.00"]));
    assert_eq!(rows(&report), expected);
    assert_eq!((&read["left_out"], &read["rows"]), (&json!(5), &json!(3)));
    assert_eq!(read["formats"], json!({"leave_out": rules}));
    // Records keep their place in the file.
    assert!(json!(report.evidence).to_string().contains("\"record:9\""));

    // A cell is compared as it is written, and one that a row lacks holds nothing.
    for rule in [
        json!({"Invoice": "total"}),
        json!({"Invoice": "Total "}),
        json!({"Amount": ""}),
    ] {
        let one = One::csv(&format!("{PLAIN}Total,4.00\n"), json!({"leave_out": rule}));
        assert_eq!(
            one.error().message,
            "record 4 has 2 fields; header declares 3"
        );
    }
    let one = One::csv(PLAIN, json!({"leave_out": {"Invoice": "Total"}}));
    assert_eq!(one.read().0["left_out"], 0);
    assert!(
        One::csv(PLAIN, json!({}))
            .read()
            .0
            .get("left_out")
            .is_none()
    );

    for (file, code) in [
        (format!("{PLAIN}Total,,\n"), "NULL_REQUIRED"),
        (format!("{PLAIN}\n"), "INVALID_CSV"),
    ] {
        let error = One::csv(&file, json!({})).error();
        assert_eq!(error.code, code);
        assert!(error.remediation.unwrap().contains("leave_out"));
    }
}

#[test]
fn a_rule_that_cannot_be_followed_is_refused_before_any_record_is_read() {
    for (rules, message) in [
        (json!("Total"), "leave_out must map columns to texts"),
        (
            json!({"Invoice": 7}),
            "leave_out of Invoice: expected a text",
        ),
        (
            json!({"Invoice": []}),
            "leave_out of Invoice: expected a text",
        ),
        (
            json!({"Invoice": ["Total", 7]}),
            "leave_out of Invoice: expected a text",
        ),
        (
            json!({"Invoice": {"ends_with": "x"}}),
            "leave_out of Invoice: there is no rule ends_with",
        ),
        (
            json!({"Invoice": {"starts_with": ""}}),
            "leave_out of Invoice: starts_with needs a text",
        ),
        // The file's own name for the column, not the recipe's.
        (
            json!({"id": "Total"}),
            "leave_out names id, which is not a column of the file",
        ),
    ] {
        let one = One::csv(PLAIN, json!({"leave_out": rules}));
        for error in [one.error(), one.schema_error().unwrap()] {
            assert_eq!(error.code, "INVALID_BINDING");
            assert!(error.message.starts_with(message), "{}", error.message);
        }
    }
    let json = One::new("ndjson", b"", json!({"leave_out": {"Invoice": "Total"}}));
    assert_eq!(json.error().message, "unsupported ndjson setting leave_out");
}

#[test]
fn a_sheet_can_leave_out_rows_too() {
    let cell = |at: &str, text: &str| match text {
        "" => String::new(),
        "=" => format!(r#"<c r="{at}"><f>B1</f></c>"#),
        _ => format!(r#"<c r="{at}" t="inlineStr"><is><t>{text}</t></is></c>"#),
    };
    let sheet = |rows: &[[&str; 3]]| {
        let rows = rows.iter().enumerate().map(|(i, row)| {
            let cells = ["A", "B", "C"].iter().zip(row);
            let cells = cells.map(|(column, text)| cell(&format!("{column}{}", i + 1), text));
            format!(r#"<row r="{}">{}</row>"#, i + 1, cells.collect::<String>())
        });
        package(&workbook_parts(
            &sheet_xml(None, &rows.collect::<String>()),
            false,
        ))
    };
    let names = ["Invoice", "Shop", "Amount"];
    let (a1, a2) = (["A1", "Café", "1.50"], ["A2", "Zoë", "2.50"]);
    // A sheet whose cells are all text is read in place, and one with gaps is not.
    for (rows, left_out) in [
        (vec![names, a1, ["Total", "-", "1.50"], a2], 1),
        (
            vec![
                names,
                a1,
                ["", "", ""],
                a2,
                ["", "", "4.00"],
                ["Total", "", "4.00"],
            ],
            3,
        ),
    ] {
        let rules = json!({"Invoice": ["Total", ""]});
        let settings = json!({"sheet": "Review", "header_row": 1, "leave_out": rules});
        let one = One::new("xlsx", &sheet(&rows), settings);
        assert!(one.schema_error().is_none());
        let (read, report) = one.read();
        assert_eq!(self::rows(&report), plain());
        assert_eq!(read["left_out"], left_out);
        assert_eq!(read["formats"], json!({"leave_out": rules}));
        assert!(json!(report.evidence).to_string().contains("\"Review!4\""));
    }
    // A formula whose result was not stored is not a blank cell.
    let settings = json!({"sheet": "Review", "header_row": 1, "leave_out": {"Invoice": ""}});
    let one = One::new(
        "xlsx",
        &sheet(&[names, ["=", "Café", "1.50"], a2]),
        settings,
    );
    assert_eq!(one.error().code, "FORMULA_CACHE_MISSING");
    let settings = json!({"sheet": "Review", "header_row": 1, "leave_out": {"id": "Total"}});
    let one = One::new("xlsx", &sheet(&[names, a1]), settings);
    assert_eq!(one.schema_error().unwrap().code, "INVALID_BINDING");
}

#[test]
fn a_large_file_is_the_same_however_it_is_read() {
    let mut plain = String::from("Invoice,Shop,Amount\n");
    let mut written = String::from("Sales\nby shop\nInvoice,Shop,Amount\n");
    let mut left_out = 0;
    for i in 0..20_000 {
        let record = format!("A{i},\"Café,\n{}\",{i}.50\n", i % 7);
        plain += &record;
        written += &record;
        if i % 300 == 299 {
            written += "Total,,1.00\n";
            left_out += 1;
        }
    }
    let windows: Vec<u8> = written.chars().map(|c| c as u8).collect();
    let expected = One::csv(&plain, json!({})).rows();
    assert_eq!(expected.as_array().unwrap().len(), 20_000);
    let settings =
        json!({"header_row": 3, "encoding": "windows-1252", "leave_out": {"Invoice": "Total"}});
    let mut one = One::new("csv", &windows, settings);
    let (whole, report) = one.read();
    assert_eq!(rows(&report), expected);
    // Read again in batches for the output.
    one.policy.limits.batch_rows = 700;
    let (batched, again) = one.read();
    assert!(batched.get("streamed").is_some());
    assert_eq!(again.tables, report.tables);
    assert_eq!(json!(again.evidence), json!(report.evidence));
    for read in [whole, batched] {
        assert_eq!(
            (&read["left_out"], &read["rows"]),
            (&json!(left_out), &json!(20_000))
        );
    }
}

#[test]
fn every_rule_is_shown_before_a_run_and_after_it() {
    let text = format!("Sales\n{PLAIN}Total,,4.00\n");
    let settings = json!({"header_row": 2, "encoding": "latin1", "delimiter": ",", "null_tokens": ["-"],
        "leave_out": {"Invoice": ["Total", ""], "Shop": {"starts_with": "Printed"}}});
    let windows: Vec<u8> = text.chars().map(|c| c as u8).collect();
    let one = One::new("csv", &windows, settings.clone());
    let mut formats = settings;
    formats["encoding"] = json!("windows-1252");
    let (read, report) = one.read();
    assert_eq!(read["formats"], formats);
    let explained = explain_bound(&one.recipe, &one.bindings, &one.policy);
    assert_eq!(explained["bound"]["reads"][0]["formats"], formats);

    let words = "Rows where Invoice is \\\"Total\\\" or blank, or Shop starts with \\\"Printed\\\"";
    let before = draw(&one.recipe, Some(&one.bindings), None).unwrap();
    assert!(before.contains("[\"Column names\",\"On line 2\"]"));
    assert!(before.contains("[\"Encoding\",\"windows-1252\"]"));
    assert!(before.contains(&format!("[\"Left out\",\"{words}\"]")));
    let run = Counts {
        manifest: &json!(report.manifest),
        diagnostics: &report.diagnostics,
    };
    let after = draw(&one.recipe, Some(&one.bindings), Some(run)).unwrap();
    assert!(after.contains(&format!("[\"Left out\",\"{words}: 1\"]")));
}
