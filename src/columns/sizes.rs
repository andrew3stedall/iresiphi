//! What the records of a table count toward a run's limits: the same as if the run held
//! each of them by itself, or its key record, so that the limits mean the same whichever
//! way a source is held.
use super::sheets::without_zeros;
use super::{
    At, Cell, Cells, Coefficients, Column, DateSystem, Form, Scales, Table, TextCells, Texts,
    Vector, View,
};
use crate::admission::string_size;
use crate::model::SourceReference;
use crate::scalar::Decimal;
use std::ops::Range;

/// The lengths of the texts of some values together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lengths {
    /// How many values there are, without the missing ones.
    values: usize,
    /// Bytes of their texts.
    text: usize,
    /// Bytes of their texts between the quotes of a JSON string.
    escaped: usize,
    /// How many texts have 255 bytes or more, whose length takes more room in a key record.
    long: usize,
}

/// The least length that takes more than one byte in a key record.
const LONG: usize = u8::MAX as usize;
/// The bytes such a length takes more.
const LONG_EXTRA: usize = size_of::<u64>();

/// How many digits `number` has.
#[inline]
pub(crate) fn digits(number: u64) -> usize {
    const POWERS: [u64; 20] = {
        let mut powers = [0; 20];
        let mut power = 1u64;
        let mut at = 1;
        while at < 20 {
            power *= 10;
            powers[at] = power;
            at += 1;
        }
        powers
    };
    // 1233 / 4096 is just above the logarithm of two, so the guess is right or one too many.
    let guess = ((64 - (number | 1).leading_zeros()) as usize * 1233) >> 12;
    guess + usize::from(number >= POWERS[guess])
}

/// The sum of the digits of each number from `first` on, `count` of them.
fn digits_of_run(first: u64, count: usize) -> usize {
    let (mut from, mut left, mut sum) = (first, count as u64, 0);
    while left > 0 {
        let len = digits(from);
        // The first number with one digit more, when there is one.
        let next = 10u64.checked_pow(len as u32).unwrap_or(u64::MAX);
        let same = left.min(next - from);
        sum += len * same as usize;
        left -= same;
        from += same;
    }
    sum
}

/// The bytes of the text of a decimal.
fn decimal_len(value: Decimal) -> usize {
    let scale = usize::from(value.scale);
    let point = usize::from(scale > 0);
    let sign = usize::from(value.coefficient < 0);
    wide_digits(value.coefficient).max(scale + 1) + point + sign
}

/// The size of a missing value as a typed JSON value.
pub(crate) const NULL_SIZE: usize = br#"{"kind":"null"}"#.len();

/// The size of a value of `cells` as a typed JSON value, beside its text.
pub(super) fn kind_size(cells: &Cells) -> usize {
    match cells {
        // `true` and `false` have no quotes.
        Cells::Boolean(_) => br#"{"kind":"boolean","value":}"#.len(),
        Cells::Int64(_) => br#"{"kind":"int64","value":""}"#.len(),
        Cells::Decimal(_) => br#"{"kind":"decimal","value":""}"#.len(),
        Cells::Date(_) => br#"{"kind":"date","value":""}"#.len(),
        Cells::String(_) => br#"{"kind":"string","value":""}"#.len(),
        Cells::Timestamp(_) => br#"{"kind":"timestamp","value":""}"#.len(),
    }
}

impl Vector {
    /// The size of one value as a typed JSON value, beside its text.
    pub(crate) fn kind_size(&self) -> usize {
        kind_size(&self.column.cells)
    }

    /// The size of the first `rows` values as typed JSON values together.
    pub(crate) fn json_size(&self, rows: usize) -> usize {
        let kind = kind_size(&self.column.cells);
        let of_all =
            |missing: usize, text: usize| missing * NULL_SIZE + (rows - missing) * kind + text;
        match &self.at {
            At::From(start) => {
                let lengths = self.column.lengths(*start..start + rows);
                of_all(rows - lengths.values, lengths.escaped)
            }
            At::One(_) => match self.present(0) {
                Some(_) => of_all(0, rows * text_size(self.cell(0))),
                None => rows * NULL_SIZE,
            },
            At::Each(..) => {
                let (mut missing, mut text) = (0, 0);
                for row in 0..rows {
                    match self.present(row) {
                        Some(at) => text += text_size(self.column.cell(at)),
                        None => missing += 1,
                    }
                }
                of_all(missing, text)
            }
        }
    }
}

