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
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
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

/// Threads that do tasks, each of which can add more. Unlike [`ordered`], nothing waits for
/// work that is not done yet: what needs several results is a task of its own, which the
/// last of them adds.
pub(crate) struct Crew<'env> {
    waiting: Mutex<Waiting<'env>>,
    changed: Condvar,
}

type Task<'env> = Box<dyn FnOnce(&Crew<'env>) + Send + 'env>;

struct Waiting<'env> {
    tasks: VecDeque<Task<'env>>,
    running: usize,
    panicked: Option<Box<dyn std::any::Any + Send>>,
}

/// Do the tasks that `begin` adds, and those they add, on up to `threads` threads.
pub(crate) fn crew<'env>(threads: usize, begin: impl FnOnce(&Crew<'env>)) {
    let crew = Crew {
        waiting: Mutex::new(Waiting {
            tasks: VecDeque::new(),
            running: 0,
            panicked: None,
        }),
        changed: Condvar::new(),
    };
    begin(&crew);
    std::thread::scope(|scope| {
        for _ in 1..threads {
            spawn(scope, || crew.work());
        }
        crew.work();
    });
    let waiting = crew.waiting.into_inner();
    if let Some(panic) = waiting.unwrap_or_else(PoisonError::into_inner).panicked {
        resume_unwind(panic);
    }
}

