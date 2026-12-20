//! Two relationships that look in the same records by the same keys find what they
//! would each find in a copy of their own, whatever memory the run may use.
//!
//! The run builds one index for both and keeps it between them. Kept memory must not
//! make a later relationship fail, or find anything else, where it would have fitted
//! alone.
use iresiphi::{ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

const LINES: usize = 200;

fn source(id: &str, fields: &[(&str, &str)]) -> Json {
    let fields: BTreeMap<&str, Json> = fields
        .iter()
        .map(|&(name, kind)| {
            let nullable = matches!(name, "end" | "code");
            (
                name,
                json!({"path":name,"data_type":{"kind":kind},"nullable":nullable}),
            )
        })
        .collect();
    json!({"id":id,"identity":["id"],"grain":["id"],"projection":{"fields":fields}})
}

/// Suppliers `a` and `b`, whose lines each look up a dated rate, a name and their
/// charges. With `copies`, `b` looks in copies of those three files.
fn recipe(copies: bool) -> Recipe {
    let mut sources = vec![];
    let mut relationships = vec![];
    let mut outputs = vec![];
    for id in ["a", "b"] {
        let suffix = if copies && id == "b" { "_copy" } else { "" };
        let target = |name: &str| format!("{name}{suffix}");
        if id == "a" || copies {
            sources.push(source(
                &target("rates"),
                &[
                    ("id", "string"),
                    ("code", "string"),
                    ("start", "date"),
                    ("end", "date"),
                    ("rate", "decimal"),
                ],
            ));
            sources.push(source(
                &target("names"),
                &[("id", "string"), ("code", "string"), ("name", "string")],
            ));
            sources.push(source(
                &target("charges"),
                &[("id", "string"), ("line", "string"), ("amount", "decimal")],
            ));
        }
        sources.push(source(
            id,
            &[("id", "string"), ("code", "string"), ("date", "date")],
        ));
        let relation = |name: &str, from: &str, to: &str, cardinality: &str| {
            json!({"id":format!("{id}_{name}"),"from":id,"to":target(name),
                "from_keys":[from],"to_keys":[to],"cardinality":cardinality})
        };
        let mut rates = relation("rates", "code", "code", "many_to_one");
        rates["validity"] = json!({"date":"date","valid_from":"start","valid_to":"end"});
        relationships.push(rates);
        relationships.push(relation("names", "code", "code", "many_to_one"));
        relationships.push(relation("charges", "id", "line", "one_to_many"));
        let field = |source: &str, name: &str, path: Option<String>| json!({"op":"field","source":source,"field":name,"path":path.into_iter().collect::<Vec<_>>()});
        outputs.push(json!({"id":format!("{id}_review"),"anchor":id,"columns":[
            {"name":"id","expr":field(id, "id", None)},
            {"name":"rate","expr":field(&target("rates"), "rate", Some(format!("{id}_rates")))},
            {"name":"name","expr":field(&target("names"), "name", Some(format!("{id}_names")))},
            {"name":"charged","expr":{"op":"aggregate","relationship":format!("{id}_charges"),
                "function":"sum","field":"amount"}},
        ]}));
    }
    let document = json!({"format_version":"0.1","name":"shared targets","sources":sources,
        "relationships":relationships,"features":[],"outputs":outputs});
    Recipe::from_json(&document.to_string()).unwrap()
}

/// Codes with one rate, codes with a long history of them, a line without a code, and
/// lines with no charge or several. Charges and names of nothing else make both indexes
/// large, and the many names of one code reserve room for many pairs: at some limits
/// either fits alone and not both.
fn write(root: &Path) -> Bindings {
    let mut files = BTreeMap::from([
        ("a", String::from("id,code,date\n")),
        ("b", String::from("id,code,date\n")),
        ("rates", String::from("id,code,start,end,rate\n")),
        ("names", String::from("id,code,name\n")),
        ("charges", String::from("id,line,amount\n")),
    ]);
    for i in 0..LINES {
        let code = match i {
            7 => "\\N".into(),
            _ => format!("c{}", i % 40),
        };
        let day = format!("2026-{:02}-{:02}", i % 12 + 1, i % 28 + 1);
        for id in ["a", "b"] {
            *files.get_mut(id).unwrap() += &format!("{id}{i},{code},{day}\n");
            for part in 0..i % 4 {
                *files.get_mut("charges").unwrap() +=
                    &format!("{id}{i}-{part},{id}{i},{part}.25\n");
            }
        }
    }
    for other in 0..5000 {
        *files.get_mut("charges").unwrap() += &format!("other{other},other{other},1.00\n");
        *files.get_mut("names").unwrap() += &format!("other{other},other{other},Other\n");
    }
    for alias in 0..60 {
        *files.get_mut("names").unwrap() += &format!("alias{alias},c1,Alias {alias}\n");
    }
    for code in 0..39 {
        *files.get_mut("names").unwrap() += &format!("n{code},c{code},Name {code}\n");
        let rates = files.get_mut("rates").unwrap();
        if code % 2 == 0 {
            *rates += &format!("r{code},c{code},2026-01-01,\\N,{code}.5\n");
            continue;
        }
        for month in 1..12 {
            for (half, (from, to)) in [("01", "15"), ("15", "01")].iter().enumerate() {
                *rates += &format!(
                    "r{code}-{month}-{half},c{code},2026-{month:02}-{from},2026-{:02}-{to},{month}.{half}\n",
                    month + half
                );
            }
        }
    }
    let mut bindings = Bindings::new();
    for (name, text) in &files {
        for name in [name.to_string(), format!("{name}_copy")] {
            let path = root.join(format!("{name}.csv"));
            std::fs::write(&path, text).unwrap();
            let settings = BTreeMap::new();
            let adapter = Adapter::named("csv").unwrap();
            bindings.insert(
                name,
                Binding {
                    path: path.into(),
                    adapter,
                    settings,
                },
            );
        }
    }
    bindings
}

fn run(recipe: &Recipe, bindings: &Bindings, root: &Path, limits: Limits) -> RunReport {
    let policy = Policy {
        allowed_read_roots: vec![root.to_owned()],
        allowed_output_roots: vec![root.to_owned()],
        limits,
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Evidence::Full,
        spill_directory: None,
        ..Policy::default()
    };
    let bindings = bindings
        .iter()
        .filter(|(id, _)| recipe.sources.iter().any(|source| source.id == **id))
        .map(|(id, binding)| (id.clone(), binding.clone()))
        .collect();
    ExecutionContext::default().run(recipe, &bindings, &policy, &AtomicBool::new(false))
}

fn finished_run(report: &RunReport) -> bool {
    report.status.as_str().starts_with("succeeded")
}

#[test]
fn sharing_an_index_changes_no_result_at_any_memory_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bindings = write(&root);
    let (shared, copied) = (recipe(false), recipe(true));
    let expected = run(&copied, &bindings, &root, Limits::default());
    assert_eq!(
        expected.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        expected.diagnostics
    );
    let (mut failed, mut finished) = (0, 0);
    let mut engine_bytes = 1 << 10;
    while engine_bytes < 2 << 20 {
        let limits = Limits {
            engine_bytes,
            ..Limits::default()
        };
        let alone = run(&copied, &bindings, &root, limits.clone());
        let together = run(&shared, &bindings, &root, limits);
        assert_eq!(
            together.status, alone.status,
            "{engine_bytes}: {:?}",
            together.diagnostics
        );
        if finished_run(&alone) {
            assert_eq!(together.tables, expected.tables, "{engine_bytes}");
            finished += 1;
        } else {
            assert_eq!(together.diagnostics[0].code, "RESOURCE_LIMIT");
            failed += 1;
        }
        engine_bytes += engine_bytes / 2;
    }
    assert!(failed > 2 && finished > 5, "{failed} and {finished} runs");
}

