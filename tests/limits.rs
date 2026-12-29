//! Bounded runs: every default budget and caller override is recorded in the
//! manifest and enforced through the public run seam, admission is one run per
//! context, and tracked reservations are reported apart from measured RSS.
#[path = "support/run_fixture.rs"]
mod run_fixture;
#[path = "support/workbook.rs"]
mod workbook_support;
use iresiphi::{CancellationToken, ExecutionContext, RunPhase, model::*};
use run_fixture::*;
use serde_json::json;
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

const MIB: usize = 1 << 20;

fn go() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn default_profile_is_recorded_in_every_manifest() {
    let limits = Limits::default();
    let expected = serde_json::to_value(&limits).unwrap();
    assert_eq!(limits.file_bytes, limits.input_bytes);
    assert_eq!(limits.retained_bytes, limits.engine_bytes);
    assert_eq!(limits.output_bytes, limits.file_bytes * 2);
    assert_eq!(limits.field_bytes, MIB);
    assert_eq!(limits.batch_rows, 8192);

    let f = fixture();
    let ok = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(
        ok.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        ok.diagnostics
    );
    assert_eq!(ok.manifest["limits"], expected);
    let admission = &ok.manifest["admission"];
    assert_eq!(admission["active_runs_per_context"], 1);
    assert_eq!(admission["partitions"], 2);
    assert_eq!(admission["batch_rows"], 8192);
    assert_eq!(admission["queued_batches_per_producer"], 2);

    // A failed run records the same admission choices it was refused under.
    let mut tiny = f.policy.clone();
    tiny.limits.anchor_rows = 2;
    let failed = ExecutionContext::default().run(&f.recipe, &f.bindings, &tiny, &go());
    assert_failed_without_results(&failed, "failed", "RESOURCE_LIMIT");
    assert_eq!(failed.manifest["limits"]["anchor_rows"], 2);
    assert_eq!(failed.manifest["admission"]["partitions"], 2);
    assert_eq!(failed.manifest["checks"]["data"], "incomplete");
}

#[test]
fn raised_limits_are_admission_choices_recorded_verbatim() {
    let mut f = fixture();
    f.policy.limits.anchor_rows = 250_000;
    f.policy.limits.engine_bytes = 512 * MIB;
    f.policy.limits.candidate_pairs = 2_000_000;
    let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(report.status.as_str(), "succeeded_with_unresolved");
    assert_eq!(
        report.manifest["limits"],
        serde_json::to_value(&f.policy.limits).unwrap()
    );
    assert_eq!(
        report.manifest["engine_peak_reservation"]["limit_bytes"],
        512 * MIB
    );
}

/// One case per budget: the smallest violating override fails the run with
/// RESOURCE_LIMIT, no partial tables, an incomplete manifest and the override recorded.
#[test]
fn each_budget_overflow_fails_the_run_with_resource_limit() {
    let base = fixture();
    let sizes = |name: &str| std::fs::metadata(base.root().join(name)).unwrap().len() as usize;
    let total = sizes("lines.json") + sizes("rates.csv") + sizes("components.csv");
    let cases: Vec<(&str, usize)> = vec![
        ("file_bytes", sizes("lines.json") - 1),
        ("input_bytes", total - 1),
        ("field_bytes", 4),
        ("json_depth", 1),
        ("anchor_rows", 2),
        ("component_rows", 2),
        ("lookup_rows", 1),
        ("candidate_pairs", 3),
        ("retained_bytes", 64),
        ("engine_bytes", 1),
    ];
    for (name, value) in cases {
        let mut policy = base.policy.clone();
        let mut limits = serde_json::to_value(&policy.limits).unwrap();
        limits[name] = json!(value);
        policy.limits = serde_json::from_value(limits).unwrap();
        let report = ExecutionContext::default().run(&base.recipe, &base.bindings, &policy, &go());
        assert_eq!(
            report.status.as_str(),
            "failed",
            "{name}: {:?}",
            report.diagnostics
        );
        assert_eq!(
            report.diagnostics[0].code, "RESOURCE_LIMIT",
            "{name}: {:?}",
            report.diagnostics
        );
        assert!(
            report.tables.is_empty() && report.evidence.is_empty(),
            "{name}"
        );
        assert_eq!(report.manifest["complete"], false, "{name}");
        assert_eq!(report.manifest["checks"]["data"], "incomplete", "{name}");
        assert_eq!(report.manifest["limits"][name], value, "{name}");
    }
}

