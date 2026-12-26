//! Parquet and Arrow files give the same however their columns are shared out, and whether
//! whole arrays are taken over or one record after another is read.
use super::cuts::Files;
use super::*;
use crate::adapters::reader_cases::arrays::{ArraysCase, arrays_case};

impl ArraysCase {
    /// [`compare_files`] for this case: whether it was read.
    fn compare(&self, policy: &Policy, threads: usize) -> Option<bool> {
        let sources = std::slice::from_ref(&self.source);
        let written = (self.adapter, &self.settings);
        let read = compare_files(sources, written, &self.files, policy, threads);
        read.map(|sources| sources == 1)
    }
}

#[test]
fn arrays_are_read_the_same_however_they_are_split() {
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
fn arrays_count_toward_the_limits_however_they_are_split() {
    let mut within = [0; 4];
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
                _ => limits.batch_rows = size / 100,
            }
            let read = case.compare(&policy, 2);
            *within += usize::from(read == Some(true));
        }
    }
    // Each of the limits allowed some of the files.
    assert!(within.iter().all(|count| *count > 10), "{within:?}");
}

#[test]
fn whole_arrays_hold_what_single_records_do() {
    let (mut same, mut longer) = (0, 0);
    for seed in 0..200u64 {
        let (case, _) = arrays_case(seed);
        let written = (case.adapter, case.settings);
        let files: Vec<_> = case.files.iter().map(Vec::as_slice).collect();
        let mut files = Files::new(written, &[case.source], &files);
        let arrays = files.read(1 << 20, 1);
        // The length of a number would be compared with so low a limit.
        files.policy.limits.field_bytes = arrays::LONGEST_NUMBER - 1;
        let records = files.read(1 << 20, 1);
        let is_longer = |error: &String| error.ends_with("columnar field bytes");
        if records.as_ref().is_err_and(is_longer) {
            longer += 1;
            continue;
        }
        assert_eq!(arrays, records, "seed {seed}");
        same += usize::from(arrays.is_ok());
    }
    assert!(
        same > 100,
        "{same} are the same, {longer} have a longer text"
    );
}

#[test]
fn a_wrong_format_is_said_of_the_first_file() {
    let mut found = 0;
    for seed in 0..40u64 {
        let (case, _) = arrays_case(seed);
        let written = |settings| (case.adapter, settings);
        let twice = [case.files[0].as_slice(), case.files[0].as_slice()];
        let sources = [case.source.clone()];
        let wrong = serde_json::json!({"date_format": {"none": "DD/MM/YYYY"}});
        let read = Files::new(written(wrong), &sources, &twice).read(1 << 20, 3);
        let error = read.unwrap_err();
        // Other cases have files that cannot be opened.
        let says = "file 1 of 2: date_format names none, which is not a declared date field";
        found += usize::from(error == format!("INVALID_BINDING: {says}"));
    }
    assert!(found > 30, "{found}");
}
