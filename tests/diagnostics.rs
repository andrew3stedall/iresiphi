//! Diagnostic records, and what bound validation covers.
#[path = "support/invoice.rs"]
mod invoice;
#[path = "support/workbook.rs"]
mod workbook_support;
use invoice::*;
use iresiphi::{
    model::*,
    validation::{validate, validate_bound},
};
use serde_json::json;

fn check<'a>(
    report: &'a iresiphi::validation::Report,
    id: &str,
) -> &'a iresiphi::validation::Check {
    report
        .checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("no check {id} in {report:?}"))
}
/// A total that validation refuses: `id` is text.
fn sum_of_text() -> Expr {
    Expr::Aggregate {
        order_statistic: None,
        relationship: "a_components".into(),
        function: AggregateFunction::Sum,
        field: Some("id".into()),
        expr: None,
        filter: None,
    }
}

#[test]
fn run_with_an_invalid_expression_fails_with_that_expressions_code() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, bindings, policy) = fixture(root.path());
    recipe.outputs[0].columns.push(Column {
        name: "unit".into(),
        expr: sum_of_text(),
    });
    let report = run(&recipe, &bindings, &policy);
    assert_eq!(report.status.as_str(), "failed");
    let d = &report.diagnostics[0];
    assert_eq!(d.code, "TYPE_MISMATCH");
    assert_eq!(d.phase.as_str(), "validation");
    assert_eq!(d.check.as_deref(), Some("expressions"));
    assert_eq!(d.severity.as_str(), "error");
    assert!(d.remediation.as_deref().is_some_and(|r| !r.is_empty()));
    assert!(report.tables.is_empty());
    assert_eq!(report.manifest["complete"], false);
}

#[test]
fn static_validation_diagnostics_name_their_check_and_remediation() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, _, _) = fixture(root.path());
    recipe.outputs[0].columns.push(Column {
        name: "unit".into(),
        expr: sum_of_text(),
    });
    let report = validate(&recipe);
    let d = check(&report, "expressions").diagnostic.as_ref().unwrap();
    assert_eq!(d.code, "TYPE_MISMATCH");
    assert_eq!(d.check.as_deref(), Some("expressions"));
    assert_eq!(d.severity.as_str(), "error");
    assert!(d.remediation.is_some());
}

#[test]
fn lookup_diagnostics_are_complete_bounded_records_without_values() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    write(
        root.path(),
        "rates.csv",
        &format!("{RATES}r3,A,shared,60,2026-06-01,\\N\n"),
    );
    let report = run(&recipe, &bindings, &policy);
    let d = diagnostic(&report, "LOOKUP_AMBIGUOUS");
    assert_eq!(d.severity.as_str(), "warning");
    assert_eq!(d.phase.as_str(), "lookup");
    assert_eq!(d.subject.as_deref(), Some("relationship:a_rate"));
    assert_eq!(d.check.as_deref(), Some("lookup.cardinality"));
    assert_eq!(d.affected_outputs, ["a_review"]);
    assert_eq!(d.affected_count, Some(1));
    assert_eq!(d.count_status.as_str(), "exact");
    assert_eq!(d.samples.len(), 1);
    assert_eq!(d.samples[0].location, "/lines/0");
    assert_eq!(&*d.samples[0].source, "a");
    assert!(!d.samples_truncated);
    assert!(d.remediation.as_deref().is_some_and(|r| !r.is_empty()));
    assert!(d.values.is_none());
    assert!(!serde_json::to_string(d).unwrap().contains("shared"));
    let unmatched = diagnostic(&report, "LOOKUP_UNMATCHED");
    assert_eq!(unmatched.subject.as_deref(), Some("relationship:a_mapping"));
    assert_eq!(unmatched.check.as_deref(), Some("lookup.coverage"));
    assert_eq!(unmatched.affected_count, Some(1));
    assert_eq!(unmatched.samples[0].location, "/lines/1");
}

