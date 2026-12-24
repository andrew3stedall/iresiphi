//! A grouped output that repeats the columns of the output before it is calculated in
//! the same pass. Nothing may show that: every case here runs a recipe twice, once as
//! it is and once with a column of the grouped output written another way round, which
//! gives it a pass of its own.
use iresiphi::{ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, fmt::Write, path::PathBuf, sync::atomic::AtomicBool};

const LINES: usize = 3000;

fn field(source: &str, name: &str) -> Json {
    json!({"op": "field", "source": source, "field": name})
}
fn rate() -> Json {
    json!({"op": "field", "source": "rates", "field": "rate", "path": ["line_rate"]})
}
fn number(value: &str) -> Json {
    json!({"op": "literal", "value": {"kind": "decimal", "value": value}})
}
fn two(op: &str, left: Json, right: Json) -> Json {
    json!({"op": op, "left": left, "right": right})
}
fn divide(left: Json, right: Json) -> Json {
    json!({"op": "divide", "left": left, "right": right, "scale": 2})
}
fn observed(function: &str) -> Json {
    json!({"op": "aggregate", "relationship": "line_parts", "function": function, "field": "amount"})
}

struct Case {
    root: tempfile::TempDir,
    doc: Json,
    bindings: Bindings,
    policy: Policy,
}

/// Lines with a rate and parts, listed by `lines` and grouped by `games` and again by
/// `codes`. Every 700th line has a code without a rate, and every 11th is not eligible.
/// `edit` changes the quantity and the divisor of a line, which are 1.
fn case(edit: impl Fn(usize) -> (u8, u8)) -> Case {
    let root = tempfile::tempdir().unwrap();
    let mut lines = String::from("id,code,amount,quantity,divisor,left_out,note\n");
    let mut parts = String::from("id,line,amount\n");
    for n in 0..LINES {
        let code = if n % 700 == 650 { 99 } else { n % 7 };
        let (quantity, divisor) = edit(n);
        let left_out = if n % 11 == 5 { "yes" } else { "no" };
        let note = "n".repeat(1500);
        writeln!(
            lines,
            "L{n},C{code},{n}.25,{quantity},{divisor},{left_out},{note}"
        )
        .unwrap();
        for part in 0..n % 3 {
            writeln!(parts, "P{n}-{part},L{n},{part}.5").unwrap();
        }
    }
    let rates: String = (0..7).map(|n| format!("C{n},1.{n}\n")).collect();
    let files = [
        ("scores", lines),
        ("parts", parts),
        ("rates", format!("code,rate\n{rates}")),
    ];
    let bindings = files.map(|(id, content)| {
        let path = root.path().join(format!("{id}.csv"));
        std::fs::write(&path, content).unwrap();
        let binding = Binding {
            path: path.into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        };
        (id.to_owned(), binding)
    });
    let source = |id: &str, key: &str, texts: &[&str], decimals: &[&str]| {
        let typed = |names: &[&str], kind: &str| {
            let column = |n: &&str| {
                (
                    n.to_string(),
                    json!({"path": n, "data_type": {"kind": kind}}),
                )
            };
            names.iter().map(column).collect::<Vec<_>>()
        };
        let fields: serde_json::Map<_, _> = typed(texts, "string")
            .into_iter()
            .chain(typed(decimals, "decimal"))
            .collect();
        json!({"id": id, "identity": [key], "grain": [key], "projection": {"fields": fields}})
    };
    let columns = json!([
        {"name": "code", "expr": field("scores", "code")},
        {"name": "value", "expr": two("multiply", field("scores", "amount"), rate())},
        {"name": "parts", "expr": observed("sum")},
        {"name": "double", "expr": two("multiply", field("scores", "amount"), number("2"))},
        {"name": "share", "expr": divide(field("scores", "amount"), field("scores", "divisor"))},
    ]);
    let eligibility = two(
        "equal",
        field("scores", "left_out"),
        json!({"op": "literal", "value": {"kind": "string", "value": "no"}}),
    );
    let grouped = |id: &str| {
        let measure = |name: &str, function: &str, expr: Json| json!({"name": name, "function": function, "expr": expr});
        json!({
            "id": id, "anchor": "scores", "columns": columns, "eligibility": eligibility,
            "group_by": ["code"],
            "aggregates": [
                measure("lines", "count_records", field(id, "code")),
                measure("value", "sum", field(id, "value")),
                measure("parts", "sum", two("add", observed("sum"), observed("max"))),
                measure("per", "max", divide(field(id, "double"), field("scores", "quantity"))),
            ],
        })
    };
    let relationship = |id: &str, to: &str, from: &str, key: &str, cardinality: &str| {
        json!({"id": id, "from": "scores", "to": to, "from_keys": [from], "to_keys": [key],
            "cardinality": cardinality})
    };
    let doc = json!({
        "format_version": "0.1",
        "name": "shared lines",
        "sources": [
            source("scores", "id", &["id", "code", "left_out", "note"],
                &["amount", "quantity", "divisor"]),
            source("parts", "id", &["id", "line"], &["amount"]),
            source("rates", "code", &["code"], &["rate"]),
        ],
        "relationships": [
            relationship("line_rate", "rates", "code", "code", "many_to_one"),
            relationship("line_parts", "parts", "id", "line", "one_to_many"),
        ],
        "outputs": [
            {"id": "lines", "anchor": "scores", "columns": columns, "eligibility": eligibility},
            grouped("games"),
            grouped("codes"),
        ],
    });
    let policy = Policy {
        allowed_read_roots: vec![root.path().into()],
        allowed_output_roots: vec![root.path().into()],
        ..Policy::default()
    };
    Case {
        root,
        doc,
        bindings: bindings.into(),
        policy,
    }
}