/// The bytes that the text of a value takes in a JSON string, without the quotes.
#[inline]
pub(super) fn text_size(value: Cell<'_>) -> usize {
    match value {
        Cell::Null => 0,
        Cell::Boolean(value) => 5 - usize::from(value),
        Cell::Int64(value) => digits(value.unsigned_abs()) + usize::from(value < 0),
        Cell::Decimal(value) => decimal_len(value),
        Cell::Date(_) => 10,
        Cell::String(value) | Cell::Timestamp(value) => string_size(value) as usize - 2,
    }
}

/// The sum of `lens` without those that `nulls` marks.
#[inline(always)]
fn sum_of(lens: impl Iterator<Item = usize>, nulls: Option<&[bool]>) -> usize {
    match nulls {
        None => lens.sum(),
        Some(nulls) => {
            let lens = lens.zip(nulls);
            lens.map(|(len, null)| if *null { 0 } else { len }).sum()
        }
    }
}

/// The sum of what `of` gives for the text of each record in `rows`, without those that
/// `nulls` marks.
#[inline(always)]
fn sum_of_texts(
    texts: &Texts,
    rows: Range<usize>,
    nulls: Option<&[bool]>,
    of: impl Fn(View) -> usize,
) -> usize {
    match &texts.cells {
        TextCells::Viewed(views) => sum_of(views[rows].iter().map(|view| of(*view)), nulls),
        TextCells::Coded { codes, values } => {
            let of_code: Vec<usize> = values.iter().map(|view| of(*view)).collect();
            sum_of(
                codes[rows].iter().map(|code| of_code[*code as usize]),
                nulls,
            )
        }
    }
}

impl Column {
    fn lengths(&self, rows: Range<usize>) -> Lengths {
        let nulls = self.nulls.as_deref().map(|nulls| &nulls[rows.clone()]);
        let missing = nulls.map_or(0, |nulls| nulls.iter().filter(|null| **null).count());
        let values = rows.len() - missing;
        let short = |text: usize| Lengths {
            values,
            text,
            escaped: text,
            long: 0,
        };
        match &self.cells {
            Cells::Boolean(all) => {
                let lens = all[rows].iter().map(|value| 5 - usize::from(*value));
                short(sum_of(lens, nulls))
            }
            Cells::Int64(all) => {
                let len = |value: &i64| digits(value.unsigned_abs()) + usize::from(*value < 0);
                short(sum_of(all[rows].iter().map(len), nulls))
            }
            Cells::Date(_) => short(values * 10),
            Cells::Decimal(all) => {
                let len = |digits: usize, negative: bool, scale: u8| {
                    let point = usize::from(scale > 0);
                    digits.max(usize::from(scale) + 1) + point + usize::from(negative)
                };
                let narrow =
                    |value: i64, scale| len(digits(value.unsigned_abs()), value < 0, scale);
                short(match (&all.coefficients, &all.scales) {
                    (Coefficients::Narrow(all), Scales::One(scale)) => {
                        let values = all[rows].iter();
                        sum_of(values.map(|value| narrow(*value, *scale)), nulls)
                    }
                    (Coefficients::Narrow(all), Scales::Each(scales)) => {
                        let values = all[rows.clone()].iter().zip(&scales[rows]);
                        sum_of(values.map(|(value, scale)| narrow(*value, *scale)), nulls)
                    }
                    (Coefficients::Wide(_), _) => {
                        sum_of(rows.map(|row| decimal_len(all.at(row))), nulls)
                    }
                })
            }
            Cells::String(texts) | Cells::Timestamp(texts) => {
                let text = sum_of_texts(texts, rows.clone(), nulls, View::len);
                let more = match texts.arena.plain_in_json() {
                    true => 0,
                    false => sum_of_texts(texts, rows.clone(), nulls, |view| {
                        string_size(texts.arena.text(view)) as usize - 2 - view.len()
                    }),
                };
                let long = |view: View| usize::from(view.len() >= LONG);
                Lengths {
                    values,
                    text,
                    escaped: text + more,
                    long: sum_of_texts(texts, rows, nulls, long),
                }
            }
        }
    }

