//! A field whose values a reader puts into a column, and which column of a file it reads.
use super::super::{
    column_rows::does_not_fit,
    err,
    formats::{Format, Formats},
    values::value_from_text,
    xlsx_settings::XlsxSettings,
    xlsx_values::{cell_value, xlsx_observed},
};
use super::{Checked, GiveUp, Read};
use crate::columns::{Cell, DateSystem, Filling, Form, FromNumber, Spans};
use crate::model::*;
use calamine::Data;

/// The longest text that a column takes.
pub(super) const LONGEST_TEXT: usize = (16 << 20) - 1;

/// What becomes of the values of one column of a file: the position of the field that
/// reads them.
#[derive(Clone)]
pub(super) enum Use {
    /// No field does.
    Pass,
    One(u32),
    Several(Box<[u32]>),
}

impl Use {
    /// The use of each of `count` columns of a file, by the fields that read those named
    /// `names`. `column` finds the one with a name. None when there is no such column.
    pub(super) fn of_columns(
        count: usize,
        column: impl Fn(&str) -> Option<usize>,
        names: &[&str],
    ) -> Option<Vec<Self>> {
        let mut uses = vec![Self::Pass; count];
        for (field, name) in (0..).zip(names) {
            let of_column = &mut uses[column(name)?];
            *of_column = match of_column {
                Self::Pass => Self::One(field),
                Self::One(other) => Self::Several([*other, field].into()),
                Self::Several(all) => Self::Several(all.iter().copied().chain([field]).collect()),
            };
        }
        Some(uses)
    }

    /// Do `add` with each field that reads the column.
    #[inline(always)]
    pub(super) fn each<T>(&self, takes: &mut [T], mut add: impl FnMut(&mut T)) {
        let done = self.try_each(takes, |take| {
            add(take);
            Ok::<_, std::convert::Infallible>(())
        });
        let Ok(()) = done;
    }

    /// Do `add` with each field that reads the column, up to one that fails.
    #[inline(always)]
    pub(super) fn try_each<T, E>(
        &self,
        takes: &mut [T],
        mut add: impl FnMut(&mut T) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        match self {
            Self::Pass => Ok(()),
            Self::One(field) => add(&mut takes[*field as usize]),
            Self::Several(all) => {
                let mut all = all.iter();
                all.try_for_each(|field| add(&mut takes[*field as usize]))
            }
        }
    }
}

/// The takes of all fields of `source`, and the name of the column that each reads, for a
/// file whose columns have names.
pub(super) fn takes_of_columns<'a>(
    source: &'a Source,
    adapter: Adapter,
    formats: &'a Formats,
) -> (Vec<Take<'a>>, Vec<&'a str>) {
    let fields = source.projection.fields.iter();
    let takes = fields.map(|(name, field)| {
        let column = crate::placement::column(adapter, field);
        (Take::new(name, field, formats), column)
    });
    takes.unzip()
}

/// One field of a source, and the column its values go to.
pub(super) struct Take<'a> {
    pub(super) name: &'a String,
    pub(super) field: &'a Field,
    pub(super) format: Format<'a>,
    /// Whether the text of a value takes more than a column knows: the binding says how it
    /// is written, or it is a timestamp.
    converted: bool,
    pub(super) filling: Filling,
}

impl<'a> Take<'a> {
    pub(super) fn new(name: &'a String, field: &'a Field, formats: &'a Formats) -> Self {
        let format = formats.of(name);
        let plain = matches!(format, Format::Plain);
        Self {
            name,
            field,
            format,
            converted: !plain || field.data_type == Type::Timestamp,
            filling: Filling::new(&field.data_type),
        }
    }

    /// The same field, with no values yet.
    pub(super) fn again(&self) -> Self {
        Self {
            filling: Filling::new(&self.field.data_type),
            ..*self
        }
    }

    /// Take the values added so far, and go on with none.
    pub(super) fn filled(&mut self) -> Filling {
        let empty = Filling::new(&self.field.data_type);
        std::mem::replace(&mut self.filling, empty)
    }

    /// Add the value that `text`, valid UTF-8, says.
    #[inline]
    pub(super) fn text(&mut self, text: &[u8], form: Form) -> Checked<()> {
        if self.converted {
            return self.convert(text, form);
        }
        match self.filling.push_text(text, form) {
            Some(()) => Ok(()),
            None => self.convert(text, form),
        }
    }

    /// Add the values that `texts` say, up to the first that [`Filling::push_spans`] leaves.
    /// Gives how many.
    /// None when one of them is longer than [`LONGEST_TEXT`].
    pub(super) fn texts(&mut self, texts: Spans<'_>, leave: u32) -> Option<usize> {
        if self.converted {
            return Some(0);
        }
        self.filling.push_spans(texts, leave)
    }

    /// [`Take::text`] for a text that is an entry of a dictionary, whose code in the column
    /// is kept in `known`.
    #[inline]
    pub(super) fn entry(&mut self, known: &mut u32, text: &[u8]) -> Read<()> {
        if self.converted {
            return Ok(self.convert(text, Form::Text)?);
        }
        self.filling.push_entry(known, text).ok_or(GiveUp)
    }