impl<'env> Crew<'env> {
    fn waiting(&self) -> MutexGuard<'_, Waiting<'env>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add a task to do after those that wait already.
    pub(crate) fn add(&self, task: impl FnOnce(&Crew<'env>) + Send + 'env) {
        self.waiting().tasks.push_back(Box::new(task));
        self.changed.notify_one();
    }

    /// Do `work` on each of `items`, and then `after` with the results in the same order.
    pub(crate) fn each<J: Send + 'env, T: Send + 'env>(
        &self,
        items: Vec<J>,
        work: impl Fn(J) -> T + Send + Sync + 'env,
        after: impl FnOnce(&Crew<'env>, Vec<T>) + Send + 'env,
    ) {
        if items.is_empty() {
            return self.add(|crew| after(crew, Vec::new()));
        }
        let gather = Gather::new(items.len(), after);
        let work = Arc::new(work);
        for (at, item) in items.into_iter().enumerate() {
            let (gather, work) = (Arc::clone(&gather), Arc::clone(&work));
            self.add(move |crew| gather.put(crew, at, work(item)));
        }
    }

    /// [`Self::each`], before the tasks that wait already.
    #[cfg(feature = "pdf")]
    pub(crate) fn each_next<J: Send + 'env, T: Send + 'env>(
        &self,
        items: Vec<J>,
        work: impl Fn(J) -> T + Send + Sync + 'env,
        after: impl FnOnce(&Crew<'env>, Vec<T>) + Send + 'env,
    ) {
        let gather = Gather::new(items.len(), after);
        let work = Arc::new(work);
        let tasks = items.into_iter().enumerate().map(|(at, item)| {
            let (gather, work) = (Arc::clone(&gather), Arc::clone(&work));
            let task = move |crew: &Crew<'env>| gather.put(crew, at, work(item));
            Box::new(task) as Task<'env>
        });
        let tasks: Vec<_> = tasks.collect();
        let mut waiting = self.waiting();
        for task in tasks.into_iter().rev() {
            waiting.tasks.push_front(task);
        }
        drop(waiting);
        self.changed.notify_all();
    }

    /// Do tasks until none is left and none is running that could add one.
    fn work(&self) {
        let mut waiting = self.waiting();
        loop {
            let Some(task) = waiting.tasks.pop_front() else {
                if waiting.running == 0 {
                    return;
                }
                let next = self.changed.wait(waiting);
                waiting = next.unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            waiting.running += 1;
            drop(waiting);
            let done = catch_unwind(AssertUnwindSafe(|| task(self)));
            waiting = self.waiting();
            waiting.running -= 1;
            if let Err(panic) = done {
                waiting.tasks.clear();
                waiting.panicked.get_or_insert(panic);
            }
            if waiting.running == 0 && waiting.tasks.is_empty() {
                self.changed.notify_all();
            }
        }
    }
}

/// The results of several tasks, for work that needs all of them.
pub(crate) struct Gather<'env, T> {
    gathered: Mutex<Gathered<'env, T>>,
}

struct Gathered<'env, T> {
    results: Vec<Option<T>>,
    left: usize,
    after: Option<After<'env, T>>,
}

type After<'env, T> = Box<dyn FnOnce(&Crew<'env>, Vec<T>) + Send + 'env>;

impl<'env, T> Gather<'env, T> {
    /// Do `after` once there are `count` results, at least one.
    pub(crate) fn new(
        count: usize,
        after: impl FnOnce(&Crew<'env>, Vec<T>) + Send + 'env,
    ) -> Arc<Self> {
        Arc::new(Self {
            gathered: Mutex::new(Gathered {
                results: (0..count).map(|_| None).collect(),
                left: count,
                after: Some(Box::new(after)),
            }),
        })
    }

    fn gathered(&self) -> MutexGuard<'_, Gathered<'env, T>> {
        self.gathered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for one more result, which comes after all others, and give its position. Only
    /// for a task that still has to give a result of its own.
    pub(crate) fn one_more(&self) -> usize {
        let mut gathered = self.gathered();
        gathered.results.push(None);
        gathered.left += 1;
        gathered.results.len() - 1
    }

    /// Give result `at`. The thread that gives the last one does the work that needs them.
    pub(crate) fn put(&self, crew: &Crew<'env>, at: usize, result: T) {
        let mut gathered = self.gathered();
        gathered.results[at] = Some(result);
        gathered.left -= 1;
        if gathered.left > 0 {
            return;
        }
        let results = std::mem::take(&mut gathered.results);
        let after = gathered.after.take();
        drop(gathered);
        let results = results.into_iter().map(|one| one.expect("it was given"));
        after.expect("one result is the last")(crew, results.collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crew_does_the_tasks_that_its_tasks_add() {
        for threads in [1, 4] {
            let sums = Mutex::new(Vec::new());
            crew(threads, |crew| {
                for group in 0..5usize {
                    let sums = &sums;
                    crew.each(
                        (0..20).collect(),
                        move |n: usize| n * group,
                        move |crew, products| {
                            assert!(products.is_sorted());
                            let halves = products.chunks(10).map(<[usize]>::to_vec).collect();
                            crew.each(
                                halves,
                                |half: Vec<usize>| half.iter().sum::<usize>(),
                                move |_, parts| {
                                    let sum = parts.iter().sum::<usize>();
                                    sums.lock().unwrap().push((group, sum));
                                },
                            );
                        },
                    );
                }
                crew.each(Vec::<u8>::new(), |n| n, |_, none| assert!(none.is_empty()));
            });
            let mut sums = sums.into_inner().unwrap();
            sums.sort_unstable();
            assert_eq!(sums, [(0, 0), (1, 190), (2, 380), (3, 570), (4, 760)]);
        }
    }

    #[test]
    fn a_task_can_wait_for_more_results_than_it_knew_of() {
        for threads in [1, 4] {
            let all = Mutex::new(Vec::new());
            crew(threads, |crew| {
                let gather = Gather::new(1, |_, numbers: Vec<usize>| {
                    all.lock().unwrap().extend(numbers);
                });
                crew.add(move |crew| {
                    for number in 1..50 {
                        let at = gather.one_more();
                        let gather = Arc::clone(&gather);
                        crew.add(move |crew| gather.put(crew, at, number));
                    }
                    gather.put(crew, 0, 0);
                });
            });
            assert_eq!(all.into_inner().unwrap(), (0..50).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_panic_of_a_task_reaches_the_caller() {
        let failing = || {
            crew(3, |crew| {
                crew.each(vec![1, 2, 3], |n| assert_ne!(n, 2), |_, _| {});
            });
        };
        assert!(catch_unwind(failing).is_err());
    }
}
