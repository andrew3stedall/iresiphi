//! Issue #58: lookups with multiple candidates that agree on all fields the
//! recipe reads resolve with full candidate evidence and visible duplication
//! diagnostics; disagreeing candidates stay ambiguous.
//!
//! Verified through public seams (`ExecutionContext::run`, `run_bundle`,
//! `read_bundle`).

use iresiphi::{
    Binding, Bindings, ExecutionContext, Limits, Policy, Recipe,
    model::{Evidence, Placement, Transfers, Value},
};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, fs, path::Path, sync::atomic::AtomicBool};

fn recipe_from(value: Json) -> Recipe {
    Recipe::from_json(&value.to_string()).expect("valid recipe document")
}

fn csv_binding(dir: &Path, name: &str, contents: &str) -> Binding {
    let path = dir.join(format!("{name}.csv"));
    fs::write(&path, contents).unwrap();
    Binding {
        path,
        adapter: "csv".into(),
        settings: BTreeMap::new(),
    }
}

fn test_policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.to_path_buf()],
        allowed_output_roots: vec![root.to_path_buf()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Placement::Local,
        transfers: Transfers::None,
        evidence: Evidence::Problems,
    }
}

fn str_val(v: &Value) -> Option<&str> {
    match v {
        Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Int64 { value }
        | Value::Date { value } => Some(value.as_str()),
        _ => None,
    }
}

fn rows_by_id<'a>(
    report: &'a iresiphi::RunReport,
    table: &str,
    id_col: &str,
) -> BTreeMap<String, &'a BTreeMap<String, Value>> {
    report.tables[table]
        .iter()
        .map(|row| (str_val(&row[id_col]).unwrap().to_owned(), row))
        .collect()
}

