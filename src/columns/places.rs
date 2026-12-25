//! Where each record of a table is in its source, worked out from its position.
use super::Formulas;
use crate::fingerprints::{DIGITS, Fingerprint};
use crate::model::SourceReference;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// What the location of a record says: for each array on the way to it, the text before
/// the record's number there. A document that is one record has none.
#[derive(Debug, Clone, Default)]
pub(crate) struct Steps {
    pub(crate) before: Vec<String>,
    /// The number of the first element of the outermost array.
    pub(crate) first: u64,
}

/// The records of nested arrays: for each innermost array that has any, where it is.
#[derive(Debug, Clone, Default)]
pub(crate) struct Nest {
    /// The position after its last record.
    pub(crate) ends: Vec<u32>,
    /// The position of each array around it in the one around that, the outermost first.
    pub(crate) around: Vec<u32>,
}

impl Nest {
    fn held_bytes(&self) -> usize {
        size_of_val(&*self.ends) + size_of_val(&*self.around)
    }
}

/// The numbers of records that a source numbers itself: runs of records whose numbers follow
/// each other.
#[derive(Debug, Clone, Default)]
pub(crate) struct Numbered {
    /// The position of the first record of each run.
    starts: Vec<u32>,
    /// Its number.
    numbers: Vec<u64>,
}

impl Numbered {
    /// Add the number of the record at `index`, which comes after those that have one.
    #[inline]
    pub(crate) fn push(&mut self, index: usize, number: u64) {
        let follows = self.last().is_some_and(|(start, first)| {
            first.checked_add((index - start) as u64) == Some(number)
        });
        if !follows {
            self.starts.push(index as u32);
            self.numbers.push(number);
        }
    }

    /// The position and the number of the first record of the last run.
    #[inline]
    fn last(&self) -> Option<(usize, u64)> {
        Some((*self.starts.last()? as usize, *self.numbers.last()?))
    }

    /// The numbers of the first and the last of `rows` records.
    pub(crate) fn ends(&self, rows: usize) -> Option<(u64, u64)> {
        let (start, number) = self.last()?;
        Some((self.numbers[0], number + (rows - 1 - start) as u64))
    }

    /// How many runs start at record `index` or before it.
    fn runs_to(&self, index: usize) -> usize {
        self.starts
            .partition_point(|start| *start as usize <= index)
    }

    /// The number of record `index`, which is in run `nth`.
    fn number_in(&self, nth: usize, index: usize) -> u64 {
        self.numbers[nth] + (index - self.starts[nth] as usize) as u64
    }

    /// Where run `nth` starts, if there is one.
    fn start(&self, nth: usize) -> Option<usize> {
        self.starts.get(nth).map(|start| *start as usize)
    }

    fn held_bytes(&self) -> usize {
        size_of_val(&*self.starts) + size_of_val(&*self.numbers)
    }
}

/// The records that one thread read of one file.
#[derive(Debug, Clone, Default)]
pub(crate) struct FilePlaces {
    /// The position of the file among those of the source.
    pub(crate) file: usize,
    pub(crate) rows: usize,
    /// How many elements of the outermost array it read, with records or not.
    pub(crate) elements: u32,
    pub(crate) nest: Nest,
    /// The numbers of its records, when they have some of their own.
    pub(crate) numbered: Numbered,
    /// Whether these count from its first element, and not from the start of the file.
    pub(crate) counts_elements: bool,
    /// How many of its elements the binding says are no records.
    pub(crate) left_out: usize,
}

impl FilePlaces {
    pub(super) fn held_bytes(&self) -> usize {
        self.nest.held_bytes() + self.numbered.held_bytes()
    }
}

/// What the references of all records of a file share. Its location is what every location
/// in the file starts with.
#[derive(Debug, Clone)]
pub(crate) struct FileReference {
    /// As long as the fingerprint is not known, there are zeros in its place.
    start: SourceReference,
    late: Option<Fingerprint>,
    whole: OnceLock<SourceReference>,
    formulas: Option<Arc<Formulas>>,
}

