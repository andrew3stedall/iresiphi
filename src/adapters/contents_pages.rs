//! Collect what the pages of PDF files are: how large, how turned, and whether each has text
//! that can be read or only images, as a scan has. Also the labels that are proposed. This is always compiled, as the report of
//! every build has the same type.
use super::{
    contents_table::{Note, sample},
    readings::PLACES,
};
use crate::names::names;
use std::collections::{BTreeMap, HashMap};

/// A text of PDF documents that can be a label with a value.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProposedLabel {
    pub name: String,
    /// How many places have it.
    pub found: usize,
    /// The first text to the right of it, and the first below it, where the policy allows
    /// `diagnostic_values`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub below: Option<String>,
}

/// So that the texts of many documents do not give a report of any size.
pub(super) const LABELS: usize = 1000;

/// The labels that were found so far, in the order of their first places.
#[derive(Default)]
pub(super) struct Proposals {
    found: Vec<ProposedLabel>,
    at: HashMap<String, usize>,
    has_more: bool,
}

impl Proposals {
    /// Say that there are more, which are not listed.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn leave_out(&mut self) {
        self.has_more = true;
    }

    /// Add a place of a label, with what is to the right of it and below it if that can be said.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn add(&mut self, name: &str, values: Option<[Option<String>; 2]>) {
        let at = match self.at.get(name) {
            Some(at) => *at,
            None if self.found.len() == LABELS => {
                self.has_more = true;
                return;
            }
            None => {
                self.at.insert(name.to_owned(), self.found.len());
                self.found.push(ProposedLabel {
                    name: name.to_owned(),
                    found: 0,
                    right: None,
                    below: None,
                });
                self.found.len() - 1
            }
        };
        let own = &mut self.found[at];
        own.found += 1;
        let [right, below] = values.unwrap_or_default();
        own.right = own.right.take().or(right.map(|text| sample(&text)));
        own.below = own.below.take().or(below.map(|text| sample(&text)));
    }

    /// What was found, with what to know of it. `has_values` is whether the policy allows data.
    pub(super) fn finish(self, has_values: bool) -> (Vec<ProposedLabel>, Vec<Note>) {
        let mut notes = Vec::new();
        let mut note = |code, message: String, remediation: &str| {
            notes.push(Note {
                code,
                message,
                remediation: remediation.into(),
                places: Vec::new(),
            });
        };
        if !self.found.is_empty() {
            note(
                "LABELS_PROPOSED",
                "labels are texts that can have a value beside or below them, and not all of them do".into(),
                "Name a field as the label to read what is to the right of it. For a value below it, set it to \"below\" in labels of the binding.",
            );
        }
        if !has_values {
            note(
                "ONLY_LABELS_WITH_COLON",
                "only labels with a colon after them are listed, as other texts can be data".into(),
                "To see the others and the values, allow diagnostic_values in the policy.",
            );
        }
        if self.has_more {
            note(
                "LABELS_NOT_LISTED",
                format!(
                    "some labels are not listed: there are more than {LABELS}, or a page has too many texts to look at all"
                ),
                "Look at some of the pages with pages, or at fewer files.",
            );
        }
        (self.found, notes)
    }
}

names! {
    /// What a page shows. Images are only looked for, and not unpacked.
    pub enum PageContent {
        NativeText = "native_text",
        NativeTextAndImages = "native_text_and_images",
        /// As in a scan. No record is read of such a page.
        OnlyImages = "only_images",
        /// The page is blank, or has only lines and shapes.
        Neither = "neither",
    }
}

/// The pages of all files of a PDF source.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PdfPages {
    pub count: usize,
    /// How many pages there are of each kind that there is.
    pub content: BTreeMap<PageContent, usize>,
    /// How many have text that is not to be seen, such as what a scanner recognized. It is not
    /// read.
    pub invisible_text: usize,
    /// The first 10,000 groups of pages in order: those that follow each other and are alike are
    /// one.
    pub groups: Vec<PageGroup>,
}

/// Pages of one file that follow each other and are alike.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PageGroup {
    /// The number of the file in the source, from 1, and of the first and last page in the file.
    pub file: usize,
    pub first: usize,
    pub last: usize,
    /// The size of the visible area as it is read, in points, whatever `units` the binding has.
    pub width_pt: String,
    pub height_pt: String,
    /// By how many degrees the page is turned clockwise to be read.
    pub rotation: u16,
    pub content: PageContent,
    pub invisible_text: bool,
}

impl PageGroup {
    /// Whether `next` starts right after this in the same file, and is alike.
    fn goes_on_with(&self, next: &Self) -> bool {
        let same = Self {
            first: next.first,
            last: next.last,
            ..self.clone()
        };
        same == *next && self.last + 1 == next.first
    }
}

/// So that a small file of many pages that all differ does not give a report of any size.
const GROUPS: usize = 10_000;

/// What has been found of the pages so far.
#[derive(Default)]
pub(super) struct Pages {
    found: PdfPages,
    unread: Places,
    unlisted: Places,
}

/// How many pages something is true of, and where the first are.
#[derive(Default)]
struct Places {
    count: usize,
    first: Vec<String>,
}