#[test]
fn diagnostic_values_are_opt_in_and_the_opt_in_is_recorded() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = fixture(root.path());
    policy.diagnostic_values = true;
    let report = run(&recipe, &bindings, &policy);
    let d = diagnostic(&report, "LOOKUP_UNMATCHED");
    let values = d.values.as_ref().expect("values were requested");
    assert_eq!(values[0], json!({"supplier":"A","raw":"unknown"}));
    assert_eq!(report.manifest["diagnostic_values"], true);
}

#[test]
fn samples_are_capped_at_twenty_with_explicit_truncation_and_exact_count() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    let lines: Vec<_> = (1..=25)
        .map(|i| json!({"id":i.to_string(),"item":"unknown","quantity":"1","billed":"1"}))
        .collect();
    write(
        root.path(),
        "a.json",
        &json!({"supplier":"A","invoice":"A1","date":"2026-11-12","currency":"AUD","lines":lines})
            .to_string(),
    );
    let report = run(&recipe, &bindings, &policy);
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.tables["a_review"].len(), 25);
    let d = report
        .diagnostics
        .iter()
        .find(|d| {
            d.code == "LOOKUP_UNMATCHED" && d.subject.as_deref() == Some("relationship:a_mapping")
        })
        .unwrap();
    assert_eq!(d.affected_count, Some(25));
    assert_eq!(d.count_status.as_str(), "exact");
    assert_eq!(d.samples.len(), 20);
    assert!(d.samples_truncated);
}

#[test]
fn identity_failures_name_source_check_count_and_samples() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    write(
        root.path(),
        "a.json",
        &A_JSON.replace(r#""id":"2""#, r#""id":"1""#),
    );
    let report = run(&recipe, &bindings, &policy);
    assert_eq!(report.status.as_str(), "failed");
    assert!(report.tables.is_empty());
    let d = &report.diagnostics[0];
    assert_eq!(d.code, "DUPLICATE_IDENTITY");
    assert_eq!(d.severity.as_str(), "error");
    assert_eq!(d.subject.as_deref(), Some("source:a"));
    assert_eq!(d.check.as_deref(), Some("data.identity"));
    assert_eq!(d.affected_outputs, ["a_review"]);
    assert_eq!(d.affected_count, Some(2));
    let mut locations: Vec<_> = d.samples.iter().map(|s| s.location.as_str()).collect();
    locations.sort();
    assert_eq!(locations, ["/lines/0", "/lines/1"]);
    assert!(d.values.is_none());
    assert!(d.remediation.is_some());
}

#[test]
fn adapter_type_failures_name_their_source_and_check() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    write(
        root.path(),
        "a.json",
        &A_JSON.replace(r#""quantity":"2""#, r#""quantity":"two""#),
    );
    let report = run(&recipe, &bindings, &policy);
    assert_eq!(report.status.as_str(), "failed");
    let d = &report.diagnostics[0];
    assert_eq!(d.subject.as_deref(), Some("source:a"));
    assert_eq!(d.check.as_deref(), Some("data.types"));
    assert_eq!(d.severity.as_str(), "error");
    assert_eq!(d.affected_outputs, ["a_review"]);
    assert!(d.remediation.is_some());
    assert!(!d.message.contains("two"));
}

// --- Bound validation with data_checks = "none" ---------------------------------