#[test]
fn candidate_pairs_are_capped_exactly_at_the_budget() {
    // Two qualified rate pairs plus three component pairs.
    let f = fixture();
    let mut policy = f.policy.clone();
    policy.limits.candidate_pairs = 5;
    let ok = ExecutionContext::default().run(&f.recipe, &f.bindings, &policy, &go());
    assert_eq!(
        ok.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        ok.diagnostics
    );
    policy.limits.candidate_pairs = 4;
    let over = ExecutionContext::default().run(&f.recipe, &f.bindings, &policy, &go());
    assert_failed_without_results(&over, "failed", "RESOURCE_LIMIT");
}

fn long_rate_history() -> Fixture {
    let mut f = fixture();
    f.recipe.relationships.retain(|rel| rel.id == "rate");
    f.recipe.outputs[0]
        .columns
        .retain(|col| col.name != "components");
    f.recipe.sources.retain(|source| source.id != "components");
    f.bindings.remove("components");
    let mut rates = String::from(
        "id,code,rate,start,end\n\
         late,A,4.00,2026-03-01,\\N\n\
         early,A,2.00,2026-02-01,2026-03-01\n\
         overlap,A,3.00,2026-02-15,2026-04-01\n\
         narrow,A,5.00,2026-02-18,2026-02-20\n\
         other,B,9.00,2026-03-01,\\N\n",
    );
    for id in 0..32 {
        rates.push_str(&format!("expired{id},A,1.00,2025-01-01,2025-02-01\n"));
    }
    std::fs::write(f.root().join("rates.csv"), rates).unwrap();
    let dates = [
        ("A", "2026-03-01"),
        ("A", "2026-02-01"),
        ("A", "2026-05-01"),
        ("A", "2026-01-01"),
        ("A", "2026-02-18"),
        ("A", "2026-03-01"),
        ("B", "2026-03-01"),
    ];
    let lines: Vec<_> = dates
        .into_iter()
        .chain(std::iter::repeat_n(("Z", "2026-03-01"), 16))
        .enumerate()
        .map(|(i, (code, date))| {
            json!({
                "id": i.to_string(), "code": code, "date": date, "qty": "1", "note": ""
            })
        })
        .collect();
    std::fs::write(
        f.root().join("lines.json"),
        serde_json::to_vec(&lines).unwrap(),
    )
    .unwrap();
    f
}

#[test]
fn date_qualification_preserves_unsorted_rows_and_source_order_evidence() {
    let f = long_rate_history();
    let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let expected: [&[&str]; 7] = [
        &["late", "overlap"],
        &["early"],
        &["late"],
        &[],
        &["early", "overlap", "narrow"],
        &["late", "overlap"],
        &["other"],
    ];
    let rows = &report.tables["review"];
    assert_eq!(rows.len(), 23);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row["id"],
            Value::String {
                value: i.to_string().into()
            }
        );
        let location = format!("/{i}");
        let candidates: Vec<_> = report
            .candidate_evidence
            .iter()
            .filter(|c| c["anchor"]["location"] == location)
            .map(|c| c["original"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            candidates.as_slice(),
            expected.get(i).copied().unwrap_or_default(),
            "{location}"
        );
    }
    let unmatched = &report.evidence[3]["relationships"][0];
    assert_eq!(unmatched["status"], "unmatched");
    assert_eq!(
        unmatched["reason"],
        "rate unmatched: 36 key candidates, none valid on date"
    );
}