impl Places {
    fn add(&mut self, most: usize, place: &dyn Fn() -> String) {
        self.count += 1;
        if self.first.len() < most {
            self.first.push(place());
        }
    }

    fn pages(&self) -> String {
        match self.count {
            1 => "1 page".into(),
            count => format!("{count} pages"),
        }
    }
}

impl Pages {
    /// Add the next page, which is a group of its own so far.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn add(&mut self, page: PageGroup, place: &dyn Fn() -> String) {
        let found = &mut self.found;
        found.count += 1;
        *found.content.entry(page.content).or_default() += 1;
        found.invisible_text += usize::from(page.invisible_text);
        let is_unread = match page.content {
            PageContent::OnlyImages => true,
            PageContent::Neither => page.invisible_text,
            PageContent::NativeText | PageContent::NativeTextAndImages => false,
        };
        if is_unread {
            self.unread.add(PLACES, place);
        }
        if let Some(last) = found.groups.last_mut().filter(|_| self.unlisted.count == 0) {
            if last.goes_on_with(&page) {
                last.last = page.last;
                return;
            }
        }
        match found.groups.len() < GROUPS {
            true => found.groups.push(page),
            false => self.unlisted.add(1, place),
        }
    }

    /// What was found, with what a recipe would miss of it.
    pub(super) fn finish(self) -> (PdfPages, Vec<Note>) {
        let mut notes = Vec::new();
        if self.unread.count > 0 {
            notes.push(Note {
                code: "PAGES_NOT_READ",
                message: format!(
                    "{} without visible text: only images, or text that is not to be seen",
                    self.unread.pages()
                ),
                remediation: "A recipe reads only the visible text that the file itself has. For the text of a scan, use a file in which it was recognized and is shown."
                    .into(),
                places: self.unread.first,
            });
        }
        if self.unlisted.count > 0 {
            notes.push(Note {
                code: "PAGES_NOT_LISTED",
                message: format!(
                    "{} after the first {GROUPS} groups are not listed",
                    self.unlisted.pages()
                ),
                remediation: "The totals are of all pages. To see the others, inspect fewer files at a time or split the file."
                    .into(),
                places: self.unlisted.first,
            });
        }
        (self.found, notes)
    }
}

names! {
    /// A layer in the PDF inspection layout.
    pub enum BoxKind {
        Word = "word",
        Line = "line",
        Block = "block",
        Table = "table",
        Column = "column",
        Cell = "cell",
        Label = "label",
        ProposedLabel = "proposed_label",
        Search = "search",
        Value = "value",
    }
}

/// A box on the visible page, in the units of the binding.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LayoutBox {
    pub kind: BoxKind,
    pub bbox: [String; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<usize>,
}

/// The boxes of one inspected page, including pages with no readable text.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LayoutPage {
    pub file: usize,
    pub page: usize,
    pub width_pt: String,
    pub height_pt: String,
    pub boxes: Vec<LayoutBox>,
    #[serde(skip)]
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    remaining: usize,
}

/// Box geometry for the selected pages of a PDF binding.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PdfLayout {
    pub units: &'static str,
    pub pages: Vec<LayoutPage>,
}

#[cfg(feature = "pdf")]
impl PdfLayout {
    pub(super) fn page(
        &mut self,
        group: PageGroup,
        budget: usize,
    ) -> crate::model::Result<&mut LayoutPage> {
        let remaining = self.pages.last().map_or(budget, |page| page.remaining);
        let cost =
            2 * std::mem::size_of::<LayoutPage>() + group.width_pt.len() + group.height_pt.len();
        super::budgets::limit(cost <= remaining, "PDF layout retained bytes")?;
        self.pages.push(LayoutPage {
            file: group.file,
            page: group.first,
            width_pt: group.width_pt,
            height_pt: group.height_pt,
            boxes: Vec::new(),
            remaining: remaining - cost,
        });
        Ok(self.pages.last_mut().expect("a page was added"))
    }
}

#[cfg(feature = "pdf")]
impl LayoutPage {
    pub(super) fn add(
        &mut self,
        kind: BoxKind,
        place: crate::columns::Region,
        name: Option<&str>,
        text: Option<&str>,
    ) -> crate::model::Result<()> {
        self.add_with_table(kind, place, name, text, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn add_with_table(
        &mut self,
        kind: BoxKind,
        place: crate::columns::Region,
        name: Option<&str>,
        text: Option<&str>,
        table: Option<usize>,
        column: Option<usize>,
        row: Option<usize>,
    ) -> crate::model::Result<()> {
        let bbox = [0, 1, 2, 3].map(|edge| place.edge_text(edge));
        let cost = 2 * std::mem::size_of::<LayoutBox>()
            + bbox.iter().map(String::len).sum::<usize>()
            + name.map_or(0, str::len)
            + text.map_or(0, str::len);
        super::budgets::limit(cost <= self.remaining, "PDF layout retained bytes")?;
        self.remaining -= cost;
        self.boxes.push(LayoutBox {
            kind,
            bbox,
            name: name.map(str::to_owned),
            text: text.map(str::to_owned),
            table,
            column,
            row,
        });
        Ok(())
    }
}
