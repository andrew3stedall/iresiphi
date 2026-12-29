//! What `inspect` says of a file before there is a recipe for it, and that a recipe
//! written from its report runs.
#[path = "support/workbook.rs"]
#[allow(dead_code)]
mod workbook_support;
use iresiphi::{Contents, ExecutionContext, inspect, model::*};
use serde_json::{Value as Json, json};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

struct Files {
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { root, _dir: dir }
    }
    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
    fn policy(&self, values: bool) -> Policy {
        serde_json::from_value(json!({"allowed_read_roots": [self.root],
            "allowed_output_roots": [self.root], "diagnostic_values": values}))
        .unwrap()
    }
    fn binding(&self, adapter: &str, settings: Json, files: &[&[u8]]) -> Binding {
        let paths: Vec<_> = (1..)
            .zip(files)
            .map(|(n, bytes)| self.write(&format!("{n}.{adapter}"), bytes))
            .collect();
        serde_json::from_value(json!({"path": paths, "adapter": adapter, "settings": settings}))
            .unwrap()
    }
    fn report(&self, adapter: &str, settings: Json, key: &[&str], files: &[&[u8]]) -> Json {
        let binding = self.binding(adapter, settings, files);
        json!(self.contents(&binding, key).unwrap())
    }
    fn contents(&self, binding: &Binding, key: &[&str]) -> Result<Contents> {
        let key: Vec<String> = key.iter().map(|name| name.to_string()).collect();
        inspect(binding, &key, &self.policy(false))
    }
}

fn csv(settings: Json, key: &[&str], text: &str) -> Json {
    Files::new().report("csv", settings, key, &[text.as_bytes()])["tables"][0].clone()
}

/// A database in cloud storage has no journal to look for, so it is asked for as any other
/// object: the error names the setting that permits it.
#[test]
fn a_database_in_cloud_storage_is_not_taken_for_a_local_file() {
    let files = Files::new();
    let binding = json!({"path": "s3://bucket/items.db", "adapter": "sqlite", "settings": {}});
    let binding: Binding = serde_json::from_value(binding).unwrap();
    let error = files.contents(&binding, &[]).err().unwrap();
    assert!(
        format!("{error:?}").contains("allowed_read_uris"),
        "{error:?}"
    );
}

fn codes(table: &Json) -> Vec<&str> {
    let notes = table["notes"].as_array().unwrap();
    notes
        .iter()
        .map(|note| note["code"].as_str().unwrap())
        .collect()
}

/// What each column reads as, as `type` or `type setting=value`.
fn reads_as(table: &Json, column: &str) -> Vec<String> {
    let columns = table["columns"].as_array().unwrap();
    let column = columns.iter().find(|c| c["name"] == column).unwrap();
    column["reads_as"]
        .as_array()
        .unwrap()
        .iter()
        .map(words)
        .collect()
}

fn words(reading: &Json) -> String {
    let settings = reading.as_object().unwrap().iter();
    let settings = settings.filter(|(name, _)| *name != "type");
    settings.fold(
        reading["type"].as_str().unwrap().into(),
        |text, (name, value)| {
            format!(
                "{text} {name}={}",
                value.as_str().map_or(value.to_string(), str::to_owned)
            )
        },
    )
}

/// The readings of one CSV column with these values.
fn column(values: &[&str]) -> Vec<String> {
    let lines: String = values.iter().map(|v| format!("\"{v}\"\n")).collect();
    let mut found = reads_as(&csv(json!({}), &[], &format!("v\n{lines}")), "v");
    assert_eq!(found.pop().as_deref(), Some("string"));
    found
}

#[test]
fn inspect_suggests_fractional_percentages_and_reports_mixed_values() {
    let table = csv(json!({}), &[], "rate\n12.5%\n0.05\n");
    assert_eq!(
        table["columns"][0]["reads_as"][0]["number_format"],
        json!({"percent":"fraction"})
    );
    assert_eq!(codes(&table), ["MIXED_PERCENTAGES"]);
}

#[test]
fn every_format_that_fits_is_reported_and_none_is_chosen() {
    for (values, expected) in [
        (&["2026-12-31"][..], &["date"][..]),
        // The day and the month can change places until a day is past the twelfth.
        (
            &["01/02/2026", "03/04/2026"],
            &["date date_format=DD/MM/YYYY", "date date_format=MM/DD/YYYY"],
        ),
        (
            &["01/02/2026", "13/04/2026"],
            &["date date_format=DD/MM/YYYY"],
        ),
        (&["1/2/2026", "4/13/2026"], &["date date_format=M/D/YYYY"]),
        (
            &["31 Dec 2026", "1 Jan 2027"],
            &["date date_format=D MMM YYYY"],
        ),
        (
            &["2026-12-31T10:00:00Z"],
            &["timestamp", "date date_format=YYYY-MM-DDTHH:mm:ssZ"],
        ),
        (
            &["2026-12-31 09:30"],
            &["date date_format=YYYY-MM-DD HH:mm"],
        ),
        (
            &["20261231", "20270101"],
            &["date date_format=YYYYMMDD", "int64", "decimal"],
        ),
        (&["true", "false"], &["boolean"]),
        (&["5", "-6"], &["int64", "decimal"]),
        (&["5", "6.50"], &["decimal"]),
        (
            &["$1,234.50", "($10.00)"],
            &[
                "decimal number_format={\"negative\":\"brackets\",\"symbol\":\"$\",\"thousands\":\",\"}",
            ],
        ),
        (
            &["10.50-", "1.00"],
            &["decimal number_format={\"negative\":\"trailing_minus\"}"],
        ),
        (
            &["1.234,50 €", "3,00 €"],
            &["decimal number_format={\"decimal\":\",\",\"symbol\":\"€\",\"thousands\":\".\"}"],
        ),
        (
            &["12,5", "3,25"],
            &["decimal number_format={\"decimal\":\",\"}"],
        ),
        // One thousand or one and a bit.
        (
            &["1,234", "5,678"],
            &[
                "int64 number_format={\"thousands\":\",\"}",
                "decimal number_format={\"thousands\":\",\"}",
                "decimal number_format={\"decimal\":\",\"}",
            ],
        ),
        (
            &["1.234"],
            &[
                "decimal",
                "int64 number_format={\"decimal\":\",\",\"thousands\":\".\"}",
                "decimal number_format={\"decimal\":\",\",\"thousands\":\".\"}",
            ],
        ),
        (
            &["1 234", "12"],
            &[
                "int64 number_format={\"thousands\":\" \"}",
                "decimal number_format={\"thousands\":\" \"}",
            ],
        ),
        (&[" 12.5 "], &["decimal number_format={}"]),
        // A number would lose the zeros of a code.
        (&["007", "123"], &[]),
        (&["Item 5", "kraft 6"], &[]),
        (&["1e5"], &[]),
    ] {
        assert_eq!(column(values), expected, "{values:?}");
    }
}