#[test]
fn long_rate_history_counts_only_qualified_pairs_against_the_limit() {
    let mut f = long_rate_history();
    let context = ExecutionContext::default();
    f.policy.limits.candidate_pairs = 10;
    let fits = context.run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(
        fits.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        fits.diagnostics
    );
    assert_eq!(fits.candidate_evidence.len(), 10);

    f.policy.limits.candidate_pairs = 9;
    let over = context.run_bundle(&f.recipe, &f.bindings, &f.policy, &f.destination(), &go());
    assert_failed_without_results(&over, "failed", "RESOURCE_LIMIT");
    assert_eq!(
        over.diagnostics[0].subject.as_deref(),
        Some("relationship:rate")
    );
    assert!(!f.destination().exists());
}

#[test]
fn date_and_weight_filters_share_the_qualified_candidate_budget() {
    let mut f = long_rate_history();
    let field = |path: &str| Field {
        path: path.into(),
        data_type: Type::Int64,
        nullable: true,
        header: false,
    };
    f.recipe.sources[0]
        .projection
        .fields
        .insert("weight".into(), field("/weight"));
    for name in ["min_kg", "max_kg"] {
        f.recipe.sources[1]
            .projection
            .fields
            .insert(name.into(), field(name));
    }
    f.recipe.relationships[0].range_keys.push(RangeKey {
        value: "weight".into(),
        lower: "min_kg".into(),
        upper: "max_kg".into(),
        bounds: RangeBounds::HalfOpen,
    });
    let mut rates = String::from(
        "id,code,rate,start,end,min_kg,max_kg\n\
         late,A,4.00,2026-03-01,\\N,3,\\N\n\
         early,A,2.00,2026-02-01,2026-03-01,0,3\n\
         overlap,A,3.00,2026-02-15,2026-04-01,10,20\n\
         narrow,A,5.00,2026-02-18,2026-02-20,3,4\n\
         other,B,9.00,2026-03-01,\\N,\\N,4\n",
    );
    for id in 0..32 {
        rates.push_str(&format!("expired{id},A,1.00,2025-01-01,2025-02-01,0,10\n"));
    }
    std::fs::write(&f.bindings["rates"].path.first(), rates).unwrap();
    let path = &f.bindings["lines"].path.first();
    let mut lines: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let weights = [Some(3), Some(3), None, Some(4), Some(3), Some(2), Some(3)];
    for (line, weight) in lines.iter_mut().zip(weights) {
        line["weight"] = json!(weight);
    }
    std::fs::write(path, serde_json::to_vec(&lines).unwrap()).unwrap();

    let ctx = ExecutionContext::default();
    f.policy.limits.candidate_pairs = 3;
    let held = ctx.run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(
        held.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        held.diagnostics
    );
    let ids: Vec<_> = held
        .candidate_evidence
        .iter()
        .map(|c| c["original"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["late", "narrow", "other"]);
    let null_weight = &held.evidence[2]["relationships"][0];
    assert_eq!(
        null_weight["reason"],
        "rate unmatched: null range key weight"
    );

    f.policy.limits.candidate_pairs = 2;
    let over = ctx.run_bundle(&f.recipe, &f.bindings, &f.policy, &f.destination(), &go());
    assert_failed_without_results(&over, "failed", "RESOURCE_LIMIT");
    assert_eq!(
        over.diagnostics[0].subject.as_deref(),
        Some("relationship:rate")
    );
    assert!(!f.destination().exists());
}

#[test]
fn cancellation_at_date_join_entry_precedes_candidate_limit_failure() {
    let mut f = long_rate_history();
    f.policy.limits.candidate_pairs = 1;

    let stop = CancellationToken::new();
    stop.cancel_at(RunPhase::Join);
    let report = ExecutionContext::default().run_bundle(
        &f.recipe,
        &f.bindings,
        &f.policy,
        &f.destination(),
        &stop,
    );
    assert_failed_without_results(&report, "cancelled", "CANCELLED");
    assert!(!f.destination().exists());
}

#[test]
fn xlsx_decompressed_and_cell_budgets_fail_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sheet.xlsx");
    std::fs::write(
        &path,
        workbook_support::workbook_bytes(
            r#"<c r="B2" t="inlineStr"><is><t>1.00</t></is></c>"#,
            false,
        ),
    )
    .unwrap();
    let recipe = Recipe::from_json(&json!({
        "format_version":"0.1","name":"sheet",
        "sources":[{"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{
            "id":{"path":"id","data_type":{"kind":"string"}},
            "amount":{"path":"amount","data_type":{"kind":"decimal"}}}}}],
        "outputs":[{"id":"out","anchor":"lines","columns":[
            {"name":"amount","expr":{"op":"field","source":"lines","field":"amount","path":[]}}]}]
    }).to_string()).unwrap();
    let bindings = BTreeMap::from([(
        "lines".to_owned(),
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
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    let ok = ExecutionContext::default().run(&recipe, &bindings, &policy, &go());
    assert_eq!(ok.status.as_str(), "succeeded", "{:?}", ok.diagnostics);
    for (name, value) in [("xlsx_bytes", 20usize), ("worksheet_cells", 5)] {
        let mut tight = policy.clone();
        let mut limits = serde_json::to_value(&tight.limits).unwrap();
        limits[name] = json!(value);
        tight.limits = serde_json::from_value(limits).unwrap();
        let report = ExecutionContext::default().run(&recipe, &bindings, &tight, &go());
        assert_failed_without_results(&report, "failed", "RESOURCE_LIMIT");
        assert_eq!(report.manifest["limits"][name], value);
    }
}

/// The first source is not JSON, which reading it would report. The second says it is too
/// large, and that is found before the first is read.
#[test]
fn a_file_that_says_it_is_too_large_fails_before_any_source_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("first.json"), "not JSON").unwrap();
    let sheet = workbook_support::workbook_bytes("", false);
    std::fs::write(root.join("second.xlsx"), &sheet).unwrap();
    let source = |id: &str, path: &str| {
        json!({"id":id,"identity":["id"],"grain":["id"],
            "projection":{"fields":{"id":{"path":path,"data_type":{"kind":"string"}}}}})
    };
    let recipe = Recipe::from_json(
        &json!({"format_version":"0.1","name":"sizes","outputs":[],
            "sources":[source("first", "/id"), source("second", "id")]})
        .to_string(),
    )
    .unwrap();
    let bindings: iresiphi::Bindings = serde_json::from_value(json!({
        "first": {"path": root.join("first.json"), "adapter": "json"},
        "second": {"path": root.join("second.xlsx"), "adapter": "xlsx",
            "settings": {"sheet": "Review", "header_row": 1}},
    }))
    .unwrap();
    for (name, value, code) in [
        ("worksheet_cells", 5, "RESOURCE_LIMIT"),
        ("file_bytes", sheet.len() - 1, "RESOURCE_LIMIT"),
        ("worksheet_cells", 6, "INVALID_JSON"),
    ] {
        let policy: Policy = serde_json::from_value(json!({
            "allowed_read_roots": [root], "allowed_output_roots": [], "limits": {name: value},
        }))
        .unwrap();
        let read = iresiphi::adapters::read_sources(&recipe, &bindings, &policy, &go());
        let error = read.unwrap_err();
        assert_eq!(error.code, code, "{name}: {error:?}");
        let failed = if code == "RESOURCE_LIMIT" {
            "source:second"
        } else {
            "source:first"
        };
        assert_eq!(error.subject.as_deref(), Some(failed), "{name}: {error:?}");
    }
}

