//! A field whose values a reader puts into a column, and which column of a file it reads.
use super::super::{
    formats::{Format, Formats},
    values::value_from_text,
    xlsx_settings::XlsxSettings,
    xlsx_values::{cell_value, xlsx_observed},
};
use super::{GiveUp, Read};
use crate::columns::{Cell, DateSystem, Filling, Form, FromNumber, Spans};
use crate::model::*;
use calamine::Data;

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
    /// `names`. `column` finds the one with a name.
    pub(super) fn of_columns(
        count: usize,
        column: impl Fn(&str) -> Option<usize>,
        names: &[&str],
    ) -> Read<Vec<Self>> {
        let mut uses = vec![Self::Pass; count];
        for (field, name) in (0..).zip(names) {
            let of_column = &mut uses[column(name).ok_or(GiveUp)?];
            *of_column = match of_column {
                Self::Pass => Self::One(field),
                Self::One(other) => Self::Several([*other, field].into()),
                Self::Several(all) => Self::Several(all.iter().copied().chain([field]).collect()),
            };
        }
        Ok(uses)
    }

    /// Do `add` with each field that reads the column.
    #[inline(always)]
    pub(super) fn each<T>(
        &self,
        takes: &mut [T],
        mut add: impl FnMut(&mut T) -> Read<()>,
    ) -> Read<()> {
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
    field: &'a Field,
    format: Format<'a>,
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
    pub(super) fn text(&mut self, text: &[u8], form: Form) -> Read<()> {
        if self.converted {
            return self.convert(text, form);
        }
        self.filling.push_text(text, form).ok_or(GiveUp)
    }

    /// Add the values that `texts` say, up to the first that [`Filling::push_spans`] leaves.
    /// Gives how many.
    pub(super) fn texts(&mut self, texts: Spans<'_>, leave: u32) -> Read<usize> {
        if self.converted {
            return Ok(0);
        }
        self.filling.push_spans(texts, leave).ok_or(GiveUp)
    }

    /// [`Take::text`] for a text that is an entry of a dictionary, whose code in the column
    /// is kept in `known`.
    #[inline]
    pub(super) fn entry(&mut self, known: &mut u32, text: &[u8]) -> Read<()> {
        if self.converted {
            return self.convert(text, Form::Text);
        }
        self.filling.push_entry(known, text).ok_or(GiveUp)
    }

    #[cold]
    fn convert(&mut self, text: &[u8], form: Form) -> Read<()> {
        let text = std::str::from_utf8(text).map_err(|_| GiveUp)?;
        self.said(text, text, form)
    }

    /// Add the value that `text` says, which the source writes as `original`.
    pub(super) fn said(&mut self, text: &str, original: &str, form: Form) -> Read<()> {
        let value = value_from_text(Some(text), self.name, self.field, self.format);
        let value = value.map_err(|_| GiveUp)?;
        let cell = Cell::of(&value).ok_or(GiveUp)?;
        self.filling
            .push_cell(cell, original, form, None)
            .ok_or(GiveUp)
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

    /// Add the value of a workbook's cell that holds a number.
    pub(super) fn cell(
        &mut self,
        held: &Data,
        settings: &XlsxSettings,
        system: DateSystem,
    ) -> Read<()> {
        let form = match held {
            Data::Float(_) => Form::Number,
            Data::DateTime(_) => Form::Serial,
            _ => return Err(GiveUp),
        };
        let from_1904 = system == DateSystem::From1904;
        let field = (self.name.as_str(), self.field);
        let value = cell_value(field, held, self.format, settings, from_1904);
        let (value, _) = value.map_err(|_| GiveUp)?;
        let (_, observed) = xlsx_observed(held);
        let value = Cell::of(&value).ok_or(GiveUp)?;
        let added = self.filling.push_cell(value, &observed, form, Some(system));
        added.ok_or(GiveUp)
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

    /// Add the value of a JSON number.
    #[inline]
    pub(super) fn number(&mut self, text: &[u8]) -> Read<()> {
        // Digits alone can be a date in a declared format. A declared number format says
        // nothing about the numbers of JSON itself.
        if matches!(self.format, Format::Date(_)) {
            return self.convert(text, Form::Number);
        }
        self.filling.push_number(text).ok_or(GiveUp)
    }

    /// [`Take::number`] for a whole number that is `value` without its sign.
    #[inline]
    pub(super) fn small_number(&mut self, text: &[u8], value: u32) -> Read<()> {
        if matches!(self.format, Format::Date(_)) {
            return self.convert(text, Form::Number);
        }
        self.filling.push_small_number(text, value).ok_or(GiveUp)
    }

    pub(super) fn boolean(&mut self, value: bool) -> Read<()> {
        self.filling.push_boolean(value).ok_or(GiveUp)
    }

    /// Add a missing value, which `text` says, or a JSON `null` or nothing at all.
    pub(super) fn missing(&mut self, text: Option<&str>) -> Read<()> {
        if !self.field.nullable {
            return Err(GiveUp);
        }
        self.filling.push_missing(text);
        Ok(())
    }
}