#[test]
fn bound_validation_inspects_source_schemas_without_scanning_data() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, mut bindings, policy) = fixture(root.path());
    let none = validate_bound(&recipe, &bindings, &policy, "none");
    assert!(none.valid, "{none:?}");
    let schema = check(&none, "source_schema");
    assert_eq!(schema.status.as_str(), "passed");
    assert!(schema.coverage.contains("headers"), "{}", schema.coverage);
    assert_eq!(check(&none, "data").status.as_str(), "not-run");
    // A malformed data value is not a schema problem: none-mode does not scan for it.
    write(
        root.path(),
        "a.json",
        &A_JSON.replace(r#""quantity":"2""#, r#""quantity":"two""#),
    );
    assert!(validate_bound(&recipe, &bindings, &policy, "none").valid);
    assert!(!validate_bound(&recipe, &bindings, &policy, "full").valid);
    write(root.path(), "a.json", A_JSON);
    let failing = |bindings: &Bindings| {
        let report = validate_bound(&recipe, bindings, &policy, "none");
        assert!(!report.valid, "{report:?}");
        let check = check(&report, "source_schema");
        assert_eq!(check.status.as_str(), "failed");
        check.diagnostic.clone().unwrap()
    };
    // Missing CSV header.
    write(
        root.path(),
        "rates.csv",
        &RATES.replacen("rate", "price", 1),
    );
    let d = failing(&bindings);
    assert_eq!(d.code, "INVALID_PROJECTION");
    assert_eq!(d.subject.as_deref(), Some("source:rates"));
    write(root.path(), "rates.csv", RATES);
    // Missing JSON array pointer.
    write(root.path(), "b.json", &B_JSON.replace("details", "items"));
    let d = failing(&bindings);
    assert_eq!(d.code, "INVALID_PROJECTION");
    assert_eq!(d.subject.as_deref(), Some("source:b"));
    // Missing required JSON header pointer.
    write(root.path(), "b.json", &B_JSON.replace("currency", "money"));
    assert_eq!(failing(&bindings).code, "INVALID_PROJECTION");
    write(root.path(), "b.json", B_JSON);
    // Missing XLSX sheet.
    bindings
        .get_mut("enrichment")
        .unwrap()
        .settings
        .insert("sheet".into(), json!("Elsewhere"));
    let d = failing(&bindings);
    assert_eq!(d.code, "INVALID_BINDING");
    assert_eq!(d.subject.as_deref(), Some("source:enrichment"));
    // Missing XLSX header column.
    bindings
        .get_mut("enrichment")
        .unwrap()
        .settings
        .insert("sheet".into(), json!("Review"));
    let mut renamed = recipe.clone();
    source_mut(&mut renamed, "enrichment")
        .projection
        .fields
        .get_mut("amount")
        .unwrap()
        .path = "total".into();
    let report = validate_bound(&renamed, &bindings, &policy, "none");
    assert_eq!(check(&report, "source_schema").status.as_str(), "failed");
    assert_eq!(
        check(&report, "source_schema")
            .diagnostic
            .as_ref()
            .unwrap()
            .code,
        "INVALID_PROJECTION"
    );
}

// --- Rebinding a delivery whose source structure changed -------------------------

/// The source-schema diagnostic of bound validation.
fn schema_fault(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Error {
    let report = validate_bound(recipe, bindings, policy, "none");
    let check = check(&report, "source_schema");
    assert_eq!(check.status.as_str(), "failed", "{report:?}");
    check.diagnostic.clone().unwrap()
}

/// A run into a new directory that must fail without publishing it.
fn failed_bundle(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    root: &std::path::Path,
) -> iresiphi::RunReport {
    let destination = root.join("bundle");
    let report = iresiphi::ExecutionContext::default().run_bundle(
        recipe,
        bindings,
        policy,
        &destination,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert_eq!(report.status.as_str(), "failed");
    assert!(!destination.exists());
    assert!(std::fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".iresiphi-")
    }));
    report
}

