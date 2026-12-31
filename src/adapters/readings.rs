//! Work out which types and formats read every value of one column, for someone who is
//! about to write a recipe.
//!
//! Every way to read a value is tried on every value, with the same code that a run reads
//! it with. Several can fit, as `01/02/2026` is a date with either the day or the month
//! first. All of them are reported, because the file does not say which is right.
use super::{
    formats::{DATE_FORMAT, DateFormat, Format, NUMBER_FORMAT, Negative, NumberFormat},
    values::value_from_text,
};
use crate::model::*;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

crate::names::names! {
    /// How a file holds a value, which is not yet what the value means.
    pub enum Stored {
        Text = "text",
        /// A JSON number, a number cell or a SQLite INTEGER.
        Number = "number",
        Boolean = "boolean",
        /// A cell that Excel shows as a date.
        Date = "date",
        /// A native timestamp column (Arrow/Parquet).
        Timestamp = "timestamp",
        /// A SQLite REAL, which is not exact.
        Real = "real",
        Blob = "blob",
        /// A cell with a spreadsheet error.
        Error = "error",
        /// A formula with no stored result. Formulas are not calculated.
        NoResult = "formula_without_result",
        /// A duration, or text that is not UTF-8. No type reads it.
        Other = "other",
    }
}

/// One value as the file has it. What a kind of value cannot show has an empty text.
#[derive(Clone, Copy)]
pub(super) struct Cell<'a> {
    pub(super) stored: Stored,
    pub(super) text: &'a str,
}

/// A type that reads every value of a column, with the settings its binding then needs.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Reading {
    #[serde(rename = "type", serialize_with = "type_word")]
    pub data_type: Type,
    /// Settings of the binding, each as it is written for one field.
    #[serde(flatten)]
    pub settings: BTreeMap<&'static str, Json>,
}

/// A report names a type by its word alone, where a recipe writes an object.
fn type_word<S: serde::Serializer>(
    data_type: &Type,
    to: S,
) -> std::result::Result<S::Ok, S::Error> {
    to.serialize_str(data_type.word())
}

/// The reading that fits most values of a column, when none but text fits all of them.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Nearly {
    #[serde(flatten)]
    pub reading: Reading,
    /// How many values it does not read, and where the first of them are.
    pub others: usize,
    pub places: Vec<String>,
}

/// How many places a report names for one fact.
pub(super) const PLACES: usize = 5;

/// The values one way of reading does not fit.
#[derive(Clone, Default)]
struct Misses {
    count: usize,
    places: Vec<String>,
}

impl Misses {
    /// Whether these are few enough of `values` for the rest to say what the column is.
    fn are_few(&self, values: usize) -> bool {
        self.count * 5 <= values
    }
    /// Note whether the latest of `values` fits. False once too many do not, so that a
    /// hopeless way is not tried on the rest of a long column.
    fn saw(&mut self, fits: bool, values: usize, place: &dyn Fn() -> String) -> bool {
        if fits {
            return true;
        }
        self.count += 1;
        if self.places.len() < PLACES {
            self.places.push(place());
        }
        self.count <= PLACES || self.are_few(values)
    }
}

/// The ways one column can still be read.
pub(super) struct Readings {
    adapter: Adapter,
    values: usize,
    plain: Vec<(Type, Misses)>,
    dates: Vec<(Dates, Misses)>,
    numbers: Numbers,
    stored: BTreeMap<Stored, usize>,
    /// A value such as `007`, which would lose its zeros as a number.
    leading_zero: bool,
    /// The most decimal places of a number cell.
    places: usize,
}

/// A date format to try: one that the binding declares, or one of [`DATES`].
#[derive(Clone)]
enum Dates {
    Declared(DateFormat),
    Known(usize),
}

impl Dates {
    fn format(&self) -> &DateFormat {
        match self {
            Self::Declared(format) => format,
            Self::Known(at) => &DATES[*at].format,
        }
    }
}

/// A date format that files are known to use. Formats of one `group` differ only in
/// whether they allow a number without its leading zero. The first is the stricter.
struct KnownDate {
    group: usize,
    format: DateFormat,
}

