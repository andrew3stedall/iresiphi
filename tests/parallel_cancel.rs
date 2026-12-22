#![cfg(unix)]

//! Cancelling a run while sources are read, or while output lines are built,
//! publishes nothing, and no thread the run started outlives it.
//!
//! The run is cancelled at a sweep of delays after it enters the parse phase.
//! Each attempt either stops with `CANCELLED` and leaves no bundle or staging,
//! or commits the same bundle as an uncancelled run. Threads are counted for
//! the whole process, so this binary holds a single test, which then cancels a
//! run while it checks the context of one large group.
#[path = "support/generated.rs"]
mod generated;
use generated::*;
use iresiphi::{Cancellation, ExecutionContext, Policy, Recipe, RunPhase};
use serde_json::json;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Sets its flag `delay` after the run enters the parse phase.
struct Timed {
    flag: AtomicBool,
    delay: Duration,
    parse: Mutex<Option<Instant>>,
}
impl Cancellation for Timed {
    fn flag(&self) -> &AtomicBool {
        &self.flag
    }
    fn entered(&self, phase: RunPhase) {
        if phase == RunPhase::Parse {
            *self.parse.lock().unwrap() = Some(Instant::now());
        }
    }
}

/// Notes when the run's destination last asked for the flag, which it does for every
/// line it records. The groups are reduced after the last line, without asking.
#[derive(Default)]
struct Writes {
    flag: AtomicBool,
    last: Mutex<Option<Instant>>,
}
impl Writes {
    /// How long ago the destination last asked, once it has begun to write.
    fn quiet(&self) -> Option<Duration> {
        self.last.lock().unwrap().map(|at| at.elapsed())
    }
}
impl Cancellation for Writes {
    fn flag(&self) -> &AtomicBool {
        if let Some(at) = self.last.lock().unwrap().as_mut() {
            *at = Instant::now();
        }
        &self.flag
    }
    fn entered(&self, phase: RunPhase) {
        if phase == RunPhase::Write {
            *self.last.lock().unwrap() = Some(Instant::now());
        }
    }
}

/// Wait up to two seconds for the process to return to `baseline` threads.
fn settled(baseline: &std::collections::BTreeSet<String>) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if threads().is_subset(baseline) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn cancelling_during_reads_or_lines_publishes_nothing_and_leaves_no_threads() {
    let mut fixture = generate(&["--lines", "4000"]);
    let mut limits = fixture.policy.limits.clone();
    limits.batch_rows = 128;
    fixture.policy.limits = limits;
    let context = ExecutionContext::default();
    let baseline = threads();
    let reference = context.run_bundle(
        &fixture.recipe,
        &fixture.bindings,
        &fixture.policy,
        &fixture.destination("reference"),
        &AtomicBool::new(false),
    );
    assert_eq!(reference.status.as_str(), "succeeded_with_unresolved");
    let wall = reference.manifest["elapsed_ms"].as_u64().unwrap();
    let expected = bundle_digest(&fixture, &fixture.destination("reference"));
    assert!(settled(&baseline), "threads outlived an uncancelled run");

    let mut cancelled = 0;
    // From the first source read to past the end of the run.
    let delays = [
        0,
        1,
        3,
        10,
        30,
        wall / 8,
        wall / 4,
        wall / 2,
        wall * 3 / 4,
        wall * 2,
    ];
    for (attempt, ms) in delays.into_iter().enumerate() {
        let name = format!("attempt-{attempt}");
        let destination = fixture.destination(&name);
        let control = Timed {
            flag: AtomicBool::new(false),
            delay: Duration::from_millis(ms),
            parse: Mutex::new(None),
        };
        let finished = AtomicBool::new(false);
        let report = std::thread::scope(|scope| {
            scope.spawn(|| {
                while control.parse.lock().unwrap().is_none() {
                    if finished.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::yield_now();
                }
                let at = control.parse.lock().unwrap().unwrap() + control.delay;
                while Instant::now() < at && !finished.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_micros(200));
                }
                control.flag.store(true, Ordering::Release);
            });
            let report = context.run_bundle(
                &fixture.recipe,
                &fixture.bindings,
                &fixture.policy,
                &destination,
                &control,
            );
            finished.store(true, Ordering::Release);
            report
        });
        match report.status.as_str() {
            "cancelled" => {
                cancelled += 1;
                assert_eq!(report.diagnostics[0].code, "CANCELLED", "{ms} ms");
                assert!(report.tables.is_empty() && report.evidence.is_empty());
                assert_eq!(report.manifest["complete"], false, "{ms} ms");
                assert!(!destination.exists(), "{ms} ms: nothing is published");
            }
            "succeeded_with_unresolved" => {
                assert_eq!(
                    bundle_digest(&fixture, &destination),
                    expected,
                    "{ms} ms: a committed bundle matches the uncancelled run"
                );
            }
            status => panic!("{ms} ms: {status}: {:?}", report.diagnostics),
        }
        let staging: Vec<_> = std::fs::read_dir(fixture.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".iresiphi-"))
            .collect();
        assert!(
            staging.is_empty(),
            "{ms} ms: staging left behind: {staging:?}"
        );
        assert!(
            settled(&baseline),
            "{ms} ms: threads outlived the run: {:?}",
            threads().difference(&baseline).collect::<Vec<_>>()
        );
    }
    assert!(
        cancelled >= 3,
        "only {cancelled} of {} attempts were cancelled",
        delays.len()
    );
    cancelling_a_context_check_stops_it(&context);
}