fn rate_card_recipe(extra_columns: Vec<Json>) -> Json {
    let mut columns = vec![
        json!({"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}}),
        json!({"name": "sku", "expr": {"op": "field", "source": "invoice", "field": "sku"}}),
        json!({"name": "billed", "expr": {"op": "field", "source": "invoice", "field": "billed"}}),
        json!({"name": "expected", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["sku_rate"]}}),
        json!({
            "name": "variance",
            "expr": {
                "op": "subtract",
                "left": {"op": "field", "source": "invoice", "field": "billed"},
                "right": {"op": "field", "source": "rates", "field": "rate", "path": ["sku_rate"]}
            }
        }),
    ];
    columns.extend(extra_columns);
    json!({
        "format_version": "0.1",
        "name": "agreeing-rate-card",
        "sources": [
            {
                "id": "invoice",
                "projection": {
                    "fields": {
                        "line_id": {"path": "line_id", "data_type": {"kind": "string"}, "role": "identifier"},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}},
                        "billed": {"path": "billed", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}, "role": "amount"},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}}
                    }
                },
                "identity": ["line_id"],
                "grain": ["line_id"]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "row_id": {"path": "row_id", "data_type": {"kind": "string"}},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}, "nullable": true, "role": "amount"},
                        "currency": {"path": "currency", "data_type": {"kind": "string"}},
                        "note": {"path": "note", "data_type": {"kind": "string"}, "nullable": true}
                    }
                },
                "identity": ["row_id"],
                "grain": ["row_id"]
            }
        ],
        "relationships": [
            {
                "id": "sku_rate",
                "from": "invoice",
                "to": "rates",
                "from_keys": ["sku"],
                "to_keys": ["sku"],
                "cardinality": "many_to_one"
            }
        ],
        "features": [],
        "outputs": [
            {
                "id": "review",
                "anchor": "invoice",
                "columns": columns
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// Slice 1: Agreeing candidates resolve with all candidates in evidence and a
// visible warning + line reason; disagreeing candidates stay ambiguous.

#[test]
fn agreeing_candidates_resolve_record_all_candidates_and_emit_warning() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L1,SKU_DUP,55.00,AUD\n\
             L2,SKU_ONE,40.00,AUD\n",
        ),
    );
    // Two rate rows for SKU_DUP agree on rate (50.00) and currency (AUD),
    // differing only on unread fields (row_id, note).
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_DUP,50.00,AUD,statement-1\n\
             R2,SKU_DUP,50.00,AUD,statement-2\n\
             R3,SKU_ONE,40.00,AUD,unique\n",
        ),
    );

    let policy = test_policy(dir.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status, "succeeded", "{:?}", report.diagnostics);

    let rows = rows_by_id(&report, "review", "line_id");
    // L1 resolved despite duplicate agreeing candidates.
    assert_eq!(str_val(&rows["L1"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L1"]["expected"]), Some("50.00"));
    assert_eq!(str_val(&rows["L1"]["variance"]), Some("5.00"));
    let reason = str_val(&rows["L1"]["_reason"]).expect("line must mark agreeing duplicate lookup");
    assert!(
        reason.contains("sku_rate") && reason.contains("2 agreeing candidates"),
        "unexpected _reason: {reason}"
    );

    // L2 resolved cleanly with no reason.
    assert_eq!(str_val(&rows["L2"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L2"]["expected"]), Some("40.00"));
    assert_eq!(rows["L2"]["_reason"], Value::Null);

    // Totals include both lines in comparable totals and reconciliation is complete.
    let aud = &report.manifest["totals"]["by_output"]["review"]["AUD"];
    assert_eq!(aud["rows"]["resolved"], 2);
    assert_eq!(aud["rows"]["unresolved"], 0);
    assert_eq!(aud["columns"]["expected"]["comparable"], "90.00");
    assert_eq!(aud["columns"]["variance"]["comparable"], "5.00");
    assert_eq!(report.manifest["reconciliation"]["status"], "complete");

    // Default evidence (`problems`) still records L1 and ALL its agreeing candidates,
    // while omitting clean L2.
    assert_eq!(report.evidence.len(), 1, "{:?}", report.evidence);
    assert_eq!(report.evidence[0]["source"]["location"], "record:2");
    let rel_ev = &report.evidence[0]["relationships"][0];
    assert_eq!(rel_ev["relationship"], "sku_rate");
    assert_eq!(rel_ev["status"], "matched");
    assert_eq!(rel_ev["candidate_count"], 2);
    assert_eq!(rel_ev["ambiguous_references"], json!([]));
    let agreed_locs: Vec<&str> = rel_ev["agreed_references"]
        .as_array()
        .expect("agreed_references must list all agreeing candidates")
        .iter()
        .map(|r| r["location"].as_str().unwrap())
        .collect();
    assert_eq!(agreed_locs, vec!["record:2", "record:3"]);

    let cand_ev: Vec<_> = report
        .candidate_evidence
        .iter()
        .filter(|c| c["relationship"] == "sku_rate")
        .collect();
    assert_eq!(cand_ev.len(), 2, "{:?}", report.candidate_evidence);
    let cand_locs: Vec<&str> = cand_ev
        .iter()
        .map(|c| c["candidate"]["location"].as_str().unwrap())
        .collect();
    assert_eq!(cand_locs, vec!["record:2", "record:3"]);
    for c in &cand_ev {
        assert_eq!(c["status"], "matched");
        assert_eq!(c["candidate_count"], 2);
        assert_eq!(c["selected"], true);
        assert_eq!(c["agreed"], true);
    }

    // Diagnostic warning keeps duplication visible without failing the run.
    let dup_diag = report
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_DUPLICATE_CANDIDATES")
        .expect("LOOKUP_DUPLICATE_CANDIDATES warning must be emitted");
    assert_eq!(dup_diag.severity, "warning");
    assert_eq!(dup_diag.phase, "lookup");
    assert_eq!(dup_diag.subject.as_deref(), Some("relationship:sku_rate"));
    assert_eq!(dup_diag.check.as_deref(), Some("lookup.cardinality"));
    assert_eq!(dup_diag.affected_outputs, vec!["review"]);
    assert_eq!(dup_diag.affected_count, Some(1));
    assert_eq!(dup_diag.samples.len(), 1);
    assert_eq!(dup_diag.samples[0].location, "record:2");
    assert!(dup_diag.values.is_none());
    assert!(
        !report
            .diagnostics
            .iter()
            .any(|d| d.code == "LOOKUP_AMBIGUOUS"),
        "agreeing duplicates must not emit LOOKUP_AMBIGUOUS"
    );
}

#[test]
fn disagreeing_candidates_stay_ambiguous_with_null_values_and_ambiguous_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L1,SKU_CONFLICT,55.00,AUD\n\
             L2,SKU_AGREE,55.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_CONFLICT,50.00,AUD,tariff-1\n\
             R2,SKU_CONFLICT,60.00,AUD,tariff-2\n\
             R3,SKU_AGREE,50.00,AUD,dup-1\n\
             R4,SKU_AGREE,50.00,AUD,dup-2\n",
        ),
    );

    let policy = test_policy(dir.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status, "succeeded_with_unresolved");

    let rows = rows_by_id(&report, "review", "line_id");
    // Disagreeing line stays ambiguous with null dependent values.
    assert_eq!(str_val(&rows["L1"]["_status"]), Some("ambiguous"));
    assert_eq!(rows["L1"]["expected"], Value::Null);
    assert_eq!(rows["L1"]["variance"], Value::Null);
    assert!(
        str_val(&rows["L1"]["_reason"])
            .unwrap()
            .contains("2 qualified candidates")
    );

    // Agreeing line resolves in the same run.
    assert_eq!(str_val(&rows["L2"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L2"]["expected"]), Some("50.00"));
    assert_eq!(str_val(&rows["L2"]["variance"]), Some("5.00"));

    // Evidence clearly distinguishes the two cases on the two lines.
    let l1_cands: Vec<_> = report
        .candidate_evidence
        .iter()
        .filter(|c| c["anchor"]["location"] == "record:2")
        .collect();
    assert_eq!(l1_cands.len(), 2);
    assert!(
        l1_cands
            .iter()
            .all(|c| c["status"] == "ambiguous" && c["selected"] == false)
    );

    let l2_cands: Vec<_> = report
        .candidate_evidence
        .iter()
        .filter(|c| c["anchor"]["location"] == "record:3")
        .collect();
    assert_eq!(l2_cands.len(), 2);
    assert!(
        l2_cands
            .iter()
            .all(|c| c["status"] == "matched" && c["selected"] == true && c["agreed"] == true)
    );

    // Both warnings appear, each counting only its own affected anchor line.
    let amb = report
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_AMBIGUOUS")
        .expect("LOOKUP_AMBIGUOUS warning expected");
    assert_eq!(amb.affected_count, Some(1));
    assert_eq!(amb.samples[0].location, "record:2");

    let dup = report
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_DUPLICATE_CANDIDATES")
        .expect("LOOKUP_DUPLICATE_CANDIDATES warning expected");
    assert_eq!(dup.affected_count, Some(1));
    assert_eq!(dup.samples[0].location, "record:3");
}

// ---------------------------------------------------------------------------
// Slice 2: Read-field sensitivity (extra column, feature, filter, currency,
// nullable agreement, 3-way candidates).

#[test]
fn disagreeing_on_any_read_field_stays_ambiguous_whether_via_column_feature_or_filter() {
    let dir = tempfile::tempdir().unwrap();
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\nL1,SKU_DUP,55.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_DUP,50.00,AUD,note-a\n\
             R2,SKU_DUP,50.00,AUD,note-b\n",
        ),
    );
    let policy = test_policy(dir.path());
    let ctx = ExecutionContext::default();

    // 1. Reading `note` in an output column makes R1 vs R2 disagree.
    let via_col = recipe_from(rate_card_recipe(vec![json!({
        "name": "rate_note",
        "expr": {"op": "field", "source": "rates", "field": "note", "path": ["sku_rate"]}
    })]));
    let r_col = ctx.run(&via_col, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(r_col.status, "succeeded_with_unresolved");
    assert_eq!(
        str_val(&r_col.tables["review"][0]["_status"]),
        Some("ambiguous")
    );
    assert_eq!(r_col.tables["review"][0]["expected"], Value::Null);

    // 2. Reading `note` through a named feature makes R1 vs R2 disagree.
    let mut via_feat_json = rate_card_recipe(vec![json!({
        "name": "rate_note",
        "expr": {"op": "feature", "id": "note_feat"}
    })]);
    via_feat_json["features"] = json!([{
        "id": "note_feat",
        "expr": {"op": "field", "source": "rates", "field": "note", "path": ["sku_rate"]}
    }]);
    let via_feat = recipe_from(via_feat_json);
    let r_feat = ctx.run(&via_feat, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(r_feat.status, "succeeded_with_unresolved");
    assert_eq!(
        str_val(&r_feat.tables["review"][0]["_status"]),
        Some("ambiguous")
    );

    // 3. Reading `note` only in output.filter still counts as a read field.
    let mut via_filter_json = rate_card_recipe(vec![]);
    via_filter_json["outputs"][0]["filter"] = json!({
        "op": "equal",
        "left": {"op": "field", "source": "rates", "field": "note", "path": ["sku_rate"]},
        "right": {"op": "literal", "value": {"kind": "string", "value": "note-a"}}
    });
    let via_filter = recipe_from(via_filter_json);
    let r_filter = ctx.run(&via_filter, &bindings, &policy, &AtomicBool::new(false));
    assert!(
        r_filter
            .diagnostics
            .iter()
            .any(|d| d.code == "LOOKUP_AMBIGUOUS"),
        "disagreeing field read by output.filter must stay ambiguous: {:?}",
        r_filter.diagnostics
    );
    assert!(r_filter.tables["review"].is_empty());
}

#[test]
fn currency_disagreement_on_monetary_read_field_stays_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    // Recipe reads rates.rate (role: amount) but does NOT explicitly project rates.currency.
    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\nL1,SKU_FX,55.00,AUD\n",
        ),
    );
    // Same numeric rate (50.00), different currencies (AUD vs USD).
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_FX,50.00,AUD,au\n\
             R2,SKU_FX,50.00,USD,us\n",
        ),
    );
    let policy = test_policy(dir.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status, "succeeded_with_unresolved");
    assert_eq!(
        str_val(&report.tables["review"][0]["_status"]),
        Some("ambiguous")
    );
    assert_eq!(report.tables["review"][0]["expected"], Value::Null);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "LOOKUP_AMBIGUOUS")
    );
}

