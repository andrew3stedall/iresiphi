//! Read the words, lines or blocks of a PDF from the text that the file itself has, one page after another.
//! `contents.rs` checks that everything can be read in full, `frame.rs` says where a page shows
//! its content, `glyphs.rs` goes through the drawing of a page, `fonts.rs` says how tall its text
//! is, and `words.rs` puts the glyphs together. Lines and blocks are made of these words.
mod contents;
mod fonts;
mod frame;
mod glyphs;
mod words;

use super::super::{
    budgets::limit,
    check_cancel, err,
    formats::Formats,
    pdf_settings::{PdfMode, WordColumn, pdf_settings, word_columns},
};
use super::one_by_one::{After, OneByOne, Wrong};
use super::pieces::{Failure, Progress};
use super::takes::{Take, boxed};
use super::{Checked, GiveUp, Read};
use crate::columns::{Form, Part, Region};
use crate::model::*;
use bytes::Bytes;
use fonts::Fonts;
use frame::Frame;
use hayro_syntax::{LoadPdfError, Pdf};
use std::borrow::Cow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use words::Word;

/// Read the records of the PDF `bytes`, up to one after which nothing can be read. A source may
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
        let columns = word_columns(source, settings.mode).map_err(boxed)?;
        let pdf = Pdf::new(Arc::new(bytes)).map_err(|error| boxed(unopened(error)))?;
        let inherited = contents::pages(&pdf).map_err(boxed)?;
        let mut fonts = Fonts::new(&pdf);
        for (index, (page, inherited)) in pdf.pages().iter().zip(&inherited).enumerate() {
            check_cancel(cancel).map_err(boxed)?;
            let on_page = |error: Error| boxed(on_page(error, index + 1));
            let frame = Frame::of(page.raw(), inherited).map_err(on_page)?;
            contents::check(page).map_err(on_page)?;
            let glyphs = glyphs::of_page(page, &frame, &mut fonts).map_err(on_page)?;
            let words = words::in_order(glyphs).map_err(on_page)?;
            records.page(index as u32);
            let is_one = |a: &Word, b: &Word| number(settings.mode, a) == number(settings.mode, b);
            for words in words.chunk_by(is_one) {
                records.number(number(settings.mode, &words[0]).into());
                let bounds = words.iter().skip(1);
                let bounds = bounds.fold(words[0].bounds, |all, word| all.union(word.bounds));
                let region = Region {
                    page: index as u32 + 1,
                    edges: frame.edges(bounds, settings.units),
                    units: settings.units,
                };
                if settings.field_bboxes {
                    records.region(region);
                }
                let longest = policy.limits.field_bytes;
                records.record(After::Every, |at, take| {
                    add(take, columns[at], words, region, longest)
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

/// The number on its page of what `word` is a record of, or a part of. Those that are one record
/// follow each other.
fn number(mode: PdfMode, word: &Word) -> u32 {
    match mode {
        PdfMode::Words => word.word,
        PdfMode::Lines => word.line,
        PdfMode::Blocks => word.block,
    }
}

/// The text of the words of a record: with a space between those of a line, and with each line
/// of a block on one of its own. Fails before a text longer than `longest` takes memory.
fn joined(words: &[Word], longest: usize) -> Result<Cow<'_, str>> {
    let separators = words.len() - 1;
    let bytes = words.iter().map(|word| word.text.len()).sum::<usize>() + separators;
    limit(bytes <= longest, "PDF field bytes")?;
    if let [word] = words {
        return Ok(Cow::Borrowed(&word.text));
    }
    let mut text = String::with_capacity(bytes);
    text.push_str(&words[0].text);
    for pair in words.windows(2) {
        text.push(if pair[0].line == pair[1].line {
            ' '
        } else {
            '\n'
        });
        text.push_str(&pair[1].text);
    }
    Ok(Cow::Owned(text))
}

/// Add what the column of a record says to the field that reads it. `words` are the ones that the
/// record is made of.
fn add(
    take: &mut Take<'_>,
    column: WordColumn,
    words: &[Word],
    region: Region,
    longest: usize,
) -> std::result::Result<(), Wrong> {
    let first = &words[0];
    let text = match column {
        WordColumn::Page => region.page.to_string().into(),
        WordColumn::Block => first.block.to_string().into(),
        WordColumn::Line => first.line.to_string().into(),
        WordColumn::Word => first.word.to_string().into(),
        WordColumn::Text => joined(words, longest).map_err(|error| Wrong::Rest(boxed(error)))?,
        WordColumn::Edge(edge) => region.edge_text(edge).into(),
        // Nothing was recognized, so there is nothing to be sure of.
        WordColumn::Confidence => return take.missing(None).map_err(Wrong::Value),
        WordColumn::Origin => Cow::Borrowed(TextOrigin::Native.as_str()),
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
