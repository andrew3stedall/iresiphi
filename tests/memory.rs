//! JSON held in memory in place of a file: the same rows and checks, and none of its
//! contents in what a run or a binding shows.
use iresiphi::{ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::sync::atomic::AtomicBool;

fn recipe() -> Recipe {
    let document = json!({"format_version": "0.1", "name": "items", "sources": [{
        "id": "items", "identity": ["id"], "grain": ["id"], "projection": {"array": "/items", "fields": {
            "id": {"path": "/id", "data_type": {"kind": "string"}},
            "amount": {"path": "/amount", "data_type": {"kind": "decimal"}}}}}],
        "outputs": [{"id": "out", "anchor": "items", "columns": [
            {"name": "amount", "expr": {"op": "field", "source": "items", "field": "amount"}}]}]});
    Recipe::from_json(&document.to_string()).unwrap()
}

fn run(files: impl Into<SourceFiles>, adapter: Adapter, limits: Json) -> RunReport {
    let binding = Binding {
        path: files.into(),
        adapter,
        settings: Default::default(),
    };
    let policy =
        serde_json::from_value(json!({"allowed_read_roots": [], "allowed_output_roots": [],
        "evidence": "full", "limits": limits}))
        .unwrap();
    ExecutionContext::default().run(
        &recipe(),
        &[("items".into(), binding)].into(),
        &policy,
        &AtomicBool::new(false),
    )
}

fn page(id: &str, amount: &str) -> Document {
    Document::new(format!(r#"{{"items":[{{"id":"{id}","amount":{amount}}}]}}"#).into_bytes())
}

fn list(documents: Vec<Document>) -> SourceFiles {
    let files: Vec<SourceFile> = documents.into_iter().map(SourceFile::from).collect();
    files.try_into().unwrap()
}

#[test]
fn documents_are_read_in_order_and_need_no_read_root() {
    let report = run(
        list(vec![page("a", "1.10"), page("b", "2")]),
        Adapter::Json,
        json!({}),
    );
    let report = serde_json::to_value(&report).unwrap();
    let rows = report["tables"]["out"].as_array().unwrap();
    let amounts: Vec<_> = rows.iter().map(|row| &row["amount"]["value"]).collect();
    assert_eq!(amounts, ["1.10", "2"], "{report}");
    assert!(report["evidence"].to_string().contains("file:2 /items/0"));
}

#[test]
fn limits_count_the_bytes_of_every_document() {
    let pages = || list(vec![page("a", "1"), page("b", "2")]);
    let size = r#"{"items":[{"id":"a","amount":1}]}"#.len();
    for (limits, fits) in [
        (json!({"file_bytes": size, "input_bytes": 2 * size}), true),
        (json!({"file_bytes": size - 1}), false),
        (json!({"input_bytes": 2 * size - 1}), false),
    ] {
        let report = run(pages(), Adapter::Json, limits.clone());
        let refused = report
            .diagnostics
            .iter()
            .any(|e| e.code == "RESOURCE_LIMIT");
        assert_eq!(refused, !fits, "{limits}: {:?}", report.diagnostics);
    }
}

#[test]
fn only_json_is_read_from_memory() {
    for adapter in [
        Adapter::Csv,
        Adapter::Ndjson,
        Adapter::Xlsx,
        Adapter::Sqlite,
    ] {
        let report = run(page("a", "1"), adapter, json!({}));
        assert_eq!(report.diagnostics[0].code, "INVALID_BINDING", "{adapter}");
    }
}

#[test]
fn contents_are_not_shown_or_written_with_a_binding() {
    let files: SourceFiles = page("secret", "1").into();
    assert!(!format!("{files:?}").contains("secret"));
    assert!(serde_json::to_string(&files).is_err());
    let path: SourceFiles = std::path::PathBuf::from("/data/a.json").into();
    assert_eq!(serde_json::to_value(&path).unwrap(), json!("/data/a.json"));
    // Its name is made from its contents and opens nothing, even where a file has it.
    let written = json!({"path": files.first(), "adapter": "json"});
    let binding: Binding = serde_json::from_value(written).unwrap();
    assert!(binding.path.iter().next().unwrap().document().is_none());
}
