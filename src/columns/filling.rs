//! Fill columns with the values a reader finds, several threads at a time, and join what
//! they filled in the order of the source.
use super::spans::Spans;
use super::texts::{self, Texts, repeat_last};
use super::{
    Cell, Cells, Coefficients, Column, DateSystem, Day, Decimals, FilePlaces, Form, Odd, Scales,
    SheetColumn, Written, push_usual, sheet_of,
};
use crate::model::{Field, Type};
use crate::scalar::Decimal;
use smol_str::ToSmolStr;

/// The values that one thread adds to a column.
#[derive(Debug)]
pub(crate) struct Filling {
    growing: Growing,
    /// Whether each value is missing. Empty until one is.
    nulls: Vec<bool>,
    /// How the first value is written.
    form: Option<Form>,
    /// The text of the first missing value, if it has one.
    missing: Option<Option<Box<str>>>,
    odd: Vec<(u32, Odd)>,
    /// Whether a JSON record had the field, also as null. A missing value alone does not say
    /// so. It stays with the values, because those of a piece that is read again do not count.
    pub(crate) supplied: bool,
}

#[derive(Debug)]
enum Growing {
    Boolean(Vec<bool>),
    Int64(Vec<i64>),
    Decimal(Vec<i64>, GrowingScales),
    Date(Vec<Day>),
    String(texts::Filling),
    Timestamp(texts::Filling),
}

#[derive(Debug, Default)]
struct GrowingScales {
    /// The scale of every value so far, once there is one.
    one: Option<u8>,
    /// The scale of each, once two differ.
    each: Vec<u8>,
    /// The coefficients that do not fit in 64 bits, by position. Zeros are in their place.
    wide: Vec<(u32, i128)>,
}

impl GrowingScales {
    /// Add the scale of the value after `count` others.
    #[inline]
    fn push(&mut self, scale: u8, count: usize) {
        if !self.each.is_empty() {
            self.each.push(scale);
        } else if *self.one.get_or_insert(scale) != scale {
            self.each = vec![self.one.expect("it was just set"); count];
            self.each.push(scale);
        }
    }
    /// A missing value has no scale that matters.
    fn push_missing(&mut self) {
        if !self.each.is_empty() {
            self.each.push(0);
        }
    }
}

impl Filling {
    /// About how much memory it takes.
    pub(crate) fn held_bytes(&self) -> usize {
        let cells = match &self.growing {
            Growing::Boolean(all) => all.len(),
            Growing::Int64(all) => size_of_val(&**all),
            Growing::Decimal(all, scales) => {
                size_of_val(&**all) + scales.each.len() + size_of_val(&*scales.wide)
            }
            Growing::Date(all) => size_of_val(&**all),
            Growing::String(all) | Growing::Timestamp(all) => all.held_bytes(),
        };
        cells + self.nulls.len() + size_of_val(&*self.odd)
    }

    /// The least memory that its values take in a column with others, whatever these are.
    fn least_held(&self) -> usize {
        match &self.growing {
            Growing::String(all) | Growing::Timestamp(all) => all.least_held(),
            _ => self.held_bytes(),
        }
    }

    pub(crate) fn new(data_type: &Type) -> Self {
        Self {
            growing: match data_type {
                Type::Boolean => Growing::Boolean(Vec::new()),
                Type::Int64 => Growing::Int64(Vec::new()),
                Type::Decimal => Growing::Decimal(Vec::new(), GrowingScales::default()),
                Type::Date => Growing::Date(Vec::new()),
                Type::String => Growing::String(texts::Filling::default()),
                Type::Timestamp => Growing::Timestamp(texts::Filling::default()),
            },
            nulls: Vec::new(),
            form: None,
            missing: None,
            odd: Vec::new(),
            supplied: false,
        }
    }

    /// A column of `cells` without texts, each written as its own text in `form`. `nulls`
    /// says which of them are missing, and is empty when none is.
    pub(crate) fn of_cells(cells: Cells, nulls: Vec<bool>, form: Form) -> Self {
        let growing = match cells {
            Cells::Boolean(all) => Growing::Boolean(all),
            Cells::Int64(all) => Growing::Int64(all),
            Cells::Decimal(Decimals {
                coefficients: Coefficients::Narrow(all),
                scales: Scales::One(scale),
            }) => {
                let scales = GrowingScales {
                    one: Some(scale),
                    ..GrowingScales::default()
                };
                Growing::Decimal(all, scales)
            }
            Cells::Date(all) => Growing::Date(all),
            Cells::Decimal(_) | Cells::String(_) | Cells::Timestamp(_) => {
                unreachable!("such values are added one by one")
            }
        };
        let mut filling = Self {
            growing,
            nulls,
            form: None,
            missing: None,
            odd: Vec::new(),
            supplied: false,
        };
        let missing = filling.nulls.iter().filter(|null| **null).count();
        filling.form = (missing < filling.len()).then_some(form);
        filling.missing = (missing > 0).then_some(None);
        filling
    }

