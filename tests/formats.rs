//! Files that write dates and numbers their own way, read as their binding declares.
#[path = "support/workbook.rs"]
#[allow(dead_code)]
mod workbook_support;
use iresiphi::{
    ExecutionContext, RunReport,
    adapters::read_sources,
    draw,
    model::*,
    validation::{DataChecks, explain_bound, validate_bound},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};
use workbook_support::{package, sheet_xml, workbook_parts};

/// `required` makes every field required, which looking up a rate by its date needs.
fn source(id: &str, array: Option<&str>, fields: &[(&str, &str)], required: bool) -> Json {
    let path = |name: &str| match array {
        Some(_) => format!("/{name}"),
        None => name.to_owned(),
    };
    let fields: BTreeMap<_, _> = fields
        .iter()
        .map(|&(name, kind)| {
            let nullable = name != "id" && !required;
            let field = json!({"path":path(name),"data_type":{"kind":kind},"nullable":nullable});
            (name, field)
        })
        .collect();
    json!({"id":id,"identity":["id"],"grain":["id"],"projection":{"array":array,"fields":fields}})
}

fn bind(path: &Path, adapter: &str, settings: Json) -> Binding {
    Binding {
        path: path.into(),
        adapter: Adapter::named(adapter).unwrap(),
        settings: serde_json::from_value(settings).unwrap(),
    }
}

fn policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.into()],
        allowed_output_roots: vec![root.into()],
        evidence: Evidence::Full,
        ..Policy::default()
    }
}

const FIELDS: [(&str, &str); 4] = [
    ("id", "string"),
    ("sold", "date"),
    ("amount", "decimal"),
    ("units", "int64"),
];

/// One file of one source named `lines`.
struct One {
    dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
}

impl One {
    fn new(adapter: &str, contents: &[u8], settings: Json) -> Self {
        let array = (adapter == "json").then_some("");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, contents).unwrap();
        let recipe = serde_json::from_value(json!({"format_version":"0.1","name":"formats",
            "sources":[source("lines", array, &FIELDS, false)],"relationships":[],"outputs":[]}));
        let bindings = Bindings::from([("lines".into(), bind(&path, adapter, settings))]);
        Self {
            recipe: recipe.unwrap(),
            bindings,
            dir,
        }
    }
    /// The values of the first record, as plain text, in the order of the fields' names:
    /// amount, id, sold, units.
    fn first(&self) -> std::result::Result<Vec<Json>, Error> {
        let policy = policy(self.dir.path());
        let mut rows = read_sources(
            &self.recipe,
            &self.bindings,
            &policy,
            &AtomicBool::new(false),
        )?;
        let row = rows.remove("lines").unwrap().remove(0);
        Ok(row
            .fields
            .values()
            .map(iresiphi::adapters::plain_value)
            .collect())
    }
    fn error(&self) -> Error {
        self.first().expect_err("the file is refused")
    }
}

fn csv(sold: &str, amount: &str, units: &str, settings: Json) -> One {
    let text = format!("id,sold,amount,units\n1,\"{sold}\",\"{amount}\",\"{units}\"\n");
    One::new("csv", text.as_bytes(), settings)
}

fn dollars() -> Json {
    json!({"thousands":",","symbol":"$","negative":"brackets"})
}

#[test]
fn marked_percentages_can_be_read_as_fractions() {
    let format = json!({"number_format":{"amount":{"percent":"fraction"}}});
    for (text, expected) in [
        ("12.5%", "0.125"),
        ("0.05", "0.05"),
        ("-2%", "-0.02"),
        ("1200%", "12.00"),
    ] {
        assert_eq!(
            csv("2026-12-01", text, "1", format.clone())
                .first()
                .unwrap()[0],
            expected
        );
    }
    let legacy = json!({"number_format":{"amount":{"symbol":"%"}}});
    assert_eq!(
        csv("2026-12-01", "12.5%", "1", legacy).first().unwrap()[0],
        "12.5"
    );
}

