//! Put rows in the order of a word that each has. Rows that follow each other and have the
//! same word stay together, so there are often far fewer to sort. They are split into
//! buckets by their word, and what needs the rows of a bucket sorts them by itself.
use super::super::check;
use super::ranks::{Ranks, words};
use crate::columns::part_of;
use crate::model::Result;
use crate::parallel;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// Rows that follow each other and have the same word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Run {
    pub(super) word: u64,
    pub(super) first: u32,
    pub(super) rows: u32,
}

impl Run {
    pub(super) fn all(self) -> Range<u32> {
        self.first..self.first + self.rows
    }
}

/// Rows whose words one worker makes at a time.
const PART_ROWS: usize = 1 << 16;
/// Runs of a bucket, on average.
const BUCKET_RUNS: usize = 8192;
const MOST_BUCKETS: usize = 1 << 12;
/// Words of a bucket that decide where it ends, on average.
const SAMPLED: usize = 32;

/// The runs of some rows, by bucket. Every word of a bucket is less than those of the next.
pub(super) struct Arranged {
    parts: Vec<Split>,
    /// The least word of every bucket but the first.
    ends: Vec<u64>,
}

/// The runs of rows that follow each other, by bucket and then in row order.
struct Split {
    runs: Vec<Run>,
    /// Where the runs of each bucket start, and where the last ones end.
    starts: Vec<u32>,
}

impl Arranged {
    /// Arrange `rows` rows by the places of `columns`, which fit a word. Rows whose words
    /// differ in no more than the last `apart` bits are in one bucket.
    pub(super) fn new(
        columns: &[Ranks],
        rows: usize,
        apart: u32,
        threads: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let size = part_of(PART_ROWS);
        let mut parts = Vec::with_capacity(rows.div_ceil(size));
        parallel::ordered(
            threads,
            |part: Range<usize>| {
                check(cancel)?;
                Ok(runs(&words(columns, part.clone()), part.start))
            },
            |submit| {
                let mut starts = (0..rows).step_by(size);
                starts.try_for_each(|start| submit(start..rows.min(start + size)))
            },
            |runs| {
                parts.push(runs?);
                Ok(())
            },
        )?;
        let ends = ends(&parts, apart);
        let mut split = Vec::with_capacity(parts.len());
        parallel::ordered(
            if ends.is_empty() { 1 } else { threads },
            |runs| Split::new(runs, &ends),
            |submit| parts.into_iter().try_for_each(submit),
            |part| {
                split.push(part);
                Ok(())
            },
        )?;
        Ok(Self { parts: split, ends })
    }

    pub(super) fn buckets(&self) -> usize {
        self.ends.len() + 1
    }

    /// The runs of bucket `at` by their word, and those with the same in row order.
    pub(super) fn bucket(&self, at: usize) -> Vec<Run> {
        let mut runs = self.unsorted(at);
        runs.sort_unstable();
        runs
    }

    /// The runs of bucket `at` in row order.
    pub(super) fn unsorted(&self, at: usize) -> Vec<Run> {
        let of = |part: &Split| part.starts[at] as usize..part.starts[at + 1] as usize;
        let count = self.parts.iter().map(|part| of(part).len()).sum();
        let mut runs = Vec::with_capacity(count);
        for part in &self.parts {
            runs.extend_from_slice(&part.runs[of(part)]);
        }
        runs
    }
}

/// The runs of rows from `first` on that have these words.
fn runs(words: &[u64], first: usize) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (&word, row) in words.iter().zip(first as u32..) {
        match runs.last_mut() {
            Some(last) if last.word == word => last.rows += 1,
            _ => runs.push(Run {
                word,
                first: row,
                rows: 1,
            }),
        }
    }
    runs
}