    pub(crate) fn len(&self) -> usize {
        match &self.growing {
            Growing::Boolean(all) => all.len(),
            Growing::Int64(all) | Growing::Decimal(all, _) => all.len(),
            Growing::Date(all) => all.len(),
            Growing::String(all) | Growing::Timestamp(all) => all.len(),
        }
    }

    /// Add the value that `text`, valid UTF-8, says. None when the column does not take it:
    /// it is no value of its type, or one of more digits than a column holds.
    #[inline]
    pub(crate) fn push_text(&mut self, text: &[u8], form: Form) -> Option<()> {
        let plain = match &mut self.growing {
            Growing::String(all) => {
                all.push(text)?;
                true
            }
            Growing::Int64(all) => {
                let (value, plain) = integer(text)?;
                all.push(value);
                plain
            }
            Growing::Decimal(all, scales) => match decimal(text) {
                Some((coefficient, scale, plain)) => {
                    scales.push(scale, all.len());
                    all.push(coefficient);
                    plain
                }
                None => long_decimal(all, scales, text)?,
            },
            Growing::Date(all) => {
                all.push(Day::parse(text)?);
                true
            }
            Growing::Boolean(all) => {
                all.push(match text {
                    b"true" => true,
                    b"false" => false,
                    _ => return None,
                });
                true
            }
            Growing::Timestamp(_) => return None,
        };
        self.added(text, form, plain)
    }

    /// Add the values that `texts` say as [`Filling::push_text`] does, all in
    /// [`Form::Text`], up to the first that needs a closer look: one whose length `leave` has
    /// a bit for, one that starts with a backslash, or one that is not written the way its
    /// value is here. Gives how many. None when the column does not take a text.
    pub(crate) fn push_spans(&mut self, texts: Spans<'_>, leave: u32) -> Option<usize> {
        if self.form.is_some_and(|form| form != Form::Text) {
            return Some(0);
        }
        let before = self.len();
        match &mut self.growing {
            Growing::Int64(all) => {
                all.extend(texts.plain(leave).map_while(|text| text.integer()));
            }
            Growing::Decimal(all, scales) => {
                for text in texts.plain(leave) {
                    let Some((coefficient, scale)) = text.decimal() else {
                        break;
                    };
                    scales.push(scale, all.len());
                    all.push(coefficient);
                }
            }
            Growing::Date(all) => all.extend(texts.plain(leave).map_while(|text| text.day())),
            Growing::String(all) => {
                all.push_spans(texts, leave)?;
            }
            Growing::Boolean(_) | Growing::Timestamp(_) => {}
        }
        let added = self.len() - before;
        if added > 0 {
            self.form = Some(Form::Text);
        }
        if !self.nulls.is_empty() {
            self.nulls.resize(before + added, false);
        }
        Some(added)
    }

    /// [`Filling::push_text`] for a text that is an entry of a dictionary, whose code
    /// [`texts::Filling::push_entry`] keeps in `known`.
    #[inline]
    pub(crate) fn push_entry(&mut self, known: &mut u32, text: &[u8]) -> Option<()> {
        let Growing::String(all) = &mut self.growing else {
            return self.push_text(text, Form::Text);
        };
        all.push_entry(known, text)?;
        self.added(text, Form::Text, true)
    }

    /// Add the value of a JSON number, as it is written. Only numbers are written this way.
    #[inline]
    pub(crate) fn push_number(&mut self, text: &[u8]) -> Option<()> {
        match self.growing {
            Growing::Int64(_) | Growing::Decimal(..) => self.push_text(text, Form::Number),
            _ => None,
        }
    }

    /// Add numbers that the source holds as such, which are whole, and 0 and 1 where a boolean
    /// is. None when the column does not take one of them.
    pub(crate) fn push_integers(&mut self, values: impl Iterator<Item = i64>) -> Option<()> {
        let before = self.len();
        let form = match &mut self.growing {
            Growing::Int64(all) => {
                all.extend(values);
                Form::Number
            }
            Growing::Decimal(all, scales) => {
                for value in values {
                    scales.push(0, all.len());
                    all.push(value);
                }
                Form::Number
            }
            Growing::Boolean(all) => {
                for value in values {
                    all.push(match value {
                        0 => false,
                        1 => true,
                        _ => return None,
                    });
                }
                Form::Bit
            }
            Growing::Date(_) | Growing::String(_) | Growing::Timestamp(_) => return None,
        };
        let rows = self.len();
        if !self.nulls.is_empty() {
            self.nulls.resize(rows, false);
        }
        if rows > before && *self.form.get_or_insert(form) != form {
            for at in before..rows {
                let value = match &self.growing {
                    Growing::Int64(all) | Growing::Decimal(all, _) => all[at],
                    Growing::Boolean(all) => all[at].into(),
                    _ => unreachable!("such a column has no numbers"),
                };
                let text = value.to_string().into();
                self.odd.push((at as u32, Odd { form, text }));
            }
        }
        Some(())
    }