#[test]
fn a_column_with_a_few_odd_values_says_what_the_rest_are_and_where_they_are_not() {
    let mut text = "id,sold\n".to_owned();
    for day in 10..28 {
        text += &format!("{day},{day}/12/2026\n");
    }
    text += "90,unknown\n91,\n";
    let table = csv(json!({}), &[], &text);
    let sold = &table["columns"][1];
    assert_eq!(reads_as(&table, "sold"), ["string"]);
    assert_eq!(
        sold["nearly"],
        json!({"type": "date", "date_format": "DD/MM/YYYY",
        "others": 1, "places": ["record:20"]})
    );
    assert_eq!((&sold["blank"], &sold["distinct"]), (&json!(1), &json!(19)));
    // Two in three is not nearly all.
    let table = csv(json!({}), &[], "v\n1\n2\nx\n");
    assert_eq!(table["columns"][0].get("nearly"), None);
}

#[test]
fn a_declared_format_is_tried_first() {
    let settings = json!({"date_format": {"sold": "D-M-YY"}, "number_format": {"symbol": "pts"}});
    let table = csv(settings, &[], "sold,score\n1-2-26,5 pts\n");
    assert_eq!(reads_as(&table, "sold")[0], "date date_format=D-M-YY");
    assert_eq!(
        reads_as(&table, "score")[0],
        "int64 number_format={\"symbol\":\"pts\"}"
    );
}

/// A comma before three digits marks thousands or decimals. Both are reported, with a note,
/// until a value or the binding shows which it is.
#[test]
fn a_comma_that_can_mark_thousands_or_decimals_is_noted() {
    let file = |values: &[&str]| {
        let lines = (1..).zip(values).map(|(id, v)| format!("{id},\"{v}\"\n"));
        format!("id,price\n{}", lines.collect::<String>())
    };
    let whole = file(&["250", "1,250", "12,500", "900"]);
    let table = csv(json!({}), &[], &whole);
    assert_eq!(codes(&table), ["AMBIGUOUS_NUMBER"]);
    let note = &table["notes"][0];
    assert_eq!(note["places"], json!(["record:3", "record:4"]));
    assert!(!note.to_string().contains("250"), "{note}");

    // Whoever takes the first reading gets whole prices.
    let first = &table["columns"][1]["reads_as"][0];
    let settings = json!({"number_format": {"amount": first["number_format"]}});
    let files = Files::new();
    let amounts = whole.replace("price", "amount");
    let binding = files.binding("csv", settings, &[amounts.as_bytes()]);
    let rows = json!(read(&files, &binding).unwrap());
    let read: Vec<_> = (0..4).map(|at| &rows[at][1]["value"]).collect();
    assert_eq!(read, ["250", "1250", "12500", "900"]);

    // The same symbol goes with both, and a few odd values change nothing.
    let mut values = vec!["$1,250"; 9];
    values.push("unknown");
    let table = csv(json!({}), &[], &file(&values));
    assert_eq!(codes(&table), ["AMBIGUOUS_NUMBER"]);
    assert_eq!(table["notes"][0]["places"].as_array().unwrap().len(), 5);
    let nearly = &table["columns"][1]["nearly"]["number_format"];
    assert_eq!(nearly, &json!({"thousands": ",", "symbol": "$"}));

    for (values, first) in [
        (&["1,250", "12,5"][..], json!({"decimal": ","})),
        (&["1,250", "0,125"], json!({"decimal": ","})),
        (&["1,250", "3.50"], json!({"thousands": ","})),
        (&["1,250", "1,250,000"], json!({"thousands": ","})),
        (
            &["1,250", "1 250"],
            json!({"thousands": " ", "decimal": ","}),
        ),
        (&["250", "900"], Json::Null),
        (&["1,250", "x", "y"], Json::Null),
        (&["1,250", "007"], Json::Null),
    ] {
        let table = csv(json!({}), &[], &file(values));
        assert!(codes(&table).is_empty(), "{values:?}");
        let found = &table["columns"][1]["reads_as"][0]["number_format"];
        assert_eq!(found, &first, "{values:?}");
    }
    // A format that is declared for another field does not say what this column means.
    for format in [
        json!({"thousands": ","}),
        json!({"decimal": ","}),
        json!({"thousands": ".", "decimal": ","}),
    ] {
        let table = csv(json!({"number_format": {"weight": format}}), &[], &whole);
        assert_eq!(codes(&table), ["AMBIGUOUS_NUMBER"], "{format}");
        let first = &table["columns"][1]["reads_as"][0]["number_format"];
        assert_eq!(first, &json!({"thousands": ","}), "{format}");
    }
    // One for the file or for a field with the name of the column does, and comes first.
    for format in [json!({"thousands": ","}), json!({"decimal": ","})] {
        let other = json!({"thousands": " "});
        for declared in [format.clone(), json!({"price": format, "area": other})] {
            let table = csv(json!({"number_format": declared}), &[], &whole);
            assert!(codes(&table).is_empty(), "{declared}");
            assert_eq!(table["columns"][1]["reads_as"][0]["number_format"], format);
        }
    }
    // The column of a JSON file is a pointer.
    let settings = json!({"number_format": {"price": {"decimal": ","}}});
    let text = br#"[{"price": "1,250", "area": "3,125"}]"#;
    let table = Files::new().report("json", settings, &[], &[text])["tables"][0].clone();
    assert_eq!(codes(&table), ["AMBIGUOUS_NUMBER"]);
    assert!(table["notes"][0].to_string().contains("area"));
    // But not when it does not read the values.
    for (format, values) in [
        (json!({"symbol": "$"}), ["$1,250", "$12,500"]),
        (json!({"negative": "brackets"}), ["1,250", "12,500"]),
    ] {
        for declared in [format.clone(), json!({"price": format})] {
            let table = csv(json!({"number_format": declared}), &[], &file(&values));
            assert_eq!(codes(&table), ["AMBIGUOUS_NUMBER"], "{declared}");
            let first = &table["columns"][1]["reads_as"][0]["number_format"];
            assert_eq!(first["thousands"], ",", "{declared}");
        }
    }
}