/// Where to split runs into buckets of about the same size.
fn ends(parts: &[Vec<Run>], apart: u32) -> Vec<u64> {
    let count: usize = parts.iter().map(Vec::len).sum();
    let buckets = (count / part_of(BUCKET_RUNS)).min(MOST_BUCKETS);
    if buckets < 2 {
        return Vec::new();
    }
    let step = (count / (buckets * SAMPLED)).max(1);
    let mut sampled: Vec<u64> = Vec::with_capacity(count / step + parts.len());
    for part in parts {
        sampled.extend(part.iter().step_by(step).map(|run| run.word));
    }
    sampled.sort_unstable();
    let whole = u64::MAX.checked_shl(apart).unwrap_or(0);
    let end = |bucket: usize| sampled[bucket * sampled.len() / buckets] & whole;
    let mut ends: Vec<u64> = (1..buckets).map(end).collect();
    ends.dedup();
    // Nothing comes before the least word.
    ends.retain(|&end| end > sampled[0] & whole);
    ends
}

impl Split {
    fn new(runs: Vec<Run>, ends: &[u64]) -> Self {
        let mut starts = vec![0; ends.len() + 2];
        if ends.is_empty() {
            starts[1] = runs.len() as u32;
            return Self { runs, starts };
        }
        let bucket = |run: &Run| ends.partition_point(|&end| end <= run.word) as u32;
        let buckets: Vec<u32> = runs.iter().map(bucket).collect();
        for &bucket in &buckets {
            starts[bucket as usize + 1] += 1;
        }
        for at in 1..starts.len() {
            starts[at] += starts[at - 1];
        }
        let mut next = starts.clone();
        let mut split = runs.clone();
        for (run, bucket) in runs.into_iter().zip(buckets) {
            let slot = &mut next[bucket as usize];
            split[*slot as usize] = run;
            *slot += 1;
        }
        Self {
            runs: split,
            starts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ranks::{By, RankedColumns};
    use super::*;
    use crate::columns::{Building, Cell, Vector};
    use std::sync::Arc;

    fn arranged(numbers: &[i64], apart: u32) -> (Arranged, Vec<u64>) {
        let mut building = Building::default();
        for &number in numbers {
            building.push(Cell::Int64(number)).unwrap();
        }
        let values = Vector::of(Arc::new(building.finish()));
        let known = RankedColumns::default();
        let ranks = Ranks::new(&values, numbers.len(), By::Value, &known).unwrap();
        let all = words(std::slice::from_ref(&ranks), 0..numbers.len());
        let cancel = AtomicBool::new(false);
        let arranged = Arranged::new(&[ranks], numbers.len(), apart, 3, &cancel).unwrap();
        (arranged, all)
    }

    #[test]
    fn buckets_have_every_row_once_in_the_order_of_its_word() {
        let rows = 3 * PART_ROWS + 17;
        let numbers: [&dyn Fn(usize) -> i64; 5] = [
            &|row| (row * 7919 % 50_021) as i64,
            &|row| (row / 3 * 31 % 1999) as i64,
            &|row| row as i64,
            &|_| 5,
            &|row| if row % 10 == 0 { row as i64 } else { 77 },
        ];
        for (nth, number) in numbers.into_iter().enumerate() {
            let numbers: Vec<i64> = (0..rows).map(number).collect();
            for apart in [0, 6] {
                let (arranged, words) = arranged(&numbers, apart);
                let mut expected: Vec<(u64, u32)> = words.iter().copied().zip(0..).collect();
                expected.sort_unstable();
                let mut found = Vec::with_capacity(rows);
                let mut last = None;
                for bucket in 0..arranged.buckets() {
                    let runs = arranged.bucket(bucket);
                    let mut unsorted = arranged.unsorted(bucket);
                    assert!(unsorted.is_sorted_by_key(|run| run.first));
                    unsorted.sort_by_key(|run| run.word);
                    assert_eq!(unsorted, runs);
                    let Some(first) = runs.first() else { continue };
                    assert!(last.is_none_or(|last| last < first.word >> apart));
                    last = runs.last().map(|run| run.word >> apart);
                    for run in runs {
                        found.extend(run.all().map(|row| (run.word, row)));
                    }
                }
                assert!(found == expected, "numbers {nth}, apart {apart}");
                assert_eq!(arranged.buckets() > 1, nth != 3, "numbers {nth}");
            }
        }
    }

    #[test]
    fn no_rows_are_one_empty_bucket() {
        let (arranged, _) = arranged(&[], 0);
        assert_eq!(arranged.buckets(), 1);
        assert!(arranged.bucket(0).is_empty());
    }
}