static DATES: LazyLock<Vec<KnownDate>> = LazyLock::new(|| {
    let mut dates: Vec<[String; 2]> = Vec::new();
    for mark in ['/', '-', '.'] {
        for year in ["YYYY", "YY"] {
            for [first, second] in [["DD", "MM"], ["MM", "DD"]] {
                dates.push([
                    format!("{first}{mark}{second}{mark}{year}"),
                    format!("{}{mark}{}{mark}{year}", &first[1..], &second[1..]),
                ]);
            }
        }
        dates.push([
            format!("YYYY{mark}MM{mark}DD"),
            format!("YYYY{mark}M{mark}D"),
        ]);
    }
    for mark in [' ', '-'] {
        for month in ["MMM", "MMMM"] {
            for year in ["YYYY", "YY"] {
                dates.push([
                    format!("DD{mark}{month}{mark}{year}"),
                    format!("D{mark}{month}{mark}{year}"),
                ]);
            }
        }
    }
    for month in ["MMM", "MMMM"] {
        dates.push([format!("{month} DD, YYYY"), format!("{month} D, YYYY")]);
    }
    dates.push(["YYYYMMDD".into(), "YYYYMMDD".into()]);
    let times = [
        ["", ""],
        [" HH:mm", " H:mm"],
        [" HH:mm:ss", " H:mm:ss"],
        [" HH:mm:ss.S", " H:mm:ss.S"],
        [" hh:mm A", " h:mm A"],
        [" hh:mm:ss A", " h:mm:ss A"],
        ["THH:mm", "THH:mm"],
        ["THH:mm:ss", "THH:mm:ss"],
        ["THH:mm:ss.S", "THH:mm:ss.S"],
        ["THH:mmZ", "THH:mmZ"],
        ["THH:mm:ssZ", "THH:mm:ssZ"],
        ["THH:mm:ss.SZ", "THH:mm:ss.SZ"],
    ];
    let mut known = Vec::new();
    for (group, (date, time)) in dates
        .iter()
        .flat_map(|date| times.iter().map(move |time| (date, time)))
        .enumerate()
    {
        let mut patterns: Vec<String> = Vec::new();
        for date in date {
            for time in time {
                let pattern = format!("{date}{time}");
                // A date as it is read without a format.
                if pattern != "YYYY-MM-DD" && !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
        known.extend(patterns.into_iter().map(|pattern| KnownDate {
            group,
            format: DateFormat::new(&pattern).expect("a known format is valid"),
        }));
    }
    known
});

/// Currency signs and codes, and `%`, that files write beside a number. A longer one
/// stands before one that it starts or ends with.
const SYMBOLS: &[&str] = &[
    "US$", "AU$", "NZ$", "CA$", "HK$", "A$", "C$", "S$", "R$", "$", "€", "£", "¥", "₹", "₩", "₺",
    "₽", "฿", "₫", "₪", "₴", "₦", "AUD", "USD", "EUR", "GBP", "NZD", "CAD", "JPY", "CNY", "INR",
    "CHF", "SEK", "NOK", "DKK", "SGD", "HKD", "ZAR", "BRL", "MXN", "PLN", "CZK", "HUF", "TRY",
    "THB", "IDR", "MYR", "PHP", "KRW", "AED", "SAR", "kr.", "kr", "zł", "Kč", "Ft", "Rs.", "Rs",
    "RM",
];

/// The number formats a column can still have. Which separators it uses are tried side by
/// side. Its symbol and its way to write a negative are taken from the first value that
/// has one, and do not change how the values before it read.
struct Numbers {
    formats: Vec<NumberWay>,
    /// Whether a value has a comma, without which `,` is not its decimal sign.
    comma: bool,
    /// Whether a value shows what a comma marks, as `12,5` and `1,250.50` do.
    comma_shown: bool,
    /// The first values with a comma that can mark thousands or decimals, as in `1,250`.
    comma_places: Vec<String>,
    marked_percent: bool,
    unmarked_number: bool,
}

/// What a comma marks in a number.
#[derive(Clone, Copy, PartialEq)]
enum Comma {
    Thousands,
    Decimals,
}

struct NumberWay {
    format: NumberFormat,
    declared: bool,
    /// Whether it is declared for this column, and so says what a comma is if it reads one.
    own: bool,
    /// Whether each value so far is a whole number.
    whole: bool,
    misses: Misses,
}

impl NumberWay {
    /// What a comma marks in this format, if it is one to try that has no other separator.
    fn comma(&self) -> Option<Comma> {
        match (self.format.thousands, self.format.decimal) {
            _ if self.declared => None,
            (Some(','), '.') => Some(Comma::Thousands),
            (None, ',') => Some(Comma::Decimals),
            _ => None,
        }
    }
}

/// A column whose commas can all mark thousands or decimals.
pub(super) struct UnclearComma<'a> {
    /// The format for each, as a binding writes it.
    pub(super) thousands: Json,
    pub(super) decimals: Json,
    pub(super) places: &'a [String],
}

impl Numbers {
    /// For the column `name`. A format that is declared for it comes before those that are
    /// declared for other fields.
    fn new(declared: &[(Option<String>, NumberFormat)], name: &str) -> Self {
        let way = |format, declared, own| NumberWay {
            format,
            declared,
            own,
            whole: true,
            misses: Misses::default(),
        };
        // The column of a JSON file is a pointer, and its field often has the name at the end.
        let last = name.rsplit('/').next();
        let own = |field: &Option<String>| {
            let field = field.as_deref();
            field.is_none_or(|field| field == name || Some(field) == last)
        };
        let declared = declared.iter();
        let mut formats: Vec<_> = declared
            .map(|(field, format)| way(format.clone(), true, own(field)))
            .collect();
        formats.sort_by_key(|way| !way.own);
        for thousands in [None, Some(','), Some('.'), Some(' '), Some('\'')] {
            for decimal in ['.', ','] {
                if thousands != Some(decimal) {
                    let format = NumberFormat {
                        thousands,
                        decimal,
                        symbol: None,
                        percent: false,
                        negative: Negative::Minus,
                    };
                    formats.push(way(format, false, false));
                }
            }
        }
        Self {
            formats,
            comma: false,
            comma_shown: false,
            comma_places: Vec::new(),
            marked_percent: false,
            unmarked_number: false,
        }
    }

    fn see(&mut self, text: &str, values: usize, place: &dyn Fn() -> String) {
        if self.formats.is_empty() {
            return;
        }
        // Every format reads a short run of digits as the same whole number.
        if (1..=18).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()) {
            self.unmarked_number = true;
            return;
        }
        self.comma |= text.contains(',');
        self.learn(text);
        let (mut as_thousands, mut as_decimals) = (false, false);
        self.formats.retain_mut(|way| {
            let plain = way.format.read(text);
            let fits = plain
                .as_deref()
                .is_some_and(|plain| crate::scalar::plain_text(plain).is_ok());
            if fits {
                if text.contains('%') {
                    self.marked_percent |=
                        way.format.percent || way.format.symbol.as_deref() == Some("%");
                } else {
                    self.unmarked_number = true;
                }
            }
            way.whole &= !fits || plain.is_some_and(|plain| plain.parse::<i64>().is_ok());
            match way.comma() {
                Some(Comma::Thousands) => as_thousands = fits,
                Some(Comma::Decimals) => as_decimals = fits,
                None => {}
            }
            way.misses.saw(fits, values, place)
        });
        self.comma_shown |= as_thousands != as_decimals;
        if as_thousands && as_decimals && text.contains(',') && self.comma_places.len() < PLACES {
            self.comma_places.push(place());
        }
    }

    /// Take the symbol or the negative sign from `text` if it is the first to have one,
    /// and is a number with it.
    fn learn(&mut self, text: &str) {
        let Some(way) = self.formats.iter().find(|way| !way.declared) else {
            return;
        };
        let (symbol, negative) = (way.format.symbol.clone(), way.format.negative);
        let text = text.trim();
        // Most values are digits with separators, and have nothing to learn from.
        let bare = |b: u8| b.is_ascii_digit() || matches!(b, b'.' | b',');
        if text.trim_start_matches('-').bytes().all(bare) {
            return;
        }
        let inner = text.trim_matches(['-', '+', '(', ')', ' ', '\u{a0}']);
        let mut found = (symbol.clone(), negative, way.format.percent);
        if symbol.is_none() && !way.format.percent {
            let symbol = |s: &&&str| inner.starts_with(**s) || inner.ends_with(**s);
            found.0 = SYMBOLS.iter().find(symbol).map(|s| s.to_string());
            found.2 = found.0.is_none() && inner.ends_with('%');
        }
        if negative == Negative::Minus {
            if text.contains('(') {
                found.1 = Negative::Brackets;
            } else if text.ends_with('-') {
                found.1 = Negative::TrailingMinus;
            }
        }
        if found == (symbol, negative, way.format.percent) {
            return;
        }
        let with_found = |way: &NumberWay| NumberFormat {
            symbol: found.0.clone(),
            negative: found.1,
            percent: found.2,
            ..way.format
        };
        let tried = self.formats.iter().filter(|way| !way.declared);
        if tried.map(with_found).any(|f| f.read(text).is_some()) {
            for way in self.formats.iter_mut().filter(|way| !way.declared) {
                way.format = with_found(way);
            }
        }
    }

    /// The formats in which a comma marks thousands and decimals, when both read the same
    /// values. None when another format reads more, or one that is declared for this column
    /// reads as many.
    fn unclear_comma(&self) -> Option<(&NumberWay, &NumberWay)> {
        if self.comma_shown || self.comma_places.is_empty() {
            return None;
        }
        let way = |comma| self.formats.iter().find(|way| way.comma() == Some(comma));
        let (thousands, decimals) = (way(Comma::Thousands)?, way(Comma::Decimals)?);
        let misses = thousands.misses.count;
        let settles =
            |way: &NumberWay| way.misses.count < misses || (way.own && way.misses.count == misses);
        let settled = self.formats.iter().any(settles);
        (!settled).then_some((thousands, decimals))
    }

    /// The formats to report. One that fits no better than a simpler one is left out, as
    /// is a decimal comma in a column without commas.
    fn found(&self) -> Vec<&NumberWay> {
        let found = self.formats.iter().filter(|way| {
            let NumberFormat {
                thousands, decimal, ..
            } = way.format;
            let simpler = |other: &&NumberWay| {
                !other.declared
                    && other.format.thousands.is_none()
                    && other.format.decimal == decimal
                    && other.misses.count <= way.misses.count
            };
            let separates = thousands.is_none() || !self.formats.iter().any(|w| simpler(&w));
            let comma = decimal == '.' || self.comma || thousands == Some('.');
            way.declared || (separates && comma)
        });
        let mut found: Vec<_> = found.collect();
        // Amounts seldom have three decimals in every value that has any.
        if self.unclear_comma().is_some() {
            found.sort_by_key(|way| way.format.decimal == ',');
        }
        found
    }
}