#[test]
fn nullable_read_fields_agree_when_both_null_and_disagree_when_mixed_and_three_way() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L_both_null,SKU_NN,10.00,AUD\n\
             L_mixed_null,SKU_MN,10.00,AUD\n\
             L_three_ok,SKU_3OK,60.00,AUD\n\
             L_three_bad,SKU_3BAD,60.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_NN,\\N,AUD,a\n\
             R2,SKU_NN,\\N,AUD,b\n\
             R3,SKU_MN,\\N,AUD,a\n\
             R4,SKU_MN,50.00,AUD,b\n\
             R5,SKU_3OK,50.00,AUD,a\n\
             R6,SKU_3OK,50.00,AUD,b\n\
             R7,SKU_3OK,50.00,AUD,c\n\
             R8,SKU_3BAD,50.00,AUD,a\n\
             R9,SKU_3BAD,50.00,AUD,b\n\
             R10,SKU_3BAD,55.00,AUD,c\n",
        ),
    );
    let policy = test_policy(dir.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(report.status, "succeeded_with_unresolved");

    let rows = rows_by_id(&report, "review", "line_id");
    assert_eq!(str_val(&rows["L_both_null"]["_status"]), Some("matched"));
    assert_eq!(rows["L_both_null"]["expected"], Value::Null);
    assert!(
        str_val(&rows["L_both_null"]["_reason"])
            .unwrap()
            .contains("2 agreeing candidates")
    );

    assert_eq!(str_val(&rows["L_mixed_null"]["_status"]), Some("ambiguous"));
    assert_eq!(rows["L_mixed_null"]["expected"], Value::Null);

    assert_eq!(str_val(&rows["L_three_ok"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L_three_ok"]["expected"]), Some("50.00"));
    assert!(
        str_val(&rows["L_three_ok"]["_reason"])
            .unwrap()
            .contains("3 agreeing candidates")
    );
    let three_ok_cands: Vec<_> = report
        .candidate_evidence
        .iter()
        .filter(|c| c["anchor"]["location"] == "record:4")
        .collect();
    assert_eq!(three_ok_cands.len(), 3);
    assert!(
        three_ok_cands
            .iter()
            .all(|c| c["candidate_count"] == 3 && c["agreed"] == true)
    );

    assert_eq!(str_val(&rows["L_three_bad"]["_status"]), Some("ambiguous"));
    let three_bad_cands: Vec<_> = report
        .candidate_evidence
        .iter()
        .filter(|c| c["anchor"]["location"] == "record:5")
        .collect();
    assert_eq!(three_bad_cands.len(), 3);
    assert!(
        three_bad_cands
            .iter()
            .all(|c| c["status"] == "ambiguous" && c["selected"] == false)
    );
}

// ---------------------------------------------------------------------------
// Slice 3: Validity intervals, range keys, strict cardinality, and one_to_one.

#[test]
fn overlapping_validity_and_range_keys_resolve_only_when_read_fields_agree() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "overlap-validity-and-range",
        "sources": [
            {
                "id": "invoice",
                "projection": {
                    "fields": {
                        "line_id": {"path": "line_id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "kg": {"path": "kg", "data_type": {"kind": "int64"}},
                        "date": {"path": "date", "data_type": {"kind": "date"}}
                    }
                },
                "identity": ["line_id"],
                "grain": ["line_id"]
            },
            {
                "id": "rates",
                "projection": {
                    "fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "lane": {"path": "lane", "data_type": {"kind": "string"}},
                        "min_kg": {"path": "min_kg", "data_type": {"kind": "int64"}, "nullable": true},
                        "max_kg": {"path": "max_kg", "data_type": {"kind": "int64"}, "nullable": true},
                        "start": {"path": "start", "data_type": {"kind": "date"}},
                        "end": {"path": "end", "data_type": {"kind": "date"}, "nullable": true},
                        "rate": {"path": "rate", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}}
                    }
                },
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {
                "id": "lane_rate",
                "from": "invoice",
                "to": "rates",
                "from_keys": ["lane"],
                "to_keys": ["lane"],
                "cardinality": "many_to_one",
                "validity": {"date": "date", "valid_from": "start", "valid_to": "end"},
                "range_keys": [{"value": "kg", "lower": "min_kg", "upper": "max_kg", "bounds": "inclusive"}]
            }
        ],
        "outputs": [
            {
                "id": "review",
                "anchor": "invoice",
                "columns": [
                    {"name": "line_id", "expr": {"op": "field", "source": "invoice", "field": "line_id"}},
                    {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["lane_rate"]}}
                ]
            }
        ]
    }));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,lane,kg,date\n\
             L_agree,SYD,50,2026-07-01\n\
             L_diff,MEL,50,2026-07-01\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "id,lane,min_kg,max_kg,start,end,rate\n\
             R1,SYD,0,50,2026-01-01,2026-12-31,12.50\n\
             R2,SYD,50,100,2026-06-01,\\N,12.50\n\
             R3,MEL,0,50,2026-01-01,2026-12-31,12.50\n\
             R4,MEL,50,100,2026-06-01,\\N,15.00\n",
        ),
    );
    let policy = test_policy(dir.path());
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    let rows = rows_by_id(&report, "review", "line_id");
    assert_eq!(str_val(&rows["L_agree"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L_agree"]["rate"]), Some("12.50"));
    assert_eq!(str_val(&rows["L_diff"]["_status"]), Some("ambiguous"));
    assert_eq!(rows["L_diff"]["rate"], Value::Null);
}

#[test]
fn strict_lookup_still_fails_and_one_to_one_shared_target_stays_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let mut strict_json = rate_card_recipe(vec![]);
    strict_json["relationships"][0]["strict"] = json!(true);
    let strict_recipe = recipe_from(strict_json);

    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\nL1,SKU_DUP,55.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_DUP,50.00,AUD,a\n\
             R2,SKU_DUP,50.00,AUD,b\n",
        ),
    );
    let policy = test_policy(dir.path());
    let strict_report = ExecutionContext::default().run(
        &strict_recipe,
        &bindings,
        &policy,
        &AtomicBool::new(false),
    );
    assert_eq!(strict_report.status, "failed");
    assert!(
        strict_report
            .diagnostics
            .iter()
            .any(|d| d.code == "CARDINALITY_VIOLATION")
    );

    // one_to_one where two distinct anchor lines share one target record stays ambiguous.
    let mut o2o_json = rate_card_recipe(vec![]);
    o2o_json["relationships"][0]["cardinality"] = json!("one_to_one");
    let o2o_recipe = recipe_from(o2o_json);
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L1,SKU_ONE,55.00,AUD\n\
             L2,SKU_ONE,55.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\nR1,SKU_ONE,50.00,AUD,a\n",
        ),
    );
    let o2o_report =
        ExecutionContext::default().run(&o2o_recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(o2o_report.status, "succeeded_with_unresolved");
    for row in &o2o_report.tables["review"] {
        assert_eq!(str_val(&row["_status"]), Some("ambiguous"));
        assert_eq!(row["expected"], Value::Null);
    }
}

