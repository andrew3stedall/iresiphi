//! Go through a PDF for `inspect`, which has no recipe yet: what each page is, and the records
//! that a binding makes of it. Everything is read and checked as a run does it, but in order.
use super::super::super::pdf_settings::{PdfColumn, PdfSettings};
use super::document::{Document, Seen};
use super::records::{number, records_of, region, value};
use crate::adapters::{PageContent, PageGroup, check_cancel};
use crate::columns::PageUnits;
use crate::model::{Limits, Result};
use bytes::Bytes;
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;

/// A page, and what is needed to make records of it.
pub(in super::super::super) struct Look<'a> {
    page: usize,
    seen: Seen,
    settings: &'a PdfSettings,
    file: usize,
    longest: usize,
}

/// Go through the pages of `bytes`, which is the file at a position in the source.
pub(in super::super::super) fn look(
    bytes: Bytes,
    file: usize,
    settings: &PdfSettings,
    limits: &Limits,
    cancel: &AtomicBool,
    mut each: impl FnMut(Look<'_>) -> Result<()>,
) -> Result<()> {
    let document = Document::open(bytes, limits, cancel)?;
    let mut kept = document.kept();
    for page in 0..document.pages() {
        check_cancel(cancel)?;
        each(Look {
            page,
            seen: document.page(page, &mut kept, limits, cancel)?,
            settings,
            file,
            longest: limits.field_bytes,
        })?;
    }
    Ok(())
}

impl Look<'_> {
    /// What the page is, as a group of its own.
    pub(in super::super::super) fn group(&self) -> PageGroup {
        let Seen { frame, .. } = &self.seen;
        let [width_pt, height_pt] = frame.size().map(|side| PageUnits::Points.text(side));
        PageGroup {
            file: self.file + 1,
            first: self.page + 1,
            last: self.page + 1,
            width_pt,
            height_pt,
            rotation: frame.rotation.degrees(),
            content: match (self.seen.words.is_empty(), self.seen.has_images) {
                (false, false) => PageContent::NativeText,
                (false, true) => PageContent::NativeTextAndImages,
                (true, true) => PageContent::OnlyImages,
                (true, false) => PageContent::Neither,
            },
            invisible_text: self.seen.has_invisible_text,
        }
    }

    /// Give each record with its number on the page, and what `columns` have of it.
    pub(in super::super::super) fn records(
        &self,
        columns: &[PdfColumn],
        mut each: impl FnMut(u32, &[Option<Cow<'_, str>>]) -> Result<()>,
    ) -> Result<()> {
        let mode = self.settings.mode;
        for record in records_of(&self.seen.words, mode) {
            let region = region(self.page, &self.seen.frame, record, self.settings.units);
            let values = columns.iter();
            let values =
                values.map(|column| value(*column, self.file, record, region, self.longest));
            each(
                number(mode, &record[0]),
                &values.collect::<Result<Vec<_>>>()?,
            )?;
        }
        Ok(())
    }
}