/// `/proc` files report a size of zero, so only counting while reading can bound them.
#[test]
#[cfg(target_os = "linux")]
fn unknown_size_input_is_counted_while_reading_and_aborts() {
    let root = std::path::PathBuf::from(format!("/proc/{}", std::process::id()));
    let status = root.join("status");
    let metadata = std::fs::metadata(&status).unwrap();
    assert!(metadata.is_file() && metadata.len() == 0, "size is unknown");
    let actual = std::fs::read(&status).unwrap().len();
    assert!(actual > 256);
    let mut f = fixture();
    f.bindings.get_mut("lines").unwrap().path = status.into();
    f.policy.allowed_read_roots.push(root);
    f.policy.limits.file_bytes = 256;
    let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_failed_without_results(&report, "failed", "RESOURCE_LIMIT");
    assert!(report.diagnostics[0].message.contains("file bytes"));
    // With room to read it, the same source gets past admission and fails for what it holds.
    f.policy.limits.file_bytes = 64 * MIB;
    for (adapter, code) in [
        (Adapter::Json, "INVALID_JSON"),
        (Adapter::Csv, "INVALID_PROJECTION"),
        (Adapter::Parquet, "INVALID_PARQUET"),
    ] {
        f.bindings.get_mut("lines").unwrap().adapter = adapter;
        let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
        assert_failed_without_results(&report, "failed", code);
    }
}