    /// The JSON size of the values in `rows`, and of how the source writes them, in the
    /// maps of their records. `numbers` has the digits that a workbook puts in each cell's
    /// name, together.
    fn json_size(&self, rows: Range<usize>, numbers: usize) -> u128 {
        let count = rows.len();
        let lengths = self.lengths(rows.clone());
        let kind = kind_size(&self.cells);
        let missing = count - lengths.values;
        let typed = lengths.values * kind + lengths.escaped + missing * NULL_SIZE;
        let form = self.written.form;
        let sheet = self.written.sheet.as_ref();
        // What each form takes beside the text that is written.
        let beside = Form::ALL.map(|form| match (sheet, form) {
            (Some(sheet), _) => sheet.cell_size(form, self.is_decimal()),
            (None, Form::Text) => 2,
            (None, Form::Null) => 4,
            (None, Form::Number | Form::Boolean | Form::Serial | Form::Bit) => 0,
        });
        let written_size =
            |form: Form, text: &str| beside[form as usize] + string_size(text) as usize - 2;
        let texts = match (sheet, form) {
            (Some(sheet), Form::Number | Form::Serial) => {
                self.number_lengths(sheet.system, rows.clone())
            }
            (_, Form::Bit) => lengths.values,
            _ => lengths.escaped,
        };
        let written = lengths.values * beside[form as usize] + texts;
        let empty = match &self.written.missing {
            Some(text) => written_size(Form::Text, text),
            None => written_size(Form::Null, ""),
        };
        let numbers = if sheet.is_some() { numbers } else { 0 };
        let mut size = typed + written + missing * empty + numbers;
        for (at, odd) in self.odd_in(&rows) {
            // It was counted as though it were written the usual way.
            let index = *at as usize;
            let usual = if self.is_null(index) {
                empty
            } else {
                let mut text = String::new();
                self.written.push_usual(self.cell(index), form, &mut text);
                written_size(form, &text)
            };
            size = size + written_size(odd.form, &odd.text) - usual;
        }
        size as u128
    }

    /// How long the numbers are together that the cells in `rows` usually hold for these
    /// values, in a workbook that counts days as `system`.
    fn number_lengths(&self, system: DateSystem, rows: Range<usize>) -> usize {
        let len = |row: usize| match self.cell(row) {
            Cell::Decimal(value) => decimal_len(without_zeros(value)),
            Cell::Date(day) => {
                let number = system.number(day);
                digits(number.unsigned_abs()) + usize::from(number < 0)
            }
            other => text_size(other),
        };
        rows.map(len).sum()
    }

    fn odd_in(&self, rows: &Range<usize>) -> &[(u32, super::Odd)] {
        let odd = &self.written.odd;
        let from = odd.partition_point(|(at, _)| (*at as usize) < rows.start);
        let to = odd.partition_point(|(at, _)| (*at as usize) < rows.end);
        &odd[from..to]
    }

    /// The memory it takes.
    fn held_bytes(&self) -> usize {
        let cells = match &self.cells {
            Cells::Boolean(all) => all.len(),
            Cells::Int64(all) => size_of_val(&**all),
            Cells::Date(all) => size_of_val(&**all),
            Cells::Decimal(all) => {
                let scales = match &all.scales {
                    Scales::One(_) => 0,
                    Scales::Each(all) => all.len(),
                };
                scales
                    + match &all.coefficients {
                        Coefficients::Narrow(all) => size_of_val(&**all),
                        Coefficients::Wide(all) => size_of_val(&**all),
                    }
            }
            Cells::String(texts) | Cells::Timestamp(texts) => texts.held_bytes(),
        };
        let odd = self.written.odd.iter();
        let odd: usize = odd.map(|one| size_of_val(one) + one.1.text.len()).sum();
        cells + self.nulls.as_ref().map_or(0, Vec::len) + odd
    }
}

