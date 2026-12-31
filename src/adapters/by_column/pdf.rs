//! Read the words of a PDF from the text that the file itself has, one page after another.
//! `contents.rs` checks that everything can be read in full, `glyphs.rs` goes through the drawing of a page, `fonts.rs` says how tall its text is, and
//! `words.rs` puts the glyphs together.
mod contents;
mod fonts;
mod glyphs;
mod words;

use super::super::{
    budgets::limit,
    check_cancel, err,
    formats::Formats,
    pdf_settings::{WordColumn, pdf_settings, word_columns},
};
use super::one_by_one::{After, OneByOne, Wrong};
use super::pieces::{Failure, Progress};
use super::takes::{Take, boxed};
use super::{Checked, GiveUp, Read};
use crate::columns::{Form, Part, Region, points};
use crate::model::*;
use bytes::Bytes;
use fonts::Fonts;
use hayro_syntax::object::Dict;
use hayro_syntax::object::dict::keys::{PARENT, ROTATE, USER_UNIT};
use hayro_syntax::page::Page;
use hayro_syntax::{LoadPdfError, Pdf};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use words::Word;

/// Read the words of the PDF `bytes`, up to one after which nothing can be read. A source may
/// have `most` of them. Fails when the file cannot count anymore.
pub(super) fn by_record(
    (source, binding): (&Source, &Binding),
    formats: &Formats,
    bytes: Bytes,
    (policy, cancel): (&Policy, &AtomicBool),
    most: usize,
    (file, progress): (usize, &Progress),
) -> Read<(Vec<Part>, Option<Failure>)> {
    if !progress.needs((file, 0)) {
        return Err(GiveUp);
    }
    let fields = source.projection.fields.iter();
    let takes = fields.map(|(name, field)| Take::new(name, field, formats));
    let mut records = OneByOne::new(takes.collect(), (file, 0), progress);
    let read = || -> Checked<bool> {
        let settings = pdf_settings(binding).map_err(boxed)?;
        let columns = word_columns(source).map_err(boxed)?;
        let pdf = Pdf::new(Arc::new(bytes)).map_err(|error| boxed(unopened(error)))?;
        contents::check_pages(&pdf).map_err(boxed)?;
        let mut fonts = Fonts::new(&pdf);
        for (index, page) in pdf.pages().iter().enumerate() {
            check_cancel(cancel).map_err(boxed)?;
            let on_page = |error: Error| boxed(on_page(error, index + 1));
            check_page(page).map_err(on_page)?;
            let glyphs = glyphs::of_page(page, &mut fonts).map_err(on_page)?;
            let words = words::in_order(glyphs).map_err(on_page)?;
            records.page(index as u32);
            for word in &words {
                records.number(word.word.into());
                if settings.field_bboxes {
                    records.region(Region {
                        page: index as u32 + 1,
                        edges: word.edges,
                    });
                }
                let longest = policy.limits.field_bytes;
                records.record(After::Every, |at, take| {
                    add(take, columns[at], word, index + 1, longest)
                })?;
                if !records.needs_more() {
                    return Ok(false);
                }
                if records.usable() > most {
                    return Ok(true);
                }
            }
        }
        Ok(true)
    };
    // The library takes for granted that some parts of a file are as they should be.
    let (stop, panic) = match catch_unwind(AssertUnwindSafe(read)) {
        Ok(Ok(true)) => (None, None),
        Ok(Ok(false)) => return Err(GiveUp),
        Ok(Err(error)) => (Some(error), None),
        Err(panic) => (Some(boxed(invalid("the PDF cannot be read"))), Some(panic)),
    };
    Ok(records.finish(stop, panic))
}

/// Add what the column of a word says to the field that reads it.
fn add(
    take: &mut Take<'_>,
    column: WordColumn,
    word: &Word,
    page: usize,
    longest: usize,
) -> std::result::Result<(), Wrong> {
    let said;
    let text = match column {
        WordColumn::Page => {
            said = page.to_string();
            &said
        }
        WordColumn::Block => {
            said = word.block.to_string();
            &said
        }
        WordColumn::Line => {
            said = word.line.to_string();
            &said
        }
        WordColumn::Word => {
            said = word.word.to_string();
            &said
        }
        WordColumn::Text => {
            let fits = limit(word.text.len() <= longest, "PDF field bytes");
            fits.map_err(|error| Wrong::Rest(boxed(error)))?;
            &word.text
        }
        WordColumn::Edge(edge) => {
            said = points(word.edges[edge]);
            &said
        }
        // Nothing was recognized, so there is nothing to be sure of.
        WordColumn::Confidence => return take.missing(None).map_err(Wrong::Value),
        WordColumn::Origin => TextOrigin::Native.as_str(),
    };
    take.text(text.as_bytes(), Form::Text).map_err(Wrong::Value)
}

fn invalid(message: &str) -> Error {
    err("INVALID_PDF", message)
}

fn unsupported(message: &str) -> Error {
    err("UNSUPPORTED_OPERATION", message)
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

/// Fail for a page whose text would get wrong places, or whose content is broken.
fn check_page(page: &Page<'_>) -> Result<()> {
    if rotation(page.raw()) != 0 {
        return Err(unsupported("rotated pages are not supported"));
    }
    let visible = page.intersected_crop_box();
    let near = |value: f64, wanted: f64| (value - wanted).abs() < 1e-6;
    if !(visible.width() > 0.0 && visible.height() > 0.0) {
        return Err(unsupported(
            "a page without a visible area is not supported",
        ));
    }
    if !near(visible.x0, 0.0) || !near(visible.y0, 0.0) {
        return Err(unsupported(
            "a page whose visible area does not start at the origin is not supported",
        ));
    }
    if (page.raw().get::<f64>(USER_UNIT)).is_some_and(|unit| !near(unit, 1.0)) {
        return Err(unsupported("a page with a user unit is not supported"));
    }
    contents::check(page)
}

/// By how much a page is rotated, as it says or takes over from those around it. The library
/// ignores a rotation that is not a multiple of 90.
fn rotation(page: &Dict<'_>) -> i32 {
    /// More than any real document has, so that a loop ends.
    const DEEPEST: usize = 64;
    let mut dict = page.clone();
    for _ in 0..DEEPEST {
        if let Some(degrees) = dict.get::<i32>(ROTATE) {
            return degrees.rem_euclid(360);
        }
        match dict.get::<Dict<'_>>(PARENT) {
            Some(parent) => dict = parent,
            None => break,
        }
    }
    0
}
