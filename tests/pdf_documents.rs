//! The labels of PDF documents read through the public API: one record for each document, with the
//! value beside, below or above each label that the recipe names. What is not clear is refused.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::adapters::{SourceRead, read_sources_observed};
use iresiphi::model::*;
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::PathBuf, sync::atomic::AtomicBool};
use support::{HELVETICA, at, field, pages};

type Text = (i32, i32, &'static str);

fn page(texts: &[Text]) -> String {
    let texts = texts.iter().map(|(x, down, text)| at(*x, *down, text));
    texts.collect()
}

fn file(contents: &[String]) -> Vec<u8> {
    let all: Vec<_> = contents.iter().map(|page| ("", page.as_str())).collect();
    pages(HELVETICA, &all, &[])
}

/// A source of documents whose fields read these labels.
struct Documents {
    dir: tempfile::TempDir,
    fields: Vec<(&'static str, &'static str, bool)>,
    binding: Binding,
    policy: Policy,
}

impl Documents {
    fn files(files: &[Vec<u8>], labels: &[&'static str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = files.iter().enumerate().map(|(at, bytes)| {
            let path = root.join(format!("{at}.pdf"));
            std::fs::write(&path, bytes).unwrap();
            path
        });
        let paths: Vec<PathBuf> = paths.collect();
        let settings = json!({"mode": "document", "ocr": "never"});
        Self {
            dir,
            fields: labels.iter().map(|name| (*name, "string", true)).collect(),
            binding: Binding {
                path: paths.try_into().unwrap(),
                adapter: Adapter::Pdf,
                settings: serde_json::from_value(settings).unwrap(),
            },
            policy: Policy {
                allowed_read_roots: vec![root],
                evidence: Evidence::Full,
                ..Policy::default()
            },
        }
    }

    fn of(texts: &[Text], labels: &[&'static str]) -> Self {
        Self::files(&[file(&[page(texts)])], labels)
    }

    fn setting(mut self, key: &str, value: Json) -> Self {
        self.binding.settings.insert(key.into(), value);
        self
    }

    fn recipe(&self) -> Recipe {
        let own = ["file", "page"];
        let mut fields = serde_json::Map::new();
        for name in ["file", "page", "last_page"] {
            fields.insert(name.into(), field(name, "int64", false));
        }
        for (at, (path, kind, nullable)) in self.fields.iter().enumerate() {
            fields.insert(format!("f{at}"), field(path, kind, *nullable));
        }
        support::recipe(json!({
            "format_version":"0.1","name":"documents",
            "sources":[{"id":"rows","projection":{"fields":fields},"identity":own,"grain":own}],
            "outputs":[{"id":"out","anchor":"rows","columns":[{"name":"page",
                "expr":{"op":"field","source":"rows","field":"page","path":[]}}]}]
        }))
    }

    fn observed(&self) -> Result<(Vec<Row>, SourceRead)> {
        let never = AtomicBool::new(false);
        let bindings = BTreeMap::from([("rows".into(), self.binding.clone())]);
        let (mut rows, mut reads) =
            read_sources_observed(&self.recipe(), &bindings, &self.policy, &never)?;
        Ok((rows.remove("rows").unwrap(), reads.remove("rows").unwrap()))
    }

    /// The values of each document, with `-` for one that is missing.
    fn rows(&self) -> Vec<Vec<String>> {
        let (rows, _) = self.observed().unwrap_or_else(|error| panic!("{error:?}"));
        let fields = |row: &Row| {
            let values = (0..self.fields.len()).map(|at| text(row, &format!("f{at}")));
            values.collect()
        };
        rows.iter().map(fields).collect()
    }

    fn row(&self) -> Vec<String> {
        let mut rows = self.rows();
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    fn error(&self) -> Error {
        self.observed().map(drop).expect_err("the read fails")
    }
}

fn text(row: &Row, name: &str) -> String {
    match &row.fields[name] {
        Value::Null => "-".to_owned(),
        Value::String { value } | Value::Decimal { value } | Value::Date { value } => {
            value.to_string()
        }
        Value::Int64 { value } => value.to_string(),
        other => panic!("{other:?}"),
    }
}

fn code(case: &Documents, wanted: &str, message: &str) {
    let error = case.error();
    assert_eq!(error.code, wanted, "{error:?}");
    assert!(error.message.contains(message), "{error:?}");
}

/// What the evidence says of a field: the page and box of each place.
fn places(row: &Row, name: &str) -> Json {
    let all = row.field_locations.as_ref().unwrap();
    json!(all[name])
}

const HEADER: [Text; 9] = [
    (50, 40, "Example Pty Ltd"),
    (350, 60, "Invoice number"),
    (460, 60, "INV-7"),
    (350, 76, "Invoice date"),
    (460, 76, "2026-12-31"),
    (350, 92, "Order"),
    (460, 92, "PO-9"),
    (50, 300, "Total due"),
    (460, 300, "1,250.50"),
];

#[test]
fn a_label_has_the_value_to_its_right() {
    let names = ["Invoice number", "Order", "Invoice date"];
    let case = Documents::of(&HEADER, &names);
    assert_eq!(case.row(), ["INV-7", "PO-9", "2026-12-31"]);
    let (rows, read) = case.observed().unwrap();
    assert_eq!(rows[0].reference.location, "page:1 document:1");
    let place = places(&rows[0], "f0");
    assert_eq!(place.as_array().unwrap().len(), 1);
    assert_eq!(
        [&place[0]["page"], &place[0]["bbox"][0]],
        [&json!(1), &json!("460.00")]
    );
    assert_eq!(places(&rows[0], "page"), json!([]));
    let labels = json!(read.labels.unwrap());
    let counts =
        json!({"found": 1, "missing": 0, "without_value": 0, "passed_over": 0, "more_lines": 0});
    assert_eq!(labels["Invoice number"], counts);
    // The same is read wherever it is on the page.
    let moved = HEADER.map(|(x, down, text)| (x - 30, down + 333, text));
    assert_eq!(Documents::of(&moved, &names).row(), case.row());
}

#[test]
fn values_have_types_and_formats() {
    let mut case = Documents::of(&HEADER, &[]);
    case.fields = vec![("Invoice date", "date", false), ("Order", "string", false)];
    assert_eq!(case.row(), ["2026-12-31", "PO-9"]);
    // It is further from its label than a value is looked for.
    case.fields = vec![("Total due", "decimal", false)];
    let case = case.setting("number_format", json!({"thousands": ","}));
    let error = case.error();
    assert_eq!(error.code, "NULL_REQUIRED");
    assert!(error.remediation.unwrap().contains("with box"));
    let boxed = json!({"Total due": {"box": [0, 450, 0, 12]}});
    assert_eq!(case.setting("labels", boxed).row(), ["1250.50"]);
}

#[test]
fn a_colon_or_number_sign_is_no_part_of_a_value() {
    for (texts, name, value) in [
        (
            vec![(50, 100, "Invoice number: INV-7")],
            "Invoice number",
            "INV-7",
        ),
        (
            vec![(50, 100, "Invoice number : INV-7")],
            "Invoice number",
            "INV-7",
        ),
        (
            vec![(50, 100, "Invoice number INV-7")],
            "Invoice number",
            "INV-7",
        ),
        (vec![(50, 100, "Invoice #: INV-7")], "Invoice", "INV-7"),
        (vec![(50, 100, "Invoice #: INV-7")], "Invoice #", "INV-7"),
        (vec![(50, 100, "Invoice#: INV-7")], "Invoice #", "INV-7"),
        (vec![(50, 100, "Invoice:INV-7")], "Invoice", "INV-7"),
        (vec![(50, 100, "Invoice #7")], "Invoice #", "7"),
        (vec![(50, 100, "Invoice #7")], "Invoice", "#7"),
        (
            vec![(50, 100, "Invoice"), (200, 100, "INV-7")],
            "Invoice",
            "INV-7",
        ),
        (
            vec![(50, 100, "Invoice:"), (200, 100, "INV-7")],
            "Invoice",
            "INV-7",
        ),
        (
            vec![(50, 100, "Invoices 9"), (50, 120, "Invoice 7")],
            "Invoice",
            "7",
        ),
        (
            vec![(50, 100, "Date: 1 May"), (50, 120, "Place: 7 Long street")],
            "Place",
            "7 Long street",
        ),
        // The value of one label can end where the next one starts.
        (
            vec![(50, 100, "Invoice: INV-7 Date: 1 May")],
            "Invoice",
            "INV-7",
        ),
        (
            vec![(50, 100, "Invoice: INV-7 Date: 1 May")],
            "Date",
            "1 May",
        ),
    ] {
        let case = Documents::of(&texts, &[name]);
        assert_eq!(case.row(), [value], "{texts:?} {name}");
    }
}

#[test]
fn a_neighbour_is_not_the_value() {
    // Without a value, the next label is not taken for it.
    let row = [
        (50, 100, "Order:"),
        (150, 100, "Date:"),
        (250, 100, "1 May"),
    ];
    assert_eq!(Documents::of(&row, &["Order"]).row(), ["-"]);
    let row = [(50, 100, "Order"), (150, 100, "Date"), (250, 100, "1 May")];
    assert_eq!(
        Documents::of(&row, &["Order", "Date"]).row(),
        ["-", "1 May"]
    );
    // A longer label that is read too is not the shorter one.
    let sums = [
        (50, 100, "Total"),
        (150, 100, "100.00"),
        (50, 120, "Total due"),
        (150, 120, "110.00"),
    ];
    let both = Documents::of(&sums, &["Total", "Total due"]);
    assert_eq!(both.row(), ["100.00", "110.00"]);
    // Where the next label starts in one text is not always clear.
    let text = [(50, 100, "Invoice: INV-7 Due date: 1 May")];
    code(
        &Documents::of(&text, &["Invoice"]),
        "INVALID_PDF",
        "label Invoice: another label",
    );
    let known = Documents::of(&text, &["Invoice", "Due date"]);
    assert_eq!(known.row(), ["INV-7", "1 May"]);
    let stops = json!({"Invoice": {"stop_at": "Due"}});
    let stopped = Documents::of(&text, &["Invoice"]).setting("labels", stops);
    assert_eq!(stopped.row(), ["INV-7"]);
}

#[test]
fn headings_above_their_values_are_not_misread() {
    let row = [
        (50, 100, "Terms"),
        (150, 100, "Account no."),
        (50, 116, "Net 30"),
        (150, 116, "ACC-4421"),
    ];
    let case = Documents::of(&row, &["Terms"]);
    code(&case, "INVALID_PDF", "to the right of it or below it");
    let below = case.setting("labels", json!({"Terms": "below"}));
    assert_eq!(below.row(), ["Net 30"]);
    let right = below.setting("labels", json!({"Terms": "right"}));
    assert_eq!(right.row(), ["Account no."]);
    // Values beside their labels are clear by a digit, a colon, or labels that are read too.
    let rows = |name: &'static str| {
        [
            (50, 100, name),
            (150, 100, "Jane Citizen"),
            (50, 116, "Terms"),
            (150, 116, "Net thirty"),
        ]
    };
    code(
        &Documents::of(&rows("Customer"), &["Customer"]),
        "INVALID_PDF",
        "right",
    );
    assert_eq!(
        Documents::of(&rows("Customer:"), &["Customer"]).row(),
        ["Jane Citizen"]
    );
    let both = Documents::of(&rows("Customer"), &["Customer", "Terms"]);
    assert_eq!(both.row(), ["Jane Citizen", "Net thirty"]);
}

#[test]
fn a_label_is_not_the_start_of_a_longer_one() {
    let texts = [(50, 100, "Order number"), (50, 200, "Invoice number INV-7")];
    for name in ["Order", "Invoice"] {
        let case = Documents::of(&texts, &[name]);
        code(&case, "INVALID_PDF", "the rest of a longer label");
    }
    // What follows a colon, or starts with a digit, is a value.
    let texts = [(50, 100, "Customer: Jane Citizen"), (50, 200, "Order 7 A")];
    let case = Documents::of(&texts, &["Customer", "Order"]);
    assert_eq!(case.row(), ["Jane Citizen", "7 A"]);
    let texts = [(50, 100, "Customer Jane Citizen")];
    let case = Documents::of(&texts, &["Customer"]);
    let case = case.setting("labels", json!({"Customer": "right"}));
    assert_eq!(case.row(), ["Jane Citizen"]);
    // A heading without a value is not read as if the one beside it was that.
    let texts = [(50, 100, "Terms"), (150, 100, "Order"), (150, 116, "PO-9")];
    code(
        &Documents::of(&texts, &["Terms"]),
        "INVALID_PDF",
        "or below it",
    );
}

#[test]
fn a_label_can_be_missing_or_have_no_value() {
    let texts = [(50, 100, "Order"), (50, 116, "PO-9")];
    let case = Documents::of(&texts, &["Order", "Terms"]);
    assert_eq!(case.row(), ["-", "-"]);
    let (rows, read) = case.observed().unwrap();
    // It says where the value was looked for, or that there is no such place.
    assert_eq!(places(&rows[0], "f0")[0]["page"], 1);
    assert_eq!(places(&rows[0], "f1"), json!([]));
    let labels = json!(read.labels.unwrap());
    assert_eq!(
        [
            &labels["Order"]["without_value"],
            &labels["Terms"]["missing"]
        ],
        [1, 1]
    );
    for (name, why) in [
        ("Order", "\"below\""),
        ("Terms", "No page has the label Terms"),
    ] {
        let mut case = Documents::of(&texts, &[]);
        case.fields = vec![(name, "string", false)];
        let error = case.error();
        assert_eq!(error.code, "NULL_REQUIRED");
        assert!(
            error.remediation.as_ref().unwrap().contains(why),
            "{error:?}"
        );
        assert!(!format!("{error:?}").contains("PO-9"));
    }
}

#[test]
fn a_label_on_several_pages_has_to_say_the_same() {
    let first = page(&[(50, 100, "Invoice INV-7")]);
    let same = [first.clone(), first.clone()];
    let case = Documents::files(&[file(&same)], &["Invoice"]);
    let (rows, _) = case.observed().unwrap();
    assert_eq!(text(&rows[0], "f0"), "INV-7");
    assert_eq!(text(&rows[0], "last_page"), "2");
    let pages: Vec<_> = places(&rows[0], "f0").as_array().unwrap().clone();
    assert_eq!([&pages[0]["page"], &pages[1]["page"]], [1, 2]);

    let other = [first.clone(), page(&[(50, 100, "Invoice INV-8")])];
    let case = Documents::files(&[file(&other)], &["Invoice"]);
    code(
        &case,
        "INVALID_PDF",
        "page 2: label Invoice has another value than on page 1",
    );
    assert!(!case.error().message.contains("INV"));
    let mut taken = case;
    for (take, value) in [("first", "INV-7"), ("last", "INV-8")] {
        taken = taken.setting("labels", json!({"Invoice": {"take": take}}));
        assert_eq!(taken.row(), [value]);
    }
    let empty = [first.clone(), page(&[(50, 100, "Invoice")])];
    let case = Documents::files(&[file(&empty)], &["Invoice"]);
    code(
        &case,
        "INVALID_PDF",
        "page 2: label Invoice has no value, and on page 1 text follows it",
    );
    let picked = json!({"Invoice": {"value_regex": "INV-\\d+"}});
    let picked = Documents::files(&[file(&empty)], &["Invoice"]).setting("labels", picked);
    assert_eq!(picked.row(), ["INV-7"]);
    let clear = [page(&[(50, 100, "Invoice: INV-7")]), empty[1].clone()];
    code(
        &Documents::files(&[file(&clear)], &["Invoice"]),
        "INVALID_PDF",
        "page 2: label Invoice has no value, and on page 1 it has one",
    );
    let case = case.setting("pages", json!([1]));
    assert_eq!(case.row(), ["INV-7"]);
}

#[test]
fn a_sentence_does_not_count_beside_a_clear_label() {
    let texts = [
        (50, 100, "Total due"),
        (200, 100, "110.00"),
        (50, 300, "Total due within 30 days of this invoice"),
        (50, 320, "Please pay the Total due on time"),
    ];
    let case = Documents::of(&texts, &["Total due"]);
    assert_eq!(case.row(), ["110.00"]);
    let (_, read) = case.observed().unwrap();
    assert_eq!(json!(read.labels.unwrap())["Total due"]["passed_over"], 1);
}

const ADDRESSES: [Text; 8] = [
    (50, 100, "Bill to"),
    (250, 100, "Ship to"),
    (50, 116, "Jane Citizen"),
    (250, 116, "Hilltop Stores"),
    (50, 132, "7 Long street"),
    (250, 132, "Dock 4"),
    (50, 148, "Sampletown"),
    (250, 148, "Exampleville"),
];

#[test]
fn values_can_be_below_or_above() {
    let case = Documents::of(&ADDRESSES, &["Bill to", "Ship to"]);
    let one = case.setting("labels", json!({"Bill to": "below", "Ship to": "below"}));
    assert_eq!(one.row(), ["Jane Citizen", "Hilltop Stores"]);
    let (_, read) = one.observed().unwrap();
    assert_eq!(json!(read.labels.unwrap())["Bill to"]["more_lines"], 2);
    let all = json!({"direction": "below", "lines": 5});
    let all = one.setting("labels", json!({"Bill to": all.clone(), "Ship to": all}));
    assert_eq!(
        all.row(),
        [
            "Jane Citizen\n7 Long street\nSampletown",
            "Hilltop Stores\nDock 4\nExampleville"
        ]
    );
    let (rows, _) = all.observed().unwrap();
    assert_eq!(places(&rows[0], "f0").as_array().unwrap().len(), 3);

    let turned = ADDRESSES.map(|(x, down, text)| (x, 300 - down, text));
    let above = json!({"direction": "above", "lines": 2});
    let above = Documents::of(&turned, &["Ship to"]).setting("labels", json!({"Ship to": above}));
    assert_eq!(above.row(), ["Dock 4\nHilltop Stores"]);
    let left = [(50, 100, "7.50"), (150, 100, "Total"), (150, 120, "Total")];
    let left = Documents::of(&left[..2], &["Total"]).setting("labels", json!({"Total": "left"}));
    assert_eq!(left.row(), ["7.50"]);
}

#[test]
fn a_text_below_two_labels_is_refused() {
    let texts = [
        (50, 100, "Terms"),
        (100, 100, "Place"),
        (50, 116, "Net thirty days"),
    ];
    let case = Documents::of(&texts, &["Terms"]).setting("labels", json!({"Terms": "below"}));
    code(&case, "INVALID_PDF", "also below or above another text");
}

#[test]
fn a_box_says_where_the_value_is() {
    let texts = [
        (50, 100, "Total"),
        (420, 100, "9.00"),
        (50, 140, "Weight"),
        (420, 140, "8 kg"),
    ];
    let far = json!({"Total": {"box": [300, "450.5", -2, 14]}});
    let case = Documents::of(&texts, &["Total"]).setting("labels", far);
    assert_eq!(case.row(), ["9.00"]);
    let across = json!({"Total": {"direction": "below", "box": [20, 50, 350, 450]}});
    let case = case.setting("labels", across);
    assert_eq!(case.row(), ["8 kg"]);
    // The same as parts of a page of 612 by 792 points.
    let parts = json!({"Total": {"box": ["0.5", "0.7", "-0.01", "0.02"]}});
    let case = case
        .setting("units", json!("normalized"))
        .setting("labels", parts);
    assert_eq!(case.row(), ["9.00"]);
}

#[test]
fn a_label_can_be_written_in_several_ways() {
    let lines = [
        (50, 100, "Purchase order"),
        (50, 113, "number"),
        (200, 107, "PO-9"),
    ];
    assert_eq!(
        Documents::of(&lines, &["Purchase order number"]).row(),
        ["PO-9"]
    );
    let files = [
        file(&[page(&[(50, 100, "Invoice no. INV-7")])]),
        file(&[page(&[(50, 100, "Inv: INV-8")])]),
    ];
    let texts = json!({"Number": {"text": ["Invoice no.", "Inv"]}});
    let case = Documents::files(&files, &["Number"]).setting("labels", texts);
    assert_eq!(case.rows(), [["INV-7"], ["INV-8"]]);
    let regex = json!({"Number": {"regex": "(?i)inv(oice no\\.)?"}});
    assert_eq!(case.setting("labels", regex).rows(), [["INV-7"], ["INV-8"]]);
}

#[test]
fn a_pattern_picks_the_value() {
    let texts = [
        (50, 100, "Total"),
        (150, 100, "$"),
        (200, 100, "1,250.00 AUD"),
    ];
    let case = |pattern: &str| {
        let rule = json!({"Total": {"value_regex": pattern}});
        Documents::of(&texts, &["Total"]).setting("labels", rule)
    };
    let amount = case(r"([\d,.]+) AUD");
    assert_eq!(amount.row(), ["1,250.00"]);
    let (rows, _) = amount.observed().unwrap();
    assert_eq!(places(&rows[0], "f0")[0]["bbox"][0], "200.00");
    assert_eq!(case("USD").row(), ["-"]);
    code(&case(r"\d"), "INVALID_PDF", "more than once");
}

#[test]
fn a_file_can_have_several_documents() {
    let invoice = |number: &str, more: &str| {
        at(50, 100, &format!("Invoice {number}")) + &at(50, 120, &format!("Terms: {more}"))
    };
    let contents = [
        invoice("INV-7", "Net 30"),
        page(&[(50, 100, "Page 2")]),
        invoice("INV-8", "Net 7"),
        invoice("INV-8", "Net 7"),
        invoice("INV-9", "Net 9"),
    ];
    let case = Documents::files(&[file(&contents)], &["Invoice", "Terms"]);
    code(&case, "INVALID_PDF", "another value");
    let case = case.setting("starts_at", json!("Invoice"));
    let (rows, read) = case.observed().unwrap();
    let of = |row: &Row| ["page", "last_page", "f0", "f1"].map(|name| text(row, name));
    let all: Vec<_> = rows.iter().map(of).collect();
    let wanted = [
        ["1", "2", "INV-7", "Net 30"],
        ["3", "4", "INV-8", "Net 7"],
        ["5", "5", "INV-9", "Net 9"],
    ];
    assert_eq!(json!(all), json!(wanted));
    assert_eq!(rows[1].reference.location, "page:3 document:1");
    assert_eq!(json!(read.labels.unwrap())["Invoice"]["found"], 4);

    let late = [page(&[(50, 100, "Cover")]), invoice("INV-7", "Net 30")];
    let late = Documents::files(&[file(&late)], &["Invoice"]);
    let late = late.setting("starts_at", json!("Invoice"));
    code(
        &late,
        "INVALID_PDF",
        "is not there, and no page before has it",
    );
    assert_eq!(late.setting("pages", json!(["2-"])).row(), ["INV-7"]);
}

#[test]
fn many_pages_give_the_same_on_every_thread() {
    let contents = (0..60).map(|at| {
        let number = at / 3;
        page(&[]) + &support::at(50, 100, &format!("Invoice INV-{number}"))
    });
    let contents: Vec<_> = contents.collect();
    let case = Documents::files(&[file(&contents)], &["Invoice"]);
    let case = case.setting("starts_at", json!("Invoice"));
    let wanted: Vec<_> = (0..20).map(|at| vec![format!("INV-{at}")]).collect();
    assert_eq!(case.rows(), wanted);
}

#[test]
fn settings_are_checked() {
    let case = || Documents::of(&HEADER, &["Order"]);
    for (key, value, message) in [
        ("labels", json!(["Order"]), "labels must map"),
        (
            "labels",
            json!({"Order": "up"}),
            "right, below, left, above",
        ),
        (
            "labels",
            json!({"Order": {"where": "right"}}),
            "there is no where",
        ),
        ("labels", json!({"Order": {"text": ""}}), "text must be"),
        ("labels", json!({"Order": {"text": []}}), "text must be"),
        (
            "labels",
            json!({"Order": {"text": "a", "regex": "a"}}),
            "do not go together",
        ),
        (
            "labels",
            json!({"Order": {"regex": "("}}),
            "not a regular expression",
        ),
        (
            "labels",
            json!({"Order": {"value_regex": "(a)(b)"}}),
            "one group",
        ),
        ("labels", json!({"Order": {"lines": 0}}), "lines must be"),
        (
            "labels",
            json!({"Order": {"box": [5, 1, 0, 1]}}),
            "box must be",
        ),
        (
            "labels",
            json!({"Order": {"box": [0, 1.5, 0, 1]}}),
            "box must be",
        ),
        (
            "labels",
            json!({"Order": {"take": "any"}}),
            "only, first, last",
        ),
        ("labels", json!({"Oder": "below"}), "which no field reads"),
        ("labels", json!({"page": "below"}), "place of a record"),
        ("starts_at", json!(""), "starts_at must be"),
        (
            "header_row",
            json!(1),
            "only for mode \"table\", and this is document",
        ),
    ] {
        code(&case().setting(key, value), "INVALID_BINDING", message);
    }
    let words = case().setting("mode", json!("words"));
    let both = words.setting("pages", json!([1]));
    code(
        &both,
        "INVALID_BINDING",
        "only for mode \"table\" or \"document\"",
    );
}

#[test]
fn limits_hold() {
    let texts: String = (0..40)
        .map(|at| support::at(50, 20 + 15 * at, "Order: PO-1234"))
        .collect();
    let mut case = Documents::files(&[file(&[texts])], &["Order"]);
    case.policy.limits.field_bytes = 5;
    let error = case.error();
    assert_eq!(error.code, "RESOURCE_LIMIT", "{error:?}");
    drop(case.dir);
}

fn seen(case: &Documents, has_values: bool) -> Json {
    let policy = Policy {
        diagnostic_values: has_values,
        ..case.policy.clone()
    };
    let contents = iresiphi::inspect(&case.binding, &[], &policy);
    json!(contents.unwrap_or_else(|error| panic!("{error:?}")))
}

fn codes(contents: &Json) -> Vec<&str> {
    let notes = contents["tables"][0]["notes"].as_array().unwrap();
    notes
        .iter()
        .map(|note| note["code"].as_str().unwrap())
        .collect()
}

#[test]
fn inspect_proposes_labels() {
    let texts = [
        (350, 60, "Invoice number:"),
        (460, 60, "INV-7"),
        (350, 76, "Order: PO-9 Date: 1 May"),
        (50, 140, "Bill to"),
        (50, 156, "Jane Citizen"),
        (50, 300, "Total due"),
        (200, 300, "9.50"),
        (50, 500, "Thank you"),
    ];
    let case = Documents::files(&[file(&[page(&texts), page(&texts[..2])])], &[]);
    let contents = seen(&case, true);
    let labels = json!([
        {"name": "Invoice number", "found": 2, "right": "INV-7"},
        {"name": "Order", "found": 1, "right": "PO-9"},
        {"name": "Date", "found": 1, "right": "1 May"},
        {"name": "Bill to", "found": 1, "below": "Jane Citizen"},
        {"name": "Total due", "found": 1, "right": "9.50"},
    ]);
    assert_eq!(contents["labels"], labels);
    assert_eq!(codes(&contents), ["LABELS_PROPOSED"]);
    let table = &contents["tables"][0];
    assert_eq!(table["rows"], 1);
    let names = |table: &Json| -> Vec<Json> {
        let columns = table["columns"].as_array().unwrap().iter();
        columns.map(|column| column["name"].clone()).collect()
    };
    assert_eq!(names(table), ["file", "page", "last_page"]);

    // Without leave to show data, only what a colon says is a label is named.
    let contents = seen(&case, false);
    let labels = json!([
        {"name": "Invoice number", "found": 2},
        {"name": "Order", "found": 1},
        {"name": "Date", "found": 1},
    ]);
    assert_eq!(contents["labels"], labels);
    assert_eq!(
        codes(&contents),
        ["LABELS_PROPOSED", "ONLY_LABELS_WITH_COLON"]
    );
    let all = contents.to_string();
    let data = ["INV-7", "PO-9", "May", "Jane", "9.50", "Bill to"];
    assert!(data.iter().all(|text| !all.contains(text)), "{all}");
}

#[test]
fn inspect_shows_the_documents_of_the_binding() {
    let invoice = |number: &'static str| {
        page(&[
            (50, 100, "Invoice"),
            (150, 100, number),
            (50, 140, "Bill to"),
            (50, 156, "Jane Citizen"),
        ])
    };
    let contents = [invoice("7"), invoice("7"), invoice("8")];
    let case = Documents::files(&[file(&contents)], &[]);
    let case = case.setting("labels", json!({"Bill to": "below"}));
    let case = case.setting("starts_at", json!("Invoice"));
    let contents = seen(&case, true);
    let table = &contents["tables"][0];
    assert_eq!(table["rows"], 2);
    let columns = table["columns"].as_array().unwrap().iter();
    let columns: Vec<_> = columns
        .map(|column| json!([column["name"], column["samples"]]))
        .collect();
    let wanted = json!([
        ["file", ["1"]],
        ["page", ["1", "3"]],
        ["last_page", ["2", "3"]],
        ["Bill to", ["Jane Citizen"]],
        ["Invoice", ["7", "8"]],
    ]);
    assert_eq!(json!(columns), wanted);

    // What a run refuses is said, and the rest is still shown.
    let other = [invoice("7"), page(&[(50, 100, "Cover")]), invoice("8")];
    let case = Documents::files(&[file(&other)], &[]);
    let case = case.setting("labels", json!({"Invoice": "right"}));
    let contents = seen(&case, false);
    assert_eq!(contents["tables"][0]["rows"], 0);
    assert_eq!(contents["pages"]["count"], 3);
    let note = &contents["tables"][0]["notes"][0];
    assert_eq!(note["code"], "DOCUMENT_REFUSED");
    let message = note["message"].as_str().unwrap();
    assert!(message.contains("page 3: label Invoice has another value"));
}