    /// Add a JSON `true` or `false`, which only a boolean column takes.
    pub(crate) fn push_boolean(&mut self, value: bool) -> Option<()> {
        let Growing::Boolean(all) = &mut self.growing else {
            return None;
        };
        all.push(value);
        let text: &[u8] = if value { b"true" } else { b"false" };
        self.added(text, Form::Boolean, true)
    }

    /// Add `value`, which was worked out from `text`. `system` is how a workbook counts days,
    /// for what a cell of one holds.
    pub(crate) fn push_cell(
        &mut self,
        value: Cell<'_>,
        text: &str,
        form: Form,
        system: Option<DateSystem>,
    ) -> Option<()> {
        self.push_value(value)?;
        let plain = match value {
            Cell::String(value) | Cell::Timestamp(value) => value == text,
            _ => {
                let mut usual = String::new();
                push_usual(value, form, system, &mut usual);
                usual == text
            }
        };
        self.added(text.as_bytes(), form, plain)
    }

    /// Add `value`, without saying how it is written. None when the column does not take it.
    #[inline]
    pub(super) fn push_value(&mut self, value: Cell<'_>) -> Option<()> {
        match (&mut self.growing, value) {
            (Growing::Boolean(all), Cell::Boolean(value)) => all.push(value),
            (Growing::Int64(all), Cell::Int64(value)) => all.push(value),
            (Growing::Decimal(all, scales), Cell::Decimal(value)) => {
                push_decimal(all, scales, value);
            }
            (Growing::Date(all), Cell::Date(value)) => all.push(value),
            (Growing::String(all), Cell::String(value))
            | (Growing::Timestamp(all), Cell::Timestamp(value)) => {
                all.push(value.as_bytes())?;
            }
            _ => return None,
        }
        Some(())
    }

    /// Whether values are mostly written in `form` so far.
    #[inline]
    pub(super) fn is_written(&self, form: Form) -> bool {
        self.form == Some(form)
    }

    /// Note how the value just added is written. `plain` says that `text` is the usual one
    /// for the value.
    #[inline]
    pub(super) fn added(&mut self, text: &[u8], form: Form, plain: bool) -> Option<()> {
        if !self.nulls.is_empty() {
            self.nulls.push(false);
        }
        if !plain || self.form != Some(form) {
            self.written_otherwise(text, form, plain);
        }
        Some(())
    }

    #[cold]
    fn written_otherwise(&mut self, text: &[u8], form: Form, plain: bool) {
        if plain && *self.form.get_or_insert(form) == form {
            return;
        }
        let at = self.len() as u32 - 1;
        let text = String::from_utf8_lossy(text).into();
        self.odd.push((at, Odd { form, text }));
    }

    /// Add a missing value, which `text` says, or a JSON `null` or nothing at all.
    pub(crate) fn push_missing(&mut self, text: Option<&str>) {
        if self.nulls.is_empty() {
            self.nulls = vec![false; self.len()];
        }
        match &mut self.growing {
            Growing::Boolean(all) => all.push(false),
            Growing::Int64(all) => all.push(0),
            Growing::Decimal(all, scales) => {
                scales.push_missing();
                all.push(0);
            }
            Growing::Date(all) => all.push(Day::default()),
            Growing::String(all) | Growing::Timestamp(all) => {
                all.push(&[]).expect("an empty text fits");
            }
        }
        self.nulls.push(true);
        let usual = self.missing.get_or_insert_with(|| text.map(Box::from));
        if usual.as_deref() != text {
            self.odd.push((self.len() as u32 - 1, Odd::missing(text)));
        }
    }

