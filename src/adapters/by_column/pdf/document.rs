//! An open PDF, whose pages can be read in any order and on any thread: the words on each, which
//! are the same for every source that reads the file, its lines if one reads tables, and whether it
//! has images or text that is not to be seen.
use super::super::super::check_cancel;
use super::containers::{self, encrypted, has_room_for, not_a_pdf};
use super::fonts::Fonts;
use super::frame::Frame;
use super::reach::Sizes;
use super::rules::{Rule, Rules};
use super::unpacked::Room;
use super::weigh;
use super::words::{self, Word};
use super::{contents, glyphs};
use crate::model::*;
use bytes::Bytes;
use hayro_syntax::{LoadPdfError, Pdf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// How many files were opened and how many pages were read, for a test that counts them.
#[cfg(test)]
pub(in super::super) mod counted {
    use std::sync::atomic::AtomicUsize;
    pub(in super::super::super) static FILES: AtomicUsize = AtomicUsize::new(0);
    pub(in super::super::super) static PAGES: AtomicUsize = AtomicUsize::new(0);
}

/// What one thread keeps of a document from page to page.
pub(super) struct Kept<'a> {
    fonts: Fonts<'a>,
    /// What all pages together took that were read with those.
    taken: usize,
    sizes: Sizes,
}

pub(super) struct Document {
    pdf: Pdf,
    /// Where each page shows its content. What is wrong with that is only said when the page is
    /// read, as something can be wrong with an earlier one.
    frames: Vec<Result<Frame>>,
}

/// What a page shows in its visible area.
pub(super) struct Seen {
    pub(super) frame: Frame,
    /// Its words in the order in which they are read.
    pub(super) words: Vec<Word>,
    /// The lines that can be those of a table, when they were asked for.
    pub(super) rules: Vec<Rule>,
    pub(super) has_images: bool,
    pub(super) has_invisible_text: bool,
}

impl Document {
    /// Open the PDF `bytes`, and check that all of it can be found.
    pub(super) fn open(bytes: Bytes, limits: &Limits, cancel: &AtomicBool) -> Result<Self> {
        #[cfg(test)]
        counted::FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        containers::check(&bytes, limits, cancel)?;
        let pdf = Pdf::new(Arc::new(bytes)).map_err(unopened)?;
        has_room_for(pdf.pages().len(), limits.pdf_pages())?;
        // The library repairs its table of objects when it first finds one that is not in its
        // place, and others can be found elsewhere from then on. So this happens before threads
        // read pages, or the text of a page would depend on which of them was first.
        for _ in pdf.objects() {
            check_cancel(cancel)?;
        }
        let inherited = contents::pages(&pdf)?;
        let pages = pdf.pages().iter().zip(&inherited);
        let frames = pages.map(|(page, inherited)| Frame::of(page.raw(), inherited));
        let frames = frames.collect();
        Ok(Self { pdf, frames })
    }

    pub(super) fn pages(&self) -> usize {
        self.frames.len()
    }

    /// What a thread keeps while it reads pages.
    pub(super) fn kept(&self) -> Kept<'_> {
        Kept {
            fonts: Fonts::new(),
            taken: 0,
            sizes: Sizes::default(),
        }
    }

    /// What the page at a position shows, also its lines when it `takes_rules`.
    pub(super) fn page<'p>(
        &'p self,
        page: usize,
        kept: &mut Kept<'p>,
        takes_rules: bool,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Result<Seen> {
        let mut read = || {
            let frame = self.frames[page].clone()?;
            let page = &self.pdf.pages()[page];
            #[cfg(test)]
            counted::PAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let room = Room {
                most: limits.pdf_stream_bytes(),
                cancel,
            };
            let weighed = weigh::page(page, room, limits.pdf_tokens(), &mut kept.sizes)?;
            // Each page is within the limit by itself, but the library keeps what is in all.
            kept.taken = kept.taken.saturating_add(weighed.kept);
            if kept.taken > room.most {
                (kept.fonts, kept.taken) = (Fonts::new(), weighed.kept);
            }
            kept.fonts.start_page(page, weighed.fonts, cancel)?;
            let rules = takes_rules.then(|| Rules::new(&frame, room.most, cancel));
            let (content, fonts) = (&weighed.content, &mut kept.fonts);
            let drawing = glyphs::of_page(page, content, &frame, fonts, rules, cancel)?;
            Ok(Seen {
                words: words::in_order(drawing.glyphs)?,
                rules: drawing.rules,
                has_images: drawing.has_images,
                has_invisible_text: drawing.has_invisible_text,
                frame,
            })
        };
        read().map_err(|error| on_page(error, page + 1))
    }
}

fn on_page(mut error: Error, page: usize) -> Error {
    error.message.insert_str(0, &format!("page {page}: "));
    error
}

fn unopened(error: LoadPdfError) -> Error {
    match error {
        LoadPdfError::Decryption(_) => encrypted(),
        LoadPdfError::Invalid => not_a_pdf(),
    }
}