/// Memory results become successful only when their serialized form fits the
/// serialized-output budget, exactly, and the memory they take fits the retained budget.
#[test]
fn memory_results_must_fit_serialized_and_retained_budgets_before_success() {
    let f = fixture();
    let reference = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    let bytes = result_bytes(&reference);
    assert_eq!(reference.manifest["retained_result_bytes"], bytes);
    // Evidence that is kept takes several times its serialized size.
    for (name, bytes) in [("output_bytes", bytes), ("retained_bytes", held_by(&f))] {
        assert!(bytes >= result_bytes(&reference));
        let mut policy = f.policy.clone();
        let mut limits = serde_json::to_value(&policy.limits).unwrap();
        limits[name] = json!(bytes);
        policy.limits = serde_json::from_value(limits.clone()).unwrap();
        let fits = ExecutionContext::default().run(&f.recipe, &f.bindings, &policy, &go());
        assert_eq!(fits.status.as_str(), "succeeded_with_unresolved", "{name}");
        limits[name] = json!(bytes - 1);
        policy.limits = serde_json::from_value(limits).unwrap();
        let over = ExecutionContext::default().run(&f.recipe, &f.bindings, &policy, &go());
        assert_failed_without_results(&over, "failed", "RESOURCE_LIMIT");
        assert_eq!(over.diagnostics[0].phase.as_str(), "delivery", "{name}");
    }
}

/// The least `limits.retained_bytes` that the results of `f` fit.
fn held_by(f: &Fixture) -> usize {
    let (mut low, mut high) = (0, 16 * MIB);
    while low + 1 < high {
        let middle = (low + high) / 2;
        let mut policy = f.policy.clone();
        policy.limits.retained_bytes = middle;
        let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &policy, &go());
        match report.status.as_str().starts_with("succeeded") {
            true => high = middle,
            false => low = middle,
        }
    }
    high
}

/// Many ambiguous lookups stop a run by the memory that their evidence takes, which is
/// many times its serialized size, and not a run that writes it to a bundle.
#[test]
fn evidence_kept_in_memory_counts_at_the_memory_it_takes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    let rows = |header: &str, row: &dyn Fn(usize) -> String| {
        (0..100).fold(header.to_owned(), |text, n| text + &row(n))
    };
    std::fs::write(
        path.join("lines.csv"),
        rows("id,item\n", &|n| format!("{n},A\n")),
    )
    .unwrap();
    let rates = rows("id,item,rate\n", &|n| format!("{n},A,{n}\n"));
    std::fs::write(path.join("rates.csv"), rates).unwrap();
    let source = |id: &str, fields: &[&str]| {
        let fields: BTreeMap<_, _> = fields
            .iter()
            .map(|name| (*name, json!({"path":name,"data_type":{"kind":"string"}})))
            .collect();
        json!({"id":id,"identity":["id"],"grain":["id"],"projection":{"fields":fields}})
    };
    let recipe = json!({"format_version":"0.1","name":"ambiguous",
        "sources":[source("lines", &["id","item"]), source("rates", &["id","item","rate"])],
        "relationships":[{"id":"rate","from":"lines","to":"rates","from_keys":["item"],"to_keys":["item"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"out","anchor":"lines","columns":[
            {"name":"rate","expr":{"op":"field","source":"rates","field":"rate","path":["rate"]}}]}]});
    let recipe = Recipe::from_json(&recipe.to_string()).unwrap();
    let bindings: Bindings = ["lines", "rates"]
        .map(|id| {
            let binding = Binding {
                path: path.join(format!("{id}.csv")).into(),
                adapter: Adapter::Csv,
                settings: BTreeMap::new(),
            };
            (id.to_owned(), binding)
        })
        .into();
    let mut policy = Policy {
        allowed_read_roots: vec![path.clone()],
        allowed_output_roots: vec![path.clone()],
        ..Policy::default()
    };
    let context = ExecutionContext::default();
    let kept = context.run(&recipe, &bindings, &policy, &go());
    assert_eq!(kept.status.as_str(), "succeeded_with_unresolved");
    let serialized = result_bytes(&kept);
    policy.limits.retained_bytes = serialized * 3;
    let failed = context.run(&recipe, &bindings, &policy, &go());
    assert_failed_without_results(&failed, "failed", "RESOURCE_LIMIT");
    let message = &failed.diagnostics[0].message;
    assert!(message.contains("limits.retained_bytes"), "{message}");
    let bundle = context.run_bundle(&recipe, &bindings, &policy, &path.join("out"), &go());
    assert_eq!(
        bundle.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        bundle.diagnostics
    );
}