fn quiet(_: usize) -> (u8, u8) {
    (1, 1)
}

impl Case {
    /// Run the recipe as it is, and with `games` in a pass of its own.
    fn both<T>(&self, run: impl Fn(&Recipe, PathBuf) -> T) -> [T; 2] {
        let mut apart = self.doc.clone();
        let double = &mut apart["outputs"][1]["columns"][3]["expr"];
        *double = two("multiply", double["right"].clone(), double["left"].clone());
        [("shared", &self.doc), ("apart", &apart)].map(|(name, doc)| {
            let recipe = serde_json::from_value(doc.clone()).unwrap();
            let to = self.root.path().join(name);
            let _ = std::fs::remove_dir_all(&to);
            run(&recipe, to)
        })
    }

    fn bundles(&self) -> [(RunReport, PathBuf); 2] {
        self.both(|recipe, to| {
            let report = ExecutionContext::default().run_bundle(
                recipe,
                &self.bindings,
                &self.policy,
                &to,
                &AtomicBool::new(false),
            );
            (report, to)
        })
    }

    /// Both runs succeed and write the same files. Returns the manifest.
    fn same_files(&self) -> Json {
        let [shared, apart] = self.bundles().map(|(report, to)| {
            let status = report.status.as_str();
            assert!(status.starts_with("succeeded"), "{:?}", report.diagnostics);
            let files: BTreeMap<_, _> = std::fs::read_dir(to)
                .unwrap()
                .map(|file| file.unwrap().path())
                .filter(|path| path.extension().is_some_and(|e| e == "csv"))
                .map(|path| {
                    (
                        path.file_name().unwrap().to_owned(),
                        std::fs::read(path).unwrap(),
                    )
                })
                .collect();
            assert!(files.len() >= 4);
            (files, report.manifest, shown(&report.diagnostics))
        });
        assert!(shared.0 == apart.0, "the files differ");
        assert_eq!(shared.2, apart.2);
        for part in [
            "counts",
            "check_results",
            "totals",
            "evidence",
            "reconciliation",
        ] {
            assert_eq!(shared.1.get(part), apart.1.get(part), "{part}");
        }
        shared.1
    }

    /// Both runs fail, and say the same. Returns what they say.
    fn same_failure(&self) -> Json {
        let [shared, apart] = self.bundles().map(|(report, to)| {
            assert_eq!(report.status.as_str(), "failed");
            assert!(!to.exists());
            shown(&report.diagnostics)
        });
        assert_eq!(shared, apart);
        shared
    }
}

