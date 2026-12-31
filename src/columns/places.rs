//! Where each record of a table is in its source, worked out from its position.
use super::Formulas;
use crate::fingerprints::{DIGITS, Fingerprint};
use crate::model::{FieldLocation, SourceReference, TextOrigin};
use crate::names::names;
use std::sync::{Arc, OnceLock};

/// What the location of a record says: for each array on the way to it, the text before
/// the record's number there. A document that is one record has none.
#[derive(Debug, Clone, Default)]
pub(crate) struct Steps {
    pub(crate) before: Vec<String>,
    /// The number of the first element of the outermost array.
    pub(crate) first: u64,
    /// Whether the source has numbers below zero, as those that are too large for others.
    pub(crate) is_signed: bool,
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

    pub(crate) fn held_bytes(&self) -> usize {
        size_of_val(&*self.starts) + size_of_val(&*self.numbers)
    }
}

names! {
    /// What the edges of a box on a page count, from the top left of its visible area.
    pub(crate) enum PageUnits {
        /// Hundredths of a point.
        Points = "points",
        /// Millionths of the width or height of the page.
        Normalized = "normalized",
    }
}

impl PageUnits {
    /// How many decimal places an edge has.
    const fn places(self) -> u32 {
        match self {
            Self::Points => 2,
            Self::Normalized => 6,
        }
    }

    /// How many of what an edge counts make a whole point, or a whole side of the page.
    pub(crate) const fn in_one(self) -> i32 {
        10_i32.pow(self.places())
    }

    /// What an edge counts as a number with all its decimal places.
    pub(crate) fn text(self, count: i32) -> String {
        let (one, places) = (self.in_one(), self.places() as usize);
        format!("{}.{:0places$}", count / one, count % one)
    }
}

/// Where on a page a record is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Region {
    /// The number of the page, counted from 1.
    pub(crate) page: u32,
    /// Its left, top, right and bottom edges, none of which is before the page starts.
    pub(crate) edges: [i32; 4],
    pub(crate) units: PageUnits,
}

impl Region {
    /// Of a field that is not read from a page, or that the page does not have.
    pub(crate) const NOWHERE: Self = Self {
        page: 0,
        edges: [0; 4],
        units: PageUnits::Points,
    };

    /// As evidence says it. All text is what the file itself has.
    pub(crate) fn describe(&self) -> FieldLocation {
        FieldLocation {
            page: self.page,
            bbox: [0, 1, 2, 3].map(|edge| self.edge_text(edge)),
            origin: TextOrigin::Native,
            confidence: None,
        }
    }

    /// An edge as a number with all its decimal places.
    pub(crate) fn edge_text(&self, edge: usize) -> String {
        self.units.text(self.edges[edge])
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
    /// Where each record is on its page, or each of its fields when they are apart. Empty when
    /// that is not known or not kept.
    pub(crate) regions: Vec<Region>,
    /// The other places of the few fields that have several, in the order of the records.
    pub(crate) others: Vec<OtherPlace>,
}

/// One more place of a field, whose value goes on there.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OtherPlace {
    /// The position of the record, and of the field in it.
    pub(crate) row: u32,
    pub(crate) field: u32,
    pub(crate) region: Region,
}

impl FilePlaces {
    pub(super) fn held_bytes(&self) -> usize {
        self.nest.held_bytes()
            + self.numbered.held_bytes()
            + size_of_val(&*self.regions)
            + size_of_val(&*self.others)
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
    /// Where each record is on its page, or each of its fields, when that is kept.
    regions: Vec<Region>,
    /// The other places of the fields that have several.
    others: Vec<OtherPlace>,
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
        let all = || parts.iter().flatten().map(|part| part.regions.len());
        let mut regions = Vec::with_capacity(all().sum());
        let mut others = Vec::new();
        let mut rows = 0;
        // The elements of the file that the parts before this one read.
        let (mut current, mut elements) = (None, 0u64);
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
            outermost.for_each(|index| *index += elements as u32);
            let runs = part.numbered.starts.iter().zip(&part.numbered.numbers);
            let first = match part.counts_elements {
                true => steps.first + elements,
                false => 0,
            };
            runs.for_each(|(start, number)| {
                numbered.push(rows + *start as usize, first + number);
            });
            left_out[part.file] += part.left_out;
            regions.extend_from_slice(&part.regions);
            others.extend(part.others.iter().map(|other| OtherPlace {
                row: rows as u32 + other.row,
                ..*other
            }));
            rows += part.rows;
            elements += u64::from(part.elements);
        }
        Self {
            steps,
            files: placed,
            numbers,
            nest,
            numbered,
            left_out,
            regions,
            others,
            rows,
        }
    }

    /// Where record `index` is on its page: one place for all of its fields, or one for each.
    pub(super) fn regions(&self, index: usize) -> &[Region] {
        // Every record has equally many.
        let each = self.regions.len() / self.rows.max(1);
        &self.regions[index * each..][..each]
    }

    /// The other places of the fields of record `index`, each with the position of its field.
    pub(super) fn others(&self, index: usize) -> impl Iterator<Item = (usize, &Region)> {
        let from = (self.others).partition_point(|other| (other.row as usize) < index);
        let own = self.others[from..].iter();
        let own = own.take_while(move |other| other.row as usize == index);
        own.map(|other| (other.field as usize, &other.region))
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
        let before = self.before(group);
        match self.number(index) {
            number if self.steps.is_signed => format!("{in_file}{before}{}", number as i64),
            number => format!("{in_file}{before}{number}"),
        }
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

    pub(super) fn held_bytes(&self) -> usize {
        let files = self.files.iter();
        let formulas = files.filter_map(|(_, file)| file.formulas.as_ref());
        let formulas: usize = formulas.map(|formulas| formulas.held_bytes()).sum();
        let files = self.files.iter();
        let files = files.map(|(_, file)| size_of_val(file) + file.start.location.len());
        let own = self.nest.held_bytes() + self.numbered.held_bytes();
        own + size_of_val(&*self.regions)
            + size_of_val(&*self.others)
            + formulas
            + files.sum::<usize>()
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

    #[test]
    fn a_record_is_numbered_within_its_file() {
        let steps = Steps {
            before: vec!["record:".into()],
            first: 2,
            is_signed: false,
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
        assert_eq!(&*places.reference(1).fingerprint, "f3");
    }

    #[test]
    fn a_nested_record_is_found_through_the_arrays_around_it() {
        let steps = Steps {
            before: vec!["/a/".into(), "/b/".into(), "/c/".into()],
            first: 0,
            is_signed: false,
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
    }

    #[test]
    fn a_record_can_have_a_number_of_its_own() {
        let steps = Steps {
            before: vec!["rowid:".into()],
            first: 1,
            is_signed: false,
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
    }
}