#[test]
fn a_renamed_csv_column_names_the_field_and_the_repair_in_validate_and_run() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = fixture(root.path());
    write(
        root.path(),
        "rates.csv",
        &RATES.replacen("rate", "price", 1),
    );

    let validated = schema_fault(&recipe, &bindings, &policy);
    assert_eq!(validated.code, "INVALID_PROJECTION");
    assert_eq!(validated.subject.as_deref(), Some("source:rates"));
    assert!(
        validated.message.contains("CSV column rate"),
        "{}",
        validated.message
    );
    assert!(
        validated.message.contains("1 column that no field reads"),
        "{}",
        validated.message
    );
    assert!(!validated.affected_outputs.is_empty());
    let remediation = validated.remediation.as_deref().unwrap();
    assert!(remediation.contains("path"), "{remediation}");
    assert!(remediation.contains("new hash"), "{remediation}");
    assert!(remediation.contains("diagnostic_values"), "{remediation}");
    // Header names are listed only where the policy allows values.
    assert!(validated.values.is_none());
    assert!(!format!("{validated:?}").contains("price"));

    let ran = failed_bundle(&recipe, &bindings, &policy, root.path());
    let d = diagnostic(&ran, "INVALID_PROJECTION");
    assert_eq!(d.subject, validated.subject);
    assert_eq!(d.message, validated.message);
    assert_eq!(d.affected_outputs, validated.affected_outputs);

    policy.diagnostic_values = true;
    let listed = schema_fault(&recipe, &bindings, &policy);
    assert_eq!(listed.values, Some(vec![json!("price")]));
    assert!(!listed.remediation.unwrap().contains("diagnostic_values"));

    // The repair is a recipe change: the field reads the new column, with a new hash.
    let mut repaired = recipe.clone();
    source_mut(&mut repaired, "rates")
        .projection
        .fields
        .get_mut("rate")
        .unwrap()
        .path = "price".into();
    assert_ne!(repaired.hash().unwrap(), recipe.hash().unwrap());
    assert!(validate_bound(&repaired, &bindings, &policy, "full").valid);
    assert_ne!(run(&repaired, &bindings, &policy).status.as_str(), "failed");
}

#[test]
fn unread_column_names_are_bounded() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, mut policy) = fixture(root.path());
    policy.diagnostic_values = true;
    let extra: Vec<String> = (0..25).map(|i| format!("extra{i:02}")).collect();
    let (header, rows) = RATES
        .replacen("rate", "price", 1)
        .split_once('\n')
        .map(|(h, r)| (h.to_owned(), r.to_owned()))
        .unwrap();
    let padding = ",".repeat(extra.len());
    let rows: String = rows
        .lines()
        .map(|line| format!("{line}{padding}\n"))
        .collect();
    write(
        root.path(),
        "rates.csv",
        &format!("{header},{}\n{rows}", extra.join(",")),
    );
    let d = schema_fault(&recipe, &bindings, &policy);
    assert!(
        d.message
            .contains("26 columns that no field reads, the first 10 listed"),
        "{}",
        d.message
    );
    let listed = d.values.unwrap();
    assert_eq!(listed.len(), 10);
    assert_eq!(listed[0], json!("price"));
}