    #[cold]
    fn convert(&mut self, text: &[u8], form: Form) -> Checked<()> {
        let text = std::str::from_utf8(text).map_err(|_| boxed(does_not_fit()))?;
        self.said(text, text, form)
    }

    /// Add the value that `text` says, which the source writes as `original`.
    pub(super) fn said(&mut self, text: &str, original: &str, form: Form) -> Checked<()> {
        self.written(text, original, self.format, form)
    }

    /// [`Take::said`] for a text that is written as `format` says.
    pub(super) fn written(
        &mut self,
        text: &str,
        original: &str,
        format: Format<'_>,
        form: Form,
    ) -> Checked<()> {
        let value = value_from_text(Some(text), self.name, self.field, format);
        let value = value.map_err(boxed)?;
        let added =
            Cell::of(&value).and_then(|cell| self.filling.push_cell(cell, original, form, None));
        added.ok_or_else(|| refused(original.as_bytes()))
    }

    /// Add a timestamp, in the text that every one is kept as.
    pub(super) fn timestamp(&mut self, text: &str) -> Checked<()> {
        let cell = Cell::Timestamp(text);
        let added = self.filling.push_cell(cell, text, Form::Text, None);
        added.ok_or_else(|| refused(text.as_bytes()))
    }

    /// Stand in for a value that failed, so that the columns stay equally long.
    #[cold]
    pub(super) fn failed(&mut self) {
        self.filling.push_missing(None);
    }

    /// What the field makes of a number in a cell of a workbook that counts days as `system`.
    /// None when it makes nothing of it, or a timestamp.
    pub(super) fn from_number(
        &self,
        settings: &XlsxSettings,
        system: DateSystem,
    ) -> Option<FromNumber> {
        match self.field.data_type {
            Type::Int64 => Some(FromNumber::Whole),
            Type::Decimal => {
                let rule = settings.quantization.get(self.name)?;
                Some(FromNumber::Decimal {
                    places: rule.scale,
                    rounding: rule.rounding,
                })
            }
            Type::Date => {
                let is_listed = settings.excel_dates.contains(self.name);
                is_listed.then_some(FromNumber::Day(system))
            }
            Type::Boolean | Type::String | Type::Timestamp => None,
        }
    }

    /// Add what a cell of a workbook holds that counts days as `system`.
    pub(super) fn cell(
        &mut self,
        held: &Data,
        settings: &XlsxSettings,
        system: DateSystem,
    ) -> Checked<()> {
        let form = match held {
            Data::Empty => return self.missing(None),
            Data::String(text) => return self.text(text.as_bytes(), Form::Text),
            Data::DateTime(_) => Form::Serial,
            Data::Bool(_) => Form::Boolean,
            Data::DateTimeIso(_) | Data::DurationIso(_) => Form::Iso,
            // An error is no value at all.
            Data::Float(_) | Data::Int(_) | Data::Error(_) => Form::Number,
        };
        let from_1904 = system == DateSystem::From1904;
        let field = (self.name.as_str(), self.field);
        let value = cell_value(field, held, self.format, settings, from_1904);
        let (value, _) = value.map_err(boxed)?;
        let (_, observed) = xlsx_observed(held);
        let added = Cell::of(&value)
            .and_then(|value| self.filling.push_cell(value, &observed, form, Some(system)));
        added.ok_or_else(|| refused(observed.as_bytes()))
    }

    /// Add whole numbers that the source holds as such.
    pub(super) fn integers(&mut self, values: impl Iterator<Item = i64>) -> Read<()> {
        self.filling.push_integers(values).ok_or(GiveUp)
    }

    /// Whether a database holds the values as texts, as it can do with all but whole numbers
    /// and booleans.
    pub(super) fn is_written_as_text(&self) -> bool {
        !matches!(self.field.data_type, Type::Int64 | Type::Boolean)
    }

    /// Whether the values are texts, so that an empty one can be a value.
    pub(super) fn is_string(&self) -> bool {
        self.field.data_type == Type::String
    }

    pub(super) fn boolean(&mut self, value: bool) -> Read<()> {
        self.filling.push_boolean(value).ok_or(GiveUp)
    }

    /// Add a missing value, which `text` says, or a JSON `null` or nothing at all.
    pub(super) fn missing(&mut self, text: Option<&str>) -> Checked<()> {
        if !self.field.nullable {
            return Err(self.required());
        }
        self.filling.push_missing(text);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn required(&self) -> Box<Error> {
        let missing = value_from_text(None, self.name, self.field, self.format);
        boxed(missing.expect_err("the field is not nullable"))
    }
}

#[cold]
#[inline(never)]
pub(super) fn boxed(error: Error) -> Box<Error> {
    Box::new(error)
}

/// The error for a text that a column does not take, though its value is right.
#[cold]
#[inline(never)]
fn refused(text: &[u8]) -> Box<Error> {
    boxed(match text.len() > LONGEST_TEXT {
        true => err("RESOURCE_LIMIT", "a text of 16 MiB or more"),
        false => does_not_fit(),
    })
}