#[test]
fn a_csv_file_is_read_as_its_binding_says_and_refused_without() {
    let plain = ("2026-12-01", "1.50", "2");
    for (sold, amount, units, settings, expected) in [
        (
            "01/12/2026",
            plain.1,
            plain.2,
            json!({"date_format":"DD/MM/YYYY"}),
            json!(["1.50", "1", "2026-12-01", "2"]),
        ),
        (
            "2026-12-01T00:00:00",
            plain.1,
            plain.2,
            json!({"date_format":"YYYY-MM-DDTHH:mm:ss"}),
            json!(["1.50", "1", "2026-12-01", "2"]),
        ),
        (
            plain.0,
            "1,234.50",
            plain.2,
            json!({"number_format":{"thousands":","}}),
            json!(["1234.50", "1", "2026-12-01", "2"]),
        ),
        (
            plain.0,
            "$10.50",
            plain.2,
            json!({"number_format":{"symbol":"$"}}),
            json!(["10.50", "1", "2026-12-01", "2"]),
        ),
        (
            plain.0,
            "(10.50)",
            plain.2,
            json!({"number_format":{"negative":"brackets"}}),
            json!(["-10.50", "1", "2026-12-01", "2"]),
        ),
        (
            plain.0,
            plain.1,
            "12,000",
            json!({"number_format":{"thousands":","}}),
            json!(["1.50", "1", "2026-12-01", "12000"]),
        ),
    ] {
        let read = csv(sold, amount, units, settings.clone());
        assert_eq!(json!(read.first().unwrap()), expected, "{settings}");
        let error = csv(sold, amount, units, json!({})).error();
        let hint = error.remediation.unwrap();
        let key = settings.as_object().unwrap().keys().next().unwrap().clone();
        assert!(hint.contains(&key), "{settings}: {hint}");
    }
    // A missing value is still missing.
    let blank = csv(
        "",
        "",
        "",
        json!({"date_format":"DD/MM/YYYY","number_format":dollars()}),
    );
    assert_eq!(
        json!(blank.first().unwrap()),
        json!([null, "1", null, null])
    );
}

#[test]
fn a_value_not_written_as_declared_is_refused_and_the_error_says_how_it_should_be() {
    let settings = json!({"date_format":"DD/MM/YYYY","number_format":dollars()});
    for (sold, amount, units, code, message) in [
        (
            "2026-12-01",
            "1",
            "1",
            "INVALID_VALUE",
            "record 2, field sold: expected a date written DD/MM/YYYY, as the binding's date_format says",
        ),
        (
            "01/12/2026",
            "1.234,50",
            "1",
            "INVALID_DECIMAL",
            "record 2, field amount: expected a decimal number such as $1,234.50, as the binding's number_format says",
        ),
        (
            "01/12/2026",
            "1",
            "1.5",
            "INVALID_VALUE",
            "record 2, field units: expected a whole number such as $1,234, as the binding's number_format says",
        ),
    ] {
        let error = csv(sold, amount, units, settings.clone()).error();
        assert_eq!(
            (error.code.as_str(), error.message.as_str()),
            (code, message)
        );
    }
    // Reading the digits does not lift the limit on them.
    let long = format!("1{}", ",000".repeat(13));
    let error = csv("01/12/2026", &long, "1", settings).error();
    assert_eq!(error.code, "PRECISION_OVERFLOW");
}

#[test]
fn each_field_can_have_its_own_format() {
    let dates =
        json!({"date_format":{"sold":"DD/MM/YYYY"},"number_format":{"amount":{"decimal":","}}});
    let read = csv("01/12/2026", "1,50", "2", dates.clone()).first();
    assert_eq!(
        json!(read.unwrap()),
        json!(["1.50", "1", "2026-12-01", "2"])
    );
    // A field that is not named is written the usual way.
    let error = csv("01/12/2026", "1,50", "2.000", dates).error();
    assert!(
        error
            .message
            .contains("field units: expected a whole number")
    );
    assert!(!error.message.contains("number_format"));
}

#[test]
fn json_text_takes_a_format_and_a_json_number_does_not() {
    let settings =
        json!({"date_format":"DD/MM/YYYY","number_format":{"thousands":".","decimal":","}});
    let text = br#"[{"id":"1","sold":"01/12/2026","amount":"1.234,50","units":"1.000"}]"#;
    let expected = json!(["1234.50", "1", "2026-12-01", "1000"]);
    assert_eq!(
        json!(One::new("json", text, settings.clone()).first().unwrap()),
        expected
    );
    let line = &text[1..text.len() - 1];
    assert_eq!(
        json!(One::new("ndjson", line, settings.clone()).first().unwrap()),
        expected
    );
    // As text, 1.234 would be one thousand two hundred and thirty-four.
    let number = br#"[{"id":"1","sold":null,"amount":1.234,"units":5}]"#;
    let read = One::new("json", number, settings).first().unwrap();
    assert_eq!(json!(read), json!(["1.234", "1", null, "5"]));
    let digits = br#"[{"id":"1","sold":20261201,"amount":null,"units":null}]"#;
    let read = One::new("json", digits, json!({"date_format":"YYYYMMDD"}))
        .first()
        .unwrap();
    assert_eq!(json!(read), json!([null, "1", "2026-12-01", null]));
    assert_eq!(
        One::new("json", digits, json!({})).error().code,
        "INVALID_VALUE"
    );
}