/// The engine pool is a hard, non-spilling reservation budget; the manifest
/// separates its tracked peak from measured process RSS.
#[test]
fn engine_reservations_are_tracked_separately_from_measured_rss() {
    let f = fixture();
    let report = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    let engine = &report.manifest["engine_peak_reservation"];
    assert_eq!(engine["limit_bytes"], f.policy.limits.engine_bytes);
    assert!(engine["peak_bytes"].as_u64().unwrap() > 0, "{engine}");
    let rss = &report.manifest["peak_rss"];
    match rss.get("bytes") {
        Some(bytes) => {
            assert!(bytes.as_u64().unwrap() > 0);
            #[cfg(not(windows))]
            assert_eq!(rss["source"], "/proc/self/status VmHWM");
            #[cfg(windows)]
            assert_eq!(rss["source"], "GetProcessMemoryInfo PeakWorkingSetSize");
        }
        None => assert_eq!(rss["status"], "unknown"),
    }

    let mut tight = f.policy.clone();
    tight.limits.engine_bytes = 64;
    let failed = ExecutionContext::default().run(&f.recipe, &f.bindings, &tight, &go());
    assert_failed_without_results(&failed, "failed", "RESOURCE_LIMIT");
    assert_eq!(
        failed.manifest["engine_peak_reservation"]["limit_bytes"],
        64
    );
}

/// A second run on the same context is refused while the first is active —
/// including while a bundle is still being written — and admitted afterwards.
#[test]
fn one_active_run_per_context_returns_run_busy() {
    let f = fixture();
    let context = ExecutionContext::default();
    let seen = std::sync::Mutex::new(Vec::new());
    let probe = hook(|phase, _| {
        if matches!(phase, RunPhase::Parse | RunPhase::Join | RunPhase::Write) {
            let nested = context.run(&f.recipe, &f.bindings, &f.policy, &go());
            assert_eq!(nested.diagnostics[0].phase.as_str(), "admission");
            assert_eq!(nested.manifest["complete"], false);
            seen.lock()
                .unwrap()
                .push((phase, nested.status, nested.diagnostics[0].code.clone()));
        }
    });
    let report = context.run_bundle(&f.recipe, &f.bindings, &f.policy, &f.destination(), &probe);
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let seen = seen.into_inner().unwrap();
    assert!(seen.iter().any(|(p, ..)| *p == RunPhase::Parse));
    assert!(seen.iter().any(|(p, ..)| *p == RunPhase::Write));
    assert!(
        seen.iter()
            .all(|(_, status, code)| status.as_str() == "failed" && code == "RUN_BUSY"),
        "{seen:?}"
    );
    // A separate context is independent, and this one is free again afterwards.
    let other = ExecutionContext::default().run(&f.recipe, &f.bindings, &f.policy, &go());
    assert_eq!(other.status.as_str(), "succeeded_with_unresolved");
    let again = context.run(&f.recipe, &f.bindings, &f.policy, &CancellationToken::new());
    assert_eq!(again.status.as_str(), "succeeded_with_unresolved");
}