    /// Give the next `count` records the last value.
    pub(crate) fn repeat(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let last = self.len() as u32 - 1;
        match &mut self.growing {
            Growing::Boolean(all) => repeat_last(all, count),
            Growing::Int64(all) => repeat_last(all, count),
            Growing::Decimal(all, scales) => {
                if let Some(&(at, value)) = scales.wide.last().filter(|(at, _)| *at == last) {
                    let repeated = 1..=count as u32;
                    scales.wide.extend(repeated.map(|n| (at + n, value)));
                }
                repeat_last(all, count);
                repeat_last(&mut scales.each, count);
            }
            Growing::Date(all) => repeat_last(all, count),
            Growing::String(all) | Growing::Timestamp(all) => all.repeat(count),
        }
        repeat_last(&mut self.nulls, count);
        if let Some((at, odd)) = self.odd.last().cloned()
            && at == last
        {
            let repeated = 1..=count as u32;
            self.odd.extend(repeated.map(|n| (last + n, odd.clone())));
        }
    }
}

/// Add a decimal of any size to a column of them.
fn push_decimal(all: &mut Vec<i64>, scales: &mut GrowingScales, value: Decimal) {
    scales.push(value.scale, all.len());
    let narrow = i64::try_from(value.coefficient);
    if narrow.is_err() {
        scales.wide.push((all.len() as u32, value.coefficient));
    }
    all.push(narrow.unwrap_or(0));
}

/// Add the decimal that `text` says, when [`decimal`] does not read it. Gives whether it is
/// written the way decimals are here. None for text that is no decimal.
#[cold]
fn long_decimal(all: &mut Vec<i64>, scales: &mut GrowingScales, text: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(text).ok()?;
    let value = Decimal::parse(text).ok()?;
    push_decimal(all, scales, value);
    Some(value.to_smolstr() == text)
}

/// The integer `text` says, and whether it is written the way integers are here. None for
/// other text.
#[inline]
fn integer(text: &[u8]) -> Option<(i64, bool)> {
    let (negative, digits) = match text {
        [b'-', digits @ ..] => (true, digits),
        [b'+', digits @ ..] => (false, digits),
        _ => (false, text),
    };
    if digits.is_empty() || digits.len() > 18 {
        return long_integer(text);
    }
    let mut value = 0i64;
    let mut wrong = false;
    for &byte in digits {
        let digit = byte.wrapping_sub(b'0');
        wrong |= digit > 9;
        value = value * 10 + i64::from(digit);
    }
    if wrong {
        return None;
    }
    let plain = (digits[0] != b'0' || digits.len() == 1) && text[0] != b'+';
    Some((
        if negative { -value } else { value },
        plain && !(negative && value == 0),
    ))
}

/// [`integer`] for one of so many digits that it may be out of range.
#[cold]
fn long_integer(text: &[u8]) -> Option<(i64, bool)> {
    let text = std::str::from_utf8(text).ok()?;
    let value: i64 = text.parse().ok()?;
    Some((value, value.to_smolstr() == text))
}

/// The coefficient and scale of the decimal `text` says, and whether it is written the way
/// decimals are here. None for other text, and for a decimal of more than 18 digits, which
/// [`long_decimal`] reads.
#[inline]
fn decimal(text: &[u8]) -> Option<(i64, u8, bool)> {
    let (negative, unsigned) = match text {
        [b'-', unsigned @ ..] => (true, unsigned),
        [b'+', unsigned @ ..] => (false, unsigned),
        _ => (false, text),
    };
    if unsigned.is_empty() || unsigned.len() > 19 {
        return None;
    }
    let mut value = 0i64;
    let mut point = None;
    for (at, &byte) in unsigned.iter().enumerate() {
        let digit = byte.wrapping_sub(b'0');
        if digit <= 9 {
            // One digit too many is refused below.
            value = value.wrapping_mul(10).wrapping_add(i64::from(digit));
        } else if byte == b'.' && point.is_none() {
            point = Some(at);
        } else {
            return None;
        }
    }
    let whole = point.unwrap_or(unsigned.len());
    let scale = point.map_or(0, |at| unsigned.len() - at - 1);
    if whole == 0 || point.is_some() && scale == 0 || whole + scale > 18 {
        return None;
    }
    let plain = (unsigned[0] != b'0' || whole == 1) && text[0] != b'+';
    let plain = plain && !(negative && value == 0);
    Some((if negative { -value } else { value }, scale as u8, plain))
}

/// What one thread read of a source: records that follow each other, by column.
#[derive(Debug)]
pub(crate) struct Part {
    pub(crate) columns: Vec<Filling>,
    /// The files its records are from. The first may go on from the part before.
    pub(crate) files: Vec<FilePlaces>,
}