#[test]
fn values_are_reported_only_where_the_policy_allows_them() {
    let files = Files::new();
    let binding = files.binding("csv", json!({}), &[b"code\nsecret\nsecret\nother\n"]);
    let report = json!(files.contents(&binding, &["code"]).unwrap()).to_string();
    assert!(!report.contains("secret"), "{report}");
    let shown = json!(inspect(&binding, &[], &files.policy(true)).unwrap());
    assert_eq!(
        shown["tables"][0]["columns"][0]["samples"],
        json!(["secret", "other"])
    );
}

#[test]
fn a_key_is_compared_as_a_run_compares_it() {
    let key = |text: &str, key: &[&str]| csv(json!({}), key, text)["key"].clone();
    let lines = "invoice,line,amount\nA,1,1.0\nA,2,1.00\nB,1,2.0\n";
    assert_eq!(
        key(lines, &["invoice", "line"]),
        json!({"columns": ["invoice", "line"], "unique": true, "blank": 0, "repeated": 0, "places": []})
    );
    assert_eq!(key(lines, &["invoice"])["places"], json!(["record:3"]));
    // Equal as decimals, though they are written differently.
    assert_eq!(key(lines, &["amount"])["repeated"], 1);
    let blank = key("a,b\n1,\n1,2\n", &["a", "b"]);
    assert_eq!(
        (&blank["unique"], &blank["blank"]),
        (&json!(false), &json!(1))
    );

    let files = Files::new();
    let binding = files.binding("csv", json!({}), &[lines.as_bytes()]);
    let error = files.contents(&binding, &["invoce"]).unwrap_err();
    assert_eq!(error.code, "UNKNOWN_COLUMN");
    assert!(
        error.message.ends_with("did you mean invoice?"),
        "{}",
        error.message
    );
}