// ---------------------------------------------------------------------------
// Slice 4: Multi-hop bridges (dotted from_keys and multi-hop Expr::Field).

#[test]
fn multi_hop_bridges_resolve_agreeing_duplicates_and_keep_disagreeing_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(json!({
        "format_version": "0.1",
        "name": "bridge-agreeing-candidates",
        "sources": [
            {
                "id": "lines",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "city": {"path": "city", "data_type": {"kind": "string"}}
                }},
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "cities",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "city": {"path": "city", "data_type": {"kind": "string"}},
                    "sku": {"path": "sku", "data_type": {"kind": "string"}},
                    "note": {"path": "note", "data_type": {"kind": "string"}}
                }},
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "products",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "sku": {"path": "sku", "data_type": {"kind": "string"}},
                    "class": {"path": "class", "data_type": {"kind": "string"}}
                }},
                "identity": ["id"],
                "grain": ["id"]
            },
            {
                "id": "rates",
                "projection": {"fields": {
                    "id": {"path": "id", "data_type": {"kind": "string"}},
                    "class": {"path": "class", "data_type": {"kind": "string"}},
                    "rate": {"path": "rate", "data_type": {"kind": "decimal", "precision": 18, "scale": 2}}
                }},
                "identity": ["id"],
                "grain": ["id"]
            }
        ],
        "relationships": [
            {"id": "city_map", "from": "lines", "to": "cities", "from_keys": ["city"], "to_keys": ["city"], "cardinality": "many_to_one"},
            {"id": "z_product", "from": "cities", "to": "products", "from_keys": ["sku"], "to_keys": ["sku"], "cardinality": "many_to_one"},
            {"id": "rate", "from": "lines", "to": "rates", "from_keys": ["city_map.z_product.class"], "to_keys": ["class"], "cardinality": "many_to_one"}
        ],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "rate", "expr": {"op": "field", "source": "rates", "field": "rate", "path": ["rate"]}},
                    {"name": "direct_class", "expr": {"op": "field", "source": "products", "field": "class", "path": ["city_map", "z_product"]}}
                ]
            }
        ]
    }));

    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        csv_binding(
            dir.path(),
            "lines",
            "id,city\n\
             L_city_dup,MEL\n\
             L_prod_dup,SYD\n\
             L_city_bad,BNE\n",
        ),
    );
    bindings.insert(
        "cities".into(),
        csv_binding(
            dir.path(),
            "cities",
            "id,city,sku,note\n\
             C1,MEL,S1,dup-a\n\
             C2,MEL,S1,dup-b\n\
             C3,SYD,S2,single\n\
             C4,BNE,S1,conflict-a\n\
             C5,BNE,S3,conflict-b\n",
        ),
    );
    bindings.insert(
        "products".into(),
        csv_binding(
            dir.path(),
            "products",
            "id,sku,class\n\
             P1,S1,A\n\
             P2,S2,B\n\
             P3,S2,B\n\
             P4,S3,C\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "id,class,rate\n\
             R1,A,10.00\n\
             R2,B,20.00\n\
             R3,C,30.00\n",
        ),
    );

    // Verify both held and spilled (target_bytes=0, batch_rows=1) match identically.
    let held_policy = test_policy(dir.path());
    let held =
        ExecutionContext::default().run(&recipe, &bindings, &held_policy, &AtomicBool::new(false));
    assert_eq!(held.status, "succeeded_with_unresolved");

    let rows = rows_by_id(&held, "review", "id");
    // L_city_dup: two cities rows agree on sku=S1 -> resolves through both hops.
    assert_eq!(str_val(&rows["L_city_dup"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L_city_dup"]["rate"]), Some("10.00"));
    assert_eq!(str_val(&rows["L_city_dup"]["direct_class"]), Some("A"));
    assert!(
        str_val(&rows["L_city_dup"]["_reason"])
            .unwrap()
            .contains("city_map matched: 2 agreeing candidates")
    );
    let mel_cands: Vec<_> = held
        .candidate_evidence
        .iter()
        .filter(|c| c["relationship"] == "city_map" && c["anchor"]["location"] == "record:2")
        .collect();
    assert_eq!(mel_cands.len(), 2);
    assert!(mel_cands.iter().all(|c| c["agreed"] == true));

    // L_prod_dup: two products rows agree on class=B -> resolves.
    assert_eq!(str_val(&rows["L_prod_dup"]["_status"]), Some("matched"));
    assert_eq!(str_val(&rows["L_prod_dup"]["rate"]), Some("20.00"));
    assert_eq!(str_val(&rows["L_prod_dup"]["direct_class"]), Some("B"));
    assert!(
        str_val(&rows["L_prod_dup"]["_reason"])
            .unwrap()
            .contains("z_product matched: 2 agreeing candidates")
    );
    let prod_cands: Vec<_> = held
        .candidate_evidence
        .iter()
        .filter(|c| c["relationship"] == "z_product" && c["anchor"]["location"] == "record:3")
        .collect();
    assert_eq!(prod_cands.len(), 2);
    assert!(prod_cands.iter().all(|c| c["agreed"] == true));

    // L_city_bad: two cities rows disagree on sku (S1 vs S3) -> ambiguous.
    assert_eq!(str_val(&rows["L_city_bad"]["_status"]), Some("ambiguous"));
    assert_eq!(rows["L_city_bad"]["rate"], Value::Null);
    assert_eq!(rows["L_city_bad"]["direct_class"], Value::Null);

    // Spilled run matches held run byte-for-byte.
    let mut spilled_policy = test_policy(dir.path());
    spilled_policy.limits.target_bytes = 0;
    spilled_policy.limits.batch_rows = 1;
    let spilled = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &spilled_policy,
        &AtomicBool::new(false),
    );
    assert_eq!(spilled.status, held.status);
    assert_eq!(spilled.tables, held.tables);
    assert_eq!(spilled.evidence, held.evidence);
    assert_eq!(spilled.candidate_evidence, held.candidate_evidence);
    assert_eq!(
        serde_json::to_value(&spilled.diagnostics).unwrap(),
        serde_json::to_value(&held.diagnostics).unwrap()
    );
}

// ---------------------------------------------------------------------------
// Slice 5: Spilled targets, SQLite key transfer + snapshot spill, full vs
// problems evidence parity, diagnostic_values opt-in, and bundle round-trip.

#[test]
fn sqlite_target_with_key_transfer_and_spill_matches_local_for_agreeing_and_disagreeing() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("rates.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE rates (row_id TEXT, sku TEXT, rate TEXT, currency TEXT, note TEXT);
         INSERT INTO rates VALUES
           ('R1', 'SKU_AGREE', '50.00', 'AUD', 'dup-1'),
           ('R2', 'SKU_AGREE', '50.00', 'AUD', 'dup-2'),
           ('R3', 'SKU_DIFF',  '50.00', 'AUD', 'tariff-1'),
           ('R4', 'SKU_DIFF',  '65.00', 'AUD', 'tariff-2'),
           ('R5', 'SKU_UNUSED','99.00', 'AUD', 'unused');",
    )
    .unwrap();
    drop(conn);

    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L1,SKU_AGREE,55.00,AUD\n\
             L2,SKU_DIFF,55.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        Binding {
            path: db_path,
            adapter: "sqlite".into(),
            settings: BTreeMap::from([("table".into(), json!("rates"))]),
        },
    );

    let local_policy = test_policy(dir.path());
    let local =
        ExecutionContext::default().run(&recipe, &bindings, &local_policy, &AtomicBool::new(false));

    let mut source_spill_policy = test_policy(dir.path());
    source_spill_policy.placement = Placement::PreferSource;
    source_spill_policy.transfers = Transfers::Keys;
    source_spill_policy.limits.target_bytes = 0;
    source_spill_policy.limits.batch_rows = 1;
    let source_spilled = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &source_spill_policy,
        &AtomicBool::new(false),
    );

    assert_eq!(source_spilled.status, "succeeded_with_unresolved");
    assert_eq!(source_spilled.tables, local.tables);
    assert_eq!(source_spilled.evidence, local.evidence);
    assert_eq!(source_spilled.candidate_evidence, local.candidate_evidence);
    assert_eq!(
        source_spilled.manifest["sources"]["rates"]["spilled"]["store"],
        "source"
    );
}