impl Part {
    /// One without records, for these fields.
    pub(crate) fn without_records<'a>(fields: impl Iterator<Item = &'a Field>) -> Self {
        Self {
            columns: fields.map(|field| Filling::new(&field.data_type)).collect(),
            files: Vec::new(),
        }
    }

    /// How many records it has.
    pub(crate) fn rows(&self) -> usize {
        self.files.iter().map(|places| places.rows).sum()
    }

    /// About how much memory it takes.
    pub(crate) fn held_bytes(&self) -> usize {
        let columns = self.columns.iter().map(Filling::held_bytes);
        let files = self.files.iter().map(FilePlaces::held_bytes);
        columns.sum::<usize>() + files.sum::<usize>()
    }

    /// The least memory that its records take in a table with others.
    pub(crate) fn least_held(&self) -> usize {
        let columns = self.columns.iter().map(Filling::least_held);
        let regions = self.files.iter();
        let regions = regions.map(|file| size_of_val(&*file.regions) + size_of_val(&*file.others));
        columns.sum::<usize>() + regions.sum::<usize>()
    }
}

/// The columns of `parts` apart, with what each part adds to it, and the places of their
/// records.
pub(crate) fn apart(parts: Vec<Part>) -> (Vec<Vec<Filling>>, Vec<Vec<FilePlaces>>) {
    let count = parts.first().map_or(0, |part| part.columns.len());
    let mut columns: Vec<Vec<Filling>> = (0..count).map(|_| Vec::new()).collect();
    let mut places = Vec::with_capacity(parts.len());
    for part in parts {
        for (column, filling) in columns.iter_mut().zip(part.columns) {
            column.push(filling);
        }
        places.push(part.files);
    }
    (columns, places)
}

impl Column {
    /// The values of `parts` one after another. `sheets` has what those that come from the
    /// cells of workbooks have in common, by the first record it is for.
    pub(crate) fn join(parts: Vec<Filling>, sheets: Vec<(u32, SheetColumn)>) -> Self {
        join_column(parts, sheets)
    }
}

fn join_column(parts: Vec<Filling>, sheets: Vec<(u32, SheetColumn)>) -> Column {
    let rows: usize = parts.iter().map(Filling::len).sum();
    let form = parts.iter().find_map(|part| part.form);
    let form = form.unwrap_or(Form::Text);
    let missing = parts.iter().find_map(|part| part.missing.clone());
    let missing = missing.unwrap_or_default();
    let mut nulls = Vec::new();
    if parts.iter().any(|part| !part.nulls.is_empty()) {
        nulls.reserve_exact(rows);
        for part in &parts {
            match part.nulls.is_empty() {
                true => nulls.resize(nulls.len() + part.len(), false),
                false => nulls.extend_from_slice(&part.nulls),
            }
        }
    }
    let mut odd = Vec::new();
    let mut before = 0;
    for part in &parts {
        let first = odd.len();
        let system = |at: usize| Some(sheet_of(&sheets, before as usize + at)?.system);
        let other_form = part.form.filter(|own| *own != form);
        let other_missing = part.missing.as_ref().is_some_and(|own| *own != missing);
        // What is odd in the part can be what is usual in the whole column.
        let is_usual = |(at, odd): &&(u32, Odd)| match part.nulls.get(*at as usize) {
            Some(true) => other_missing && *odd == Odd::missing(missing.as_deref()),
            _ => other_form.is_some() && *odd == part.usual(*at as usize, form, system),
        };
        let own = part.odd.iter().filter(|odd| !is_usual(odd));
        odd.extend(own.map(|(at, odd)| (before + at, odd.clone())));
        if let Some(own) = other_form {
            let texts = part.usual_texts(own, system);
            odd.extend(texts.map(|(at, odd)| (before + at, odd)));
        }
        if let Some(own) = part.missing.as_ref().filter(|own| **own != missing) {
            let own = Odd::missing(own.as_deref());
            let places = part.plain_missing();
            odd.extend(places.map(|at| (before + at, own.clone())));
        }
        odd[first..].sort_unstable_by_key(|(at, _)| *at);
        before += part.len() as u32;
    }
    Column {
        cells: join_cells(parts, rows),
        nulls: (!nulls.is_empty()).then_some(nulls),
        written: Written {
            form,
            missing,
            odd,
            sheets,
        },
        texts: Default::default(),
    }
}

impl Odd {
    fn missing(text: Option<&str>) -> Self {
        Self {
            form: if text.is_some() {
                Form::Text
            } else {
                Form::Null
            },
            text: text.unwrap_or_default().into(),
        }
    }
}

impl Filling {
    /// The missing values that are written as the first one is.
    fn plain_missing(&self) -> impl Iterator<Item = u32> {
        let mut odd = self.odd.iter().map(|(at, _)| *at).peekable();
        (0..).zip(&self.nulls).filter_map(move |(at, null)| {
            let odd = odd.next_if_eq(&at).is_some();
            (*null && !odd).then_some(at)
        })
    }

