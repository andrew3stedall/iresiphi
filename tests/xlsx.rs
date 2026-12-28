//! Public XLSX adapter contract: declared sheets, explicit numeric/date/cache
//! policies, original cell evidence and bounded package admission. Every case
//! writes a real `.xlsx` package to disk and reads it through the public
//! adapter or run seam.
#[path = "support/workbook.rs"]
mod workbook_support;
use iresiphi::{ExecutionContext, adapters::read_sources, model::*};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use workbook_support::{package, set_part, sheet_xml, workbook_parts};

type Parts = Vec<(String, String)>;

fn inline(reference: &str, text: &str) -> String {
    format!(r#"<c r="{reference}" t="inlineStr"><is><t>{text}</t></is></c>"#)
}
fn header() -> String {
    format!(
        r#"<row r="1">{}{}{}</row>"#,
        inline("A1", "id"),
        inline("B1", "amount"),
        inline("C1", "supplier")
    )
}
/// Header row plus one data row whose B2 cell is the supplied XML.
fn one_row(b2: &str) -> String {
    format!(
        r#"{}<row r="2">{}{b2}{}</row>"#,
        header(),
        inline("A2", "x"),
        inline("C2", "A")
    )
}
fn standard(b2: &str) -> Parts {
    workbook_parts(&sheet_xml(Some("A1:C2"), &one_row(b2)), false)
}
fn standard_1904(b2: &str) -> Parts {
    workbook_parts(&sheet_xml(Some("A1:C2"), &one_row(b2)), true)
}

#[test]
fn a_projected_cell_covered_by_a_merge_is_refused_and_inspect_names_it() {
    let rows = format!(
        r#"{}<row r="3">{}{}</row>"#,
        one_row(&inline("B2", "12.50")),
        inline("A3", "y"),
        inline("C3", "A")
    );
    let sheet = sheet_xml(Some("A1:C3"), &rows).replace(
        "</worksheet>",
        r#"<mergeCells count="1"><mergeCell ref="B2:B3"/></mergeCells></worksheet>"#,
    );
    let case = Case::new(&workbook_parts(&sheet, false)).nullable_amount();
    let binding = &case.bindings["lines"];
    let inspected = iresiphi::inspect(binding, &[], &case.policy).unwrap();
    let note = inspected.tables[0]
        .notes
        .iter()
        .find(|note| note.code == "MERGED_CELLS")
        .unwrap();
    assert_eq!(note.places, ["Review!B2:B3"]);
    let error = case.read().unwrap_err();
    assert_eq!(error.code, "XLSX_MERGED_CELL");
    assert!(error.message.contains("Review!B3"));
    let full = iresiphi::validation::validate_bound(
        &case.recipe,
        &case.bindings,
        &case.policy,
        iresiphi::validation::DataChecks::Full,
    );
    assert_eq!(full.error().unwrap().code, "XLSX_MERGED_CELL");
}

/// One record with an amount and one without, and the ranges `merges`.
fn merged(merges: &[&str]) -> Case {
    let rows = format!(
        r#"{}<row r="3">{}{}</row>"#,
        one_row(&inline("B2", "12.50")),
        inline("A3", "y"),
        inline("C3", "A")
    );
    let merges: String = merges
        .iter()
        .map(|range| format!(r#"<mergeCell ref="{range}"/>"#))
        .collect();
    let sheet = sheet_xml(Some("A1:E3"), &rows).replace(
        "</worksheet>",
        &format!("<mergeCells>{merges}</mergeCells></worksheet>"),
    );
    Case::new(&workbook_parts(&sheet, false)).nullable_amount()
}

#[test]
fn merged_cells_that_no_field_reads_do_not_matter() {
    // Beside the columns, in the headings, below the records, and one cell alone.
    for merges in [&["D2:E3"][..], &["D1:E1"], &["A9:C12"], &["B3:B3"]] {
        let rows = merged(merges).read().unwrap();
        assert_eq!(rows.len(), 2, "{merges:?}");
        assert_eq!(rows[0].fields["amount"], decimal("12.50"));
        assert_eq!(rows[1].fields["amount"], Value::Null);
    }
}

#[test]
fn the_first_covered_cell_is_named_whatever_the_order_of_the_ranges() {
    for merges in [["B2:C2", "B3:C3"], ["B3:C3", "B2:C2"]] {
        let error = merged(&merges).read().unwrap_err();
        assert_eq!(error.code, "XLSX_MERGED_CELL");
        assert!(error.message.contains("Review!C2"), "{}", error.message);
    }
}

#[test]
fn a_merged_row_that_is_left_out_does_not_matter() {
    let case = merged(&["A3:C3"]).setting("leave_out", json!({"id": "y"}));
    assert_eq!(case.read().unwrap().len(), 1);
}

fn dense_inline() -> Parts {
    let mut parts = workbook_parts(&sheet_xml(None, &one_row(&inline("B2", "1.25"))), false);
    set_part(
        &mut parts,
        "xl/workbook.xml",
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Review" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
    );
    parts
}

struct Case {
    _dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
    policy: Policy,
}
impl Case {
    fn new(parts: &Parts) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input.xlsx");
        std::fs::write(&path, package(parts)).unwrap();
        let recipe: Recipe = serde_json::from_value(json!({"format_version":"0.1","name":"xlsx","sources":[{"id":"lines","projection":{"fields":{"id":{"path":"id","data_type":{"kind":"string"}},"amount":{"path":"amount","data_type":{"kind":"decimal"}},"supplier":{"path":"supplier","data_type":{"kind":"string"}}}},"identity":["id"],"grain":["id"]}],"outputs":[]})).unwrap();
        let bindings = BTreeMap::from([(
            "lines".into(),
            Binding {
                path: path.into(),
                adapter: Adapter::Xlsx,
                settings: BTreeMap::from([
                    ("sheet".into(), json!("Review")),
                    ("header_row".into(), json!(1)),
                ]),
            },
        )]);
        let policy = Policy {
            allowed_read_roots: vec![dir.path().into()],
            allowed_output_roots: vec![dir.path().into()],
            evidence: iresiphi::model::Evidence::Full,
            ..Policy::default()
        };
        Case {
            _dir: dir,
            recipe,
            bindings,
            policy,
        }
    }
    fn field(&mut self, name: &str) -> &mut Field {
        self.recipe.sources[0]
            .projection
            .fields
            .get_mut(name)
            .unwrap()
    }
    fn amount_type(mut self, data_type: Type) -> Self {
        self.field("amount").data_type = data_type;
        self
    }
    fn nullable_amount(mut self) -> Self {
        self.field("amount").nullable = true;
        self
    }
    fn setting(mut self, key: &str, value: serde_json::Value) -> Self {
        self.bindings
            .get_mut("lines")
            .unwrap()
            .settings
            .insert(key.into(), value);
        self
    }
    fn half_even(self) -> Self {
        self.setting(
            "decimal_quantization",
            json!({"amount":{"scale":2,"rounding":"half_even"}}),
        )
    }
    fn excel_dates(self) -> Self {
        self.amount_type(Type::Date)
            .setting("excel_dates", json!(["amount"]))
    }
    fn read(&self) -> Result<Vec<Row>> {
        read_sources(
            &self.recipe,
            &self.bindings,
            &self.policy,
            &AtomicBool::new(false),
        )
        .map(|mut sources| sources.remove("lines").unwrap())
    }
    fn amount(&self) -> Value {
        let rows = self.read().unwrap_or_else(|e| panic!("{e:?}"));
        rows[0].fields["amount"].clone()
    }
    fn code(&self) -> String {
        match self.read() {
            Ok(rows) => panic!("expected an adapter error, read {:?}", rows[0].fields),
            Err(e) => e.code,
        }
    }
}
fn decimal(value: &str) -> Value {
    Value::Decimal {
        value: value.into(),
    }
}
fn date(value: &str) -> Value {
    Value::Date {
        value: value.into(),
    }
}
fn number(b2: &str) -> String {
    format!(r#"<c r="B2"><v>{b2}</v></c>"#)
}

#[test]
fn dense_inline_cells_keep_the_original_and_count_toward_the_range_limit() {
    let mut case = Case::new(&dense_inline());
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], decimal("1.25"));
    assert_eq!(rows[0].raw["amount"]["cell"], "Review!B2");
    assert_eq!(rows[0].raw["amount"]["observed"], "1.25");
    case.policy.limits.worksheet_cells = 5;
    assert_eq!(case.code(), "RESOURCE_LIMIT");
}

#[test]
fn dense_inline_cells_are_read_only_from_the_declared_sheets_part() {
    let mut parts = dense_inline();
    set_part(
        &mut parts,
        "xl/_rels/workbook.xml.rels",
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/missing.xml"/></Relationships>"#,
    );
    assert_eq!(Case::new(&parts).code(), "INVALID_XLSX");
}

// ---------------------------------------------------------------------------
// Public run seam

#[test]
fn public_run_enriches_invoice_lines_with_original_cell_evidence() {
    let root = tempfile::tempdir().unwrap();
    workbook_support::enrichment_workbook(&root.path().join("enrichment.xlsx"));
    std::fs::write(
        root.path().join("invoice.json"),
        r#"{"supplier":"A","lines":[{"id":"1"},{"id":"2"}]}"#,
    )
    .unwrap();
    let field = |source: &str, name: &str, path: &[&str]| json!({"op":"field","source":source,"field":name,"path":path});
    let recipe = Recipe::from_json(&json!({"format_version":"0.1","name":"xlsx enrichment","sources":[
        {"id":"invoice","identity":["supplier","id"],"grain":["supplier","id"],"projection":{"array":"/lines","fields":{"supplier":{"path":"/supplier","header":true,"data_type":{"kind":"string"}},"id":{"path":"/id","data_type":{"kind":"string"}}}}},
        {"id":"enrichment","identity":["supplier","id"],"grain":["supplier","id"],"projection":{"fields":{"id":{"path":"id","data_type":{"kind":"string"}},"supplier":{"path":"supplier","data_type":{"kind":"string"}},"amount":{"path":"amount","data_type":{"kind":"decimal"}}}}}],
        "relationships":[{"id":"enrich","from":"invoice","to":"enrichment","from_keys":["supplier","id"],"to_keys":["supplier","id"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"review","anchor":"invoice","columns":[{"name":"id","expr":field("invoice","id",&[])},{"name":"enriched","expr":field("enrichment","amount",&["enrich"])}]}]}).to_string()).unwrap();
    let bindings = BTreeMap::from([
        (
            "invoice".to_string(),
            Binding {
                path: root.path().join("invoice.json").into(),
                adapter: Adapter::Json,
                settings: BTreeMap::new(),
            },
        ),
        (
            "enrichment".to_string(),
            Binding {
                path: root.path().join("enrichment.xlsx").into(),
                adapter: Adapter::Xlsx,
                settings: BTreeMap::from([
                    ("sheet".into(), json!("Review")),
                    ("header_row".into(), json!(1)),
                ]),
            },
        ),
    ]);
    let policy = Policy {
        allowed_read_roots: vec![root.path().into()],
        allowed_output_roots: vec![root.path().into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let enriched: BTreeMap<_, _> = report.tables["review"]
        .iter()
        .map(|r| {
            (
                serde_json::to_string(&r["id"]).unwrap(),
                r["enriched"].clone(),
            )
        })
        .collect();
    assert_eq!(
        enriched[&serde_json::to_string(&Value::String { value: "1".into() }).unwrap()],
        Value::Decimal {
            value: "7.00".into(),
        }
    );
    assert_eq!(
        enriched[&serde_json::to_string(&Value::String { value: "2".into() }).unwrap()],
        Value::Decimal {
            value: "9.00".into(),
        }
    );
    let line_one = report
        .evidence
        .iter()
        .find(|e| e["original"]["id"] == json!("1"))
        .expect("evidence for invoice line 1");
    let candidate = &line_one["relationships"][0]["candidates"][0];
    assert_eq!(line_one["relationships"][0]["candidate_count"], 1);
    assert_eq!(candidate["reference"]["location"], "Review!2");
    assert_eq!(candidate["raw"]["amount"]["cell"], "Review!B2");
    assert_eq!(candidate["raw"]["amount"]["observed"], "7.00");
    assert_eq!(candidate["raw"]["amount"]["cell_type"], "string");
}

/// A lookup target large enough to be decoded on several threads gives the
/// same tables and evidence whether its records are held as decoded, held in
/// their spill encoding until the run ends, or spilled.
#[test]
fn a_large_dense_workbook_target_reads_alike_whatever_the_batch_size() {
    let root = tempfile::tempdir().unwrap();
    let lines = 30_000u32;
    // An unprojected column of text that hardly compresses makes the workbook
    // large beside its decoded records.
    let mut seed = 1u64;
    let mut note = || {
        (0..96)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                char::from(b"0123456789abcdefghijklmnopqrstuv"[(seed >> 59) as usize])
            })
            .collect::<String>()
    };
    let mut rows = format!(
        r#"<row r="1">{}{}{}{}</row>"#,
        inline("A1", "id"),
        inline("B1", "amount"),
        inline("C1", "supplier"),
        inline("D1", "note")
    );
    for line in 1..=lines {
        let row = line + 1;
        let supplier = if line % 2 == 0 { "B" } else { "A" };
        rows.push_str(&format!(
            r#"<row r="{row}">{}{}{}{}</row>"#,
            inline(&format!("A{row}"), &line.to_string()),
            inline(
                &format!("B{row}"),
                &format!("{}.{:02}", line % 977, line % 100)
            ),
            inline(&format!("C{row}"), supplier),
            inline(&format!("D{row}"), &note()),
        ));
    }
    let mut parts = dense_inline();
    set_part(
        &mut parts,
        "xl/worksheets/sheet1.xml",
        sheet_xml(None, &rows),
    );
    std::fs::write(root.path().join("enrichment.xlsx"), package(&parts)).unwrap();
    let ids = [1, 2, 4097, lines - 1, lines];
    let invoice = json!({"lines": ids.iter().map(|id| json!({"id": id.to_string(), "supplier": if id % 2 == 0 { "B" } else { "A" }})).collect::<Vec<_>>()});
    std::fs::write(root.path().join("invoice.json"), invoice.to_string()).unwrap();
    let field = |source: &str, name: &str, path: &[&str]| json!({"op":"field","source":source,"field":name,"path":path});
    let recipe = Recipe::from_json(&json!({"format_version":"0.1","name":"xlsx target","sources":[
        {"id":"invoice","identity":["supplier","id"],"grain":["supplier","id"],"projection":{"array":"/lines","fields":{"supplier":{"path":"/supplier","data_type":{"kind":"string"}},"id":{"path":"/id","data_type":{"kind":"string"}}}}},
        {"id":"enrichment","identity":["supplier","id"],"grain":["supplier","id"],"projection":{"fields":{"id":{"path":"id","data_type":{"kind":"string"}},"supplier":{"path":"supplier","data_type":{"kind":"string"}},"amount":{"path":"amount","data_type":{"kind":"decimal"}}}}}],
        "relationships":[{"id":"enrich","from":"invoice","to":"enrichment","from_keys":["supplier","id"],"to_keys":["supplier","id"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"review","anchor":"invoice","columns":[{"name":"id","expr":field("invoice","id",&[])},{"name":"enriched","expr":field("enrichment","amount",&["enrich"])}]}]}).to_string()).unwrap();
    let binding =
        |file: &str, adapter: &str, settings: BTreeMap<String, serde_json::Value>| Binding {
            path: root.path().join(file).into(),
            adapter: Adapter::named(adapter).unwrap(),
            settings,
        };
    let bindings = BTreeMap::from([
        (
            "invoice".to_string(),
            binding("invoice.json", "json", BTreeMap::new()),
        ),
        (
            "enrichment".to_string(),
            binding(
                "enrichment.xlsx",
                "xlsx",
                BTreeMap::from([
                    ("sheet".into(), json!("Review")),
                    ("header_row".into(), json!(1)),
                ]),
            ),
        ),
    ]);
    let run = |batch_rows: usize| {
        let mut limits = Limits::default();
        limits.batch_rows = batch_rows;
        let policy = Policy {
            allowed_read_roots: vec![root.path().into()],
            allowed_output_roots: vec![root.path().into()],
            limits,
            evidence: iresiphi::model::Evidence::Full,
            ..Policy::default()
        };
        let report =
            ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
        assert_eq!(
            report.status.as_str(),
            "succeeded",
            "{:?}",
            report.diagnostics
        );
        report
    };
    let held = run(8192);
    let batched = run(100);
    assert_eq!(batched.tables, held.tables);
    assert_eq!(batched.evidence, held.evidence);
    assert_eq!(batched.candidate_evidence, held.candidate_evidence);
    assert_eq!(held.manifest["sources"]["enrichment"]["rows"], json!(lines));
    let last = held
        .evidence
        .iter()
        .find(|e| e["original"]["id"] == json!(lines.to_string()))
        .expect("evidence for the last line");
    let candidate = &last["relationships"][0]["candidates"][0];
    assert_eq!(
        candidate["reference"]["location"],
        format!("Review!{}", lines + 1)
    );
    assert_eq!(
        candidate["raw"]["amount"]["cell"],
        format!("Review!B{}", lines + 1)
    );
    assert_eq!(candidate["raw"]["amount"]["observed"], "690.00");
}

// ---------------------------------------------------------------------------
// Declared sheet, header row and typed columns

#[test]
fn header_row_is_declared_not_inferred() {
    let rows = format!(
        r#"<row r="1">{}</row><row r="2">{}{}{}</row><row r="3">{}{}{}</row>"#,
        inline("A1", "Invoice enrichment export"),
        inline("A2", "id"),
        inline("B2", "amount"),
        inline("C2", "supplier"),
        inline("A3", "x"),
        inline("B3", "1.25"),
        inline("C3", "A"),
    );
    let case = Case::new(&workbook_parts(&sheet_xml(Some("A1:C3"), &rows), false))
        .setting("header_row", json!(2));
    let read = case.read().unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].fields["amount"], decimal("1.25"));
    assert_eq!(read[0].reference.location, "Review!3");
    assert_eq!(read[0].raw["amount"]["cell"], "Review!B3");
}

#[test]
fn sheet_and_header_row_must_be_explicit_and_exist() {
    let parts = standard(&inline("B2", "1.00"));
    let mut case = Case::new(&parts);
    case.bindings
        .get_mut("lines")
        .unwrap()
        .settings
        .remove("sheet");
    assert_eq!(case.code(), "INVALID_BINDING");
    let mut case = Case::new(&parts);
    case.bindings
        .get_mut("lines")
        .unwrap()
        .settings
        .remove("header_row");
    assert_eq!(case.code(), "INVALID_BINDING");
    assert_eq!(
        Case::new(&parts).setting("header_row", json!(0)).code(),
        "INVALID_BINDING"
    );
    assert_eq!(
        Case::new(&parts).setting("header_row", json!("1")).code(),
        "INVALID_BINDING"
    );
    assert_eq!(
        Case::new(&parts).setting("sheet", json!("Missing")).code(),
        "INVALID_BINDING"
    );
}

#[test]
fn unknown_binding_settings_are_rejected() {
    let case = Case::new(&standard(&inline("B2", "1.00")))
        .setting("decimal_quantisation", json!({"amount":"half_even"}));
    assert_eq!(case.code(), "INVALID_BINDING");
}

#[test]
fn missing_declared_columns_and_inexact_headers_fail() {
    let rows = format!(
        r#"<row r="1">{}{}{}</row><row r="2">{}{}{}</row>"#,
        inline("A1", "id"),
        inline("B1", "Amount"),
        inline("C1", "supplier"),
        inline("A2", "x"),
        inline("B2", "1.00"),
        inline("C2", "A"),
    );
    let case = Case::new(&workbook_parts(&sheet_xml(Some("A1:C2"), &rows), false));
    assert_eq!(case.code(), "INVALID_PROJECTION");
    let rows = rows.replace("<t>Amount</t>", r#"<t xml:space="preserve">amount </t>"#);
    let case = Case::new(&workbook_parts(&sheet_xml(Some("A1:C2"), &rows), false));
    assert_eq!(case.code(), "INVALID_PROJECTION");
}

#[test]
fn duplicate_header_names_fail() {
    let rows = format!(
        r#"<row r="1">{}{}{}{}</row><row r="2">{}{}{}{}</row>"#,
        inline("A1", "id"),
        inline("B1", "amount"),
        inline("C1", "supplier"),
        inline("D1", "amount"),
        inline("A2", "x"),
        inline("B2", "1.00"),
        inline("C2", "A"),
        inline("D2", "2.00"),
    );
    let case = Case::new(&workbook_parts(&sheet_xml(Some("A1:D2"), &rows), false));
    assert_eq!(case.code(), "INVALID_XLSX");
}

#[test]
fn cell_types_are_not_coerced_to_other_declared_types() {
    // A numeric cell is not a string, and a Boolean cell is not a string.
    let case = Case::new(&standard(&number("12"))).amount_type(Type::String);
    assert_eq!(case.code(), "INVALID_VALUE");
    let case = Case::new(&standard(r#"<c r="B2" t="b"><v>1</v></c>"#)).amount_type(Type::String);
    assert_eq!(case.code(), "INVALID_VALUE");
    // A Boolean cell is not a decimal.
    let case = Case::new(&standard(r#"<c r="B2" t="b"><v>1</v></c>"#)).half_even();
    assert_eq!(case.code(), "INVALID_VALUE");
}

#[test]
fn malformed_cell_contents_are_not_echoed_in_xlsx_errors() {
    for (cell, reason, secret) in [
        (r#"<c r="B2" t="b"><v>SECRET</v></c>"#, "boolean", "SECRET"),
        (
            r#"<c r="B2" t="e"><v>SECRET</v></c>"#,
            "cell error",
            "SECRET",
        ),
        (
            r#"<c r="B2" t="str"><v>&SECRET;</v></c>"#,
            "XML entity",
            "SECRET",
        ),
        (
            r#"<c r="B2" t="str"><v>&#1234567;</v></c>"#,
            "XML character reference",
            "1234567",
        ),
    ] {
        let error = Case::new(&standard(cell)).read().unwrap_err();
        assert_eq!(error.code, "INVALID_XLSX");
        assert!(error.message.contains(reason), "{error:?}");
        assert!(!error.message.contains(secret), "{error:?}");
    }
}

#[test]
fn shared_strings_inline_strings_and_booleans_are_read() {
    let mut parts = workbook_parts(
        &sheet_xml(
            Some("A1:C3"),
            &format!(
                r#"{}<row r="2">{}<c r="B2" t="s"><v>0</v></c>{}</row><row r="3">{}<c r="B3" t="s"><v>1</v></c>{}</row>"#,
                header(),
                inline("A2", "x"),
                r#"<c r="C2" t="b"><v>1</v></c>"#,
                inline("A3", "y"),
                r#"<c r="C3" t="b"><v>0</v></c>"#,
            ),
        ),
        false,
    );
    set_part(
        &mut parts,
        "xl/sharedStrings.xml",
        r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2"><si><t>9007199254740993.01</t></si><si><r><t>12.</t></r><r><t>50</t></r></si></sst>"#,
    );
    set_part(
        &mut parts,
        "xl/_rels/workbook.xml.rels",
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
    );
    let mut case = Case::new(&parts);
    case.field("supplier").data_type = Type::Boolean;
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], decimal("9007199254740993.01"));
    assert_eq!(rows[1].fields["amount"], decimal("12.50"));
    assert_eq!(rows[0].fields["supplier"], Value::Boolean { value: true });
    assert_eq!(rows[1].fields["supplier"], Value::Boolean { value: false });
    assert_eq!(rows[0].raw["amount"]["cell_type"], "string");
    assert_eq!(rows[0].raw["supplier"]["cell_type"], "boolean");
}

#[test]
fn integer_cells_must_identify_exactly_one_int64() {
    let case = Case::new(&standard(&number("42"))).amount_type(Type::Int64);
    assert_eq!(case.amount(), Value::Int64 { value: "42".into() });
    let case = Case::new(&standard(&number("9007199254740991"))).amount_type(Type::Int64);
    assert_eq!(
        case.amount(),
        Value::Int64 {
            value: "9007199254740991".into()
        }
    );
    // 2^53 + 1 is stored as 2^53, so the stored double no longer identifies one integer.
    for stored in ["42.5", "9007199254740993", "-9007199254740992"] {
        let case = Case::new(&standard(&number(stored))).amount_type(Type::Int64);
        assert_eq!(case.code(), "INVALID_VALUE", "{stored}");
    }
}

// ---------------------------------------------------------------------------
// Decimals: text exact; numeric cells need an explicit quantization policy

#[test]
fn text_decimals_stay_exact_and_are_never_rounded() {
    let case = Case::new(&standard(&inline("B2", "9007199254740993.01")));
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], decimal("9007199254740993.01"));
    assert_eq!(rows[0].raw["amount"]["cell"], "Review!B2");
    // Text cells keep their own fractional digits and are never rounded by the numeric policy.
    let case = Case::new(&standard(&inline("B2", "1.005"))).half_even();
    assert_eq!(case.amount(), decimal("1.005"));
    // Values exceeding Decimal128's 38-digit ceiling fail with PRECISION_OVERFLOW.
    let overflow = "9".repeat(39);
    let case = Case::new(&standard(&inline("B2", &overflow)));
    assert_eq!(case.code(), "PRECISION_OVERFLOW");
}

#[test]
fn numeric_cells_require_an_explicit_policy_even_when_integral() {
    for (stored, expected) in [("7", "7.00"), ("1.015", "1.02")] {
        let case = Case::new(&standard(&number(stored)));
        assert_eq!(case.code(), "XLSX_QUANTIZATION_REQUIRED");
        assert_eq!(case.half_even().amount(), decimal(expected));
    }
}

#[test]
fn numeric_cells_use_shortest_roundtrip_decimal_then_declared_rounding() {
    // 2.675 is stored as 2.67499999999999982236431605997495353221893310546875; the
    // documented conversion uses its shortest round-trip text "2.675" before rounding.
    for (stored, rounding, expected) in [
        ("2.675", "half_even", "2.68"),
        ("2.665", "half_even", "2.66"),
        ("2.665", "half_away_from_zero", "2.67"),
        ("2.664", "half_away_from_zero", "2.66"),
        ("2.675", "toward_zero", "2.67"),
        ("2.671", "ceiling", "2.68"),
        ("2.671", "away_from_zero", "2.68"),
        ("2.67", "ceiling", "2.67"),
        ("2.67", "away_from_zero", "2.67"),
        ("0.0001", "ceiling", "0.01"),
        ("0.0001", "away_from_zero", "0.01"),
        ("0.30000000000000004", "half_even", "0.30"),
        ("0.30000000000000004", "ceiling", "0.31"),
        ("0.30000000000000004", "away_from_zero", "0.31"),
        ("-2.675", "half_even", "-2.68"),
        ("-2.675", "toward_zero", "-2.67"),
        ("-2.665", "half_away_from_zero", "-2.67"),
        ("-2.664", "half_away_from_zero", "-2.66"),
        ("-2.671", "ceiling", "-2.67"),
        ("-2.671", "away_from_zero", "-2.68"),
        ("-0.0001", "ceiling", "0.00"),
        ("-0.0001", "away_from_zero", "-0.01"),
        ("-2.67", "ceiling", "-2.67"),
        ("-2.67", "away_from_zero", "-2.67"),
        ("-1.015", "half_even", "-1.02"),
        ("-1.015", "toward_zero", "-1.01"),
        ("-1.015", "ceiling", "-1.01"),
        ("-1.015", "away_from_zero", "-1.02"),
        ("1e-100", "half_even", "0.00"),
        ("1e-100", "half_away_from_zero", "0.00"),
        ("1e-100", "ceiling", "0.01"),
        ("1e-100", "away_from_zero", "0.01"),
        ("-1e-100", "ceiling", "0.00"),
        ("-1e-100", "away_from_zero", "-0.01"),
        ("0", "ceiling", "0.00"),
        ("-0.0", "away_from_zero", "0.00"),
        ("1E+21", "half_even", "1000000000000000000000.00"),
    ] {
        let case = Case::new(&standard(&number(stored))).setting(
            "decimal_quantization",
            json!({ "amount": { "scale": 2, "rounding": rounding } }),
        );
        assert_eq!(case.amount(), decimal(expected), "{stored} {rounding}");
    }
}

#[test]
fn numeric_quantization_is_checked_against_38_digit_ceiling() {
    let case = Case::new(&standard(&number("1E+36"))).half_even();
    assert_eq!(case.code(), "PRECISION_OVERFLOW");
    let case = Case::new(&standard(&number("1E+35"))).half_even();
    assert_eq!(case.amount(), decimal(&format!("1{}.00", "0".repeat(35))));
    // Rounding up across the 38-digit ceiling also overflows rather than saturating.
    let case = Case::new(&standard(&number("1E+38"))).setting(
        "decimal_quantization",
        json!({"amount": {"scale": 0, "rounding": "half_even"}}),
    );
    assert_eq!(case.code(), "PRECISION_OVERFLOW");
}

#[test]
fn numeric_evidence_records_observed_representation_policy_and_cell() {
    let case = Case::new(&standard(&number("2.675"))).half_even();
    let rows = case.read().unwrap();
    let raw = &rows[0].raw["amount"];
    assert_eq!(raw["cell"], "Review!B2");
    assert_eq!(raw["cell_type"], "number");
    assert_eq!(raw["observed"], "2.675");
    assert_eq!(
        raw["quantization"],
        json!({"scale": 2, "rounding": "half_even"})
    );
    assert_eq!(raw["conversion"], "shortest_roundtrip_decimal");
    assert_eq!(rows[0].reference.location, "Review!2");
    assert_eq!(rows[0].reference.fingerprint.len(), 64);
    for mode in ["ceiling", "away_from_zero", "half_away_from_zero"] {
        let case = Case::new(&standard(&number("2.671"))).setting(
            "decimal_quantization",
            json!({"amount": {"scale": 2, "rounding": mode}}),
        );
        let rows = case.read().unwrap();
        assert_eq!(
            rows[0].raw["amount"]["quantization"],
            json!({"scale": 2, "rounding": mode})
        );
    }
}

#[test]
fn quantization_policy_is_validated_even_without_numeric_cells() {
    let text = standard(&inline("B2", "1.00"));
    for invalid in ["half_up", "up", "floor"] {
        let case = Case::new(&text).setting(
            "decimal_quantization",
            json!({"amount": {"scale": 2, "rounding": invalid}}),
        );
        assert_eq!(case.code(), "INVALID_BINDING", "{invalid}");
    }
    // Legacy bare-string rounding without scale is rejected.
    let case = Case::new(&text).setting("decimal_quantization", json!({"amount": "half_even"}));
    assert_eq!(case.code(), "INVALID_BINDING");
    // Out-of-range scale is rejected.
    let case = Case::new(&text).setting(
        "decimal_quantization",
        json!({"amount": {"scale": 39, "rounding": "half_even"}}),
    );
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&text).setting(
        "decimal_quantization",
        json!({"undeclared": {"scale": 2, "rounding": "half_even"}}),
    );
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&text).setting(
        "decimal_quantization",
        json!({"supplier": {"scale": 2, "rounding": "half_even"}}),
    );
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&text).setting("decimal_quantization", json!("half_even"));
    assert_eq!(case.code(), "INVALID_BINDING");
}