fn wide_digits(number: i128) -> usize {
    match u64::try_from(number.unsigned_abs()) {
        Ok(number) => digits(number),
        Err(_) => number.unsigned_abs().ilog10() as usize + 1,
    }
}

impl Table {
    /// What the records in `rows` count as records held whole: their size in the JSON
    /// transport.
    pub(crate) fn whole_size(&self, rows: Range<usize>) -> u128 {
        let numbers = self.places().number_digits(rows.clone());
        let names: u128 = self.names().iter().map(|name| string_size(name) + 1).sum();
        // The commas of the two maps, and their braces.
        let commas = self.names().len().saturating_sub(1) as u128;
        let maps = 2 * (names + commas + 2);
        let fixed = |file: &SourceReference| {
            br#"{"fields":,"reference":{"source":,"binding":,"fingerprint":,"location":},"raw":}"#
                .len() as u128
                + string_size(&file.source)
                + string_size(&file.binding)
                + string_size(&file.fingerprint)
                + maps
        };
        let files = self.places().files_in(rows.clone());
        let fixed: u128 = files.map(|(count, file)| count as u128 * fixed(file)).sum();
        let columns = self.columns().iter();
        let columns: u128 = columns.map(|c| c.json_size(rows.clone(), numbers)).sum();
        fixed + self.places().location_sizes(rows) as u128 + columns
    }

    /// What the key records of the records in `rows` count, when they keep the fields at
    /// `columns`.
    pub(crate) fn key_size(&self, columns: &[usize], rows: Range<usize>) -> usize {
        let values = columns.iter().map(|&at| {
            let column = &self.columns()[at];
            let lengths = column.lengths(rows.clone());
            let has_text = !matches!(column.cells, Cells::Boolean(_));
            let text = lengths.values + lengths.text + LONG_EXTRA * lengths.long;
            rows.len() + if has_text { text } else { 0 }
        });
        let values: usize = values.sum();
        let places = self.places();
        let locations = rows.len() + places.location_bytes(rows.clone());
        let long = LONG_EXTRA * places.long_locations(rows.clone(), LONG);
        values + locations + long + rows.len() * size_of::<u32>()
    }

    /// The memory the table takes.
    pub(crate) fn held_bytes(&self) -> usize {
        let columns = self.columns().iter().map(|column| column.held_bytes());
        columns.sum::<usize>() + self.places().held_bytes()
    }
}

impl super::Places {
    /// How long the locations of the records in `rows` are together.
    fn location_bytes(&self, rows: Range<usize>) -> usize {
        let runs = self.runs(rows).map(|(rows, before, first)| {
            before * rows.len() + first.map_or(0, |first| digits_of_run(first, rows.len()))
        });
        runs.sum()
    }

    /// The size that the locations of the records in `rows` have as JSON strings together.
    pub(crate) fn location_sizes(&self, rows: Range<usize>) -> usize {
        let escapes = |text: &str| string_size(text) as usize - 2 - text.len();
        let steps: usize = self.step_texts().map(escapes).sum();
        let files = self.files_in(rows.clone());
        let files = files.map(|(count, file)| count * (steps + escapes(&file.location)));
        files.sum::<usize>() + self.location_bytes(rows.clone()) + 2 * rows.len()
    }

    /// The digits of the numbers that the records in `rows` have in their innermost arrays,
    /// together.
    fn number_digits(&self, rows: Range<usize>) -> usize {
        let runs = self.runs(rows);
        let digits = |first, count| digits_of_run(first, count);
        runs.map(|(rows, _, first)| first.map_or(0, |first| digits(first, rows.len())))
            .sum()
    }

    /// How many of the records in `rows` have a location of `len` bytes or more.
    fn long_locations(&self, rows: Range<usize>, len: usize) -> usize {
        let runs = self.runs(rows).map(|(rows, before, first)| {
            // Past the longest number nothing more can be found one by one.
            if before + 20 < len {
                return 0;
            }
            let long = |nth: usize| {
                let number = first.map_or(0, |first| digits(first + nth as u64));
                before + number >= len
            };
            (0..rows.len()).filter(|nth| long(*nth)).count()
        });
        runs.sum()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        FilePlaces, Filling, FromNumber, Nest, Part, Places, SheetColumn, Span, Spans, Steps, apart,
    };
    use super::*;
    use crate::model::Type;
    use crate::scalar::Rounding;