    /// How each value is written that is written the usual way for `form`. `system` gives
    /// that of the workbook, for the cells of one.
    fn usual_texts(
        &self,
        form: Form,
        system: impl Fn(usize) -> Option<DateSystem>,
    ) -> impl Iterator<Item = (u32, Odd)> {
        let mut odd = self.odd.iter().map(|(at, _)| *at).peekable();
        (0..self.len()).filter_map(move |index| {
            let at = index as u32;
            if odd.next_if_eq(&at).is_some() || self.nulls.get(index) == Some(&true) {
                return None;
            }
            Some((at, self.usual(index, form, &system)))
        })
    }

    /// The value at `index`, written the usual way for `form`.
    fn usual(&self, index: usize, form: Form, system: impl Fn(usize) -> Option<DateSystem>) -> Odd {
        let mut text = String::new();
        push_usual(self.growing.cell(index), form, system(index), &mut text);
        let text = text.into();
        Odd { form, text }
    }
}

impl Growing {
    fn cell(&self, index: usize) -> Cell<'_> {
        match self {
            Self::Boolean(all) => Cell::Boolean(all[index]),
            Self::Int64(all) => Cell::Int64(all[index]),
            Self::Decimal(all, scales) => {
                let each = scales.each.get(index).copied();
                let wide = scales
                    .wide
                    .binary_search_by_key(&(index as u32), |(at, _)| *at);
                Cell::Decimal(Decimal {
                    coefficient: wide.map_or(all[index].into(), |at| scales.wide[at].1),
                    scale: each.or(scales.one).unwrap_or(0),
                })
            }
            Self::Date(all) => Cell::Date(all[index]),
            Self::String(all) => Cell::String(all.text(index)),
            Self::Timestamp(all) => Cell::Timestamp(all.text(index)),
        }
    }
}

/// The items of `parts` one after another. A single part is not copied.
fn concatenate<T: Copy>(parts: Vec<Vec<T>>, rows: usize) -> Vec<T> {
    let mut parts = parts.into_iter();
    if parts.len() == 1 {
        return parts.next().expect("there is one part");
    }
    let mut all = Vec::with_capacity(rows);
    parts.for_each(|part| all.extend_from_slice(&part));
    all
}

fn join_cells(parts: Vec<Filling>, rows: usize) -> Cells {
    macro_rules! all {
        ($kind:ident) => {{
            let all = parts.into_iter().map(|part| match part.growing {
                Growing::$kind(all) => all,
                _ => unreachable!("the parts of a column have one type"),
            });
            all.collect::<Vec<_>>()
        }};
    }
    // A source without files has no parts. Nothing reads its values.
    match parts.first().map(|part| &part.growing) {
        None | Some(Growing::Boolean(_)) => Cells::Boolean(concatenate(all!(Boolean), rows)),
        Some(Growing::Int64(_)) => Cells::Int64(concatenate(all!(Int64), rows)),
        Some(Growing::Date(_)) => Cells::Date(concatenate(all!(Date), rows)),
        Some(Growing::String(_)) => Cells::String(Texts::join(all!(String))),
        Some(Growing::Timestamp(_)) => Cells::Timestamp(Texts::join(all!(Timestamp))),
        Some(Growing::Decimal(..)) => {
            let (coefficients, scales): (Vec<_>, Vec<_>) = parts
                .into_iter()
                .map(|part| match part.growing {
                    Growing::Decimal(coefficients, scales) => (coefficients, scales),
                    _ => unreachable!("the parts of a column have one type"),
                })
                .unzip();
            let lens: Vec<usize> = coefficients.iter().map(Vec::len).collect();
            Cells::Decimal(Decimals {
                scales: join_scales(&scales, &lens),
                coefficients: join_coefficients(coefficients, &scales, rows),
            })
        }
    }
}

fn join_coefficients(parts: Vec<Vec<i64>>, scales: &[GrowingScales], rows: usize) -> Coefficients {
    if scales.iter().all(|part| part.wide.is_empty()) {
        return Coefficients::Narrow(concatenate(parts, rows));
    }
    let mut all: Vec<i128> = Vec::with_capacity(rows);
    for (part, scales) in parts.iter().zip(scales) {
        let before = all.len();
        all.extend(part.iter().map(|value| i128::from(*value)));
        for (at, value) in &scales.wide {
            all[before + *at as usize] = *value;
        }
    }
    Coefficients::Wide(all)
}

