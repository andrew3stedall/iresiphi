//! Tables of SQLite databases with random columns and records are read by column as SQLite
//! gives them, or given up.
use super::*;
use crate::adapters::reader_cases::databases::database;

fn read_both_ways(
    sources: &[serde_json::Value],
    bytes: Vec<u8>,
    policy: &Policy,
    threads: usize,
) -> Option<usize> {
    let written = (Adapter::Sqlite, &serde_json::json!({}));
    compare_files(sources, written, &[bytes], policy, threads)
}

#[test]
fn tables_are_read_by_column_as_sqlite_gives_them() {
    const THREADS: u64 = 4;
    std::thread::scope(|scope| {
        for first in 0..THREADS {
            scope.spawn(move || {
                let (mut read, mut cases) = (0, 0);
                for seed in (0..400u64).skip(first as usize).step_by(THREADS as usize) {
                    let (sources, bytes, plain) = database(seed);
                    let threads = [1, 3][seed as usize / 16 % 2];
                    let policy = Policy::default();
                    let by_column = read_both_ways(&sources, bytes, &policy, threads);
                    assert!(!plain || by_column == Some(sources.len()), "seed {seed}");
                    cases += usize::from(by_column.is_some());
                    read += usize::from(by_column.is_some_and(|read| read > 0));
                }
                assert!(read * 10 > cases * 7, "{read} of {cases}");
            });
        }
    });
}

#[test]
fn tables_count_toward_the_limits_as_they_do_one_by_one() {
    let mut within = [0; 5];
    for seed in 0..120u64 {
        let (sources, bytes, _) = database(seed);
        for (at, within) in within.iter_mut().enumerate() {
            let size = [100, 1_000, 10_000, 100_000, 1_000_000][seed as usize / 4 % 5];
            let mut policy = Policy::default();
            let limits = &mut policy.limits;
            match at {
                0 => limits.file_bytes = size,
                1 => limits.field_bytes = size / 4,
                2 => limits.lookup_rows = size / 50,
                3 => limits.batch_rows = size / 100,
                _ => limits.input_bytes = size,
            }
            let read = read_both_ways(&sources, bytes.clone(), &policy, 2);
            *within += usize::from(read.is_some_and(|read| read > 0));
        }
    }
    // Each of the limits allowed some of the tables.
    assert!(within.iter().all(|count| *count > 10), "{within:?}");
}
