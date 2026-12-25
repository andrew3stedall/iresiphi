#![cfg(unix)]

//! A bundle run over independent sources uses more than one core.
//!
//! The run's CPU time is compared with its wall time. Process CPU time counts
//! every thread, so this binary holds a single test and nothing else runs
//! beside it.
#[path = "support/generated.rs"]
mod generated;
use generated::*;
use iresiphi::ExecutionContext;
use std::{sync::atomic::AtomicBool, time::Instant};

/// User plus system CPU time of this process, in seconds.
fn cpu_seconds() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    let usage = unsafe { usage.assume_init() };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

#[test]
fn a_bundle_run_keeps_more_than_one_core_busy() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    if cores < 4 {
        eprintln!("skipped: {cores} CPUs available, the check needs 4");
        return;
    }
    let mut fixture = generate(&["--lines", "60000"]);
    let mut limits = fixture.policy.limits.clone();
    limits.batch_rows = 256;
    fixture.policy.limits = limits;
    let started_cpu = cpu_seconds();
    let started = Instant::now();
    let report = ExecutionContext::default().run_bundle(
        &fixture.recipe,
        &fixture.bindings,
        &fixture.policy,
        &fixture.destination("bundle"),
        &AtomicBool::new(false),
    );
    let wall = started.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - started_cpu;
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    let ratio = cpu / wall;
    eprintln!("wall {wall:.3} s, cpu {cpu:.3} s, ratio {ratio:.2}");
    assert!(
        ratio >= 1.3,
        "the run used {ratio:.2} cores on average (cpu {cpu:.3} s over wall {wall:.3} s); \
         independent sources and output batches should run on more than one"
    );
}
