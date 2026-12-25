//! The fingerprint of each file that a run reads: the SHA-256 of its bytes.
//!
//! One file cannot be hashed by several threads, so hashing a large one takes longer than
//! reading its records does. A thread of its own hashes it while the run already works with
//! the records. Whoever needs the fingerprint before that is done goes on with the file.
use crate::columns::part_of;
use bytes::Bytes;
use ring::digest::{Context, SHA256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;

/// How much of a file a thread hashes before it looks whether it should go on.
const STEP: usize = 1 << 20;

/// A file of up to this size is hashed at once. That takes no longer than starting a thread
/// and waiting for it.
const AT_ONCE: usize = 64 << 10;

/// How many hexadecimal digits a fingerprint has.
pub(crate) const DIGITS: usize = 2 * crate::digest::BYTES;

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The SHA-256 of a file in hexadecimal, which may still have to be found.
#[derive(Clone)]
pub(crate) struct Fingerprint(Arc<File>);

struct File {
    found: OnceLock<Arc<str>>,
    /// None once the fingerprint is found.
    left: Mutex<Option<Left>>,
    /// Whether somebody waits, and so goes on with the file.
    wanted: AtomicBool,
}

/// What is left to hash of a file.
struct Left {
    before: Context,
    bytes: Bytes,
    from: usize,
}

impl File {
    /// Hash what is left, asking `goes_on` before each step.
    fn hash(&self, goes_on: impl Fn() -> bool) {
        loop {
            let mut held = lock(&self.left);
            let Some(left) = held.as_mut().filter(|_| goes_on()) else {
                return;
            };
            let to = left.bytes.len().min(left.from + STEP);
            left.before.update(&left.bytes[left.from..to]);
            left.from = to;
            if to < left.bytes.len() {
                continue;
            }
            let digest = left.before.clone().finish();
            let found = crate::validation::hex(digest.as_ref());
            self.found.set(found.into()).expect("it is found once");
            // Giving back the memory of the file takes time that nobody has to wait for.
            let done = held.take();
            drop(held);
            drop(done);
            return;
        }
    }
}

impl Fingerprint {
    /// One that is known already.
    pub(crate) fn known(found: impl Into<Arc<str>>) -> Self {
        Self(Arc::new(File {
            found: OnceLock::from(found.into()),
            left: Mutex::new(None),
            wanted: AtomicBool::new(false),
        }))
    }

    fn of(bytes: Bytes) -> Self {
        Self(Arc::new(File {
            found: OnceLock::new(),
            left: Mutex::new(Some(Left {
                before: Context::new(&SHA256),
                bytes,
                from: 0,
            })),
            wanted: AtomicBool::new(false),
        }))
    }

    /// The fingerprint, if nobody has to wait for it.
    pub(crate) fn found(&self) -> Option<&Arc<str>> {
        self.0.found.get()
    }

    /// The fingerprint, once the rest of the file is hashed.
    pub(crate) fn get(&self) -> &Arc<str> {
        if self.0.found.get().is_none() {
            self.0.wanted.store(true, Ordering::Relaxed);
            self.0.hash(|| true);
        }
        self.0.found.get().expect("the whole file is hashed")
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Fingerprint")
            .field(&self.0.found.get())
            .finish()
    }
}

/// Threads that hash large files. They end when there is nothing left to hash, and at the
/// latest when this is dropped, which waits for them.
pub(crate) struct Hashing {
    /// How many files are hashed at the same time. With none, each is hashed at once.
    most: usize,
    files: Arc<Files>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Default)]
struct Files {
    waiting: Mutex<Waiting>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Waiting {
    files: VecDeque<Fingerprint>,
    /// Threads that will still look for files.
    threads: usize,
}

impl Files {
    fn hash(&self) {
        loop {
            let mut waiting = lock(&self.waiting);
            let Some(Fingerprint(file)) = waiting.files.pop_front() else {
                waiting.threads -= 1;
                return;
            };
            drop(waiting);
            let stops = || self.stop.load(Ordering::Relaxed);
            file.hash(|| !stops() && !file.wanted.load(Ordering::Relaxed));
        }
    }
}

impl Hashing {
    pub(crate) fn new(most: usize) -> Self {
        Self {
            most,
            files: Arc::default(),
            threads: Mutex::default(),
        }
    }

    /// The fingerprint of a file with these bytes.
    pub(crate) fn add(&self, bytes: Bytes) -> Fingerprint {
        let at_once = self.most == 0 || bytes.len() <= part_of(AT_ONCE);
        let fingerprint = Fingerprint::of(bytes);
        if at_once {
            fingerprint.get();
            return fingerprint;
        }
        let mut waiting = lock(&self.files.waiting);
        waiting.files.push_back(fingerprint.clone());
        if waiting.threads < self.most {
            let files = Arc::clone(&self.files);
            let thread = std::thread::Builder::new().name("iresiphi-hash".into());
            // Without a thread, whoever needs the fingerprint does all of the work.
            if let Ok(thread) = thread.spawn(move || files.hash()) {
                waiting.threads += 1;
                lock(&self.threads).push(thread);
            }
        }
        fingerprint
    }
}

impl Drop for Hashing {
    fn drop(&mut self) {
        self.files.stop.store(true, Ordering::Relaxed);
        let threads = self.threads.get_mut();
        let threads = threads.unwrap_or_else(PoisonError::into_inner);
        for thread in threads.drain(..) {
            // One that panicked left its file to whoever needs the fingerprint.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::sha256_hex;

    /// Files of sizes around those where the hash or a step ends.
    fn files() -> Vec<Bytes> {
        let sizes = [0, 1, 64, STEP - 1, STEP, STEP + 1, 3 * STEP + 77];
        let file = |size: usize| -> Bytes { (0..size).map(|at| (at % 251) as u8).collect() };
        sizes.map(file).into()
    }

    #[test]
    fn a_fingerprint_is_the_hash_of_the_whole_file() {
        for most in [0, 1, 3] {
            let hashing = Hashing::new(most);
            let files = files();
            let found = files.iter().map(|file| hashing.add(file.clone()));
            let found: Vec<Fingerprint> = found.collect();
            for (file, fingerprint) in files.iter().zip(found).rev() {
                assert_eq!(**fingerprint.get(), sha256_hex(file));
                assert_eq!(fingerprint.get().len(), DIGITS);
            }
        }
    }

    #[test]
    fn a_fingerprint_is_there_after_the_threads_stopped() {
        let files = files();
        let hashing = Hashing::new(2);
        let found: Vec<_> = files.iter().map(|file| hashing.add(file.clone())).collect();
        drop(hashing);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    for (file, fingerprint) in files.iter().zip(&found) {
                        assert_eq!(**fingerprint.get(), sha256_hex(file));
                    }
                });
            }
        });
        assert_eq!(&**Fingerprint::known("abc").get(), "abc");
    }
}