#[test]
fn a_moved_json_header_fails_the_same_way_in_validate_and_run() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    write(root.path(), "b.json", &B_JSON.replace("currency", "money"));
    let validated = schema_fault(&recipe, &bindings, &policy);
    let ran = failed_bundle(&recipe, &bindings, &policy, root.path());
    let d = diagnostic(&ran, "INVALID_PROJECTION");
    for d in [&validated, d] {
        assert_eq!(d.code, "INVALID_PROJECTION");
        assert_eq!(d.subject.as_deref(), Some("source:b"));
        assert!(
            d.message.contains("/currency is not present"),
            "{}",
            d.message
        );
        assert!(d.remediation.as_deref().unwrap().contains("new hash"));
        assert!(!d.affected_outputs.is_empty());
    }
    // An explicit null is a missing value, not a moved field.
    write(root.path(), "b.json", &B_JSON.replace(r#""AUD""#, "null"));
    let null = schema_fault(&recipe, &bindings, &policy);
    assert_eq!(null.code, "NULL_REQUIRED");
    assert!(
        null.message.contains("/currency is null"),
        "{}",
        null.message
    );
    assert_eq!(
        diagnostic(&run(&recipe, &bindings, &policy), "NULL_REQUIRED").code,
        "NULL_REQUIRED"
    );
}

#[test]
fn an_absent_json_record_field_is_told_apart_from_an_explicit_null() {
    let root = tempfile::tempdir().unwrap();
    let (recipe, bindings, policy) = fixture(root.path());
    // Record fields are data: schema inspection says it did not look at them.
    write(
        root.path(),
        "b.json",
        &B_JSON.replace(r#""units""#, r#""qty""#),
    );
    let none = validate_bound(&recipe, &bindings, &policy, "none");
    assert!(none.valid);
    assert!(
        check(&none, "source_schema")
            .coverage
            .contains("checked only with data_checks full")
    );

    let absent = failed_bundle(&recipe, &bindings, &policy, root.path());
    let absent = diagnostic(&absent, "NULL_REQUIRED");
    assert!(
        absent.message.contains("the record has nothing at /units"),
        "{}",
        absent.message
    );
    assert!(
        absent
            .remediation
            .as_deref()
            .unwrap()
            .contains("JSON pointer")
    );
    assert_eq!(
        absent.loosens.as_deref(),
        Some("Declare the field nullable.")
    );
    assert_eq!(absent.subject.as_deref(), Some("source:b"));

    write(
        root.path(),
        "b.json",
        &B_JSON.replace(r#""units":"1""#, r#""units":null"#),
    );
    let null = run(&recipe, &bindings, &policy);
    let null = diagnostic(&null, "NULL_REQUIRED");
    assert!(
        null.message.contains("the value at /units is null"),
        "{}",
        null.message
    );
    assert_ne!(null.remediation, absent.remediation);

    // A nullable field still reads an absent value as null.
    let mut nullable = recipe.clone();
    let field = source_mut(&mut nullable, "b")
        .projection
        .fields
        .values_mut()
        .find(|f| f.path == "/units")
        .unwrap();
    field.nullable = true;
    write(
        root.path(),
        "b.json",
        &B_JSON.replace(r#""units""#, r#""qty""#),
    );
    assert_ne!(
        run(&nullable, &bindings, &policy)
            .diagnostics
            .iter()
            .find(|d| d.message.contains("/units"))
            .map(|d| d.code.as_str()),
        Some("NULL_REQUIRED")
    );

    // Repairing the projection gives a new hash and reads the moved field.
    let mut repaired = recipe.clone();
    source_mut(&mut repaired, "b")
        .projection
        .fields
        .values_mut()
        .find(|f| f.path == "/units")
        .unwrap()
        .path = "/qty".into();
    assert_ne!(repaired.hash().unwrap(), recipe.hash().unwrap());
    assert_ne!(run(&repaired, &bindings, &policy).status.as_str(), "failed");
}

#[test]
fn a_whole_document_record_fails_the_same_way_in_validate_and_run() {
    let root = tempfile::tempdir().unwrap();
    let (mut recipe, bindings, policy) = fixture(root.path());
    // Without an array the document is the one record, so its fields are checked as
    // a record's: the same code and words whether validation or a run finds them.
    source_mut(&mut recipe, "b").projection.array = None;
    let one = r#"{"vendor":"B","number":"B1","issued":"2026-11-12","currency":"AUD","position":"1","description":"service B","charge":"50"}"#;
    write(root.path(), "b.json", one);
    let validated = schema_fault(&recipe, &bindings, &policy);
    let ran = failed_bundle(&recipe, &bindings, &policy, root.path());
    let ran = diagnostic(&ran, "NULL_REQUIRED");
    assert_eq!(validated.code, "NULL_REQUIRED");
    assert_eq!(validated.message, ran.message);
    assert!(
        validated
            .message
            .contains("the record has nothing at /units"),
        "{}",
        validated.message
    );
    assert_eq!(validated.remediation, ran.remediation);
    assert_eq!(validated.loosens, ran.loosens);

    // An explicit null gets the run's remediation in validation too.
    write(
        root.path(),
        "b.json",
        &one.replace(r#""charge":"50""#, r#""charge":"50","units":null"#),
    );
    let validated = schema_fault(&recipe, &bindings, &policy);
    let ran = run(&recipe, &bindings, &policy);
    let ran = diagnostic(&ran, "NULL_REQUIRED");
    assert_eq!(validated.message, ran.message);
    assert_eq!(
        validated.remediation.as_deref(),
        Some("Supply the value in the file.")
    );
}