fn workbook(rows: &[[&str; 4]]) -> Vec<u8> {
    let mut sheet = String::new();
    for (at, row) in rows.iter().enumerate() {
        let number = at + 1;
        let cells: String = ["A", "B", "C", "D"]
            .iter()
            .zip(row)
            .map(|(column, text)| {
                format!(r#"<c r="{column}{number}" t="inlineStr"><is><t>{text}</t></is></c>"#)
            })
            .collect();
        sheet += &format!(r#"<row r="{number}">{cells}</row>"#);
    }
    package(&workbook_parts(&sheet_xml(None, &sheet), false))
}

#[test]
fn a_workbook_text_cell_takes_a_format() {
    let bytes = workbook(&[
        ["id", "sold", "amount", "units"],
        ["1", "1 Dec 2026", "$1,234.50", "1,000"],
    ]);
    let mut settings = json!({"sheet":"Review","header_row":1});
    let plain = One::new("xlsx", &bytes, settings.clone());
    assert_eq!(plain.error().code, "INVALID_DECIMAL");
    settings["date_format"] = json!("D MMM YYYY");
    settings["number_format"] = dollars();
    let read = One::new("xlsx", &bytes, settings).first().unwrap();
    assert_eq!(json!(read), json!(["1234.50", "1", "2026-12-01", "1000"]));
}

#[test]
fn a_declaration_that_does_not_fit_is_refused_before_any_record_is_read() {
    for (settings, message) in [
        (
            json!({"date_format":"dd/mm/yyyy"}),
            "date_format: \"dd/mm/yyyy\" has \"dd\"",
        ),
        (
            json!({"date_format":{"amount":"DD/MM/YYYY"}}),
            "date_format names amount, which is not a declared date field",
        ),
        (
            json!({"date_format":{"sold":7}}),
            "date_format of sold: expected a pattern",
        ),
        (
            json!({"number_format":{"sold":{"decimal":","}}}),
            "number_format names sold, which is not a declared number field",
        ),
        (
            json!({"number_format":{"amount":{"decimal":";"}}}),
            "number_format of amount: decimal must be one of \".\", \",\"",
        ),
        (
            json!({"dates":"DD/MM/YYYY"}),
            "unsupported csv setting dates",
        ),
    ] {
        let one = csv("01/12/2026", "1", "1", settings);
        let error = one.error();
        assert_eq!(error.code, "INVALID_BINDING");
        assert!(error.message.starts_with(message), "{}", error.message);
        let report = validate_bound(
            &one.recipe,
            &one.bindings,
            &policy(one.dir.path()),
            DataChecks::None,
        );
        assert!(!report.valid, "{message}");
    }
    // A database compares the dates it holds itself, so it has no format here.
    let error = One::new(
        "sqlite",
        b"",
        json!({"table":"t","date_format":"DD/MM/YYYY"}),
    )
    .error();
    assert_eq!(error.message, "unsupported sqlite setting date_format");
}

/// Lines that look up a dated rate, written twice: plainly, and as `settings` say. The
/// rates are always plain, so a key and a date of each kind are compared.
fn written_twice(root: &Path, adapter: &str) -> (Recipe, Bindings, Bindings) {
    let array = (adapter == "json").then_some("");
    let field = |source: &str, name: &str, path: &[&str]| json!({"op":"field","source":source,"field":name,"path":path});
    let recipe = json!({"format_version":"0.1","name":"formats","features":[],
        "sources":[source("lines", array, &FIELDS, true),
            source("rates", None, &[("id","string"),("units","int64"),("start","date"),("end","date"),("rate","decimal")], true)],
        "relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":["units"],"to_keys":["units"],
            "cardinality":"many_to_one","validity":{"date":"sold","valid_from":"start","valid_to":"end"}}],
        "outputs":[{"id":"review","anchor":"lines","columns":[
            {"name":"id","expr":field("lines","id",&[])},
            {"name":"sold","expr":field("lines","sold",&[])},
            {"name":"amount","expr":field("lines","amount",&[])},
            {"name":"rate","expr":field("rates","rate",&["rate"])}]}]});
    let recipe = Recipe::from_json(&recipe.to_string()).unwrap();
    let mut rates = String::from("id,units,start,end,rate\n");
    for units in 0..40 {
        rates += &format!(
            "{units}a,{},2026-01-01,2026-07-01,1.{units:02}\n",
            units * 100
        );
        rates += &format!(
            "{units}b,{},2026-07-01,2027-01-01,2.{units:02}\n",
            units * 100
        );
    }
    std::fs::write(root.join("rates.csv"), rates).unwrap();
    let (mut plain, mut written) = (vec![], vec![]);
    for i in 0..3000 {
        let (month, day, units) = (i % 12 + 1, i % 28 + 1, i % 41 * 100);
        let sign = if i % 5 == 0 { "-" } else { "" };
        let id = format!("L{i}");
        plain.push([
            id.clone(),
            format!("2026-{month:02}-{day:02}"),
            format!("{sign}{}.50", i * 7),
            units.to_string(),
        ]);
        let grouped = |n: usize| match n {
            0..1000 => n.to_string(),
            _ => format!("{},{:03}", n / 1000, n % 1000),
        };
        let amount = format!("${}.50", grouped(i * 7));
        let amount = match sign {
            "" => amount,
            _ => format!("({amount})"),
        };
        written.push([
            id,
            format!("{day:02}/{month:02}/2026"),
            amount,
            grouped(units),
        ]);
    }
    let write = |name: &str, rows: &[[String; 4]]| {
        let path = root.join(name);
        let names = ["id", "sold", "amount", "units"];
        let text = match adapter {
            "csv" => rows.iter().fold(names.join(",") + "\n", |text, row| {
                text + &format!("\"{}\"\n", row.join("\",\""))
            }),
            _ => {
                let records = rows.iter().map(|row| names.iter().zip(row).collect());
                json!(records.collect::<Vec<BTreeMap<_, _>>>()).to_string()
            }
        };
        std::fs::write(&path, text).unwrap();
        path
    };
    let settings = json!({"date_format":"DD/MM/YYYY","number_format":dollars()});
    let bindings = |path: &Path, settings| {
        let rates = bind(&root.join("rates.csv"), "csv", json!({}));
        Bindings::from([
            ("lines".into(), bind(path, adapter, settings)),
            ("rates".into(), rates),
        ])
    };
    let plain = bindings(&write("plain", &plain), json!({}));
    let written = bindings(&write("written", &written), settings);
    (recipe, plain, written)
}

