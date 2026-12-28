//! Read a table through SQLite, one record after another. SQLite knows what the pages of a
//! file do not say by themselves, such as the values of a generated column, and it says when a
//! file is damaged. Values are taken as they are stored, and never through a float.
use super::super::super::{
    budgets::limit,
    column_rows::does_not_fit,
    formats::{Format, Formats},
    sqlite,
    values::misfit,
};
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::pieces::{Failure, Place, Progress};
use super::super::takes::{Take, boxed};
use super::super::{GiveUp, Read};
use crate::columns::{Form, Part};
use crate::model::*;
use bytes::Bytes;
use rusqlite::types::ValueRef;
use std::sync::atomic::AtomicBool;

/// The records of a table, what is wrong with it, and how many SQLite counts in it.
pub(in super::super) type OfTable = (Vec<Part>, Option<Failure>, Option<usize>);

/// Read the table that `source` reads from the database `image`, up to a record after which
/// nothing can be read. A source may have `most` records. The first part of them will be at
/// `place`. Fails when the table cannot count anymore.
pub(in super::super) fn by_record(
    (source, binding): (&Source, &Binding),
    formats: &Formats,
    image: &Bytes,
    (limits, cancel): (&Limits, &AtomicBool),
    most: usize,
    (place, progress): (Place, &Progress),
) -> Read<OfTable> {
    let fields = source.projection.fields.iter();
    let takes = fields.map(|(name, field)| Take::new(name, field, formats));
    let mut records = OneByOne::new(takes.collect(), place, progress);
    let mut is_needed = progress.needs(place);
    let counted = sqlite::open(image, limits).and_then(|conn| {
        sqlite::read(&conn, source, binding, cancel, |rowid, value| {
            records.number(rowid as u64);
            let added = records.record(After::Every, |at, take| {
                let value = value(at).map_err(|error| Wrong::Rest(boxed(error)))?;
                add(take, value, limits.field_bytes)
            });
            added.map_err(|error| *error)?;
            is_needed = records.needs_more();
            Ok(is_needed && records.usable() <= most)
        })
    });
    if !is_needed {
        return Err(GiveUp);
    }
    let (count, stop) = match counted {
        Ok(count) => (Some(count), None),
        Err(error) => (None, Some(boxed(error))),
    };
    let (parts, failure) = records.finish(stop, None);
    Ok((parts, failure, count))
}

/// Add a value by the way it is stored. A text may have up to `longest` bytes.
fn add(take: &mut Take<'_>, value: ValueRef<'_>, longest: usize) -> std::result::Result<(), Wrong> {
    let (name, field) = (take.name, take.field);
    let misfit = |stored: &str, found: String| {
        let error = misfit(name, field, stored, found);
        Err(Wrong::Value(boxed(error)))
    };
    let added = match value {
        ValueRef::Null => take.missing(None),
        ValueRef::Integer(number) => match field.data_type {
            Type::Int64 | Type::Decimal => {
                let text = number.to_string();
                take.written(&text, &text, Format::Plain, Form::Number)
            }
            Type::Boolean if number == 0 || number == 1 => take
                .integers(std::iter::once(number))
                .map_err(|GiveUp| boxed(does_not_fit())),
            _ => return misfit("an INTEGER", number.to_string()),
        },
        ValueRef::Text(text) => {
            let fits = limit(text.len() <= longest, "single SQLite text value bytes");
            fits.map_err(|error| Wrong::Rest(boxed(error)))?;
            match std::str::from_utf8(text) {
                Err(_) => return misfit("text that is not UTF-8", "<invalid text>".into()),
                Ok(_) if take.is_written_as_text() => take.text(text, Form::Text),
                Ok(text) => return misfit("TEXT", text.into()),
            }
        }
        // A float has no exact decimal value, so it is never converted.
        ValueRef::Real(number) => return misfit("a REAL, which is not exact", number.to_string()),
        ValueRef::Blob(_) => return misfit("a BLOB", "<blob>".into()),
    };
    added.map_err(Wrong::Value)
}