/// The formats a binding declares, for any of its fields. `inspect` has no recipe that says
/// which column a field reads, so each is tried on every column.
#[derive(Default)]
pub(super) struct Declared {
    dates: Vec<DateFormat>,
    /// Each with the name of its field, or without one when it is for the whole file.
    numbers: Vec<(Option<String>, NumberFormat)>,
    /// Whether the binding could declare any.
    has_formats: bool,
}

impl Declared {
    pub(super) fn from_binding(binding: &Binding) -> Result<Self> {
        let invalid = |setting: &str| {
            let setting = setting.to_owned();
            move |why: String| super::err("INVALID_BINDING", format!("{setting}: {why}"))
        };
        let of_table = binding.settings.get("mode").and_then(Json::as_str) == Some("table");
        let mut declared = Self {
            has_formats: match binding.adapter {
                Adapter::Sqlite => false,
                Adapter::Pdf => of_table,
                _ => true,
            },
            ..Self::default()
        };
        match binding.settings.get(DATE_FORMAT) {
            None => {}
            Some(Json::Object(fields)) => {
                for format in fields.values() {
                    let format = DateFormat::from_json(format).map_err(invalid(DATE_FORMAT))?;
                    declared.dates.push(format);
                }
            }
            Some(format) => declared
                .dates
                .push(DateFormat::from_json(format).map_err(invalid(DATE_FORMAT))?),
        }
        match binding.settings.get(NUMBER_FORMAT) {
            None => {}
            Some(Json::Object(fields)) if fields.values().any(Json::is_object) => {
                for (field, format) in fields {
                    let format = NumberFormat::from_json(format).map_err(invalid(NUMBER_FORMAT))?;
                    declared.numbers.push((Some(field.clone()), format));
                }
            }
            Some(format) => {
                let format = NumberFormat::from_json(format).map_err(invalid(NUMBER_FORMAT))?;
                declared.numbers.push((None, format));
            }
        }
        Ok(declared)
    }
}