fn run(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> RunReport {
    let report = ExecutionContext::default().run(recipe, bindings, policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    report
}

#[test]
fn a_file_written_another_way_gives_the_same_result() {
    for adapter in ["csv", "json"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (recipe, plain, written) = written_twice(&root, adapter);
        let mut policy = policy(&root);
        let expected = run(&recipe, &plain, &policy);
        assert_eq!(expected.tables["review"].len(), 3000);
        for batch_rows in [8192, 100] {
            policy.limits.batch_rows = batch_rows;
            let report = run(&recipe, &written, &policy);
            assert_eq!(report.tables, expected.tables, "{adapter} {batch_rows}");
            assert_eq!(
                report.manifest["recipe_hash"],
                expected.manifest["recipe_hash"]
            );
            assert_eq!(
                report.manifest["totals"]["combined"],
                expected.manifest["totals"]["combined"]
            );
            if adapter == "csv" && batch_rows == 8192 {
                let rules =
                    json!({"thousands":",","decimal":".","symbol":"$","negative":"brackets"});
                let formats = json!({"date_format":{"sold":"DD/MM/YYYY"},"number_format":{"amount":rules,"units":rules}});
                assert_eq!(report.manifest["sources"]["lines"]["formats"], formats);
                assert!(report.manifest["sources"]["rates"].get("formats").is_none());
                // The evidence still holds what the file says.
                let evidence = serde_json::to_string(&report.evidence).unwrap();
                assert!(evidence.contains("\"01/01/2026\"") && evidence.contains("\"($0.50)\""));

                let explained = explain_bound(&recipe, &written, &policy);
                assert_eq!(explained["bound"]["reads"][0]["formats"], formats);
                let explained = explain_bound(&recipe, &plain, &policy);
                assert!(explained["bound"]["reads"][0].get("formats").is_none());

                let page = draw(&recipe, Some(&written), None).unwrap();
                assert!(page.contains("DD/MM/YYYY in sold"));
                assert!(page.contains("$1,234.50 or ($1,234.50) in amount, units"));
            }
        }
    }
}