impl FileReference {
    /// What `reference` says, except that the fingerprint may still have to be found.
    pub(crate) fn new(mut reference: SourceReference, fingerprint: &Fingerprint) -> Self {
        let found = fingerprint.found();
        let late = found.is_none().then(|| fingerprint.clone());
        reference.fingerprint = match found {
            Some(found) => Arc::clone(found),
            None => "0".repeat(DIGITS).into(),
        };
        Self {
            start: reference,
            late,
            whole: OnceLock::new(),
            formulas: None,
        }
    }

    /// The same for a workbook with a sheet that has `formulas`.
    pub(crate) fn with_formulas(self, formulas: Option<Arc<Formulas>>) -> Self {
        Self { formulas, ..self }
    }

    /// The reference with the fingerprint of the file, which this may have to wait for.
    fn get(&self) -> &SourceReference {
        let Some(fingerprint) = &self.late else {
            return &self.start;
        };
        self.whole.get_or_init(|| SourceReference {
            fingerprint: Arc::clone(fingerprint.get()),
            ..self.start.clone()
        })
    }
}

impl From<SourceReference> for FileReference {
    fn from(start: SourceReference) -> Self {
        Self {
            start,
            late: None,
            whole: OnceLock::new(),
            formulas: None,
        }
    }
}

/// Where the records of a source are.
#[derive(Debug, Clone)]
pub(crate) struct Places {
    steps: Steps,
    /// Each file with records, and the position of its first.
    files: Vec<(usize, FileReference)>,
    /// The position of each of these files among those of the source.
    numbers: Vec<usize>,
    /// Only when there are arrays in arrays.
    nest: Nest,
    /// Only when the source numbers its records itself.
    numbered: Numbered,
    /// How many elements of each file of the source are no records.
    left_out: Vec<usize>,
    rows: usize,
}