#[test]
fn inspect_lists_so_many_labels() {
    let label = |number: u8| {
        let place = i32::from(number);
        move |sheet: u8| {
            let name = [sheet, number / 26, number % 26].map(|at| char::from(b'a' + at));
            let name = String::from_iter(name);
            let [x, down] = [20 + 90 * (place % 6), 20 + 18 * (place / 6)];
            at(x, down, &format!("{name}: 7"))
        }
    };
    let sheets = (0..5).map(|sheet| (0..240).map(|number| label(number)(sheet)).collect());
    let case = Documents::files(&[file(&sheets.collect::<Vec<String>>())], &[]);
    let contents = seen(&case, false);
    assert_eq!(contents["labels"].as_array().unwrap().len(), 1000);
    assert!(codes(&contents).contains(&"LABELS_NOT_LISTED"));
}

#[test]
fn a_read_can_be_cancelled() {
    let case = Documents::of(&HEADER, &["Order"]);
    let bindings = BTreeMap::from([("rows".into(), case.binding.clone())]);
    let stop = AtomicBool::new(true);
    let read = read_sources_observed(&case.recipe(), &bindings, &case.policy, &stop);
    assert_eq!(read.map(drop).unwrap_err().code, "CANCELLED");
}

#[test]
fn a_fixed_area_reads_only_the_address_on_each_first_page() {
    let bytes = file(&[
        page(&[
            (300, 80, "Invoice: A-1"),
            (50, 112, "Jane Citizen"),
            (50, 128, "7 Long Street"),
            (300, 128, "Unrelated text"),
        ]),
        page(&[(50, 112, "Continuation text")]),
        page(&[(300, 80, "Invoice: A-2"), (50, 112, "Hilltop Stores")]),
    ]);
    let case = Documents::files(&[bytes], &["Invoice", "Address"])
        .setting("starts_at", json!("Invoice"))
        .setting("labels", json!({"Address": {"area": [40, 95, 195, 140]}}));
    assert_eq!(
        case.rows(),
        [
            ["A-1", "Jane Citizen\n7 Long Street"],
            ["A-2", "Hilltop Stores"]
        ]
    );
    let (rows, _) = case.observed().unwrap();
    assert_eq!(places(&rows[0], "f1").as_array().unwrap().len(), 2);

    let found = iresiphi::inspect_with_layout(
        &case.binding,
        &[],
        &case.policy,
        &AtomicBool::new(false),
        true,
    )
    .unwrap();
    let found = json!(found);
    let pages = found["layout"]["pages"].as_array().unwrap();
    let address_boxes = |index: usize, kind: &str| {
        pages[index]["boxes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|own| own["name"] == "Address" && own["kind"] == kind)
            .count()
    };
    assert_eq!(address_boxes(0, "value"), 2);
    assert_eq!(address_boxes(1, "search"), 0);
    assert_eq!(address_boxes(2, "value"), 1);
    let boxes = pages[0]["boxes"].as_array().unwrap();
    assert!(boxes.iter().any(|own| own["kind"] == "search"
        && own["bbox"] == json!(["40.00", "95.00", "195.00", "140.00"])));
}

#[test]
fn a_shortened_address_is_visible_in_run_diagnostics() {
    let case = Documents::of(&ADDRESSES, &["Bill to", "Ship to"])
        .setting("labels", json!({"Bill to": "below", "Ship to": {"direction": "below", "stop_at": "Exampleville", "lines": 2}}));
    let run = iresiphi::ExecutionContext::default().run(
        &case.recipe(),
        &BTreeMap::from([("rows".into(), case.binding.clone())]),
        &case.policy,
        &AtomicBool::new(false),
    );
    assert_eq!(
        run.status,
        iresiphi::engine::RunStatus::Succeeded,
        "{:?}",
        run.diagnostics
    );
    let warnings: Vec<_> = run
        .diagnostics
        .iter()
        .filter(|note| note.code == "PDF_LABEL_TRUNCATED")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].severity, Severity::Warning);
    assert!(
        warnings[0]
            .message
            .contains("Bill to has 2 more text lines")
    );
    assert_eq!(
        run.manifest["sources"]["rows"]["labels"]["Bill to"]["more_lines"],
        2
    );
}