#[test]
fn full_evidence_diagnostic_values_and_bundle_round_trip_preserve_agreeing_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = recipe_from(rate_card_recipe(vec![]));
    let mut bindings = Bindings::new();
    bindings.insert(
        "invoice".into(),
        csv_binding(
            dir.path(),
            "invoice",
            "line_id,sku,billed,currency\n\
             L1,SKU_DUP,55.00,AUD\n\
             L2,SKU_ONE,40.00,AUD\n",
        ),
    );
    bindings.insert(
        "rates".into(),
        csv_binding(
            dir.path(),
            "rates",
            "row_id,sku,rate,currency,note\n\
             R1,SKU_DUP,50.00,AUD,s1\n\
             R2,SKU_DUP,50.00,AUD,s2\n\
             R3,SKU_ONE,40.00,AUD,s3\n",
        ),
    );

    let mut problems_policy = test_policy(dir.path());
    problems_policy.diagnostic_values = true;
    let problems = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &problems_policy,
        &AtomicBool::new(false),
    );

    let mut full_policy = problems_policy.clone();
    full_policy.evidence = Evidence::Full;
    let full =
        ExecutionContext::default().run(&recipe, &bindings, &full_policy, &AtomicBool::new(false));

    // Same tables, counts, totals, and diagnostics under both evidence levels.
    assert_eq!(problems.tables, full.tables);
    assert_eq!(problems.manifest["counts"], full.manifest["counts"]);
    assert_eq!(problems.manifest["totals"], full.manifest["totals"]);
    assert_eq!(
        serde_json::to_value(&problems.diagnostics).unwrap(),
        serde_json::to_value(&full.diagnostics).unwrap()
    );
    // Opt-in diagnostic values appear on LOOKUP_DUPLICATE_CANDIDATES.
    let dup = problems
        .diagnostics
        .iter()
        .find(|d| d.code == "LOOKUP_DUPLICATE_CANDIDATES")
        .unwrap();
    assert_eq!(dup.values.as_ref().unwrap()[0], json!({"sku": "SKU_DUP"}));

    // The agreeing-duplicate line's primary and candidate evidence under `problems`
    // match its `full` counterparts identically.
    assert_eq!(problems.evidence.len(), 1);
    assert_eq!(full.evidence.len(), 2);
    assert_eq!(problems.evidence[0], full.evidence[0]);
    let full_l1_cands: Vec<_> = full
        .candidate_evidence
        .iter()
        .filter(|c| c["anchor"]["location"] == "record:2")
        .cloned()
        .collect();
    assert_eq!(problems.candidate_evidence, full_l1_cands);

    // Bundle round-trip preserves rows, evidence, candidate evidence, and diagnostics.
    let bundle_dir = dir.path().join("bundle-out");
    let bundle_report = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &problems_policy,
        &bundle_dir,
        &AtomicBool::new(false),
    );
    assert_eq!(bundle_report.status, "succeeded");
    let read_back = iresiphi::sink::read_bundle(&bundle_dir).unwrap();
    assert_eq!(read_back["review"], problems.tables["review"]);
    let bundle_ev: Vec<Json> = read_back["_evidence"]
        .iter()
        .map(|r| serde_json::from_str(str_val(&r["record_json"]).unwrap()).unwrap())
        .collect();
    let bundle_cands: Vec<Json> = read_back["_candidate_evidence"]
        .iter()
        .map(|r| serde_json::from_str(str_val(&r["record_json"]).unwrap()).unwrap())
        .collect();
    assert_eq!(bundle_ev, problems.evidence);
    assert_eq!(bundle_cands, problems.candidate_evidence);
}
