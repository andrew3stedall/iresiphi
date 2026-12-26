//! Parquet and Arrow files with random columns are read by column as they are record by
//! record, or given up.
use super::*;
use crate::adapters::reader_cases::arrays::{ArraysCase, arrays_case};

impl ArraysCase {
    /// [`compare_files`] for this case: whether it was read by column.
    fn compare(&self, policy: &Policy, threads: usize) -> Option<bool> {
        let sources = std::slice::from_ref(&self.source);
        let written = (self.adapter, &self.settings);
        let read = compare_files(sources, written, &self.files, policy, threads);
        read.map(|sources| sources == 1)
    }
}

#[test]
fn arrays_are_read_by_column_as_they_are_one_by_one() {
    const THREADS: u64 = 4;
    std::thread::scope(|scope| {
        for first in 0..THREADS {
            scope.spawn(move || {
                let (mut read, mut cases) = (0, 0);
                for seed in (0..800u64).skip(first as usize).step_by(THREADS as usize) {
                    let (case, plain) = arrays_case(seed);
                    let threads = [1, 3][seed as usize / 16 % 2];
                    let policy = Policy::default();
                    let by_column = case.compare(&policy, threads);
                    // Some types of a file say another thing without its Arrow schema, and
                    // then neither reader takes it.
                    assert!(!plain || by_column != Some(false), "seed {seed}");
                    cases += usize::from(by_column.is_some());
                    read += usize::from(by_column == Some(true));
                }
                assert!(read * 10 > cases * 7, "{read} of {cases}");
            });
        }
    });
}

#[test]
fn arrays_count_toward_the_limits_as_they_do_one_by_one() {
    let mut within = [0; 5];
    for seed in 0..120u64 {
        let (case, _) = arrays_case(seed);
        for (at, within) in within.iter_mut().enumerate() {
            let size = [100, 1_000, 10_000, 100_000, 1_000_000][seed as usize / 4 % 5];
            let mut policy = Policy::default();
            let limits = &mut policy.limits;
            match at {
                0 => limits.engine_bytes = size,
                1 => limits.field_bytes = size / 4,
                2 => limits.lookup_rows = size / 50,
                3 => limits.batch_rows = size / 100,
                _ => limits.input_bytes = size,
            }
            let read = case.compare(&policy, 2);
            *within += usize::from(read == Some(true));
        }
    }
    // Each of the limits allowed some of the files.
    assert!(within.iter().all(|count| *count > 10), "{within:?}");
}