#[test]
fn a_multiline_value_to_the_right_honors_the_inline_stop() {
    let case = Documents::of(
        &[
            (50, 100, "Buyer:"),
            (200, 100, "Jane Citizen"),
            (200, 115, "Suite 2 Phone 5550"),
            (200, 130, "Other text"),
        ],
        &["Buyer"],
    )
    .setting("labels", json!({"Buyer": {"lines": 2, "stop_at": "Phone"}}));
    assert_eq!(case.row(), ["Jane Citizen\nSuite 2"]);
    let (_, read) = case.observed().unwrap();
    assert_eq!(read.labels.unwrap().0["Buyer"].more_lines, 0);

    let case = case.setting("labels", json!({"Buyer": {"lines": 2}}));
    let (_, read) = case.observed().unwrap();
    assert_eq!(read.labels.unwrap().0["Buyer"].more_lines, 1);
}

#[test]
fn relative_bounds_track_shifted_addresses_without_fixed_coordinates() {
    // Document 1 has a 4-line address starting at y=96; document 2 shifts the header, pushes
    // the address 50 pt lower and grows it to 5 lines while moving the right column sideways.
    let doc1_p1 = page(&[
        (40, 48, "Example Fasteners Pty Ltd"),
        (340, 68, "Invoice number: INV-1"),
        (340, 84, "Invoice date: 2026-12-01"),
        (40, 96, "Northside Hardware"),
        (40, 110, "Level 2, 18 Example Street"),
        (40, 124, "Sampletown NSW 2000"),
        (40, 138, "Australia"),
        (40, 170, "Item"),
        (160, 170, "Description"),
        (360, 170, "Amount"),
    ]);
    // Continuation page of document 1 does not carry the header landmarks.
    let doc1_p2 = page(&[(40, 96, "Continued lines")]);
    let doc2_p1 = page(&[
        (40, 74, "Example Fasteners Pty Ltd"),
        (375, 94, "Invoice number: INV-2"),
        (375, 110, "Invoice date: 2026-12-15"),
        (40, 146, "Bayview Builders"),
        (40, 160, "Unit 9"),
        (40, 174, "PO Box 12"),
        (40, 188, "Harbour VIC 3000"),
        (40, 202, "Australia"),
        (40, 240, "Item"),
        (160, 240, "Description"),
        (360, 240, "Amount"),
    ]);
    let bytes = file(&[doc1_p1, doc1_p2, doc2_p1]);
    let case = Documents::files(&[bytes], &["Invoice number", "Buyer"])
        .setting("starts_at", json!("Invoice number"))
        .setting(
            "labels",
            json!({
                "Buyer": {
                    "below": "Example Fasteners Pty Ltd",
                    "above": "Item",
                    "left_of": "Invoice number",
                }
            }),
        );
    assert_eq!(
        case.rows(),
        [
            [
                "INV-1",
                "Northside Hardware\nLevel 2, 18 Example Street\nSampletown NSW 2000\nAustralia"
            ],
            [
                "INV-2",
                "Bayview Builders\nUnit 9\nPO Box 12\nHarbour VIC 3000\nAustralia"
            ],
        ]
    );
    let (rows, _) = case.observed().unwrap();
    assert_eq!(places(&rows[0], "f1").as_array().unwrap().len(), 4);
    assert_eq!(places(&rows[1], "f1").as_array().unwrap().len(), 5);

    // Layout inspection shows the three landmark anchors, dynamic search box, and extracted lines.
    let found = iresiphi::inspect_with_layout(
        &case.binding,
        &[],
        &case.policy,
        &AtomicBool::new(false),
        true,
    )
    .unwrap();
    let pages = json!(found)["layout"]["pages"].as_array().unwrap().clone();
    let buyer_boxes = |page_idx: usize, kind: &str| {
        pages[page_idx]["boxes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|own| own["name"] == "Buyer" && own["kind"] == kind)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(buyer_boxes(0, "label").len(), 3);
    assert_eq!(buyer_boxes(0, "search").len(), 1);
    assert_eq!(buyer_boxes(0, "value").len(), 4);
    assert_eq!(buyer_boxes(1, "search").len(), 0);
    assert_eq!(buyer_boxes(2, "label").len(), 3);
    assert_eq!(buyer_boxes(2, "search").len(), 1);
    assert_eq!(buyer_boxes(2, "value").len(), 5);
    // The dynamic search box moves down and widens for document 2.
    assert_ne!(
        buyer_boxes(0, "search")[0]["bbox"],
        buyer_boxes(2, "search")[0]["bbox"]
    );
}

#[test]
fn relative_bounds_support_alternatives_stop_at_lines_warning_and_right_of() {
    let bytes = file(&[page(&[
        (40, 48, "Supplier B Pty Ltd"),
        (40, 100, "Billing address"),
        (40, 114, "Left Co"),
        (260, 100, "Dock 4, 7 Depot Road"),
        (260, 114, "Sampletown NSW 2001"),
        (260, 128, "Attn: Receiving"),
        (260, 142, "Phone: 5550 0100"),
        (40, 180, "SKU"),
    ])]);
    let case = Documents::files(&[bytes.clone()], &["Ship to"]).setting(
        "labels",
        json!({
            "Ship to": {
                "below": ["Supplier A", "Supplier B Pty Ltd"],
                "above": ["Item", "SKU"],
                "right_of": "Billing address",
                "stop_at": "Phone",
                "lines": 2,
            }
        }),
    );
    let run = iresiphi::ExecutionContext::default().run(
        &case.recipe(),
        &BTreeMap::from([("rows".into(), case.binding.clone())]),
        &case.policy,
        &AtomicBool::new(false),
    );
    assert_eq!(run.status, iresiphi::engine::RunStatus::Succeeded);
    assert_eq!(case.row(), ["Dock 4, 7 Depot Road\nSampletown NSW 2001"]);
    let warnings: Vec<_> = run
        .diagnostics
        .iter()
        .filter(|note| note.code == "PDF_LABEL_TRUNCATED")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        run.manifest["sources"]["rows"]["labels"]["Ship to"]["more_lines"],
        1
    );
}

#[test]
fn relative_bounds_refuse_ambiguous_inverted_and_invalid_settings() {
    // Ambiguous landmark on the same page.
    let dup = Documents::of(
        &[
            (40, 40, "Header"),
            (40, 80, "Address line"),
            (40, 120, "Item"),
            (40, 220, "Item"),
        ],
        &["Buyer"],
    )
    .setting(
        "labels",
        json!({"Buyer": {"below": "Header", "above": "Item"}}),
    );
    let error = dup.error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(error.message.contains("more than once"), "{error:?}");

    // Inverted landmarks (below is lower than above).
    let inverted = Documents::of(
        &[(40, 40, "Item"), (40, 120, "Header"), (40, 80, "Middle")],
        &["Buyer"],
    )
    .setting(
        "labels",
        json!({"Buyer": {"below": "Header", "above": "Item"}}),
    );
    let error = inverted.error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error.message.contains("do not enclose an area"),
        "{error:?}"
    );

    // Invalid binding combinations.
    for bad in [
        json!({"Buyer": {"below": "Header", "area": [0, 0, 100, 100]}}),
        json!({"Buyer": {"below": "Header", "direction": "below"}}),
        json!({"Buyer": {"below": "Header", "box": [0, 50, 0, 100]}}),
        json!({"Buyer": {"below": "   "}}),
        json!({"Buyer": {"above": []}}),
    ] {
        let case = Documents::of(&[(40, 40, "Header")], &["Buyer"]).setting("labels", bad);
        assert_eq!(case.error().code, "INVALID_BINDING");
    }
}

#[test]
fn relative_box_stops_before_multicolumn_header_with_stop_at() {
    let case = Documents::of(
        &[
            (40, 48, "Example Fasteners Pty Ltd"),
            (40, 84, "Northside Hardware"),
            (40, 98, "18 Example Street"),
            (40, 130, "Item"),
            (180, 130, "Description"),
            (40, 146, "A1"),
            (180, 146, "Hex bolt"),
        ],
        &["Buyer"],
    )
    .setting(
        "labels",
        json!({
            "Buyer": {
                "text": "Example Fasteners Pty Ltd",
                "direction": "below",
                "box": [10, 150, -5, 260],
                "lines": 6,
                "stop_at": "Item",
            }
        }),
    );
    assert_eq!(case.row(), ["Northside Hardware\n18 Example Street"]);
}