    #[test]
    fn digits_are_counted_as_they_are_written() {
        let mut numbers = vec![0, u64::MAX, u64::MAX - 1];
        for power in 0..20 {
            let power = 10u64.pow(power);
            numbers.extend([power - 1, power, power + 1, power.saturating_mul(3)]);
        }
        for number in numbers {
            assert_eq!(digits(number), number.to_string().len(), "{number}");
        }
        for (first, count) in [(0, 0), (0, 1), (7, 5), (0, 1234), (95, 10), (999, 2)] {
            let numbers = first..first + count as u64;
            let expected: usize = numbers.map(|number| number.to_string().len()).sum();
            assert_eq!(digits_of_run(first, count), expected, "{first} {count}");
        }
        assert_eq!(wide_digits(-i128::from(u64::MAX) * 10), 21);
    }

    /// What the cells of a workbook hold, in the order of [`TYPES`]. One that starts with an
    /// equals sign holds a number.
    fn push_cell(column: &mut Filling, data_type: &Type, text: &str) {
        let Some(number) = text.strip_prefix('=') else {
            return match text {
                "true" => column.push_boolean(true).unwrap(),
                _ => column.push_text(text.as_bytes(), Form::Text).unwrap(),
            };
        };
        let (into, form) = match data_type {
            Type::Date => (FromNumber::Day(DateSystem::From1904), Form::Serial),
            Type::Int64 => (FromNumber::Whole, Form::Number),
            _ => {
                let into = FromNumber::Decimal {
                    places: 2,
                    rounding: Rounding::HalfEven,
                };
                (into, Form::Number)
            }
        };
        let file = [number.as_bytes(), &[0; 16]].concat();
        let span = [Span::new(0, number.len())];
        let texts = Spans::new(&file, &[], &span, 1);
        assert_eq!(column.push_numbers(texts, into, form), 1);
    }

    const TYPES: [Type; 6] = [
        Type::Boolean,
        Type::Date,
        Type::Decimal,
        Type::Int64,
        Type::String,
        Type::String,
    ];

    fn table(sheet: bool, texts: &[[Option<&str>; 6]], nested: bool) -> Table {
        let types = TYPES;
        let names = ["b", "da\"te", "de", "i", "s", "t"].map(String::from);
        // The records are read by two threads, from two files.
        let parts = texts.chunks(3).enumerate().map(|(file, rows)| {
            let mut columns: Vec<_> = types.iter().map(Filling::new).collect();
            for row in rows {
                for ((column, data_type), text) in columns.iter_mut().zip(&types).zip(row) {
                    match text {
                        None if sheet => column.push_missing(None),
                        None => column.push_missing(Some("")),
                        Some("N/A") => column.push_missing(Some("N/A")),
                        Some(text) if sheet => push_cell(column, data_type, text),
                        Some(text) => column.push_text(text.as_bytes(), Form::Text).unwrap(),
                    }
                }
            }
            let rows = rows.len();
            let nest = Nest {
                ends: vec![1, rows as u32],
                around: vec![9, 12],
            };
            let nest = if nested { nest } else { Nest::default() };
            let place = FilePlaces {
                file,
                rows,
                elements: 100,
                nest,
                ..FilePlaces::default()
            };
            Part {
                columns,
                files: vec![place],
            }
        });
        let steps = Steps {
            before: match nested {
                true => vec!["/a \"b\"/".into(), "/b/".into()],
                false => vec!["record:".into()],
            },
            first: if nested { 0 } else { 9 },
        };
        let files = (1..=2).map(|number| SourceReference {
            source: "a \"source\"".into(),
            binding: "b".into(),
            fingerprint: "f".repeat(number * 7).as_str().into(),
            location: format!("file:{number} "),
        });
        let names = std::sync::Arc::new(names.to_vec());
        let (columns, places) = apart(parts.collect());
        let places = Places::new(steps, files.collect(), places);
        let columns = columns.into_iter().zip('A'..).map(|(parts, letter)| {
            let cells = SheetColumn {
                position: 0,
                label: format!("a \"sheet\"!{letter}"),
                system: DateSystem::From1904,
                quantization: serde_json::json!({"rounding": "half_even", "scale": 2}),
            };
            match sheet {
                true => Column::join_cells(parts, cells),
                false => Column::join(parts),
            }
        });
        Table::new(names, columns.collect(), texts.len(), places)
    }