/// One group of 200,000 lines with several measures that check their context. The
/// last measure has two values, so a run that does not stop reports that instead.
fn cancelling_a_context_check_stops_it(context: &ExecutionContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut lines = String::from("id,customer\n");
    for i in 0..200_000 {
        lines.push_str(&format!("L{i},C{}\n", i % 2));
    }
    std::fs::write(root.join("lines.csv"), lines).unwrap();
    std::fs::write(
        root.join("customers.csv"),
        "id,shared,own\nC0,10.5,1\nC1,10.50,2\n",
    )
    .unwrap();
    let source = |id: &str, fields: serde_json::Value| json!({"id":id,"identity":["id"],"grain":["id"],"projection":{"fields":fields}});
    let column =
        |name: &str, kind: &str| json!({"path":name,"data_type":{"kind":kind},"nullable":false});
    let context_of = |name: String, field: &str| {
        json!({"name":name,"function":"max","context":true,
            "expr":{"op":"field","source":"customers","field":field,"path":["customer"]}})
    };
    let mut measures: Vec<_> = (0..3)
        .map(|i| context_of(format!("shared_{i}"), "shared"))
        .collect();
    measures.push(context_of("own".into(), "own"));
    let recipe: Recipe = serde_json::from_value(json!({
        "format_version":"0.1",
        "name":"context",
        "sources":[
            source("lines", json!({"id":column("id","string"),"customer":column("customer","string")})),
            source("customers", json!({"id":column("id","string"),
                "shared":column("shared","decimal"),"own":column("own","decimal")})),
        ],
        "relationships":[{"id":"customer","from":"lines","to":"customers",
            "from_keys":["customer"],"to_keys":["id"],"cardinality":"many_to_one"}],
        "outputs":[{"id":"review","anchor":"lines","columns":[],"group_by":[],"aggregates":measures}],
    }))
    .unwrap();
    let bindings = serde_json::from_value(json!({
        "lines":{"path":root.join("lines.csv"),"adapter":"csv"},
        "customers":{"path":root.join("customers.csv"),"adapter":"csv"},
    }))
    .unwrap();
    let policy = Policy {
        allowed_read_roots: vec![root.into()],
        allowed_output_roots: vec![root.into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    let run = |name: &str, control: &Writes| {
        context.run_bundle(&recipe, &bindings, &policy, &root.join(name), control)
    };

    let whole = Writes::default();
    let report = run("whole", &whole);
    assert_eq!(
        report.diagnostics[0].code, "CONTEXT_NOT_CONSTANT",
        "{:?}",
        report.diagnostics
    );
    let reducing = whole.quiet().unwrap();

    let control = Writes::default();
    let finished = AtomicBool::new(false);
    let report = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                if control.quiet().is_some_and(|quiet| quiet >= reducing / 3) {
                    control.flag.store(true, Ordering::Release);
                    return;
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        let report = run("stopped", &control);
        finished.store(true, Ordering::Release);
        report
    });
    assert_eq!(
        report.status.as_str(),
        "cancelled",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.diagnostics[0].code, "CANCELLED");
    assert!(!root.join("stopped").exists(), "nothing is published");
}