impl Readings {
    /// For the column `name`.
    pub(super) fn new(adapter: Adapter, declared: &Declared, name: &str) -> Self {
        let plain = [
            Type::Boolean,
            Type::Date,
            Type::Timestamp,
            Type::Int64,
            Type::Decimal,
            Type::String,
        ];
        let (mut dates, mut numbers) = (Vec::new(), Numbers::new(&declared.numbers, name));
        if !declared.has_formats {
            numbers.formats.clear();
        } else {
            let declared = declared.dates.iter().cloned().map(Dates::Declared);
            dates.extend(declared.chain((0..DATES.len()).map(Dates::Known)));
        }
        Self {
            adapter,
            values: 0,
            plain: plain.map(|data_type| (data_type, Misses::default())).into(),
            dates: dates
                .into_iter()
                .map(|date| (date, Misses::default()))
                .collect(),
            numbers,
            stored: BTreeMap::new(),
            leading_zero: false,
            places: 0,
        }
    }

    pub(super) fn values(&self) -> usize {
        self.values
    }

    pub(super) fn stored(&self) -> &BTreeMap<Stored, usize> {
        &self.stored
    }

    /// The two formats of a column whose commas can all mark thousands or decimals. None
    /// for one that is not reported as a number.
    pub(super) fn unclear_comma(&self) -> Option<UnclearComma<'_>> {
        let (thousands, decimals) = self.numbers.unclear_comma()?;
        let number = !self.leading_zero && thousands.misses.are_few(self.values);
        number.then(|| UnclearComma {
            thousands: thousands.format.setting(),
            decimals: decimals.format.setting(),
            places: &self.numbers.comma_places,
        })
    }

    pub(super) fn mixed_percentages(&self) -> bool {
        self.numbers.marked_percent && self.numbers.unmarked_number
    }

    /// Try every way that is left on the next value, which is at `place`.
    pub(super) fn see(&mut self, cell: Cell<'_>, place: &dyn Fn() -> String) {
        self.values += 1;
        *self.stored.entry(cell.stored).or_default() += 1;
        let (adapter, values) = (self.adapter, self.values);
        if cell.stored == Stored::Text {
            let digits = cell.text.trim_start_matches(['-', '+']).as_bytes();
            self.leading_zero |= matches!(digits, [b'0', b'0'..=b'9', ..]);
        }
        if cell.stored == Stored::Number {
            let places = cell.text.split_once('.').map_or(0, |(_, p)| p.len());
            self.places = self.places.max(places);
        }
        self.plain.retain_mut(|(data_type, misses)| {
            let fits = reads(adapter, cell, data_type, Format::Plain).is_some();
            misses.saw(fits, values, place)
        });
        self.dates.retain_mut(|(date, misses)| {
            let format = Format::Date(date.format());
            let fits = reads(adapter, cell, &Type::Date, format).is_some();
            misses.saw(fits, values, place)
        });
        match cell.stored {
            Stored::Text => self.numbers.see(cell.text, values, place),
            // A number that needs no format is read beside text that does.
            Stored::Number => {
                let fits = reads(adapter, cell, &Type::Decimal, Format::Plain).is_some();
                self.numbers.unmarked_number |= fits;
                let whole = reads(adapter, cell, &Type::Int64, Format::Plain).is_some();
                self.numbers.formats.retain_mut(|way| {
                    way.whole &= !fits || whole;
                    way.misses.saw(fits, values, place)
                });
            }
            _ => self
                .numbers
                .formats
                .retain_mut(|way| way.misses.saw(false, values, place)),
        }
        if self.dates.is_empty() {
            self.dates.shrink_to_fit();
        }
    }

    /// Every way that is left, the likeliest first, with the values it does not fit.
    fn ways(&self) -> Vec<(Reading, &Misses)> {
        let count = |stored| self.stored.get(&stored).copied().unwrap_or(0);
        let reading = |data_type: Type, settings: &[(&'static str, Json)]| Reading {
            data_type,
            settings: settings.iter().cloned().collect(),
        };
        let plain = |wanted: Type| self.plain.iter().find(|(t, _)| *t == wanted);
        let date_cells: &[_] = match count(Stored::Date) {
            0 => &[],
            _ => &[("excel_dates", Json::Bool(true))],
        };
        // A run rounds a number cell to the declared places, and these leave it as it is.
        let number_cells: &[_] = match self.adapter {
            Adapter::Xlsx if count(Stored::Number) > 0 => &[(
                "decimal_quantization",
                json!({"scale": self.places, "rounding": "half_even"}),
            )],
            _ => &[],
        };
        let mut ways = Vec::new();
        let boolean = plain(Type::Boolean).map(|(_, misses)| (reading(Type::Boolean, &[]), misses));
        // SQLite has no true or false, and a column of 0 and 1 may be a count.
        let (first, last) = match self.adapter {
            Adapter::Sqlite => (None, boolean),
            _ => (boolean, None),
        };
        ways.extend(first);

        let without_format = plain(Type::Date);
        if let Some((_, misses)) = without_format {
            ways.push((reading(Type::Date, date_cells), misses));
        }
        if let Some((_, misses)) = plain(Type::Timestamp) {
            ways.push((reading(Type::Timestamp, &[]), misses));
        }
        // Date cells need no format, so only text or digits can show one.
        let has_text = count(Stored::Text) > 0 || count(Stored::Number) > 0;
        if has_text && without_format.is_none_or(|(_, misses)| misses.count > 0) {
            let mut best: Vec<(Option<usize>, &DateFormat, &Misses)> = Vec::new();
            for (date, misses) in &self.dates {
                let group = match date {
                    Dates::Declared(_) => None,
                    Dates::Known(at) => Some(DATES[*at].group),
                };
                let same = best
                    .iter_mut()
                    .find(|(other, ..)| group.is_some() && *other == group);
                match same {
                    Some(same) if same.2.count <= misses.count => {}
                    Some(same) => *same = (group, date.format(), misses),
                    None => best.push((group, date.format(), misses)),
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            for (_, format, misses) in best {
                if seen.insert(&format.pattern) {
                    let mut settings = vec![(DATE_FORMAT, Json::from(format.pattern.as_str()))];
                    settings.extend_from_slice(date_cells);
                    ways.push((reading(Type::Date, &settings), misses));
                }
            }
        }

        if !self.leading_zero {
            if let Some((_, misses)) = plain(Type::Int64) {
                ways.push((reading(Type::Int64, &[]), misses));
            }
            let without_format = plain(Type::Decimal);
            if let Some((_, misses)) = without_format {
                ways.push((reading(Type::Decimal, number_cells), misses));
            }
            let mut seen = Vec::new();
            for way in self.numbers.found() {
                let setting = way.format.setting();
                // The format that only forgives spaces around a number.
                let simple = setting.as_object().is_some_and(serde_json::Map::is_empty);
                let no_better = || without_format.is_some_and(|(_, m)| m.count <= way.misses.count);
                if simple && no_better() || seen.contains(&setting) {
                    continue;
                }
                let format = [(NUMBER_FORMAT, setting.clone())];
                if way.whole {
                    ways.push((reading(Type::Int64, &format), &way.misses));
                }
                let settings = [&format, number_cells].concat();
                ways.push((reading(Type::Decimal, &settings), &way.misses));
                seen.push(setting);
            }
        }
        ways.extend(last);
        if let Some((_, misses)) = plain(Type::String) {
            ways.push((reading(Type::String, &[]), misses));
        }
        ways
    }

    /// The readings that fit every value, the likeliest first. None for a column without
    /// values. Beside them, the one that nearly does when only text fits all.
    pub(super) fn finish(&self) -> (Vec<Reading>, Option<Nearly>) {
        if self.values == 0 {
            return (Vec::new(), None);
        }
        let ways = self.ways();
        let fit: Vec<_> = ways
            .iter()
            .filter(|(_, misses)| misses.count == 0)
            .map(|(reading, _)| reading.clone())
            .collect();
        let nearly = ways
            .into_iter()
            .filter(|(reading, misses)| {
                reading.data_type != Type::String && misses.are_few(self.values)
            })
            .min_by_key(|(_, misses)| misses.count)
            .filter(|_| fit.iter().all(|reading| reading.data_type == Type::String))
            .map(|(reading, misses)| Nearly {
                reading,
                others: misses.count,
                places: misses.places.clone(),
            });
        (fit, nearly)
    }
}

/// The value that `cell` has as `data_type`, or None when a run would refuse it.
fn reads(adapter: Adapter, cell: Cell<'_>, data_type: &Type, format: Format<'_>) -> Option<Value> {
    let text = cell.text;
    let parsed = |format| {
        let field = Field {
            path: String::new(),
            data_type: data_type.clone(),
            nullable: false,
            header: false,
        };
        value_from_text(Some(text), "", &field, format).ok()
    };
    match (cell.stored, data_type) {
        // SQLite keeps whole numbers and booleans as INTEGER.
        (Stored::Text, Type::Int64 | Type::Boolean) if adapter == Adapter::Sqlite => None,
        (Stored::Text, _) => parsed(format),
        (Stored::Number, Type::Int64) if adapter == Adapter::Xlsx => {
            // Beyond 2^53 a stored double no longer identifies one integer.
            let exact = |n: &i64| n.unsigned_abs() < 1 << 53;
            text.parse()
                .ok()
                .filter(exact)
                .and_then(|_| parsed(Format::Plain))
        }
        (Stored::Number, Type::Int64 | Type::Decimal) => parsed(Format::Plain),
        // Digits alone can be a date, such as 20261231.
        (Stored::Number, Type::Date) if adapter.reads_json() => match format {
            Format::Date(_) => parsed(format),
            _ => None,
        },
        (Stored::Number, Type::Boolean) if adapter == Adapter::Sqlite => {
            let value = ["0", "1"].iter().position(|known| *known == text)? == 1;
            Some(Value::Boolean { value })
        }
        (Stored::Boolean, Type::Boolean) => parsed(Format::Plain),
        (Stored::Date, Type::Date) => parsed(Format::Plain),
        (Stored::Timestamp, Type::Timestamp) => parsed(Format::Plain),
        _ => None,
    }
}

/// A [`Reading`] ready to read values with, to compare keys as a run compares them.
pub(super) struct Reader {
    adapter: Adapter,
    data_type: Type,
    date: Option<DateFormat>,
    number: Option<NumberFormat>,
}

impl Reader {
    pub(super) fn new(adapter: Adapter, reading: &Reading) -> Self {
        let setting = |name| reading.settings.get(name);
        Self {
            adapter,
            data_type: reading.data_type.clone(),
            date: setting(DATE_FORMAT).and_then(|f| DateFormat::from_json(f).ok()),
            number: setting(NUMBER_FORMAT).and_then(|f| NumberFormat::from_json(f).ok()),
        }
    }

    /// The value of `cell`. One that the reading does not fit is taken as it is written.
    pub(super) fn value(&self, cell: Cell<'_>) -> Value {
        let format = match (&self.date, &self.number) {
            (Some(date), _) => Format::Date(date),
            (_, Some(number)) => Format::Number(number),
            _ => Format::Plain,
        };
        reads(self.adapter, cell, &self.data_type, format).unwrap_or_else(|| Value::String {
            value: cell.text.into(),
        })
    }
}