    #[test]
    fn records_count_what_they_count_when_each_is_held_by_itself() {
        let long = "long ".repeat(60);
        let texts = [
            [
                Some("true"),
                Some("2024-02-29"),
                Some("-0.05"),
                Some("-12"),
                Some("a"),
                Some("b"),
            ],
            [
                Some("false"),
                None,
                Some("007.10"),
                Some("+3"),
                Some("a\"\n"),
                Some("N/A"),
            ],
            [None, Some("N/A"), None, None, None, None],
            [
                Some("true"),
                Some("1999-12-31"),
                Some("12345678901234567"),
                Some("0"),
                Some(&long),
                Some("ü"),
            ],
            [
                Some("true"),
                Some("1999-12-31"),
                Some("0.000"),
                Some("99999"),
                Some(""),
                Some("x"),
            ],
        ];
        let sheet = |rows: &[[&'static str; 6]]| -> Vec<[Option<&str>; 6]> {
            let cells = rows.iter().cycle().take(5);
            cells
                .map(|row| row.map(|text| (text != "blank").then_some(text)))
                .collect()
        };
        // All decimals and integers here are written in an unusual way.
        let of_texts = sheet(&[
            ["true", "2024-02-29", "007", "+3", "a\"b", "x"],
            ["false", "1999-12-31", "+0.50", "0009", "c", "ü"],
        ]);
        let of_numbers = sheet(&[
            ["true", "=45351", "=12.5", "=3", "a\"b", "blank"],
            ["blank", "=0", "=0.125", "=-1200", "c", "ü"],
        ]);
        let of_both = sheet(&[
            ["blank", "=45351", "=12.5", "=3", "", "blank"],
            ["true", "0000-01-01", "12.50", "blank", "a\"b", "x"],
            ["true", "blank", "blank", "12", "c", "x"],
        ]);
        let tables = [
            table(false, &texts, false),
            table(false, &texts, true),
            table(true, &of_texts, false),
            table(true, &of_numbers, false),
            table(true, &of_both, false),
        ];
        for table in tables {
            let rows: Vec<_> = (0..table.len()).map(|index| table.row(index)).collect();
            for range in [0..5, 0..3, 1..4, 3..5, 4..5, 2..2] {
                let whole = rows[range.clone()]
                    .iter()
                    .map(crate::admission::row_json_size);
                let expected: usize = whole.sum();
                assert_eq!(
                    table.whole_size(range.clone()),
                    expected as u128,
                    "{range:?}"
                );
                for keep in [vec![], vec![0, 1, 2, 3, 4, 5], vec![3, 4]] {
                    let names = keep.iter().map(|&at| table.names()[at].clone());
                    let names = std::sync::Arc::new(names.collect::<Vec<_>>());
                    let keys = rows[range.clone()].iter().map(|row| {
                        let mut key = Vec::new();
                        crate::spill::encode_key(&mut key, row, &names);
                        crate::held::key_size(&key)
                    });
                    let expected: usize = keys.sum();
                    assert_eq!(table.key_size(&keep, range.clone()), expected, "{range:?}");
                }
                for len in [0, 15, 16, 17, 19, 20, 21, 60] {
                    let locations = rows[range.clone()]
                        .iter()
                        .map(|row| &row.reference.location);
                    let expected = locations.filter(|location| location.len() >= len).count();
                    let found = table.places().long_locations(range.clone(), len);
                    assert_eq!(found, expected, "{range:?} {len}");
                }
            }
        }
    }
}