fn join_scales(parts: &[GrowingScales], lens: &[usize]) -> Scales {
    let one = parts.iter().find_map(|part| part.one).unwrap_or(0);
    let same = |part: &GrowingScales| part.each.is_empty() && part.one.unwrap_or(one) == one;
    if parts.iter().all(same) {
        return Scales::One(one);
    }
    let mut each = Vec::with_capacity(lens.iter().sum());
    for (part, len) in parts.iter().zip(lens) {
        match part.each.is_empty() {
            true => each.resize(each.len() + len, part.one.unwrap_or(0)),
            false => each.extend_from_slice(&part.each),
        }
    }
    Scales::Each(each)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_read_as_the_standard_library_reads_them() {
        let texts = [
            "0",
            "7",
            "42",
            "-1",
            "007",
            "+5",
            "-0",
            "",
            "-",
            "+",
            "1.0",
            "1e3",
            " 1",
            "1 ",
            "123456789012345678",
            "-123456789012345678",
            "1234567890123456789",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "0000000000000000000000000001",
            "½",
            "--1",
            "1_000",
        ];
        for text in texts {
            let found = integer(text.as_bytes());
            assert_eq!(found.map(|(value, _)| value), text.parse().ok(), "{text}");
            if let Some((value, plain)) = found {
                assert_eq!(plain, value.to_string() == text, "{text}");
            }
        }
    }

    #[test]
    fn decimals_are_read_as_decimals_are_everywhere() {
        let texts = [
            "0",
            "7",
            "42.50",
            "-1.5",
            "007.10",
            "+5",
            "-0",
            "-0.00",
            "-0.01",
            "",
            ".5",
            "5.",
            "1.2.3",
            "1e3",
            " 1",
            "1,5",
            "123456789012345.678",
            "0.000000000000000001",
            "00",
            "-",
            "0.0",
            "00.5",
        ];
        for text in texts {
            let found = decimal(text.as_bytes());
            let expected = Decimal::parse(text).ok();
            let value = found.map(|(coefficient, scale, _)| Decimal {
                coefficient: coefficient.into(),
                scale,
            });
            let within = text.bytes().filter(u8::is_ascii_digit).count() <= 18;
            assert_eq!(value, expected.filter(|_| within), "{text}");
            if let Some((_, _, plain)) = found {
                let plain_text = crate::scalar::plain_text(text).unwrap();
                assert_eq!(plain, plain_text == text, "{text}");
                assert_eq!(value.unwrap().to_smolstr(), plain_text, "{text}");
            }
        }
    }

    fn column(data_type: Type, parts: &[&[Option<&str>]]) -> Column {
        let parts = parts.iter().map(|texts| {
            let mut filling = Filling::new(&data_type);
            for text in *texts {
                match text {
                    Some(text) => filling.push_text(text.as_bytes(), Form::Text).unwrap(),
                    None => filling.push_missing(None),
                }
            }
            filling
        });
        join_column(parts.collect(), Vec::new())
    }

    fn values(column: &Column) -> Vec<String> {
        let texts = (0..column.len()).map(|index| match column.cell(index).to_value() {
            crate::model::Value::Null => "null".to_owned(),
            value => match crate::adapters::plain_value(&value) {
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            },
        });
        texts.collect()
    }

    fn originals(column: &Column) -> Vec<serde_json::Value> {
        (0..column.len())
            .map(|i| column.original(i, 0, None))
            .collect()
    }

    #[test]
    fn parts_keep_scales_missing_values_and_how_values_are_written() {
        let decimals = column(
            Type::Decimal,
            &[
                &[Some("1.50"), Some("02.25")],
                &[],
                &[None, Some("3"), Some("4.5")],
                &[Some("+5.00")],
            ],
        );
        let expected = ["1.50", "2.25", "null", "3", "4.5", "5.00"];
        assert_eq!(values(&decimals), expected);
        let written = serde_json::json!(["1.50", "02.25", null, "3", "4.5", "+5.00"]);
        assert_eq!(serde_json::json!(originals(&decimals)), written);
        let one = column(Type::Decimal, &[&[Some("1.50")], &[None, Some("2.25")]]);
        let Cells::Decimal(one) = &one.cells else {
            panic!("the column has decimals")
        };
        assert_eq!(one.scales, Scales::One(2));
    }

    #[test]
    fn parts_written_in_two_forms_keep_them() {
        let mut numbers = Filling::new(&Type::Int64);
        numbers.push_number(b"1").unwrap();
        numbers.push_text(b"02", Form::Text).unwrap();
        let mut texts = Filling::new(&Type::Int64);
        texts.push_text(b"3", Form::Text).unwrap();
        texts.push_missing(None);
        texts.push_number(b"4").unwrap();
        texts.push_text(b"5", Form::Text).unwrap();
        texts.repeat(2);
        let column = join_column(vec![numbers, texts], Vec::new());
        assert_eq!(values(&column), ["1", "2", "3", "null", "4", "5", "5", "5"]);
        let written = serde_json::json!([1, "02", "3", null, 4, "5", "5", "5"]);
        assert_eq!(serde_json::json!(originals(&column)), written);
    }

    #[test]
    fn whole_columns_are_what_their_values_are_one_by_one() {
        let day = |text: &str| Day::parse(text.as_bytes()).unwrap();
        let decimals = Decimals {
            coefficients: Coefficients::Narrow(vec![150, 0, -7]),
            scales: Scales::One(2),
        };
        let cases = [
            (
                Type::Boolean,
                Cells::Boolean(vec![true, false, false]),
                ["true", "false", "false"],
            ),
            (Type::Int64, Cells::Int64(vec![-5, 0, 7]), ["-5", "0", "7"]),
            (
                Type::Decimal,
                Cells::Decimal(decimals),
                ["1.50", "0.00", "-0.07"],
            ),
            (
                Type::Date,
                Cells::Date(vec![day("2024-02-29"), Day::default(), day("0001-01-01")]),
                ["2024-02-29", "2023-01-01", "0001-01-01"],
            ),
        ];
        // Which of the values are missing: one, all or none.
        let missing = [vec![false, true, false], vec![true; 3], Vec::new()];
        for ((data_type, cells, texts), nulls) in cases
            .iter()
            .flat_map(|case| missing.iter().map(move |nulls| (case, nulls)))
        {
            if nulls.is_empty() && *data_type == Type::Date {
                continue;
            }
            let texts: Vec<Option<&str>> = (0..3)
                .map(|at| (nulls.get(at) != Some(&true)).then_some(texts[at]))
                .collect();
            let one_by_one = column(data_type.clone(), &[&texts]);
            let whole = Filling::of_cells(cells.clone(), nulls.clone(), Form::Text);
            assert_eq!(whole.len(), 3);
            let whole = join_column(vec![whole], Vec::new());
            assert_eq!(values(&whole), values(&one_by_one));
            assert_eq!(originals(&whole), originals(&one_by_one));
            assert!(whole.written.odd.is_empty());
        }
    }

    #[test]
    fn a_repeated_value_repeats_how_it_is_written() {
        let mut filling = Filling::new(&Type::Int64);
        filling.push_text(b"1", Form::Text).unwrap();
        filling.push_text(b"+7", Form::Text).unwrap();
        filling.repeat(1);
        filling.push_missing(Some("\\N"));
        filling.repeat(1);
        let column = join_column(vec![filling], Vec::new());
        assert_eq!(values(&column), ["1", "7", "7", "null", "null"]);
        let written = serde_json::json!(["1", "+7", "+7", "\\N", "\\N"]);
        assert_eq!(serde_json::json!(originals(&column)), written);
    }

    #[test]
    fn missing_values_keep_the_text_that_says_so() {
        let filled = |texts: &[Option<&str>]| {
            let mut filling = Filling::new(&Type::Int64);
            filling.push_text(b"1", Form::Text).unwrap();
            texts.iter().for_each(|text| filling.push_missing(*text));
            filling
        };
        let parts = vec![
            filled(&[]),
            filled(&[Some(""), Some("-"), Some("")]),
            filled(&[Some("-"), Some(""), None, Some("-")]),
            filled(&[None, Some("")]),
        ];
        let column = join_column(parts, Vec::new());
        let written = serde_json::json!([
            "1", "1", "", "-", "", "1", "-", "", null, "-", "1", null, ""
        ]);
        assert_eq!(serde_json::json!(originals(&column)), written);
        assert_eq!(column.written.odd.len(), 5);
    }

    #[test]
    fn how_much_a_column_holds_does_not_depend_on_its_parts() {
        let written = [
            ("7", Some(Form::Number)),
            ("8", Some(Form::Text)),
            ("-", None),
            ("+9", Some(Form::Text)),
            ("7.50", Some(Form::Number)),
            ("", None),
            ("-", None),
            ("8", Some(Form::Text)),
            ("7", Some(Form::Number)),
        ];
        for data_type in [Type::Decimal, Type::String] {
            let cut = |size: usize| {
                let parts = written.chunks(size).map(|part| {
                    let mut filling = Filling::new(&data_type);
                    for (text, form) in part {
                        match form {
                            Some(form) => filling.push_text(text.as_bytes(), *form).unwrap(),
                            None => filling.push_missing(Some(text)),
                        }
                    }
                    filling
                });
                join_column(parts.collect(), Vec::new())
            };
            let whole = cut(written.len());
            for size in 1..written.len() {
                let column = cut(size);
                assert_eq!(values(&column), values(&whole));
                assert_eq!(originals(&column), originals(&whole));
                assert_eq!(column.held_bytes(), whole.held_bytes(), "{size}");
            }
        }
    }
}
