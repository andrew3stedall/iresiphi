//! An open PDF, whose pages can be read in any order and on any thread: the words on each, which
//! are the same for every source that reads the file.
use super::super::super::check_cancel;
use super::fonts::Fonts;
use super::frame::Frame;
use super::words::{self, Word};
use super::{contents, glyphs, invalid, unsupported};
use crate::model::*;
use bytes::Bytes;
use hayro_syntax::{LoadPdfError, Pdf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// How many objects are looked at before asking again whether the run was cancelled.
const OBJECTS: usize = 1024;

/// How many files were opened and how many pages were read, for a test that counts them.
#[cfg(test)]
pub(in super::super) mod counted {
    use std::sync::atomic::AtomicUsize;
    pub(in super::super::super) static FILES: AtomicUsize = AtomicUsize::new(0);
    pub(in super::super::super) static PAGES: AtomicUsize = AtomicUsize::new(0);
}

pub(super) struct Document {
    pdf: Pdf,
    /// Where each page shows its content. What is wrong with that is only said when the page is
    /// read, as something can be wrong with an earlier one.
    frames: Vec<Result<Frame>>,
}

impl Document {
    /// Open the PDF `bytes`, and check that all of it can be found.
    pub(super) fn open(bytes: Bytes, cancel: &AtomicBool) -> Result<Self> {
        #[cfg(test)]
        counted::FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pdf = Pdf::new(Arc::new(bytes)).map_err(unopened)?;
        // The library repairs its table of objects when it first finds one that is not in its
        // place, and others can be found elsewhere from then on. So this happens before threads
        // read pages, or the text of a page would depend on which of them was first.
        for (nth, _) in pdf.objects().into_iter().enumerate() {
            if nth % OBJECTS == 0 {
                check_cancel(cancel)?;
            }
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

    /// The fonts of the file, for one thread.
    pub(super) fn fonts(&self) -> Fonts<'_> {
        Fonts::new(&self.pdf)
    }

    /// The words of the page at a position, in the order in which they are read.
    pub(super) fn words<'p>(
        &'p self,
        page: usize,
        fonts: &mut Fonts<'p>,
    ) -> Result<(Frame, Vec<Word>)> {
        let mut read = || {
            let frame = self.frames[page].clone()?;
            let page = &self.pdf.pages()[page];
            #[cfg(test)]
            counted::PAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            contents::check(page)?;
            let glyphs = glyphs::of_page(page, &frame, fonts)?;
            Ok((frame, words::in_order(glyphs)?))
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
        LoadPdfError::Decryption(_) => unsupported("the PDF is encrypted")
            .with_remediation("Save the document without a password or restrictions."),
        LoadPdfError::Invalid => invalid("the file is not a PDF that can be read"),
    }
}
