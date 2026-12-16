//! Work spread over a run's own threads, taken back in order.
//!
//! Every thread is scoped to the call that starts it and joined before that call
//! returns, so no thread outlives its run. Results reach the caller in the order
//! the work was handed out: the first failure the caller sees is the one a
//! single thread would have met first.
use crate::model::{Error, Result};
use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

/// Most worker threads one stage of a run starts. With more, the workloads of
/// `scripts/bench/workloads.py` take more CPU time and on average end no sooner.
const MAX_WORKERS: usize = 6;
/// Jobs handed out and not yet taken back, per worker.
pub(crate) const QUEUED_PER_WORKER: usize = 2;
/// Worker stacks match a main thread's: expressions and JSON are walked
/// recursively.
const STACK_BYTES: usize = 8 << 20;

/// Worker threads a stage uses: the CPUs this process may run on, at most
/// [`MAX_WORKERS`]. One means the stage runs on the caller's thread.
pub(crate) fn workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_WORKERS)
}

/// Spawn a scoped run thread, or `None` when the system refuses one.
pub(crate) fn spawn<'scope, T: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    work: impl FnOnce() -> T + Send + 'scope,
) -> Option<std::thread::ScopedJoinHandle<'scope, T>> {
    std::thread::Builder::new()
        .name("iresiphi-work".into())
        .stack_size(STACK_BYTES)
        .spawn_scoped(scope, work)
        .ok()
}

/// Run `work` on every job `produce` submits, on up to `threads` threads, and
/// give each result to `consume` on the caller's thread in submission order.
/// `produce` also runs on the caller's thread; submitting waits while
/// [`QUEUED_PER_WORKER`] jobs per worker are outstanding.
///
/// The first error of `consume` ends the call. An error of `produce` itself is
/// returned after the results of every job submitted before it were consumed,
/// so an earlier job's error still wins.
pub(crate) fn ordered<J: Send, T: Send>(
    threads: usize,
    work: impl Fn(J) -> T + Sync,
    produce: impl FnOnce(&mut dyn FnMut(J) -> Result<()>) -> Result<()>,
    mut consume: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    if threads < 2 {
        return produce(&mut |job| consume(work(job)));
    }
    type Done<T> = mpsc::SyncSender<std::thread::Result<T>>;
    let (jobs, queue) = mpsc::channel::<(J, Done<T>)>();
    let queue = Mutex::new(queue);
    let stop = AtomicBool::new(false);
    let (work, queue, stop) = (&work, &queue, &stop);
    std::thread::scope(move |scope| {
        // Owned by this closure, so unwinding out of it releases the workers.
        let jobs = jobs;
        let handles: Vec<_> = (0..threads)
            .map_while(|_| {
                spawn(scope, move || {
                    loop {
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok((job, done)) = next else { break };
                        if !stop.load(Ordering::Relaxed) {
                            // A panic travels to the caller with its result.
                            let _ = done.send(catch_unwind(AssertUnwindSafe(|| work(job))));
                        }
                    }
                })
            })
            .collect();
        if handles.is_empty() {
            return produce(&mut |job| consume(work(job)));
        }
        let mut pending = VecDeque::new();
        let mut failed: Option<Error> = None;
        let mut take = |pending: &mut VecDeque<mpsc::Receiver<std::thread::Result<T>>>| {
            let next = pending.pop_front().expect("a job is outstanding");
            match next.recv().expect("a worker answers every job") {
                Ok(result) => consume(result),
                Err(panic) => resume_unwind(panic),
            }
        };
        let produced = produce(&mut |job| {
            let (done, result) = mpsc::sync_channel(1);
            jobs.send((job, done))
                .expect("the queue outlives the workers");
            pending.push_back(result);
            while pending.len() > handles.len() * QUEUED_PER_WORKER {
                if let Err(error) = take(&mut pending) {
                    failed = Some(error.clone());
                    return Err(error);
                }
            }
            Ok(())
        });
        let outcome = match failed {
            Some(error) => Err(error),
            None => loop {
                if pending.is_empty() {
                    break produced;
                }
                if let Err(error) = take(&mut pending) {
                    break Err(error);
                }
            },
        };
        stop.store(true, Ordering::Relaxed);
        drop(jobs);
        // An explicit join waits for the thread itself to end, not only its work.
        for handle in handles {
            if let Err(panic) = handle.join() {
                resume_unwind(panic);
            }
        }
        outcome
    })
}