fn shown(diagnostics: &[Error]) -> Json {
    serde_json::to_value(diagnostics).unwrap()
}

#[test]
fn a_shared_pass_writes_the_same_files() {
    let mut case = case(quiet);
    for batch_rows in [7, 640, 4096] {
        // Without room for the targets, a line reads them back from disk.
        for target_bytes in [0, 16 << 20] {
            case.policy.limits.batch_rows = batch_rows;
            case.policy.limits.target_bytes = target_bytes;
            let manifest = case.same_files();
            assert_eq!(manifest["counts"]["games"]["unresolved_rows"], 4);
        }
    }
    case.policy.evidence = Evidence::Full;
    case.same_files();
}

#[test]
fn a_shared_pass_returns_the_same_rows() {
    let case = case(quiet);
    let [shared, apart] = case.both(|recipe, _| {
        let cancel = AtomicBool::new(false);
        ExecutionContext::default().run(recipe, &case.bindings, &case.policy, &cancel)
    });
    assert_eq!(shared.status.as_str(), apart.status.as_str());
    assert_eq!(shared.tables, apart.tables);
    assert_eq!(shared.tables["games"].len(), 8);
    assert_eq!(shared.evidence, apart.evidence);
    assert_eq!(shared.evidence.len(), 12);
    assert_eq!(shared.candidate_evidence, apart.candidate_evidence);
    assert_eq!(shared.detail_evidence, apart.detail_evidence);
}

#[test]
fn a_fault_of_the_grouped_output_is_reported_in_its_turn() {
    for batch_rows in [7, 4096] {
        // Only the measure of `games` divides by the quantity.
        let mut only_grouped = case(|n| (u8::from(n != 1700), 1));
        only_grouped.policy.limits.batch_rows = batch_rows;
        let failure = only_grouped.same_failure().to_string();
        assert!(failure.contains("DIVISION_BY_ZERO"), "{failure}");
        assert!(failure.contains("output:games"), "{failure}");
        assert!(failure.contains("record:1702"), "{failure}");

        // A later fault of `lines` comes first, because its output does.
        let mut both = case(|n| (u8::from(n != 1700), u8::from(n != 2900)));
        both.policy.limits.batch_rows = batch_rows;
        let failure = both.same_failure().to_string();
        assert!(failure.contains("output:lines"), "{failure}");
        assert!(failure.contains("record:2902"), "{failure}");
    }
}

#[test]
fn evidence_that_is_too_much_to_keep_is_made_in_its_turn() {
    let mut case = case(quiet);
    // No code has a rate, so every line is recorded as evidence.
    std::fs::write(case.bindings["rates"].path.first(), "code,rate\nC50,1\n").unwrap();
    let recorded = case.same_files()["counts"]["games"]["unresolved_rows"].clone();
    let eligible = (0..LINES).filter(|n| n % 11 != 5).count();
    assert_eq!(recorded, eligible);
    // The evidence of `games` is about twice this.
    case.policy.limits.retained_bytes = 3 << 20;
    case.same_files();
    case.policy.limits.batch_rows = 7;
    case.same_files();
}

#[test]
fn evidence_over_the_limit_fails_the_same_way() {
    let mut case = case(quiet);
    std::fs::write(case.bindings["rates"].path.first(), "code,rate\nC50,1\n").unwrap();
    let [(report, _), _] = case.bundles();
    let bytes = report.manifest["retained_result_bytes"].as_u64();
    let bytes = usize::try_from(bytes.expect("the size of the results")).unwrap();
    // The rows and evidence of `lines` fit; those of `games` and `codes` do not.
    for part in [2, 3] {
        case.policy.limits.output_bytes = bytes * part / 5;
        for batch_rows in [640, 4096] {
            case.policy.limits.batch_rows = batch_rows;
            let failure = case.same_failure().to_string();
            assert!(failure.contains("RESOURCE_LIMIT"), "{failure}");
        }
    }
}
