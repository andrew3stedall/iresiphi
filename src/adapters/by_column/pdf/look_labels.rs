//! Go through the labels of documents for `inspect`, which has no recipe yet: the documents with
//! the labels that a binding says something of, and proposals for the names of others.
use super::super::super::budgets::limit;
use super::super::super::label_settings::{Direction, LabelRule};
use super::super::super::pdf_settings::{DocumentFields, PdfSettings, Sought, labels_of};
use super::area::Area;
use super::documents::{Going, LOOKS, Reads};
use super::grid::Work;
use super::headings::lines;
use super::labels::{Texts, find, has_digit};
use super::look::Look;
use super::values::Reader;
use crate::adapters::contents_pages::{LABELS, Proposals};
use crate::model::{Error, Limits, Result};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// How many words a text can have to be proposed as a label without a colon after it.
const WORDS: usize = 6;

/// What a document has in each column, or why a run refuses the file.
pub(in super::super::super) type DocumentSeen =
    std::result::Result<(usize, Vec<Option<String>>), Error>;

/// The documents of a file, page by page.
pub(in super::super::super) struct DocumentsSeen<'a> {
    settings: &'a PdfSettings,
    fields: DocumentFields,
    file: usize,
    going: Going,
    /// Nothing after what a run refuses is a record.
    is_refused: bool,
    limits: &'a Limits,
    cancel: &'a AtomicBool,
}

impl<'a> DocumentsSeen<'a> {
    pub(in super::super::super) fn new(
        settings: &'a PdfSettings,
        file: usize,
        limits: &'a Limits,
        cancel: &'a AtomicBool,
    ) -> Self {
        let documents = settings.documents.as_ref();
        Self {
            fields: labels_of(documents.expect("the mode reads documents")),
            settings,
            file,
            going: Going::default(),
            is_refused: false,
            limits,
            cancel,
        }
    }

    /// The names of the labels that the binding says something of.
    pub(in super::super::super) fn names(&self) -> impl Iterator<Item = &str> {
        self.fields.labels.iter().map(|label| label.name.as_str())
    }

    /// Add the next page, and give the document that ends before it.
    pub(in super::super::super) fn page(
        &mut self,
        look: &Look<'_>,
    ) -> Result<Option<DocumentSeen>> {
        self.step(|reads, going, limits, cancel| {
            let found = reads.find(look.page, &look.seen, limits, cancel)?;
            reads.page(look.page, found, going)
        })
    }

    /// Give the last document.
    pub(in super::super::super) fn end(&mut self) -> Result<Option<DocumentSeen>> {
        self.step(|reads, going, _, _| reads.end(going))
    }

    fn step(
        &mut self,
        next: impl FnOnce(
            &Reads<'_>,
            &mut Going,
            &Limits,
            &AtomicBool,
        ) -> Result<Option<super::documents::Document>>,
    ) -> Result<Option<DocumentSeen>> {
        if self.is_refused {
            return Ok(None);
        }
        let documents = self.settings.documents.as_ref();
        let reads = Reads {
            settings: documents.expect("the mode reads documents"),
            fields: &self.fields,
            file: self.file,
            field_bboxes: false,
            units: self.settings.units,
        };
        let ended = match next(&reads, &mut self.going, self.limits, self.cancel) {
            Ok(ended) => ended,
            Err(error) if error.code == "INVALID_PDF" => {
                self.is_refused = true;
                return Ok(Some(Err(error)));
            }
            Err(error) => return Err(error),
        };
        Ok(ended.map(|document| {
            let places = self.settings.mode.columns();
            let places = places.map(|(_, place)| Some(reads.place(&document, place)));
            let labels = self.fields.labels.iter().enumerate();
            let labels = labels.map(|(at, sought)| document.value(at, sought).map(str::to_owned));
            Ok((document.first, places.chain(labels).collect()))
        }))
    }
}

