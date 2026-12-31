//! Collect what the pages of PDF files are: how large, how turned, and whether each has text
//! that can be read or only images, as a scan has. This is always compiled, as the report of
//! every build has the same type.
use super::{contents_table::Note, readings::PLACES};
use crate::names::names;
use std::collections::BTreeMap;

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