#[test]
fn a_kept_index_gives_way_to_a_relationship_that_fits_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bindings = write(&root);
    let peak = |copies, engine_bytes| {
        let limits = Limits {
            engine_bytes,
            ..Limits::default()
        };
        let report = run(&recipe(copies), &bindings, &root, limits);
        assert!(finished_run(&report), "{:?}", report.diagnostics);
        report.manifest["engine_peak_reservation"]["peak_bytes"]
            .as_u64()
            .unwrap() as usize
    };
    let alone = peak(true, Limits::default().engine_bytes);
    // With room to spare, the charges' index is held while the names are matched.
    assert!(peak(false, Limits::default().engine_bytes) > alone);
    // With room for the names alone, they still go through an index and not the join,
    // which would reserve less.
    assert_eq!(peak(false, alone), alone);
}

#[test]
fn every_relationship_counts_its_pairs_against_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bindings = write(&root);
    let fits = |recipe: &Recipe, candidate_pairs| {
        let limits = Limits {
            candidate_pairs,
            ..Limits::default()
        };
        let report = run(recipe, &bindings, &root, limits);
        if !finished_run(&report) {
            assert_eq!(report.diagnostics[0].code, "RESOURCE_LIMIT");
        }
        finished_run(&report)
    };
    // The least limit under which the run finishes is the number of its pairs.
    let least = |recipe: &Recipe| {
        let (mut low, mut high) = (0, 1 << 16);
        while low < high {
            let middle = (low + high) / 2;
            if fits(recipe, middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    };
    let pairs = least(&recipe(true));
    assert!(pairs > 4 * LINES, "{pairs}");
    assert_eq!(least(&recipe(false)), pairs);
}