impl Places {
    /// The records of `parts` one after another. `files` has the reference of each file.
    pub(crate) fn new(
        steps: Steps,
        files: Vec<impl Into<FileReference>>,
        parts: Vec<Vec<FilePlaces>>,
    ) -> Self {
        let depth = steps.before.len().saturating_sub(1);
        let files = files.into_iter().map(|file| Some(file.into()));
        let mut files: Vec<Option<FileReference>> = files.collect();
        let (mut placed, mut numbers) = (Vec::new(), Vec::new());
        let nests = || parts.iter().flatten().map(|part| &part.nest);
        let mut nest = Nest {
            ends: Vec::with_capacity(nests().map(|nest| nest.ends.len()).sum()),
            around: Vec::with_capacity(nests().map(|nest| nest.around.len()).sum()),
        };
        let mut numbered = Numbered::default();
        let mut left_out = vec![0; files.len()];
        let mut rows = 0;
        // The elements of the file that the parts before this one read.
        let (mut current, mut elements) = (None, 0);
        for part in parts.into_iter().flatten() {
            if current != Some(part.file) {
                (current, elements) = (Some(part.file), 0);
            }
            if part.rows > 0
                && let Some(reference) = files[part.file].take()
            {
                placed.push((rows, reference));
                numbers.push(part.file);
            }
            let ends = part.nest.ends.iter();
            nest.ends.extend(ends.map(|end| rows as u32 + end));
            let before = nest.around.len();
            nest.around.extend_from_slice(&part.nest.around);
            let outermost = nest.around[before..].iter_mut().step_by(depth.max(1));
            outermost.for_each(|index| *index += elements);
            let runs = part.numbered.starts.iter().zip(&part.numbered.numbers);
            let first = match part.counts_elements {
                true => steps.first + u64::from(elements),
                false => 0,
            };
            runs.for_each(|(start, number)| {
                numbered.push(rows + *start as usize, first + number);
            });
            left_out[part.file] += part.left_out;
            rows += part.rows;
            elements += part.elements;
        }
        Self {
            steps,
            files: placed,
            numbers,
            nest,
            numbered,
            left_out,
            rows,
        }
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    /// The file of record `index`, and the position of its first record.
    fn file_of(&self, index: usize) -> &(usize, FileReference) {
        let after = self.files.partition_point(|(first, _)| *first <= index);
        &self.files[after - 1]
    }

    /// What the references of all records of the file of record `index` share. Its location
    /// is what every location in the file starts with.
    pub(crate) fn file(&self, index: usize) -> &SourceReference {
        self.file_of(index).1.get()
    }

    /// The formulas of the sheet that record `index` is from, if it has any.
    pub(super) fn formulas(&self, index: usize) -> Option<&Formulas> {
        self.file_of(index).1.formulas.as_deref()
    }

    /// The number the source gives record `index`, as that in its innermost array.
    pub(crate) fn number(&self, index: usize) -> u64 {
        if let Some(run) = self.numbered.runs_to(index).checked_sub(1) {
            return self.numbered.number_in(run, index);
        }
        let (first, group) = self.group(index);
        let from = if group.is_none() { self.steps.first } else { 0 };
        from + (index - first) as u64
    }

    /// The position of the first record of the innermost array that record `index` is in,
    /// and which array that is when there are arrays in arrays.
    fn group(&self, index: usize) -> (usize, Option<usize>) {
        if self.nest.ends.is_empty() {
            return (self.file_of(index).0, None);
        }
        let group = self.nest.ends.partition_point(|end| *end as usize <= index);
        let first = group.checked_sub(1).map_or(0, |last| self.nest.ends[last]);
        (first as usize, Some(group))
    }

    /// What the location of every record of the innermost array of record `index` starts
    /// with, after what the file gives.
    fn before(&self, group: Option<usize>) -> String {
        let Some((last, outer)) = self.steps.before.split_last() else {
            return String::new();
        };
        let mut text = String::new();
        if let Some(group) = group {
            let around = &self.nest.around[group * outer.len()..][..outer.len()];
            for (depth, (before, index)) in outer.iter().zip(around).enumerate() {
                let from = if depth == 0 { self.steps.first } else { 0 };
                text += before;
                text += &(from + u64::from(*index)).to_string();
            }
        }
        text + last
    }

    pub(crate) fn reference(&self, index: usize) -> SourceReference {
        SourceReference {
            location: self.location(index),
            ..self.file(index).clone()
        }
    }

    /// The location of record `index`, which does not depend on the fingerprint of its file.
    pub(crate) fn location(&self, index: usize) -> String {
        let (_, file) = self.file_of(index);
        let in_file = &file.start.location;
        if self.steps.before.is_empty() {
            // The document is the record, so the file is all there is to name.
            return in_file.trim_end().to_owned();
        }
        let (_, group) = self.group(index);
        format!("{in_file}{}{}", self.before(group), self.number(index))
    }

    /// Add the records of each file to its entry in `counts`.
    pub(crate) fn count_files(&self, counts: &mut [usize]) {
        for (at, (first, _)) in self.files.iter().enumerate() {
            let next = self.files.get(at + 1);
            let end = next.map_or(self.rows, |(first, _)| *first);
            counts[self.numbers[at]] += end - first;
        }
    }

    /// How many elements of each file the binding says are no records.
    pub(crate) fn left_out(&self) -> &[usize] {
        &self.left_out
    }

    /// The files that the records in `rows` are from, and how many are from each. Where a
    /// fingerprint is not known, zeros that take as much room are in its place.
    pub(super) fn files_in(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = (usize, &SourceReference)> {
        let from = self
            .files
            .partition_point(|(first, _)| *first <= rows.start);
        let files = self.files.iter().enumerate().skip(from.saturating_sub(1));
        files.map_while(move |(at, (first, file))| {
            let end = self.files.get(at + 1).map_or(self.rows, |(next, _)| *next);
            let own = (*first).max(rows.start)..end.min(rows.end);
            (own.start < own.end).then_some((own.len(), &file.start))
        })
    }

    /// Each run of the records in `rows` whose locations differ only in their last number:
    /// its records, how long the text before the number is, and the number of the first.
    pub(super) fn runs(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, usize, Option<u64>)> {
        let mut start = rows.start;
        let mut file = self.files.partition_point(|(first, _)| *first <= start);
        let (_, mut group) = match start < rows.end {
            true => self.group(start),
            false => (0, None),
        };
        let mut own = self.numbered.runs_to(start);
        let texts: usize = self.steps.before.iter().map(String::len).sum();
        std::iter::from_fn(move || {
            if start >= rows.end {
                return None;
            }
            while self
                .files
                .get(file)
                .is_some_and(|(first, _)| *first <= start)
            {
                file += 1;
            }
            let (first, reference) = &self.files[file - 1];
            let in_file = &reference.start.location;
            let next = self.files.get(file).map_or(self.rows, |(first, _)| *first);
            let (before, number, end) = match group {
                _ if self.steps.before.is_empty() => (in_file.trim_end().len(), None, start + 1),
                None if own > 0 => {
                    let number = self.numbered.number_in(own - 1, start);
                    let next = self.numbered.start(own).unwrap_or(self.rows);
                    own += 1;
                    (in_file.len() + texts, Some(number), next)
                }
                None => {
                    let number = self.steps.first + (start - first) as u64;
                    (in_file.len() + texts, Some(number), next)
                }
                Some(at) => {
                    let depth = self.steps.before.len() - 1;
                    let around = &self.nest.around[at * depth..][..depth];
                    let outer = super::sizes::digits(self.steps.first + u64::from(around[0]));
                    let inner = around[1..]
                        .iter()
                        .map(|index| super::sizes::digits((*index).into()));
                    let before = in_file.len() + texts + outer + inner.sum::<usize>();
                    let from = at
                        .checked_sub(1)
                        .map_or(0, |last| self.nest.ends[last] as usize);
                    group = Some(at + 1);
                    (
                        before,
                        Some((start - from) as u64),
                        self.nest.ends[at] as usize,
                    )
                }
            };
            let run = start..end.min(rows.end);
            start = run.end;
            Some((run, before, number))
        })
    }

    /// The texts that every location in a file has between its numbers.
    pub(super) fn step_texts(&self) -> impl Iterator<Item = &str> {
        self.steps.before.iter().map(String::as_str)
    }

    pub(super) fn held_bytes(&self) -> usize {
        let files = self.files.iter();
        let formulas = files.filter_map(|(_, file)| file.formulas.as_ref());
        let formulas: usize = formulas.map(|formulas| formulas.held_bytes()).sum();
        self.nest.held_bytes() + self.numbered.held_bytes() + formulas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(number: usize) -> SourceReference {
        SourceReference {
            source: "s".into(),
            binding: "b".into(),
            fingerprint: format!("f{number}").as_str().into(),
            location: format!("file:{number} "),
        }
    }

    fn locations(places: &Places) -> Vec<String> {
        let all = (0..places.rows()).map(|index| places.reference(index).location);
        all.collect()
    }

    /// The runs of `places` say how long each location is.
    fn lengths(places: &Places) -> Vec<usize> {
        let runs = places
            .runs(0..places.rows())
            .flat_map(|(rows, before, first)| {
                rows.enumerate().map(move |(nth, _)| match first {
                    Some(first) => before + (first + nth as u64).to_string().len(),
                    None => before,
                })
            });
        runs.collect()
    }

    #[test]
    fn a_record_is_numbered_within_its_file() {
        let steps = Steps {
            before: vec!["record:".into()],
            first: 2,
        };
        let part = |file, rows| FilePlaces {
            file,
            rows,
            ..FilePlaces::default()
        };
        let parts = vec![
            vec![part(0, 1), part(1, 0)],
            vec![],
            vec![part(2, 1)],
            vec![part(2, 2)],
        ];
        let places = Places::new(steps, vec![file(1), file(2), file(3)], parts);
        let expected = [
            "file:1 record:2",
            "file:3 record:2",
            "file:3 record:3",
            "file:3 record:4",
        ];
        assert_eq!(locations(&places), expected);
        assert_eq!(lengths(&places), expected.map(str::len));
        assert_eq!(&*places.reference(1).fingerprint, "f3");
    }

    #[test]
    fn a_nested_record_is_found_through_the_arrays_around_it() {
        let steps = Steps {
            before: vec!["/a/".into(), "/b/".into(), "/c/".into()],
            first: 0,
        };
        let part = |file, elements, ends: &[u32], around: &[u32]| FilePlaces {
            file,
            rows: *ends.last().unwrap_or(&0) as usize,
            elements,
            nest: Nest {
                ends: ends.to_vec(),
                around: around.to_vec(),
            },
            ..FilePlaces::default()
        };
        // The second part goes on with the first file, after its three elements.
        let parts = vec![
            vec![part(0, 3, &[2, 3], &[0, 1, 2, 0])],
            vec![part(0, 10, &[1], &[9, 4]), part(1, 1, &[1], &[0, 0])],
        ];
        let places = Places::new(steps, vec![file(1), file(2)], parts);
        let expected = [
            "file:1 /a/0/b/1/c/0",
            "file:1 /a/0/b/1/c/1",
            "file:1 /a/2/b/0/c/0",
            "file:1 /a/12/b/4/c/0",
            "file:2 /a/0/b/0/c/0",
        ];
        assert_eq!(locations(&places), expected);
        assert_eq!(lengths(&places), expected.map(str::len));
    }

    #[test]
    fn a_record_can_have_a_number_of_its_own() {
        let steps = Steps {
            before: vec!["rowid:".into()],
            first: 1,
        };
        let part = |numbers: &[u64]| {
            let mut numbered = Numbered::default();
            let each = numbers.iter().enumerate();
            each.for_each(|(index, number)| numbered.push(index, *number));
            let ends = numbers
                .first()
                .map(|first| (*first, numbers[numbers.len() - 1]));
            assert_eq!(numbered.ends(numbers.len()), ends);
            vec![FilePlaces {
                rows: numbers.len(),
                numbered,
                ..FilePlaces::default()
            }]
        };
        // The second part goes on with the numbers of the first.
        let parts = vec![
            part(&[3, 4, 9]),
            part(&[10, 11, 100]),
            part(&[]),
            part(&[102]),
        ];
        let places = Places::new(
            steps,
            vec![SourceReference {
                location: String::new(),
                ..file(1)
            }],
            parts,
        );
        assert_eq!(places.numbered.starts, [0, 2, 5, 6]);
        let expected = [
            "rowid:3",
            "rowid:4",
            "rowid:9",
            "rowid:10",
            "rowid:11",
            "rowid:100",
            "rowid:102",
        ];
        assert_eq!(locations(&places), expected);
        assert_eq!(lengths(&places), expected.map(str::len));
        for from in 0..expected.len() {
            let runs = places.runs(from..expected.len());
            let numbers = runs.flat_map(|(rows, _, first)| {
                (0..rows.len() as u64).map(move |nth| first.unwrap() + nth)
            });
            let own: Vec<_> = (from..expected.len())
                .map(|index| places.number(index))
                .collect();
            assert_eq!(numbers.collect::<Vec<_>>(), own);
        }
    }

    #[test]
    fn a_document_that_is_one_record_is_named_by_its_file() {
        let part = |file| FilePlaces {
            file,
            rows: 1,
            ..FilePlaces::default()
        };
        let files = vec![file(1), file(2)];
        let places = Places::new(Steps::default(), files, vec![vec![part(0), part(1)]]);
        assert_eq!(locations(&places), ["file:1", "file:2"]);
        assert_eq!(lengths(&places), [6, 6]);
    }
}