/// Excel stores a number cell as a binary double, and may write it with an exponent that
/// nobody typed. A text cell holds what was typed.
#[test]
fn only_a_number_cell_may_be_stored_with_an_exponent() {
    let case = Case::new(&standard(&number("1.5E2"))).half_even();
    assert_eq!(case.amount(), decimal("150.00"));
    let case = Case::new(&standard(&number("4.0000000000000001E-2"))).half_even();
    assert_eq!(case.amount(), decimal("0.04"));
    let case = Case::new(&standard(r#"<c r="B2" t="str"><v>1.5E2</v></c>"#));
    assert_eq!(case.code(), "INVALID_DECIMAL");
}

#[test]
fn nonfinite_numeric_cells_are_rejected_not_null() {
    for stored in ["NaN", "inf", "1e400"] {
        let case = Case::new(&standard(&number(stored)))
            .half_even()
            .nullable_amount();
        assert!(case.read().is_err(), "{stored} must be rejected");
    }
}

// ---------------------------------------------------------------------------
// Formula caches

#[test]
fn formula_cached_values_are_used_and_never_evaluated() {
    let case = Case::new(&standard(r#"<c r="B2"><f>1+1</f><v>7</v></c>"#)).half_even();
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], decimal("7.00"));
    assert_eq!(rows[0].raw["amount"]["formula"], "1+1");
    let case = Case::new(&standard(r#"<c r="B2" t="str"><f>A2</f><v>3.50</v></c>"#));
    assert_eq!(case.amount(), decimal("3.50"));
}

#[test]
fn missing_formula_caches_fail() {
    for cell in [
        r#"<c r="B2"><f>1+1</f></c>"#,
        r#"<c r="B2"><f>1+1</f><v></v></c>"#,
        r#"<c r="B2"><f>1+1</f><v/></c>"#,
        r#"<c r="B2" t="str"><f>A2</f><v/></c>"#,
        r#"<c r="B2"><f t="shared" si="0"/></c>"#,
    ] {
        let case = Case::new(&standard(cell)).half_even().nullable_amount();
        assert_eq!(case.code(), "FORMULA_CACHE_MISSING", "{cell}");
    }
}

#[test]
fn caches_declared_stale_by_the_workbook_are_uncertain() {
    let mut parts = standard(r#"<c r="B2"><f>1+1</f><v>0</v></c>"#);
    let workbook = parts
        .iter()
        .find(|(n, _)| n == "xl/workbook.xml")
        .unwrap()
        .1
        .replace("</sheets>", r#"</sheets><calcPr fullCalcOnLoad="1"/>"#);
    set_part(&mut parts, "xl/workbook.xml", workbook);
    let case = Case::new(&parts).half_even();
    assert_eq!(case.code(), "FORMULA_CACHE_UNCERTAIN");
    // The same workbook without formulas in projected cells is still readable.
    let mut parts = standard(&inline("B2", "1.00"));
    let workbook = parts
        .iter()
        .find(|(n, _)| n == "xl/workbook.xml")
        .unwrap()
        .1
        .replace("</sheets>", r#"</sheets><calcPr fullCalcOnLoad="1"/>"#);
    set_part(&mut parts, "xl/workbook.xml", workbook);
    assert_eq!(Case::new(&parts).amount(), decimal("1.00"));
}

#[test]
fn cached_error_values_fail() {
    let case = Case::new(&standard(r#"<c r="B2" t="e"><f>1/0</f><v>#DIV/0!</v></c>"#))
        .half_even()
        .nullable_amount();
    assert_eq!(case.code(), "XLSX_CELL_ERROR");
}

// ---------------------------------------------------------------------------
// Dates

#[test]
fn both_epochs_map_declared_serials_to_gregorian_dates() {
    for (epoch1904, serial, expected) in [
        (false, "1", "1900-01-01"),
        (false, "59", "1900-02-28"),
        (false, "61", "1900-03-01"),
        (false, "45000", "2023-03-15"),
        (false, "2958465", "9999-12-31"),
        (true, "0", "1904-01-01"),
        (true, "59", "1904-02-29"),
        (true, "43538", "2023-03-15"),
    ] {
        let parts = if epoch1904 {
            standard_1904(&number(serial))
        } else {
            standard(&number(serial))
        };
        let case = Case::new(&parts).excel_dates();
        let rows = case.read().unwrap();
        assert_eq!(rows[0].fields["amount"], date(expected), "{serial}");
        assert_eq!(
            rows[0].raw["amount"]["date_system"],
            if epoch1904 { "1904" } else { "1900" }
        );
    }
}

#[test]
fn fictitious_fractional_and_out_of_range_serials_fail() {
    for (epoch1904, serial) in [
        (false, "60"),
        (false, "61.5"),
        (false, "0"),
        (false, "-1"),
        (false, "45000.5"),
        (false, "2958466"),
        (true, "-1"),
        (true, "0.25"),
        (true, "2957004"),
    ] {
        let parts = if epoch1904 {
            standard_1904(&number(serial))
        } else {
            standard(&number(serial))
        };
        let case = Case::new(&parts).excel_dates();
        assert_eq!(case.code(), "INVALID_DATE", "{epoch1904} {serial}");
    }
}

/// Read the cells as timestamps of UTC, one workbook for each.
fn times(epoch1904: bool, serials: &[String]) -> Vec<String> {
    let texts = serials.iter().map(|serial| {
        let parts = if epoch1904 {
            standard_1904(&number(serial))
        } else {
            standard(&number(serial))
        };
        let case = Case::new(&parts)
            .amount_type(Type::Timestamp)
            .setting("excel_dates", json!(["amount"]))
            .setting("timezone", json!("UTC"));
        match case.read() {
            Ok(rows) => match &rows[0].fields["amount"] {
                Value::Timestamp { value } => value.to_string(),
                other => panic!("{other:?}"),
            },
            Err(error) => error.code,
        }
    });
    texts.collect()
}

#[test]
fn a_time_of_day_is_the_one_that_was_entered() {
    for (epoch1904, first) in [(false, 46_000), (true, 44_538)] {
        // As programs compute them, with an error in the last digits: a part of a day, a little
        // less or more than that, and a sum of parts.
        let halves = (0..48).map(|half| (half, f64::from(first) + f64::from(half) / 48.0));
        let (mut serials, mut expected) = (Vec::new(), Vec::new());
        for (half, serial) in halves {
            let summed = (0..half).fold(f64::from(first), |sum, _| sum + 1.0 / 48.0);
            for serial in [serial, serial - 4e-11, serial + 4e-11, summed] {
                serials.push(serial.to_string());
                let (hour, minute) = (half / 2, half % 2 * 30);
                expected.push(format!("2025-12-09T{hour:02}:{minute:02}:00Z"));
            }
        }
        assert_eq!(times(epoch1904, &serials), expected);
    }
}

#[test]
fn a_time_is_rounded_to_the_millisecond_and_midnight_is_the_next_day() {
    let day = 86_400_000.0;
    let serial = |days: f64, millis: f64| (days + millis / day).to_string();
    let cases = [
        (false, serial(46_000.0, 1.0), "2025-12-09T00:00:00.001Z"),
        (
            false,
            serial(46_000.0, day - 1.0),
            "2025-12-09T23:59:59.999Z",
        ),
        (false, serial(46_000.0, day - 0.4), "2025-12-10T00:00:00Z"),
        (true, serial(44_538.0, day - 0.4), "2025-12-10T00:00:00Z"),
        // The day before the one that 1900 did not have, that day, and the one after.
        (false, serial(59.0, day - 1.0), "1900-02-28T23:59:59.999Z"),
        (false, serial(59.0, day - 0.4), "INVALID_TIMESTAMP"),
        (false, "60.5".into(), "INVALID_TIMESTAMP"),
        (false, serial(60.0, day - 0.4), "1900-03-01T00:00:00Z"),
        (true, "0.25".into(), "1904-01-01T06:00:00Z"),
        (true, "-0.25".into(), "INVALID_TIMESTAMP"),
        (false, "0.5".into(), "INVALID_TIMESTAMP"),
        (
            false,
            serial(2_958_465.0, day - 1.0),
            "9999-12-31T23:59:59.999Z",
        ),
        (false, "2958466".into(), "DATE_OUT_OF_RANGE"),
    ];
    for (epoch1904, serial, expected) in cases {
        assert_eq!(
            times(epoch1904, std::slice::from_ref(&serial)),
            [expected],
            "{serial}"
        );
    }
}

#[test]
fn numeric_dates_require_an_explicit_binding_declaration() {
    let case = Case::new(&standard(&number("45000"))).amount_type(Type::Date);
    assert_eq!(case.code(), "INVALID_BINDING");
}

fn date_styled(b2: &str) -> Parts {
    let mut parts = standard(b2);
    set_part(
        &mut parts,
        "xl/styles.xml",
        r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/></cellXfs></styleSheet>"#,
    );
    set_part(
        &mut parts,
        "xl/_rels/workbook.xml.rels",
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
    );
    parts
}

#[test]
fn date_formatted_numeric_cells_still_require_declaration() {
    let styled = date_styled(r#"<c r="B2" s="1"><v>45000</v></c>"#);
    let case = Case::new(&styled).amount_type(Type::Date);
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&styled).excel_dates();
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], date("2023-03-15"));
    assert_eq!(rows[0].raw["amount"]["cell_type"], "date_serial");
    let fractional = date_styled(r#"<c r="B2" s="1"><v>45000.75</v></c>"#);
    assert_eq!(Case::new(&fractional).excel_dates().code(), "INVALID_DATE");
}

#[test]
fn excel_date_declarations_must_name_declared_date_fields() {
    let parts = standard(&number("45000"));
    let case = Case::new(&parts)
        .amount_type(Type::Date)
        .setting("excel_dates", json!(["undeclared"]));
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&parts)
        .amount_type(Type::Date)
        .setting("excel_dates", json!(["amount", "supplier"]));
    assert_eq!(case.code(), "INVALID_BINDING");
    let case = Case::new(&parts)
        .amount_type(Type::Date)
        .setting("excel_dates", json!("amount"));
    assert_eq!(case.code(), "INVALID_BINDING");
}

#[test]
fn iso_dates_are_explicit_and_not_locale_guessed() {
    let case = Case::new(&standard(&inline("B2", "2026-11-12"))).amount_type(Type::Date);
    assert_eq!(case.amount(), date("2026-11-12"));
    let case =
        Case::new(&standard(r#"<c r="B2" t="d"><v>2026-11-12</v></c>"#)).amount_type(Type::Date);
    assert_eq!(case.amount(), date("2026-11-12"));
    for cell in [
        inline("B2", "12/11/2026"),
        inline("B2", "2026-02-29"),
        inline("B2", "2026-1-2"),
        r#"<c r="B2" t="d"><v>2026-11-12T00:00:00</v></c>"#.to_owned(),
    ] {
        let case = Case::new(&standard(&cell)).amount_type(Type::Date);
        assert_eq!(case.code(), "INVALID_VALUE", "{cell}");
    }
}

#[test]
fn a_cell_that_does_not_fit_names_its_field_and_what_was_expected() {
    let message = |case: Case| case.read().unwrap_err().message;
    let number = || Case::new(&standard(r#"<c r="B2"><v>12.5</v></c>"#));
    assert_eq!(
        message(number().amount_type(Type::String)),
        "Review row 2, field amount: expected text, not a number cell"
    );
    assert_eq!(
        message(Case::new(&standard(&inline("B2", "12/11/2026"))).amount_type(Type::Date)),
        "Review row 2, field amount: expected a date written YYYY-MM-DD"
    );
    assert!(message(number()).starts_with("field amount: "));
}

/// The date system comes from the workbook part the package actually designates,
/// not from a conventional path.
#[test]
fn date_system_follows_the_relocated_workbook_part() {
    let sheet = sheet_xml(Some("A1:C2"), &one_row(&number("0")));
    let parts: Parts = vec![
        ("[Content_Types].xml".into(), r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/wb/book.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/wb/sheets/s1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#.into()),
        ("_rels/.rels".into(), r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="wb/book.xml"/></Relationships>"#.into()),
        ("wb/book.xml".into(), r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><workbookPr date1904="1"/><sheets><sheet name="Review" sheetId="1" r:id="rId1"/></sheets></workbook>"#.into()),
        ("wb/_rels/book.xml.rels".into(), r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="sheets/s1.xml"/></Relationships>"#.into()),
        ("wb/sheets/s1.xml".into(), sheet),
    ];
    let case = Case::new(&parts).excel_dates();
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], date("1904-01-01"));
    assert_eq!(rows[0].raw["amount"]["date_system"], "1904");
}

// ---------------------------------------------------------------------------
// Blank cells versus empty strings

#[test]
fn blank_cells_are_null_only_for_nullable_fields() {
    let rows = format!(
        r#"{}<row r="2">{}{}</row>"#,
        header(),
        inline("A2", "x"),
        inline("C2", "A")
    );
    let parts = workbook_parts(&sheet_xml(Some("A1:C2"), &rows), false);
    assert_eq!(Case::new(&parts).code(), "NULL_REQUIRED");
    let case = Case::new(&parts).nullable_amount();
    let read = case.read().unwrap();
    assert_eq!(read[0].fields["amount"], Value::Null);
    assert_eq!(read[0].raw["amount"]["cell_type"], "blank");
    // A present-but-empty styled numeric cell is blank too.
    let case = Case::new(&standard(r#"<c r="B2" s="0"/>"#)).nullable_amount();
    assert_eq!(case.amount(), Value::Null);
}

#[test]
fn empty_strings_are_not_blank() {
    let mut parts = standard(&inline("B2", ""));
    let case = Case::new(&parts)
        .amount_type(Type::String)
        .nullable_amount();
    let rows = case.read().unwrap();
    assert_eq!(rows[0].fields["amount"], Value::String { value: "".into() });
    assert_eq!(rows[0].raw["amount"]["cell_type"], "string");
    // A shared empty string is also an empty string, not null.
    let sheet = sheet_xml(Some("A1:C2"), &one_row(r#"<c r="B2" t="s"><v>0</v></c>"#));
    set_part(&mut parts, "xl/worksheets/sheet1.xml", sheet);
    set_part(
        &mut parts,
        "xl/sharedStrings.xml",
        r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="1" uniqueCount="1"><si><t></t></si></sst>"#,
    );
    let case = Case::new(&parts)
        .amount_type(Type::String)
        .nullable_amount();
    assert_eq!(case.amount(), Value::String { value: "".into() });
    // An empty string is malformed for a decimal, never silently null.
    let case = Case::new(&standard(&inline("B2", ""))).nullable_amount();
    assert!(case.read().is_err());
}

// ---------------------------------------------------------------------------
// Package admission: ZIP preflight, cell accounting, field bytes, cancellation

#[test]
fn actual_decompressed_bytes_are_bounded_in_aggregate() {
    let mut parts = standard(&inline("B2", "1.00"));
    // Highly compressible parts: the archive is small, the expansion is not.
    set_part(&mut parts, "xl/media/padding-1.bin", "0".repeat(600 << 10));
    set_part(&mut parts, "xl/media/padding-2.bin", "0".repeat(600 << 10));
    let mut case = Case::new(&parts);
    let encoded = std::fs::metadata(&case.bindings["lines"].path.first())
        .unwrap()
        .len();
    assert!(encoded < 32 << 10, "fixture must be a compression bomb");
    case.policy.limits.xlsx_bytes = 1 << 20;
    assert_eq!(case.code(), "RESOURCE_LIMIT");
    case.policy.limits.xlsx_bytes = 2 << 20;
    assert_eq!(case.amount(), decimal("1.00"));
}

#[test]
fn decoded_cells_per_worksheet_are_bounded_without_a_dimension() {
    let parts = workbook_parts(&sheet_xml(None, &one_row(&inline("B2", "1.00"))), false);
    let mut case = Case::new(&parts);
    case.policy.limits.worksheet_cells = 5;
    assert_eq!(case.code(), "RESOURCE_LIMIT");
    case.policy.limits.worksheet_cells = 6;
    assert_eq!(case.amount(), decimal("1.00"));
}

#[test]
fn dimension_and_sparse_range_bombs_are_rejected_before_allocation() {
    let case = Case::new(&workbook_parts(
        &sheet_xml(Some("A1:XFD1048576"), &one_row(&inline("B2", "1.00"))),
        false,
    ));
    assert_eq!(case.code(), "RESOURCE_LIMIT");
    // Two populated cells far apart would make the reader allocate their bounding box.
    let rows = format!(
        r#"{}<row r="2">{}{}{}</row><row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>far</t></is></c></row>"#,
        header(),
        inline("A2", "x"),
        inline("B2", "1.00"),
        inline("C2", "A")
    );
    let case = Case::new(&workbook_parts(&sheet_xml(None, &rows), false));
    assert_eq!(case.code(), "RESOURCE_LIMIT");
}

/// Worksheets are identified by content and package relationships, so relocating
/// a sheet to an unconventional part name cannot bypass cell accounting.
#[test]
fn relocated_worksheet_parts_are_still_accounted() {
    for target in ["grid/data.xml", "worksheets/sheet1.bin"] {
        let mut parts = standard(&inline("B2", "1.00"));
        let sheet = parts
            .iter()
            .position(|(n, _)| n == "xl/worksheets/sheet1.xml")
            .unwrap();
        let (_, content) = parts.remove(sheet);
        parts.push((format!("xl/{target}"), content));
        set_part(
            &mut parts,
            "xl/_rels/workbook.xml.rels",
            format!(
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target}"/></Relationships>"#
            ),
        );
        let mut case = Case::new(&parts);
        assert_eq!(case.amount(), decimal("1.00"), "{target} must be readable");
        case.policy.limits.worksheet_cells = 5;
        assert_eq!(case.code(), "RESOURCE_LIMIT", "{target}");
    }
}

/// Cells that share a text or a formula each get a copy of it. A sheet with merged cells is
/// read record by record.
#[test]
fn copies_of_what_cells_share_count_toward_the_retained_bytes() {
    const RECORDS: usize = 40;
    let long = "9+".repeat(10_000) + "9";
    let shared_text = |_: usize| r#"t="s"><v>0</v>"#.to_owned();
    let shared_formula = |row: usize| match row {
        2 => format!(r#"t="str"><f t="shared" ref="C2:C41" si="0">{long}</f><v>A</v>"#),
        _ => r#"t="str"><f t="shared" si="0"/><v>A</v>"#.to_owned(),
    };
    let merges = r#"<mergeCells count="1"><mergeCell ref="F2:F3"/></mergeCells></worksheet>"#;
    let cells: [&dyn Fn(usize) -> String; 2] = [&shared_text, &shared_formula];
    for (cell, end) in cells
        .into_iter()
        .flat_map(|cell| [(cell, "</worksheet>"), (cell, merges)])
    {
        let rows = (2..RECORDS + 2).map(|row| {
            format!(
                r#"<row r="{row}">{}{}<c r="C{row}" {}</c></row>"#,
                inline(&format!("A{row}"), &format!("x{row}")),
                inline(&format!("B{row}"), "1.00"),
                cell(row),
            )
        });
        let rows = header() + &rows.collect::<String>();
        let sheet = sheet_xml(Some("A1:C41"), &rows).replace("</worksheet>", end);
        let mut parts = workbook_parts(&sheet, false);
        set_part(
            &mut parts,
            "xl/sharedStrings.xml",
            format!(
                r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>{long}</t></si></sst>"#
            ),
        );
        set_part(
            &mut parts,
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
        );
        let mut case = Case::new(&parts);
        let inspected = |case: &Case| iresiphi::inspect(&case.bindings["lines"], &[], &case.policy);
        case.policy.limits.retained_bytes = long.len() * (RECORDS - 1);
        assert_eq!(case.code(), "RESOURCE_LIMIT");
        assert_eq!(inspected(&case).unwrap_err().code, "RESOURCE_LIMIT");
        case.policy.limits.retained_bytes = 2 * long.len() * RECORDS;
        assert_eq!(case.read().unwrap().len(), RECORDS);
        assert_eq!(inspected(&case).unwrap().tables[0].rows, RECORDS);
    }
}

#[test]
fn projected_field_bytes_are_bounded() {
    let mut case = Case::new(&standard(&inline("B2", "1.00"))).amount_type(Type::String);
    case.policy.limits.field_bytes = 9;
    let long = Case::new(&standard(&inline("B2", "0123456789"))).amount_type(Type::String);
    assert_eq!(
        case.amount(),
        Value::String {
            value: "1.00".into()
        }
    );
    let mut long = long;
    long.policy.limits.field_bytes = 9;
    assert_eq!(long.code(), "RESOURCE_LIMIT");
}

#[test]
fn unprojected_field_bytes_are_bounded_across_entities_and_cdata() {
    for note in [
        "aaaaaaaa&amp;aaaaaaaa&amp;aaaaaaaa".to_owned(),
        "<![CDATA[aaaaaaaaaaaaaaaaaaaaaaaa]]>".to_owned(),
    ] {
        let rows = format!(
            r#"<row r="1">{}{}{}{}</row><row r="2">{}{}{}<c r="D2" t="inlineStr"><is><t>{note}</t></is></c></row>"#,
            inline("A1", "id"),
            inline("B1", "amount"),
            inline("C1", "supplier"),
            inline("D1", "note"),
            inline("A2", "x"),
            inline("B2", "1.00"),
            inline("C2", "A"),
        );
        let mut case = Case::new(&workbook_parts(&sheet_xml(Some("A1:D2"), &rows), false));
        assert_eq!(case.amount(), decimal("1.00"));
        case.policy.limits.field_bytes = 16;
        assert_eq!(case.code(), "RESOURCE_LIMIT", "{note}");
    }
}

#[test]
fn xml_document_types_are_forbidden() {
    let sheet = format!(
        r#"<!DOCTYPE worksheet [<!ENTITY x "1.00">]>{}"#,
        sheet_xml(Some("A1:C2"), &one_row(&inline("B2", "1.00")))
    );
    let case = Case::new(&workbook_parts(&sheet, false));
    assert_eq!(case.code(), "INVALID_XLSX");
}

#[test]
fn malformed_packages_fail_with_stable_codes() {
    let dir = tempfile::tempdir().unwrap();
    let mut case = Case::new(&standard(&inline("B2", "1.00")));
    let path = dir.path().join("not-a-zip.xlsx");
    std::fs::write(&path, b"PK\x03\x04 not really a zip").unwrap();
    case.bindings.get_mut("lines").unwrap().path = path.into();
    case.policy.allowed_read_roots = vec![dir.path().into()];
    assert_eq!(case.code(), "INVALID_XLSX");
    let mut parts = standard(&inline("B2", "1.00"));
    set_part(
        &mut parts,
        "xl/worksheets/sheet1.xml",
        "<worksheet><sheetData>",
    );
    assert_eq!(Case::new(&parts).code(), "INVALID_XLSX");
}

#[test]
fn workbook_outside_allowed_roots_is_refused_before_access() {
    let mut case = Case::new(&standard(&inline("B2", "1.00")));
    let elsewhere = tempfile::tempdir().unwrap();
    case.policy.allowed_read_roots = vec![elsewhere.path().into()];
    assert_eq!(case.code(), "POLICY_DENIED");
}

#[test]
fn cancellation_stops_an_in_progress_workbook_read() {
    let mut rows = header();
    for row in 2..=40_000 {
        rows.push_str(&format!(
            r#"<row r="{row}">{}{}{}</row>"#,
            inline(&format!("A{row}"), &row.to_string()),
            inline(&format!("B{row}"), "1.00"),
            inline(&format!("C{row}"), "A"),
        ));
    }
    let case = Case::new(&workbook_parts(&sheet_xml(None, &rows), false));
    let started = std::time::Instant::now();
    let full = case.read().unwrap();
    let uncancelled = started.elapsed();
    assert_eq!(full.len(), 39_999);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let delay = uncancelled / 10;
    let setter = std::thread::spawn(move || {
        std::thread::sleep(delay);
        flag.store(true, Ordering::Relaxed);
    });
    let result = read_sources(&case.recipe, &case.bindings, &case.policy, &cancel);
    setter.join().unwrap();
    assert_eq!(result.unwrap_err().code, "CANCELLED");
}

const RELATED: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

/// A workbook with a cover sheet, and a sheet `Review` that has titles, two tables beside
/// each other, totals and a remark. Its cells have the names that `defined` gives them, and
/// `C4:E7` is an Excel table with a row of totals.
fn report(defined: &str, table: &str) -> Parts {
    let row = |row: usize, cells: &[(&str, &str)]| {
        let cells = cells.iter();
        let cells = cells.map(|(column, text)| inline(&format!("{column}{row}"), text));
        format!(r#"<row r="{row}">{}</row>"#, cells.collect::<String>())
    };
    let rows = [
        row(1, &[("A", "Monthly report")]),
        row(2, &[("A", "Prepared by"), ("B", "Finance")]),
        row(
            4,
            &[
                ("C", "id"),
                ("D", "amount"),
                ("E", "supplier"),
                ("G", "id"),
                ("H", "amount"),
                ("I", "supplier"),
            ],
        ),
        row(
            5,
            &[
                ("C", "x"),
                ("D", "1.50"),
                ("E", "A"),
                ("G", "p"),
                ("H", "7.00"),
                ("I", "B"),
            ],
        ),
        row(6, &[("C", "y"), ("D", "2.50"), ("E", "A")]),
        row(7, &[("C", "Total"), ("D", "4.00")]),
        row(9, &[("C", "a remark")]),
    ];
    let mut parts = workbook_parts(&sheet_xml(None, &rows.concat()), false);
    set_part(
        &mut parts,
        "xl/workbook.xml",
        format!(
            r#"<workbook xmlns="{MAIN}" xmlns:r="{RELATED}"><sheets><sheet name="Cover" sheetId="2" r:id="rId2"/><sheet name="Review" sheetId="1" r:id="rId1"/></sheets><definedNames>{defined}</definedNames></workbook>"#
        ),
    );
    let relations = "http://schemas.openxmlformats.org/package/2006/relationships";
    set_part(
        &mut parts,
        "xl/_rels/workbook.xml.rels",
        format!(
            r#"<Relationships xmlns="{relations}"><Relationship Id="rId1" Type="{RELATED}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{RELATED}/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#
        ),
    );
    let cover = row(1, &[("A", "Cover")]);
    set_part(
        &mut parts,
        "xl/worksheets/sheet2.xml",
        sheet_xml(None, &cover),
    );
    set_part(
        &mut parts,
        "xl/worksheets/_rels/sheet1.xml.rels",
        format!(
            r#"<Relationships xmlns="{relations}"><Relationship Id="rId1" Type="{RELATED}/table" Target="../tables/table1.xml"/></Relationships>"#
        ),
    );
    set_part(
        &mut parts,
        "xl/tables/table1.xml",
        format!(
            r#"<table xmlns="{MAIN}" id="1" name="Lines" displayName="Lines" {table}><tableColumns count="3"><tableColumn id="1" name="id"/><tableColumn id="2" name="amount"/><tableColumn id="3" name="supplier"/></tableColumns></table>"#
        ),
    );
    parts
}

const TABLE: &str = r#"ref="C4:E7" totalsRowCount="1""#;

/// A binding of `parts` with these settings and no others.
fn bound(parts: &Parts, settings: serde_json::Value) -> Case {
    let mut case = Case::new(parts);
    case.bindings.get_mut("lines").unwrap().settings = serde_json::from_value(settings).unwrap();
    case
}

/// The place of each record and its identity.
fn placed(case: &Case) -> Vec<(String, Value)> {
    let rows = case.read().unwrap_or_else(|e| panic!("{e:?}"));
    let rows = rows.into_iter();
    rows.map(|row| (row.reference.location.clone(), row.fields["id"].clone()))
        .collect()
}

fn text(value: &str) -> Value {
    Value::String {
        value: value.into(),
    }
}

#[test]
fn a_sheet_can_be_given_by_its_position() {
    let mut parts = report("", TABLE);
    let rows = format!(
        "{}{}",
        header(),
        one_row(&inline("B2", "1")).replace(&header(), "")
    );
    set_part(
        &mut parts,
        "xl/worksheets/sheet1.xml",
        sheet_xml(None, &rows),
    );
    let second = bound(&parts, json!({"sheet": 2, "header_row": 1}));
    assert_eq!(placed(&second), [("Review!2".to_owned(), text("x"))]);
    let error = |settings| bound(&parts, settings).read().unwrap_err();
    let past = error(json!({"sheet": 3, "header_row": 1}));
    assert_eq!(past.code, "INVALID_BINDING");
    assert!(
        past.message
            .ends_with("sheet 3 does not exist; the workbook has 2"),
        "{past:?}"
    );
    for wrong in [json!(0), json!(-1), json!(1.5), json!(true)] {
        let wrong = error(json!({"sheet": wrong, "header_row": 1}));
        assert!(
            wrong.message.contains("a position counted from 1"),
            "{wrong:?}"
        );
    }
    let near = error(json!({"sheet": "Revew", "header_row": 1}));
    assert!(near.message.ends_with("did you mean Review?"), "{near:?}");
}

#[test]
fn a_position_finds_the_sheet_of_each_file_whatever_its_name() {
    let parts = standard(&inline("B2", "1"));
    let mut other = parts.clone();
    for (_, content) in &mut other {
        *content = content
            .replace("\"Review\"", "\"February\"")
            .replace("<t>x</t>", "<t>y</t>");
    }
    let mut case = bound(&parts, json!({"sheet": 1, "header_row": 1}));
    let second = case._dir.path().join("second.xlsx");
    std::fs::write(&second, package(&other)).unwrap();
    let binding = case.bindings.get_mut("lines").unwrap();
    let first = case._dir.path().join("input.xlsx");
    binding.path = vec![first, second].try_into().unwrap();
    let places: Vec<_> = placed(&case).into_iter().map(|(place, _)| place).collect();
    assert_eq!(places.len(), 2);
    assert!(
        places[0].ends_with("Review!2") && places[1].ends_with("February!2"),
        "{places:?}"
    );
}

#[test]
fn a_named_range_or_table_is_read_without_what_is_around_it() {
    let defined = r#"<definedName name="Right">Review!$G$4:$I$20</definedName><definedName name="Titled">'Review'!$C$2:$E$6</definedName><definedName name="Columns">Review!$G:$I</definedName>"#;
    let parts = report(defined, TABLE);
    let left = [
        ("Review!5".to_owned(), text("x")),
        ("Review!6".to_owned(), text("y")),
    ];
    let right = [("Review!5".to_owned(), text("p"))];
    // The table ends before its totals.
    let read = |settings| placed(&bound(&parts, settings));
    assert_eq!(read(json!({"range": "Lines", "header_row": 1})), left);
    assert_eq!(
        read(json!({"range": "Lines", "sheet": 2, "header_row": 1})),
        left
    );
    // The rows of a range count from its first.
    assert_eq!(read(json!({"range": "Titled", "header_row": 3})), left);
    assert_eq!(read(json!({"range": "Right", "header_row": 1})), right);
    assert_eq!(read(json!({"range": "Columns", "header_row": 4})), right);
    let cell = &bound(&parts, json!({"range": "Right", "header_row": 1}))
        .read()
        .unwrap()[0];
    assert_eq!(cell.raw["amount"]["cell"], "Review!H5");
}

#[test]
fn a_range_that_cannot_be_read_says_why() {
    let defined = r#"<definedName name="Moving">OFFSET(Review!$C$4,0,0,3,3)</definedName><definedName name="Gone">#REF!</definedName><definedName name="Twice" localSheetId="0">Cover!$A$1:$C$5</definedName><definedName name="Twice" localSheetId="1">Review!$C$4:$E$6</definedName>"#;
    let parts = report(defined, TABLE);
    let refused = |parts: &Parts, settings| {
        let error = bound(parts, settings).read().unwrap_err();
        assert_eq!(error.code, "INVALID_BINDING", "{error:?}");
        error.message
    };
    let of = |name: &str| refused(&parts, json!({"range": name, "header_row": 1}));
    assert!(of("Line").ends_with("no named range or table Line; did you mean Lines?"));
    assert!(of("Moving").contains("not the name of one block of cells"));
    assert!(of("Gone").contains("not the name of one block of cells"));
    assert!(of("Twice").contains("several ranges named Twice"));
    let one = bound(
        &parts,
        json!({"range": "Twice", "sheet": "Review", "header_row": 1}),
    );
    assert_eq!(placed(&one).len(), 2);
    let on_cover = refused(
        &parts,
        json!({"range": "Lines", "sheet": "Cover", "header_row": 1}),
    );
    assert!(on_cover.contains("Lines on sheet Cover"), "{on_cover}");
    let below = refused(&parts, json!({"range": "Lines", "header_row": 9}));
    assert!(below.contains("below the last row of Lines"), "{below}");
    let headless = report("", r#"ref="C5:E6" headerRowCount="0""#);
    let headless = refused(&headless, json!({"range": "Lines", "header_row": 1}));
    assert!(headless.contains("no header row"), "{headless}");
    let broken = report("", r#"ref="nowhere""#);
    let error = bound(&broken, json!({"range": "Lines", "header_row": 1}))
        .read()
        .unwrap_err();
    assert_eq!(error.code, "INVALID_XLSX");
}