impl Look<'_> {
    /// Propose labels of the page: the texts before a colon, and with `has_values` also others that
    /// have a text beside or below them, which can be data themselves. Only with that is it said
    /// what their values are.
    pub(in super::super::super) fn propose(
        &self,
        has_values: bool,
        proposals: &mut Proposals,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let Some(settings) = &self.settings.documents else {
            return Ok(());
        };
        let (seen, units) = (&self.seen, self.settings.units);
        let area = Area::new(&seen.frame, &settings.area, units);
        let texts = Texts::new(lines(&seen.words, |bounds| area.has(bounds)), &seen.words);
        let mut work = Work {
            most: limits.pdf_tokens().saturating_mul(LOOKS),
            done: 0,
            cancel,
        };
        // In the order of the page, so that the first ones are looked for when there are many.
        let mut named = Names::default();
        let mut others = Names::default();
        for (line, runs) in texts.runs.iter().enumerate() {
            for run in runs {
                for own in before_colons(&texts, line, run) {
                    let name = joined(&texts, line, own);
                    let name = name.trim_end_matches([':', '#', ' ']);
                    if !name.is_empty() {
                        limit(name.len() <= limits.field_bytes, "PDF field bytes")?;
                        named.add(name.to_owned());
                    }
                }
                let mut words = run.clone().map(|at| texts.word(line, at));
                let is_name = run.len() <= WORDS
                    && words.all(|word| !has_digit(word) && !word.ends_with(':'))
                    && joined(&texts, line, run.clone())
                        .chars()
                        .any(char::is_alphabetic);
                if has_values && is_name {
                    others.add(joined(&texts, line, run.clone()));
                }
            }
        }
        others.all.retain(|name| !named.known.contains(name));
        if named.all.len() + others.all.len() > LABELS {
            proposals.leave_out();
        }
        let count = named.all.len().min(LABELS);
        let names = named.all.into_iter().chain(others.all).take(LABELS);
        let sought = |direction| {
            move |name: String| Sought {
                rule: LabelRule {
                    direction: Some(direction),
                    ..LabelRule::named(&name)
                },
                name,
                is_text: true,
            }
        };
        let right: Vec<_> = names.map(sought(Direction::Right)).collect();
        // Only what is before a colon surely ends the value of another one.
        let (_, known) = find(&texts, &right[..count], &mut work)?;
        let (labels, _) = find(&texts, &right, &mut work)?;
        let below = right.iter().map(|label| label.name.clone());
        let below: Vec<_> = below.map(sought(Direction::Below)).collect();
        let mut reader = Reader {
            texts: &texts,
            known: &known,
            frame: &seen.frame,
            units,
            longest: limits.field_bytes,
            work: &mut work,
        };
        let mut found = Vec::new();
        for (at, labels) in labels.iter().enumerate() {
            for label in labels.iter().filter(|label| label.is_set_off) {
                let mut value = |sought: &Sought| -> Result<Option<String>> {
                    let got = reader.read(label, sought)?;
                    Ok(got.value.ok().flatten().map(|value| value.text))
                };
                let right_of = value(&right[at])?;
                let is_end = label.rest.is_none();
                let below_of = if is_end { value(&below[at])? } else { None };
                if at < count || right_of.is_some() || below_of.is_some() {
                    let place = (label.bounds[1], label.bounds[0]);
                    found.push((place, &right[at].name, right_of, below_of));
                }
            }
        }
        // In the order of the page.
        found.sort_by_key(|(place, ..)| *place);
        for (_, name, right, below) in found {
            proposals.add(name, has_values.then_some([right, below]));
        }
        Ok(())
    }
}

/// Names, each once and in the order in which they are found.
#[derive(Default)]
struct Names {
    all: Vec<String>,
    known: HashSet<String>,
}

impl Names {
    fn add(&mut self, name: String) {
        if self.known.insert(name.clone()) {
            self.all.push(name);
        }
    }
}

fn joined(texts: &Texts<'_>, line: usize, words: Range<usize>) -> String {
    let words: Vec<_> = words.map(|at| texts.word(line, at)).collect();
    words.join(" ")
}

/// The words before each colon of a text. After a value that has a digit it is known where a
/// label starts, and after another one it is not.
fn before_colons(texts: &Texts<'_>, line: usize, run: &Range<usize>) -> Vec<Range<usize>> {
    let mut all = Vec::new();
    let mut from = Some(run.start);
    for at in run.clone() {
        let word = texts.word(line, at);
        if word.ends_with(':') {
            all.extend(from.map(|from| from..at + 1));
            from = None;
        } else if has_digit(word) {
            from = Some(at + 1);
        }
    }
    all.retain(|own| own.len() <= WORDS);
    all
}