#[test]
fn rows_that_a_run_would_refuse_or_misread_are_noted_with_the_setting_for_them() {
    let title = "Sales report\nPrinted 1 May\n\nid,sold,qty\n1,x,5\n2,y,6\n";
    let table = csv(json!({}), &[], title);
    assert_eq!(codes(&table)[0], "HEADER_ROW");
    let remedy = table["notes"][0]["remediation"].as_str().unwrap();
    assert!(remedy.ends_with("header_row 4."), "{remedy}");
    // A spreadsheet saves each line with as many commas.
    let padded = "Sales report,,\n,,\nid,sold,qty\n1,x,5\n2,y,6\n";
    let table = csv(json!({}), &[], padded);
    assert_eq!(codes(&table), ["DUPLICATE_HEADER", "HEADER_ROW"]);
    assert!(
        table["notes"][1]["message"]
            .as_str()
            .unwrap()
            .ends_with("may be on line 3")
    );
    let table = csv(json!({"header_row": 3}), &[], padded);
    assert_eq!((codes(&table), &table["rows"]), (vec![], &json!(2)));

    let total = "id,sold,qty\n1,x,5\n2,y,6\nGrand Total: 2,,11\n";
    let table = csv(json!({}), &[], total);
    assert_eq!(codes(&table), ["POSSIBLE_TOTAL"]);
    assert_eq!(table["notes"][0]["places"], json!(["record:4"]));
    let remedy = table["notes"][0]["remediation"].as_str().unwrap();
    assert!(
        remedy.contains(r#"leave_out {"id":{"starts_with":"Grand Total"}}"#),
        "{remedy}"
    );
    let rule = json!({"leave_out": {"id": {"starts_with": "Grand Total"}}});
    let table = csv(rule, &[], total);
    assert_eq!(
        (codes(&table), &table["rows"], &table["left_out"]),
        (vec![], &json!(2), &json!(1))
    );

    let unnamed = "id,sold,qty\n1,x,5\n2,y,6\n,,11\n";
    let table = csv(json!({}), &[], unnamed);
    assert!(
        table["notes"][0]["remediation"]
            .as_str()
            .unwrap()
            .contains(r#"leave_out {"id":""}"#)
    );
    // A product can have the word in its name.
    assert!(codes(&csv(json!({}), &[], "id,name\n1,Total care\n2,x\n")).is_empty());

    let uneven = csv(json!({}), &[], "a,b\n1,2\n1\n\n1,2\n");
    assert_eq!(codes(&uneven), ["BLANK_LINE", "UNEVEN_ROW"]);
    assert_eq!(uneven["rows"], 2);
    let other = csv(json!({}), &[], "a;b\n1;2\n");
    assert!(
        other["notes"][0]["remediation"]
            .as_str()
            .unwrap()
            .ends_with("delimiter \";\".")
    );
}

#[test]
fn several_files_are_one_table() {
    let files = Files::new();
    let parts: [&[u8]; 2] = [
        b"id,sold\n1,2026-01-01\n2,2026-01-02\n",
        b"sold,id,note\n2026-02-01,2,x\n",
    ];
    let report = files.report("csv", json!({}), &["id"], &parts);
    let table = &report["tables"][0];
    assert_eq!((&report["files"], &table["rows"]), (&json!(2), &json!(3)));
    assert_eq!(table["key"]["places"], json!(["file:2 record:2"]));
    assert_eq!(codes(table), ["COLUMN_NOT_IN_EVERY_FILE"]);
    // Files from a spreadsheet program can start with a mark, which is not a name.
    let titled = b"\xEF\xBB\xBFSales\nid,sold\n1,x\n";
    let report = files.report("csv", json!({}), &[], &[b"id,sold\n1,x\n", titled]);
    let note = report["tables"][0]["notes"][0]["message"].as_str().unwrap();
    assert!(
        note.starts_with("file 2 of 2: ") && note.ends_with("line 2"),
        "{note}"
    );
    let last = files.binding("csv", json!({}), &[b"id\n1\n", b"id\n\"1\n"]);
    let error = files.contents(&last, &[]).unwrap_err();
    assert!(
        error.message.starts_with("file 2 of 2: unterminated"),
        "{}",
        error.message
    );
}

#[test]
fn each_level_of_a_json_file_is_a_table() {
    let files = Files::new();
    let nested = br#"{"batch": "B1", "invoices": [
        {"id": 1, "to": {"name": "Acme", "a/b": null}, "lines": [{"id": 1, "tags": ["x", "y"]}, {"id": 2, "tags": []}]},
        {"id": 2, "to": {"name": "Best"}, "lines": [{"id": 1, "tags": ["x"], "price": 1.50}]},
        {"id": 3, "to": {"name": "Coda"}}]}"#;
    let key = ["/batch", "/invoices/*/id", "/id"];
    let report = files.report("json", json!({}), &key, &[nested]);
    let shape = |report: &Json| -> Vec<Json> {
        let tables = report["tables"].as_array().unwrap().iter();
        tables
            .map(|t| {
                let columns = t["columns"].as_array().unwrap().iter();
                let names: Vec<_> = columns.map(|c| c["name"].clone()).collect();
                json!([t["arrays"], t["rows"], names])
            })
            .collect()
    };
    assert_eq!(
        json!(shape(&report)),
        json!([
            [[], 1, ["/batch"]],
            [["/invoices"], 3, ["/id", "/to/name", "/to/a~1b"]],
            [["/invoices", "/lines"], 3, ["/id", "/price"]],
            [["/invoices", "/lines", "/tags"], 3, [""]],
        ])
    );
    let tables = report["tables"].as_array().unwrap();
    // The number of a line starts again in each invoice, and the invoice tells them apart.
    assert_eq!(tables[2]["key"]["unique"], true);
    let alone = files.report("json", json!({}), &["/id"], &[nested]);
    assert_eq!(alone["tables"][1]["key"]["unique"], true);
    assert_eq!(
        alone["tables"][2]["key"]["places"],
        json!(["/invoices/1/lines/0"])
    );
    assert_eq!(codes(&tables[2]), ["MISSING_ARRAY"]);
    assert_eq!(tables[1]["columns"][2]["blank"], 3);

    let lines = files.report(
        "ndjson",
        json!({}),
        &["id"],
        &[b"{\"id\":1,\"n\":[{\"k\":1}]}\n{\"id\":1,\"n\":[]}\n"],
    );
    assert_eq!(
        json!(shape(&lines)),
        json!([[[""], 2, ["/id"]], [["", "/n"], 1, ["/k"]]])
    );
    assert_eq!(lines["tables"][0]["key"]["places"], json!(["line:2"]));

    let twice = files.binding("json", json!({}), &[br#"[{"a": 1, "a": 2}]"#]);
    assert_eq!(
        files.contents(&twice, &[]).unwrap_err().code,
        "DUPLICATE_JSON_KEY"
    );
}

#[test]
fn a_byte_order_mark_before_json_is_not_part_of_what_is_reported() {
    let files = Files::new();
    for (adapter, text) in [
        ("json", "[{\"id\":1},{\"id\":2}]"),
        ("ndjson", "{\"id\":1}\n{\"id\":2}\n"),
    ] {
        let plain = files.report(adapter, json!({}), &["id"], &[text.as_bytes()]);
        let marked = format!("\u{feff}{text}");
        let marked = files.report(adapter, json!({}), &["id"], &[marked.as_bytes()]);
        assert_eq!(marked, plain);
        assert_eq!(plain["tables"][0]["rows"], 2);
    }
}

/// A workbook with the sheets `Review` and `Notes`. Style 1 is a date.
fn workbook(review: &str, notes: &str) -> Vec<u8> {
    use workbook_support::*;
    let mut parts = workbook_parts(&sheet_xml(None, review), false);
    for (name, content) in &mut parts {
        if name == "xl/workbook.xml" {
            *content = content.replace(
                "</sheets>",
                r#"<sheet name="Notes" sheetId="2" r:id="rId2"/></sheets>"#,
            );
        }
        if name == "xl/_rels/workbook.xml.rels" {
            *content = content.replace("</Relationships>", r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#);
        }
    }
    set_part(
        &mut parts,
        "xl/worksheets/sheet2.xml",
        sheet_xml(None, notes),
    );
    set_part(
        &mut parts,
        "xl/styles.xml",
        r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/></cellXfs></styleSheet>"#,
    );
    package(&parts)
}

#[test]
fn a_workbook_says_which_ranges_it_has_and_one_can_be_read() {
    let titled = sheet(&[
        &["=Monthly report"],
        &[],
        &["", "=id", "=place"],
        &["", "=a", "=x"],
        &["", "=b", "=y"],
        &["", "=c", "=z"],
    ]);
    let names = r#"</sheets><definedNames><definedName name="Rows">Review!$B$3:$C$5</definedName><definedName name="Titled">Review!$B$2:$C$6</definedName><definedName name="_xlnm.Print_Area">Review!$A$1:$C$6</definedName><definedName name="Rate">0.2</definedName></definedNames>"#;
    let bytes = {
        use std::io::{Read, Write};
        let made = workbook(&titled, &sheet(&[&["=topic"], &["=x"]]));
        let mut made = zip::ZipArchive::new(std::io::Cursor::new(made)).unwrap();
        let mut named = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for at in 0..made.len() {
            let mut part = made.by_index(at).unwrap();
            let mut text = String::new();
            part.read_to_string(&mut text).unwrap();
            let name = part.name().unwrap().into_owned();
            named
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            named
                .write_all(text.replace("</sheets>", names).as_bytes())
                .unwrap();
        }
        named.finish().unwrap().into_inner()
    };
    let files = Files::new();
    let table = |settings| {
        let report = files.report("xlsx", settings, &[], &[&bytes]);
        report["tables"].as_array().unwrap().clone()
    };
    let all = table(json!({}));
    assert_eq!(all[0]["ranges"], json!(["Rows", "Titled"]));
    assert_eq!(all[1].get("ranges"), None);
    let note = |table: &Json| table["notes"][0]["message"].as_str().unwrap().to_owned();
    assert!(note(&all[0]).ends_with("may be on row 3"));
    // Those of a range count from its first row.
    let titled = table(json!({"range": "Titled"}));
    assert!(note(&titled[0]).ends_with("from row 1, and may be on row 2"));
    let rows = table(json!({"range": "Rows"}));
    let names = rows[0]["columns"].as_array().unwrap().iter();
    let names: Vec<_> = names.map(|column| &column["name"]).collect();
    assert_eq!(
        (names, &rows[0]["rows"]),
        (vec![&json!("id"), &json!("place")], &json!(2))
    );
    let second = table(json!({"sheet": 2}));
    assert_eq!((second.len(), &second[0]["sheet"]), (1, &json!("Notes")));
}

/// Rows of cells: `=text` is text, `@serial` a date, and anything else a number.
fn sheet(rows: &[&[&str]]) -> String {
    let mut sheet = String::new();
    for (row, cells) in (1..).zip(rows) {
        let cells: String = ('A'..)
            .zip(*cells)
            .filter(|(_, cell)| !cell.is_empty())
            .map(|(column, cell)| match cell.split_at(1) {
                ("=", text) => {
                    format!(r#"<c r="{column}{row}" t="inlineStr"><is><t>{text}</t></is></c>"#)
                }
                ("@", serial) => format!(r#"<c r="{column}{row}" s="1"><v>{serial}</v></c>"#),
                _ => format!(r#"<c r="{column}{row}"><v>{cell}</v></c>"#),
            })
            .collect();
        sheet += &format!(r#"<row r="{row}">{cells}</row>"#);
    }
    sheet
}

#[test]
fn a_workbook_is_read_whole_or_by_the_sheet_that_is_named() {
    let review = sheet(&[
        &["=id", "=sold", "=amount", "=units"],
        &["=a", "@46000", "10.5", "3"],
        &["=b", "@46001", "2.25", "4"],
        &["=Total", "", "12.75", "7"],
    ]);
    let bytes = workbook(
        &review,
        &sheet(&[&["=Notes"], &["=topic", "=text"], &["=x", "=y"]]),
    );
    let files = Files::new();
    let report = files.report("xlsx", json!({}), &["id"], &[&bytes]);
    let [first, second] = report["tables"].as_array().unwrap().as_slice() else {
        panic!("{report}")
    };
    assert_eq!(
        (&first["sheet"], &first["rows"]),
        (&json!("Review"), &json!(3))
    );
    assert_eq!(reads_as(first, "sold"), ["date excel_dates=true"]);
    assert_eq!(
        reads_as(first, "amount"),
        ["decimal decimal_quantization={\"rounding\":\"half_even\",\"scale\":2}"]
    );
    assert_eq!(reads_as(first, "units")[0], "int64");
    assert_eq!(first["columns"][1]["stored"], json!({"date": 2}));
    assert_eq!(codes(first), ["POSSIBLE_TOTAL"]);
    assert_eq!(
        (&second["sheet"], second.get("key")),
        (&json!("Notes"), None)
    );
    assert_eq!(codes(second), ["HEADER_ROW"]);

    let one = json!({
        "sheet": "Notes",
        "header_row": 2,
        "timestamp_format": "YYYY-MM-DD HH:mm:ss",
        "timezone": "UTC",
    });
    let report = files.report("xlsx", one, &[], &[&bytes]);
    assert_eq!(report["tables"].as_array().unwrap().len(), 1);
    assert_eq!(reads_as(&report["tables"][0], "text"), ["string"]);
    let wrong = files.binding("xlsx", json!({"sheet": "Reviews"}), &[&bytes]);
    let error = files.contents(&wrong, &[]).unwrap_err();
    assert!(
        error.message.ends_with("did you mean Review?"),
        "{}",
        error.message
    );
}

fn database(files: &Files) -> Vec<u8> {
    let path = files.root.join("made.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE lines (id INTEGER, paid INTEGER, amount TEXT, rate REAL);
         INSERT INTO lines VALUES (1, 0, '10.50', 1.5), (2, 1, '7', 2.5), (2, 1, NULL, 2.5);
         CREATE TABLE empty (code TEXT); CREATE VIEW all_lines AS SELECT * FROM lines;",
    )
    .unwrap();
    drop(conn);
    std::fs::read(path).unwrap()
}

#[test]
fn a_database_is_read_whole_or_by_the_table_that_is_named() {
    let files = Files::new();
    let bytes = database(&files);
    let report = files.report("sqlite", json!({}), &["id"], &[&bytes]);
    let names: Vec<_> = report["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["table"])
        .collect();
    assert_eq!(names, ["empty", "lines"]);
    let lines = &report["tables"][1];
    assert_eq!(reads_as(lines, "id"), ["int64", "decimal"]);
    assert_eq!(reads_as(lines, "paid"), ["int64", "decimal", "boolean"]);
    assert_eq!(reads_as(lines, "amount"), ["decimal", "string"]);
    assert!(reads_as(lines, "rate").is_empty());
    assert_eq!(lines["key"]["places"], json!(["rowid:3"]));
    let view = files.binding("sqlite", json!({"table": "all_lines"}), &[&bytes]);
    assert_eq!(
        files.contents(&view, &[]).unwrap_err().code,
        "INVALID_BINDING"
    );
}

/// Run a recipe that reads `column` as `reading` says, and give the error if it fails.
fn run(
    files: &Files,
    binding: &Binding,
    table: &Json,
    column: &Json,
    reading: &Json,
) -> Option<Error> {
    let mut binding = binding.clone();
    for (name, value) in reading
        .as_object()
        .unwrap()
        .iter()
        .filter(|(name, _)| *name != "type")
    {
        let value = match name.as_str() {
            "excel_dates" => json!(["v"]),
            _ => json!({"v": value}),
        };
        binding.settings.insert(name.clone(), value);
    }
    let path = &column["name"];
    let mut projection = json!({"fields": {
        "v": {"path": path, "data_type": {"kind": reading["type"]}, "nullable": column["blank"] != 0},
        "id": {"path": table["columns"][0]["name"], "data_type": {"kind": "string"}}}});
    if let Some(array) = table["arrays"].get(0) {
        projection["array"] = array.clone();
    }
    let own = |name: &str| json!({"name": name, "expr": {"op": "field", "source": "rows", "field": name}});
    let recipe = json!({"format_version": "0.1", "name": "check",
        "sources": [{"id": "rows", "identity": ["id"], "grain": ["id"], "projection": projection}],
        "outputs": [{"id": "all", "anchor": "rows", "columns": [own("id"), own("v")]}]});
    let recipe = Recipe::from_json(&recipe.to_string()).unwrap();
    let bindings = Bindings::from([("rows".into(), binding)]);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &files.policy(false),
        &AtomicBool::new(false),
    );
    report
        .diagnostics
        .into_iter()
        .find(|d| d.severity == Severity::Error)
}

/// The report must be neither more nor less generous than a run. Every reading runs, and a
/// type that is not among them does not.
#[test]
fn a_run_agrees_with_every_reading() {
    let files = Files::new();
    let text = [
        [
            "2026-12-31",
            "01/02/2026",
            "1.234",
            "5",
            "true",
            "$1,200",
            "0.5",
            "x",
            " 7",
            "20261231",
        ],
        [
            "2026-12-30",
            "02/12/2026",
            "5.678",
            "-6",
            "false",
            "($3.50)",
            "",
            "5",
            "8",
            "20261230",
        ],
    ];
    let mut lines = String::from("id,a,b,c,d,e,f,g,h,i,j\n");
    let mut records = Vec::new();
    for (id, values) in text.iter().enumerate() {
        let quoted = values.map(|value| format!("\"{value}\""));
        lines += &format!("r{id},{}\n", quoted.join(","));
        let mut record = json!({"id": format!("r{id}")});
        for (name, value) in ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
            .iter()
            .zip(values)
        {
            record[name] = json!(value);
        }
        records.push(record);
    }
    let numbers =
        br#"[{"id": "a", "n": 1, "m": 1.5, "t": true, "mixed": 5, "day": 20261231, "o": null},
        {"id": "b", "n": -2, "m": 2, "t": false, "mixed": "1,000", "day": 20270101, "o": null}]"#;
    let cells = sheet(&[
        &["=id", "=day", "=n", "=m", "=mixed", "=both", "=time"],
        &["=a", "@46000", "5", "1.125", "=$5", "@46000", "@46000.5"],
        &["=b", "@46001", "6", "2", "7", "=31/12/2026", "@46001"],
    ]);
    let database = {
        let path = files.root.join("typed.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE t (id TEXT, flag INTEGER, n INTEGER, amount TEXT, day TEXT, rate REAL, whole TEXT);
             INSERT INTO t VALUES ('a', 0, 5, '1.50', '2026-12-31', 1.5, '5'), ('b', 1, 6, NULL, '2026-12-30', 2.0, '6');",
        )
        .unwrap();
        drop(conn);
        std::fs::read(path).unwrap()
    };
    let mut checked = [0, 0];
    for (adapter, settings, bytes) in [
        ("csv", json!({}), lines.into_bytes()),
        ("json", json!({}), json!(records).to_string().into_bytes()),
        ("json", json!({}), numbers.to_vec()),
        (
            "xlsx",
            json!({"sheet": "Review", "header_row": 1}),
            workbook(&cells, ""),
        ),
        ("sqlite", json!({"table": "t"}), database),
    ] {
        let binding = files.binding(adapter, settings, &[&bytes]);
        let report = json!(files.contents(&binding, &[]).unwrap());
        let table = &report["tables"].as_array().unwrap().last().unwrap().clone();
        for column in table["columns"].as_array().unwrap() {
            let readings = column["reads_as"].as_array().unwrap();
            for reading in readings {
                let error = run(&files, &binding, table, column, reading);
                assert!(
                    error.is_none(),
                    "{adapter} {} {reading}: {error:?}",
                    column["name"]
                );
                checked[0] += 1;
            }
            for data_type in ["boolean", "date", "int64", "decimal", "string"] {
                let plain = json!({"type": data_type});
                let blank = column["blank"] == table["rows"];
                if !blank && !readings.contains(&plain) {
                    let error = run(&files, &binding, table, column, &plain);
                    assert!(
                        error.is_some(),
                        "{adapter} {} is also {data_type}",
                        column["name"]
                    );
                    checked[1] += 1;
                }
            }
        }
    }
    assert!(checked[0] > 60 && checked[1] > 60, "{checked:?}");
}

/// The name that the report gives a column of the records of a file.
fn named(binding: &Binding, name: &str) -> String {
    match binding.adapter {
        Adapter::Json | Adapter::Ndjson => format!("/{name}"),
        _ => name.into(),
    }
}

/// Read `id` as text and `amount` as a decimal that can be missing.
fn read(files: &Files, binding: &Binding) -> Result<Vec<[Value; 2]>> {
    let mut projection = json!({"fields": {
        "id": {"path": named(binding, "id"), "data_type": {"kind": "string"}},
        "amount": {"path": named(binding, "amount"), "data_type": {"kind": "decimal"},
            "nullable": true}}});
    if named(binding, "").starts_with('/') {
        projection["array"] = json!("");
    }
    let recipe = json!({"format_version": "0.1", "name": "check", "outputs": [],
        "sources": [{"id": "rows", "identity": ["id"], "grain": ["id"], "projection": projection}]});
    let recipe = Recipe::from_json(&recipe.to_string()).unwrap();
    let bindings = Bindings::from([("rows".into(), binding.clone())]);
    let policy = files.policy(false);
    let mut rows =
        iresiphi::adapters::read_sources(&recipe, &bindings, &policy, &AtomicBool::new(false))?;
    let rows = rows.remove("rows").unwrap().into_iter();
    let field = |row: &Row, name: &str| row.fields.get(name).cloned().unwrap();
    Ok(rows
        .map(|row| [field(&row, "id"), field(&row, "amount")])
        .collect())
}

/// A database with a table `t` that `sql` makes and fills.
fn made(files: &Files, sql: &str) -> Vec<u8> {
    let path = files.root.join("cells.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(sql).unwrap();
    drop(conn);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    bytes
}

fn said(error: Error) -> String {
    format!("{} {}", error.code, error.message)
}

/// A file has the same cells for an inspection as for a run, and what neither can read is
/// refused by both.
#[test]
fn an_inspection_and_a_run_find_the_same_cells() {
    let files = Files::new();
    let lines = made(
        &files,
        "CREATE TABLE t (id TEXT, amount TEXT); INSERT INTO t VALUES ('a', '1.250'), ('b', NULL);
         CREATE VIEW v AS SELECT * FROM t;",
    );
    let book = workbook(
        &sheet(&[&["=id", "=amount"], &["=a", "=1.250"], &["=b", ""]]),
        "",
    );
    let review = json!({"sheet": "Review", "header_row": 1});
    let array = br#"[{"id": "a", "amount": "1.250"}, {"id": "b", "amount": null}]"#;
    let objects =
        b"{\"id\": \"a\", \"amount\": \"1.250\"}\r\n{\"id\": \"b\", \"amount\": null}\r\n\r\n";
    for (adapter, settings, bytes) in [
        ("json", json!({}), &array[..]),
        ("ndjson", json!({}), objects),
        ("csv", json!({}), b"id,amount\na,\"1.250\"\nb,\\N\n"),
        ("sqlite", json!({"table": "t"}), &lines),
        ("xlsx", review.clone(), &book),
    ] {
        let binding = files.binding(adapter, settings, &[bytes]);
        let report = files.contents(&binding, &[&named(&binding, "id")]);
        let table = &json!(report.unwrap())["tables"][0];
        let column = &table["columns"][1];
        assert_eq!((&table["rows"], &column["blank"]), (&json!(2), &json!(1)));
        assert_eq!(table["key"]["unique"], true, "{adapter}");
        assert_eq!(column["reads_as"][0]["type"], "decimal", "{adapter}");
        let rows = json!(read(&files, &binding).unwrap());
        let amount = json!({"kind": "decimal", "value": "1.250"});
        assert_eq!(
            (&rows[0][1], &rows[1][1]),
            (&amount, &json!({"kind": "null"}))
        );
        assert_eq!(
            (&rows[0][0]["value"], &rows[1][0]["value"]),
            (&json!("a"), &json!("b"))
        );
    }

    let formula = r#"<row r="1"><c r="A1" t="inlineStr"><is><t>id</t></is></c><c r="B1" t="inlineStr"><is><t>amount</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>a</t></is></c><c r="B2"><f>1+1</f></c></row>"#;
    let uncached = workbook(formula, "");
    let blank = "INVALID_JSON line 2 is blank";
    let quote = "INVALID_CSV unterminated quoted field at byte 15";
    let view = "INVALID_BINDING v is not an ordinary rowid table; views, virtual tables and WITHOUT ROWID tables are not supported";
    let cache = "FORMULA_CACHE_MISSING formula requires an unambiguous stored cached value; formulas are not evaluated";
    let twice = br#"[{"id": "a", "amount": "1", "\u0061mount": "2"}]"#;
    for (adapter, settings, bytes, found, read_as) in [
        (
            "ndjson",
            json!({}),
            &b"{\"id\": \"a\", \"amount\": \"1\"}\n\n{\"id\": \"b\", \"amount\": \"2\"}\n"[..],
            blank,
            blank,
        ),
        (
            "json",
            json!({}),
            twice,
            "DUPLICATE_JSON_KEY duplicate JSON key at line 1 column 40",
            "DUPLICATE_JSON_KEY duplicate JSON key at line 1 column 41",
        ),
        ("csv", json!({}), b"id,amount\na,\"1\n", quote, quote),
        ("sqlite", json!({"table": "v"}), &lines, view, view),
        ("xlsx", review, &uncached, cache, cache),
    ] {
        let binding = files.binding(adapter, settings, &[bytes]);
        assert_eq!(said(files.contents(&binding, &[]).unwrap_err()), found);
        assert_eq!(said(read(&files, &binding).unwrap_err()), read_as);
    }
}

/// An inspection describes what a run refuses, so that its reader can set it right.
#[test]
fn an_inspection_notes_what_a_run_refuses() {
    let files = Files::new();
    let review = json!({"sheet": "Review", "header_row": 1});
    let twice = workbook(&sheet(&[&["=id", "=id"], &["=a", "=1"]]), "");
    let blank = workbook("", "");
    let none = made(
        &files,
        "CREATE TABLE t (id TEXT PRIMARY KEY, amount TEXT) WITHOUT ROWID;",
    );
    let header = &["DUPLICATE_HEADER"][..];
    // The tables that are found, with the rows and notes of each, and what a run says.
    for (adapter, settings, bytes, tables, run) in [
        (
            "csv",
            json!({}),
            &b"id,id\na,1\n"[..],
            vec![(1, header)],
            "INVALID_CSV duplicate header",
        ),
        (
            "csv",
            json!({}),
            b"id,amount\n\nx,1,2\n",
            vec![(0, &["BLANK_LINE", "UNEVEN_ROW"])],
            "INVALID_CSV record 2 has 1 fields; header declares 2",
        ),
        (
            "xlsx",
            review.clone(),
            &twice,
            vec![(1, header)],
            "INVALID_XLSX duplicate worksheet header",
        ),
        (
            "xlsx",
            review,
            &blank,
            vec![(0, &[])],
            "INVALID_PROJECTION worksheet has no header",
        ),
        (
            "xlsx",
            json!({}),
            &blank,
            vec![(0, &[]), (0, &[])],
            "INVALID_BINDING XLSX sheet or range must be explicitly named",
        ),
        (
            "sqlite",
            json!({}),
            &none,
            vec![],
            "INVALID_BINDING a sqlite binding names one table in settings.table",
        ),
    ] {
        let binding = files.binding(adapter, settings, &[bytes]);
        let report = json!(files.contents(&binding, &[]).unwrap());
        let found = report["tables"].as_array().unwrap().iter();
        let found = found.map(|table| (table["rows"].as_u64().unwrap(), codes(table)));
        let expected = tables
            .into_iter()
            .map(|(rows, notes)| (rows, notes.to_vec()));
        assert!(found.eq(expected), "{report}");
        assert_eq!(said(read(&files, &binding).unwrap_err()), run);
    }

    // Text that is left empty is blank, and a run keeps it unless it is another type.
    let binding = files.binding("csv", json!({}), &[b"id,amount\n,\n"]);
    let report = json!(files.contents(&binding, &[]).unwrap());
    let blank = &report["tables"][0]["columns"];
    assert_eq!(
        (&blank[0]["blank"], &blank[1]["blank"]),
        (&json!(1), &json!(1))
    );
    let rows = json!(read(&files, &binding).unwrap());
    assert_eq!(rows[0][0], json!({"kind": "string", "value": ""}));
    assert_eq!(rows[0][1], json!({"kind": "null"}));
}

/// A report stays small, whatever is in the file.
#[test]
fn a_report_has_limits_of_its_own() {
    let files = Files::new();
    let long = |first: char| format!("{first}{}", "é".repeat(80));
    let text: String = ['a', 'b', 'c', 'd']
        .map(|first| long(first) + "\n")
        .concat();
    let binding = files.binding("csv", json!({}), &[format!("code\n{text}").as_bytes()]);
    let shown = json!(inspect(&binding, &[], &files.policy(true)).unwrap());
    let cut = ['a', 'b', 'c'].map(|first| format!("{first}{}…", "é".repeat(79)));
    let column = &shown["tables"][0]["columns"][0];
    assert_eq!(
        (&column["samples"], &column["distinct"]),
        (&json!(cut), &json!(4))
    );

    // The document is a table of its own.
    let tables = |count: usize| {
        let arrays = (1..count).map(|n| (format!("a{n}"), json!([{"b": 1}])));
        Json::Object(arrays.collect()).to_string()
    };
    let columns = |count: usize| {
        let fields = (0..count).map(|n| (format!("c{n}"), Json::Null));
        json!([Json::Object(fields.collect())]).to_string()
    };
    for (what, most, text) in [
        ("tables", 1_000, &tables as &dyn Fn(usize) -> String),
        ("columns", 10_000, &columns),
    ] {
        let inspected = |count| {
            let binding = files.binding("json", json!({}), &[text(count).as_bytes()]);
            files.contents(&binding, &[])
        };
        let report = json!(inspected(most).unwrap());
        let tables = report["tables"].as_array().unwrap();
        let found = match what {
            "tables" => tables.len(),
            _ => tables.last().unwrap()["columns"].as_array().unwrap().len(),
        };
        assert_eq!(found, most);
        let error = said(inspected(most + 1).unwrap_err());
        assert_eq!(error, format!("RESOURCE_LIMIT {what} of a file"));
    }
}

#[test]
fn a_cancelled_or_forbidden_inspection_reports_nothing() {
    let files = Files::new();
    let binding = files.binding("csv", json!({}), &[b"a\n1\n"]);
    let cancel = AtomicBool::new(true);
    let error = iresiphi::inspect_with_cancel(&binding, &[], &files.policy(false), &cancel);
    assert_eq!(error.unwrap_err().code, "CANCELLED");
    let mut policy = files.policy(false);
    policy.allowed_read_roots = vec![files.root.join("elsewhere")];
    std::fs::create_dir(files.root.join("elsewhere")).unwrap();
    assert_eq!(
        inspect(&binding, &[], &policy).unwrap_err().code,
        "POLICY_DENIED"
    );
    let unknown = files.binding("csv", json!({"sheet": "x"}), &[b"a\n1\n"]);
    assert_eq!(
        files.contents(&unknown, &[]).unwrap_err().code,
        "INVALID_BINDING"
    );
}

#[test]
fn naming_a_cloud_object_does_not_grant_access() {
    let access = iresiphi::access::resolve(
        serde_json::json!({
            "items": {"adapter": "csv", "path": "s3://example-bucket/private/items.csv"}
        }),
        None,
        None,
    )
    .unwrap();
    let source = &access.bindings["items"];
    assert_eq!(
        source.path.first().to_str(),
        Some("s3://example-bucket/private/items.csv"),
    );
    let error = iresiphi::adapters::inspect(source, &[], &access.policy).unwrap_err();
    assert_eq!(error.code, "POLICY_DENIED");
}

#[test]
fn cloud_prefix_listing_requires_an_explicit_allowlist() {
    let binding = serde_json::from_value(json!({
        "adapter": "csv",
        "path": "s3://example-bucket/private/"
    }))
    .unwrap();
    let policy = Policy {
        allowed_read_uris: vec!["s3://example-bucket/public".into()],
        ..Policy::default()
    };
    assert_eq!(
        inspect(&binding, &[], &policy).unwrap_err().code,
        "POLICY_DENIED"
    );
}
