//! Find the cells in the rows of a workbook's sheet: the column of each, what it holds, and
//! where that stands.
//!
//! A program writes the cells of a column alike. So what stands between the address of a
//! cell and its value is compared, all of it at once, with what stood there in the rows
//! before. Only what is new is looked at byte by byte.
use super::scan::{Digits, PADDING, any_of, block, from_byte, same, word};
use super::shared_texts::put_beside;
use super::sheet::is_range;
use super::workbook::Shows;
use super::xml_text::{decoded, element_end, raw_text, trimmed};
use super::{GiveUp, Read, SHORT};
use crate::columns::Span;
use smallvec::SmallVec;

pub(super) const ROW: &[u8; 8] = br#"<row r=""#;

/// What a cell holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Blank,
    Text,
    /// The number of a text that cells share.
    Shared,
    /// A number, by how the style of the cell shows it.
    Number,
    Date,
    Duration,
    Boolean,
    /// What says that a formula has no result.
    Error,
    /// Elements that have a text, which Calamine has to read.
    Asked,
}

/// How many cells there are, how far they go, and how large their formulas can get.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Extent {
    cells: usize,
    /// The numbers of the last row and the last column with a cell.
    rows: usize,
    columns: usize,
    /// Cells with a formula that others have too. Calamine makes a copy for each.
    shared_formulas: usize,
    /// The bytes of the longest such formula.
    longest_shared: usize,
}

impl Extent {
    pub(super) fn and(self, other: Self) -> Self {
        Self {
            cells: self.cells + other.cells,
            rows: self.rows.max(other.rows),
            columns: self.columns.max(other.columns),
            shared_formulas: self.shared_formulas + other.shared_formulas,
            longest_shared: self.longest_shared.max(other.longest_shared),
        }
    }

    /// About the most that the copies of shared formulas can take.
    pub(super) fn formula_copies(self) -> usize {
        self.shared_formulas.saturating_mul(self.longest_shared)
    }

    /// Whether neither the cells nor the range that they are in are more than `most`.
    pub(super) fn fits(self, most: usize) -> bool {
        let range = self.rows.checked_mul(self.columns);
        self.cells <= most && range.is_some_and(|cells| cells <= most)
    }
}

/// Eight bytes or fewer, to compare with those of a text at once.
#[derive(Clone, Copy)]
struct Word {
    bytes: u64,
    len: usize,
}

impl Word {
    fn new(text: &[u8]) -> Read<Self> {
        let mut bytes = [0; 8];
        let own = bytes.get_mut(..text.len()).ok_or(GiveUp)?;
        own.copy_from_slice(text);
        Ok(Self {
            bytes: u64::from_le_bytes(bytes),
            len: text.len(),
        })
    }

    #[inline(always)]
    fn is_at(self, text: &[u8], at: usize) -> bool {
        // What follows them is shifted out.
        (word(text, at) ^ self.bytes) << (64 - 8 * self.len) == 0
    }
}

/// The number of a row, and its digits up to the quote after them.
#[derive(Clone, Copy)]
pub(super) struct Number {
    pub(super) number: u32,
    digits: Word,
}

impl Number {
    /// This gives up on a number of more digits than any row has.
    pub(super) fn new(number: u32) -> Read<Self> {
        let digits = Word::new(format!("{number}\"").as_bytes())?;
        Ok(Self { number, digits })
    }

    #[inline(always)]
    pub(super) fn next(self) -> Read<Self> {
        let number = self.number + 1;
        if self.number % 10 == 9 {
            return Self::new(number);
        }
        let mut digits = self.digits;
        digits.bytes += 1 << (8 * (digits.len - 2));
        Ok(Self { number, digits })
    }

    /// The number of the row whose digits are at byte `at`. It is probably `next`.
    #[inline(always)]
    fn read(text: &[u8], at: usize, next: Self) -> Read<Self> {
        if next.digits.is_at(text, at) {
            return Ok(next);
        }
        let digits = Digits::of(word(text, at));
        if !(1..8).contains(&digits.count()) {
            return Err(GiveUp);
        }
        let other = Self::new(digits.value())?;
        // One that is written another way is left to others.
        (other.number > 0 && other.digits.is_at(text, at))
            .then_some(other)
            .ok_or(GiveUp)
    }
}

/// What the bytes between the address of a cell and its value say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// There is no value, and the cell ends with them.
    Nothing,
    /// The value is what the `v` element has.
    Value(Kind),
    /// The same after an `f` element, whose name is the last of the bytes.
    Formula(Kind),
    /// It is what the one `t` element has. Spaces around the text may be no part of it.
    Inline { trims: bool },
    /// It is what other elements in `is` say together.
    Runs,
}

/// Bytes that stood between the address of a cell and its value.
struct Way {
    bytes: [u8; PADDING],
    len: usize,
    /// The bits of the bytes that are not its own.
    after: [u32; 2],
    holds: Holds,
}

impl Way {
    #[inline(always)]
    fn is_at(&self, found: &[u8; PADDING]) -> bool {
        let own = self.bytes.as_chunks::<32>().0;
        let found = found.as_chunks::<32>().0;
        let half = |nth: usize| same(&own[nth], &found[nth]) | self.after[nth] == u32::MAX;
        half(0) && (self.len <= 32 || half(1))
    }

    /// Look at what stands between the address of a cell and its value.
    fn read(bytes: &[u8; PADDING], styles: &[Shows]) -> Read<Self> {
        let mut rest = &bytes[..];
        let (mut style, mut of_type) = (None, None);
        while let [b' ', name @ (b's' | b't'), b'=', b'"', value @ ..] = rest {
            let end = value.iter().position(|byte| *byte == b'"').ok_or(GiveUp)?;
            let attribute = if *name == b's' {
                &mut style
            } else {
                &mut of_type
            };
            if attribute.replace(&value[..end]).is_some() {
                return Err(GiveUp);
            }
            rest = &value[end + 1..];
        }
        let shows = match style {
            None => Some(Shows::Number),
            Some(digits) => styles.get(style_of(digits)?).copied(),
        };
        let mut goes_on_with = |expected: &[u8]| {
            let after = rest.strip_prefix(expected);
            rest = after.unwrap_or(rest);
            after.is_some()
        };
        let empty = [&b"/>"[..], b" />", b"></c>"];
        let holds = if empty.into_iter().any(&mut goes_on_with) {
            match of_type.unwrap_or(b"n") {
                b"n" | b"s" | b"b" | b"e" | b"d" | b"str" | b"inlineStr" => Holds::Nothing,
                _ => return Err(GiveUp),
            }
        } else if let Some(has_formula) = [(&b"><v>"[..], false), (b"><f", true)]
            .into_iter()
            .find_map(|(next, has_formula)| goes_on_with(next).then_some(has_formula))
        {
            let kind = match of_type.unwrap_or(b"n") {
                b"n" => match shows.ok_or(GiveUp)? {
                    Shows::Number => Kind::Number,
                    Shows::Date => Kind::Date,
                    Shows::Duration => Kind::Duration,
                },
                b"s" => Kind::Shared,
                b"b" => Kind::Boolean,
                b"str" => Kind::Text,
                b"e" => Kind::Error,
                _ => return Err(GiveUp),
            };
            match has_formula {
                true => Holds::Formula(kind),
                false => Holds::Value(kind),
            }
        } else if of_type == Some(b"inlineStr") && goes_on_with(b"><is>") {
            if goes_on_with(TRIMMED) {
                Holds::Inline { trims: true }
            } else if goes_on_with(PRESERVED) {
                Holds::Inline { trims: false }
            } else {
                Holds::Runs
            }
        } else {
            return Err(GiveUp);
        };
        let len = PADDING - rest.len();
        Ok(Self {
            bytes: *bytes,
            len,
            after: [from_byte(len), from_byte(len.saturating_sub(32))],
            holds,
        })
    }
}

fn style_of(digits: &[u8]) -> Read<usize> {
    let known = (1..=6).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit);
    let digits = std::str::from_utf8(digits).ok().filter(|_| known);
    digits.ok_or(GiveUp)?.parse().map_err(|_| GiveUp)
}

/// The start of an element that has a text.
const TRIMMED: &[u8] = b"<t>";
const PRESERVED: &[u8] = b"<t xml:space=\"preserve\">";
/// What follows the value of a cell.
const VALUE_END: u64 = u64::from_le_bytes(*b"</v></c>");
const TEXT_END: &[u8; 4] = b"</t>";
const INLINE_END: &[u8; 13] = b"</t></is></c>";
const RUNS_END: &[u8] = b"</is></c>";
const FORMULA_END: &[u8; 4] = b"</f>";
/// What six bytes at once are.
const SIX: u64 = 0xffff_ffff_ffff;
const CELL: u64 = u64::from_le_bytes(*b"<c r=\"\0\0");
const ROW_END: u64 = u64::from_le_bytes(*b"</row>\0\0");

/// Columns with one letter or two.
const COLUMNS: usize = 26 + 26 * 26;
/// The most ways that are remembered.
const MOST_WAYS: usize = 64;

/// Goes through rows of a sheet from cell to cell. [`PADDING`] zeros follow the text that it
/// reads, so what goes on past its end is not taken for anything else.
pub(super) struct Finder<'a> {
    styles: &'a [Shows],
    field_bytes: usize,
    ways: Vec<Way>,
    /// The way of the last cell in each column.
    last: [u8; COLUMNS],
    /// What stood between the number of a row and its cells, and whether it had any.
    rows: Vec<(Vec<u8>, bool)>,
    last_row: usize,
    /// Texts that do not stand in the sheet the way they are.
    pub(super) beside: Vec<u8>,
    /// Whether it found a cell that is [`Kind::Asked`].
    pub(super) asks: bool,
    /// The columns of the cells with a formula in the last row, and whether it found any.
    pub(super) formulas: Vec<usize>,
    pub(super) has_formulas: bool,
    pub(super) extent: Extent,
}

impl<'a> Finder<'a> {
    pub(super) fn new(styles: &'a [Shows], field_bytes: usize) -> Self {
        Self {
            styles,
            field_bytes,
            ways: Vec::new(),
            last: [0; COLUMNS],
            rows: Vec::new(),
            last_row: 0,
            beside: Vec::new(),
            asks: false,
            formulas: Vec::new(),
            has_formulas: false,
            extent: Extent::default(),
        }
    }

    /// Go past the start of the row at byte `at`. Gives its number, which is probably
    /// `next`, and whether its cells follow. If not, the row is gone past.
    #[inline(always)]
    pub(super) fn row(
        &mut self,
        text: &[u8],
        at: &mut usize,
        next: Number,
    ) -> Read<(Number, bool)> {
        if word(text, *at) != u64::from_le_bytes(*ROW) {
            return Err(GiveUp);
        }
        let number = Number::read(text, *at + ROW.len(), next)?;
        let place = *at + ROW.len() + number.digits.len;
        let rest = &text[place..];
        let (len, has_cells) = match self.rows.get(self.last_row) {
            Some((way, has_cells)) if rest.starts_with(way) => (way.len(), *has_cells),
            _ => self.other_row(rest)?,
        };
        *at = place + len;
        if !has_cells {
            *at = after_spaces(text, *at)?;
        }
        Ok((number, has_cells))
    }

    #[inline(never)]
    fn other_row(&mut self, rest: &[u8]) -> Read<(usize, bool)> {
        let known = self.rows.iter().position(|(way, _)| rest.starts_with(way));
        self.last_row = match known {
            Some(nth) => nth,
            None => {
                let (len, has_cells) = row_way(rest)?;
                if self.rows.len() == MOST_WAYS {
                    self.rows.clear();
                }
                self.rows.push((rest[..len].to_vec(), has_cells));
                self.rows.len() - 1
            }
        };
        let (way, has_cells) = &self.rows[self.last_row];
        Ok((way.len(), *has_cells))
    }

    /// Give each cell of row `row` to `found`, and go past the end of the row. The first one
    /// is at byte `at`. They come from left to right.
    #[inline(always)]
    pub(super) fn cells(
        &mut self,
        text: &[u8],
        at: &mut usize,
        row: Number,
        mut found: impl FnMut(usize, Kind, Span),
    ) -> Read<()> {
        let mut place = *at;
        let (mut next, mut count) = (0, 0);
        self.formulas.clear();
        loop {
            let start = word(text, place);
            if start & SIX != CELL {
                if start & SIX == ROW_END {
                    break;
                }
                // Some programs start a line here.
                let after = after_spaces(text, place)?;
                if after == place {
                    return Err(GiveUp);
                }
                place = after;
                continue;
            }
            let [.., first, second] = start.to_le_bytes();
            let (first, second) = (first.wrapping_sub(b'A'), second.wrapping_sub(b'A'));
            if first >= 26 {
                return Err(GiveUp);
            }
            let (column, letters) = match second < 26 {
                true => (26 * (usize::from(first) + 1) + usize::from(second), 2),
                false => (usize::from(first), 1),
            };
            place += 6 + letters;
            if column < next || !row.digits.is_at(text, place) {
                return Err(GiveUp);
            }
            next = column + 1;
            count += 1;
            place += row.digits.len;
            let (len, holds) = self.way(text, place, column)?;
            let start = place + len;
            let (kind, span, end) = match holds {
                Holds::Nothing => (Kind::Blank, Span::default(), start),
                Holds::Value(kind) => self.value(text, start, kind)?,
                Holds::Formula(kind) => {
                    let start = self.after_formula(text, start)?;
                    self.formulas.push(column);
                    self.has_formulas = true;
                    self.value(text, start, kind)?
                }
                Holds::Inline { trims } => self.inline(text, start, trims)?,
                Holds::Runs => self.runs(text, start)?,
            };
            place = end;
            found(column, kind, span);
        }
        *at = after_spaces(text, place + 6)?;
        if count > 0 {
            self.extent = self.extent.and(Extent {
                cells: count,
                rows: row.number as usize,
                columns: next,
                ..Extent::default()
            });
        }
        Ok(())
    }

    /// The value of a cell in its `v` element, whose content starts at byte `start`.
    #[inline(always)]
    fn value(&mut self, text: &[u8], start: usize, kind: Kind) -> Read<(Kind, Span, usize)> {
        if kind == Kind::Text {
            return self.string(text, start);
        }
        let end = value_end(text, start);
        let len = end - start;
        if len == 0 || len > self.field_bytes || word(text, end) != VALUE_END {
            return Err(GiveUp);
        }
        Ok((kind, Span::new(start, len), end + 8))
    }

    /// Go past the rest of an `f` element whose name ends at byte `at`, and give where the
    /// content of the `v` element after it starts. Calamine reads the formula later, so this
    /// gives up on one that it could fail to read.
    fn after_formula(&mut self, text: &[u8], at: usize) -> Read<usize> {
        let (mut place, mut names) = (at, SmallVec::<[&[u8]; 4]>::new());
        let (mut is_shared, mut number) = (false, None);
        while text[place] == b' ' {
            let rest = &text[place + 1..];
            let name = rest.iter().take_while(|byte| byte.is_ascii_alphanumeric());
            let (name, rest) = rest.split_at(name.count());
            let value = rest.strip_prefix(b"=\"").ok_or(GiveUp)?;
            let is_plain = |byte: &&u8| **byte >= b' ' && !b"\"<>&".contains(*byte);
            let (value, rest) = value.split_at(value.iter().take_while(is_plain).count());
            if name.is_empty() || names.contains(&name) || rest.first() != Some(&b'"') {
                return Err(GiveUp);
            }
            match name {
                b"t" => is_shared = value == b"shared",
                b"si" => number = Some(value),
                b"ref" if !is_range(value) => return Err(GiveUp),
                _ => {}
            }
            names.push(name);
            place += 1 + name.len() + 2 + value.len() + 1;
        }
        // Calamine makes room for as many formulas as the number says.
        let is_small = |number: &[u8]| {
            (1..=6).contains(&number.len()) && number.iter().all(u8::is_ascii_digit)
        };
        if is_shared && !number.is_some_and(is_small) {
            return Err(GiveUp);
        }
        self.extent.shared_formulas += usize::from(is_shared);
        let end = if text[place..].starts_with(b"/>") {
            place + 2
        } else if text[place] == b'>' {
            let raw = raw_text(text, place + 1)?;
            let own = &text[place + 1..raw.end];
            if own.len() > self.field_bytes || !text[raw.end..].starts_with(FORMULA_END) {
                return Err(GiveUp);
            }
            if !raw.plain {
                let before = self.beside.len();
                self.decoded(own, false)?.ok_or(GiveUp)?;
                self.beside.truncate(before);
            }
            if is_shared {
                self.extent.longest_shared = self.extent.longest_shared.max(own.len());
            }
            raw.end + FORMULA_END.len()
        } else {
            return Err(GiveUp);
        };
        match text[end..].starts_with(b"<v>") {
            true => Ok(end + 3),
            false => Err(GiveUp),
        }
    }

    /// How long what stands between the address of a cell and its value is, and what it says.
    #[inline(always)]
    fn way(&mut self, text: &[u8], at: usize, column: usize) -> Read<(usize, Holds)> {
        let bytes = text[at..].first_chunk().ok_or(GiveUp)?;
        match self.ways.get(usize::from(self.last[column])) {
            Some(way) if way.is_at(bytes) => Ok((way.len, way.holds)),
            _ => self.other_way(bytes, column),
        }
    }

    #[inline(never)]
    fn other_way(&mut self, bytes: &[u8; PADDING], column: usize) -> Read<(usize, Holds)> {
        let known = self.ways.iter().position(|way| way.is_at(bytes));
        let nth = match known {
            Some(nth) => nth,
            None => {
                let way = Way::read(bytes, self.styles)?;
                if self.ways.len() == MOST_WAYS {
                    self.ways.clear();
                }
                self.ways.push(way);
                self.ways.len() - 1
            }
        };
        self.last[column] = nth as u8;
        Ok((self.ways[nth].len, self.ways[nth].holds))
    }

    /// The text in the only `t` element of a cell, which starts at byte `start`.
    #[inline(always)]
    fn inline(&mut self, text: &[u8], start: usize, trims: bool) -> Read<(Kind, Span, usize)> {
        let raw = raw_text(text, start)?;
        let len = raw.end - start;
        if !text[raw.end..].starts_with(INLINE_END) || len > self.field_bytes {
            return Err(GiveUp);
        }
        let end = raw.end + INLINE_END.len();
        if raw.plain {
            let (spaces, len) = match trims {
                true => trimmed(text, start, len),
                false => (0, len),
            };
            return Ok((Kind::Text, Span::new(start + spaces, len), end));
        }
        if let Some(span) = self.decoded(&text[start..raw.end], trims)? {
            return Ok((Kind::Text, span, end));
        }
        self.asks = true;
        let tag = if trims { TRIMMED } else { PRESERVED };
        let element = start - tag.len()..raw.end + TEXT_END.len();
        Ok((Kind::Asked, Span::new(element.start, element.len()), end))
    }

    /// The text in the `v` element of a cell. Spaces around it are part of it.
    #[inline(always)]
    fn string(&mut self, text: &[u8], start: usize) -> Read<(Kind, Span, usize)> {
        let raw = raw_text(text, start)?;
        let len = raw.end - start;
        if word(text, raw.end) != VALUE_END || len > self.field_bytes {
            return Err(GiveUp);
        }
        let end = raw.end + 8;
        if raw.plain {
            return Ok((Kind::Text, Span::new(start, len), end));
        }
        let own = &text[start..raw.end];
        if let Some(span) = self.decoded(own, false)? {
            return Ok((Kind::Text, span, end));
        }
        // It is read as the same text in a `t` element is.
        self.asks = true;
        let from = self.beside.len();
        for part in [PRESERVED, own, TEXT_END] {
            put_beside(&mut self.beside, part)?;
        }
        let len = self.beside.len() - from;
        Ok((Kind::Asked, Span::beside(from, len), end))
    }

    #[cold]
    fn decoded(&mut self, raw: &[u8], trims: bool) -> Read<Option<Span>> {
        if self.beside.len() + raw.len() > Span::MOST {
            return Err(GiveUp);
        }
        Ok(decoded(raw, trims, &mut self.beside))
    }

    /// The elements in the `is` of a cell.
    #[cold]
    fn runs(&mut self, text: &[u8], start: usize) -> Read<(Kind, Span, usize)> {
        let end = element_end(text, start, &RUNS_END[..5]).ok_or(GiveUp)?;
        if !text[end..].starts_with(RUNS_END) {
            return Err(GiveUp);
        }
        self.asks = true;
        let span = Span::new(start, end - start);
        Ok((Kind::Asked, span, end + RUNS_END.len()))
    }
}

/// Where a value at byte `at` ends: at the next tag. If the text ends before that, there.
#[inline(always)]
fn value_end(text: &[u8], at: usize) -> usize {
    let mut end = at;
    loop {
        let stops = any_of(block(text, end), [b'<', 0]);
        if stops != 0 {
            return end + stops.trailing_zeros() as usize;
        }
        end += 16;
    }
}

/// Where the text goes on after spaces that stand at byte `at`, if any do.
#[inline(always)]
pub(super) fn after_spaces(text: &[u8], at: usize) -> Read<usize> {
    let mut end = at;
    while matches!(text[end], b' ' | b'\t' | b'\r' | b'\n') {
        end += 1;
        // More are compared with the limit on the length of a text.
        if end - at > SHORT {
            return Err(GiveUp);
        }
    }
    Ok(end)
}

/// How long the rest of a start tag is that stands after the number of a row, and whether
/// cells follow it.
fn row_way(text: &[u8]) -> Read<(usize, bool)> {
    let mut rest = text;
    while let [b' ', attribute @ ..] = rest {
        let is_name = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_');
        let name = attribute.iter().take_while(|byte| is_name(byte)).count();
        let value = attribute[name..].strip_prefix(b"=\"");
        let value = value.filter(|_| name > 0 && attribute[..name] != *b"r");
        let Some(value) = value else { break };
        let is_plain = |byte: &u8| *byte >= b' ' && !b"\"<>&".contains(byte);
        let len = value.iter().take_while(|byte| is_plain(byte)).count();
        rest = value[len..].strip_prefix(b"\"").ok_or(GiveUp)?;
    }
    let ends = [(&b">"[..], true), (b"/>", false), (b" />", false)];
    let mut ends = ends.into_iter().filter(|(end, _)| rest.starts_with(end));
    let (end, has_cells) = ends.next().ok_or(GiveUp)?;
    Ok((text.len() - rest.len() + end.len(), has_cells))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Spans;

    /// The cells of rows from byte zero on: the row, the column, and what each holds.
    fn cells(rows: &str) -> Read<Vec<(u32, usize, Kind, String)>> {
        let mut text = rows.as_bytes().to_vec();
        text.resize(rows.len() + PADDING, 0);
        // Old text after the zeros is not read.
        text.extend_from_slice(b"</v></c></row><row r=\"1\"></row>");
        let styles = [Shows::Number, Shows::Date, Shows::Duration];
        let mut finder = Finder::new(&styles, 100);
        let (mut at, mut next) = (0, Number::new(1)?);
        let mut all = Vec::new();
        while text[at..].starts_with(ROW) {
            let (number, has_cells) = finder.row(&text, &mut at, next)?;
            next = number.next()?;
            let mut row = Vec::new();
            if has_cells {
                let found = |column, kind, span| row.push((column, kind, [span]));
                finder.cells(&text, &mut at, number, found)?;
            }
            for (column, kind, span) in row {
                let spans = Spans::new(&text, &finder.beside, &span, 1);
                let held = String::from_utf8(spans.text(0).to_vec()).unwrap();
                all.push((number.number, column, kind, held));
            }
        }
        match at == rows.len() {
            true => Ok(all),
            false => Err(GiveUp),
        }
    }

    fn of_row(rows: &str) -> Vec<(usize, Kind, String)> {
        let cells = cells(rows).unwrap_or_else(|_| panic!("{rows}"));
        let cells = cells.into_iter();
        cells
            .map(|(_, column, kind, held)| (column, kind, held))
            .collect()
    }

    #[test]
    fn a_cell_is_found_however_a_program_writes_it() {
        let cases = [
            ("<c r=\"A1\"><v>12.5</v></c>", Kind::Number, "12.5"),
            ("<c r=\"A1\" t=\"n\"><v>1</v></c>", Kind::Number, "1"),
            ("<c r=\"A1\" s=\"0\"><v>1</v></c>", Kind::Number, "1"),
            ("<c r=\"A1\" s=\"1\"><v>45351</v></c>", Kind::Date, "45351"),
            (
                "<c r=\"A1\" s=\"2\" t=\"n\"><v>0.5</v></c>",
                Kind::Duration,
                "0.5",
            ),
            ("<c r=\"A1\" t=\"s\"><v>7</v></c>", Kind::Shared, "7"),
            (
                "<c r=\"A1\" t=\"s\" s=\"99\"><v>7</v></c>",
                Kind::Shared,
                "7",
            ),
            ("<c r=\"A1\" t=\"b\"><v>1</v></c>", Kind::Boolean, "1"),
            (
                "<c r=\"A1\" t=\"str\"><v> a text of more than 16 bytes </v></c>",
                Kind::Text,
                " a text of more than 16 bytes ",
            ),
            ("<c r=\"A1\" t=\"str\"><v></v></c>", Kind::Text, ""),
            (
                "<c r=\"A1\" t=\"str\"><v> a &amp; b</v></c>",
                Kind::Text,
                " a & b",
            ),
            (
                "<c r=\"A1\" t=\"str\"><v>_x000D_</v></c>",
                Kind::Asked,
                "<t xml:space=\"preserve\">_x000D_</t>",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><t> a </t></is></c>",
                Kind::Text,
                "a",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><t></t></is></c>",
                Kind::Text,
                "",
            ),
            (
                "<c r=\"A1\" s=\"12345\" t=\"inlineStr\"><is><t xml:space=\"preserve\"> a </t></is></c>",
                Kind::Text,
                " a ",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><t> &lt;é&gt; </t></is></c>",
                Kind::Text,
                "<é>",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><t>_x000D_</t></is></c>",
                Kind::Asked,
                "<t>_x000D_</t>",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><t xml:space=\"preserve\">a\rb</t></is></c>",
                Kind::Asked,
                "<t xml:space=\"preserve\">a\rb</t>",
            ),
            (
                "<c r=\"A1\" t=\"inlineStr\"><is><r><t>a</t></r></is></c>",
                Kind::Asked,
                "<r><t>a</t></r>",
            ),
            ("<c r=\"A1\" t=\"inlineStr\"><is></is></c>", Kind::Asked, ""),
            ("<c r=\"A1\"><f>1</f><v>1</v></c>", Kind::Number, "1"),
            (
                "<c r=\"A1\" t=\"str\"><f>A2&amp;\"&lt;\"</f><v>x</v></c>",
                Kind::Text,
                "x",
            ),
            (
                "<c r=\"A1\"><f t=\"shared\" ref=\"A1:B9\" si=\"0\">A2</f><v>1</v></c>",
                Kind::Number,
                "1",
            ),
            (
                "<c r=\"A1\"><f t=\"shared\" si=\"0\"/><v>1</v></c>",
                Kind::Number,
                "1",
            ),
            (
                "<c r=\"A1\" t=\"e\"><f>1/0</f><v>#DIV/0!</v></c>",
                Kind::Error,
                "#DIV/0!",
            ),
            ("<c r=\"A1\" t=\"e\"><v>#N/A</v></c>", Kind::Error, "#N/A"),
            ("<c r=\"A1\"/>", Kind::Blank, ""),
            ("<c r=\"A1\" s=\"99\" />", Kind::Blank, ""),
            ("<c r=\"A1\" s=\"1\" t=\"s\"></c>", Kind::Blank, ""),
        ];
        for (cell, kind, held) in cases {
            let expected = (0, kind, held.to_owned());
            assert_eq!(
                of_row(&format!("<row r=\"1\">{cell}</row>")),
                [expected.clone()]
            );
            // The second time it is known.
            let other = "<c r=\"A2\"><v>1</v></c>";
            let third = cell.replace("A1", "B2");
            let rows = format!("<row r=\"1\">{cell}</row><row r=\"2\">{other}{third}</row>");
            let after = [
                (0, Kind::Number, "1".to_owned()),
                (1, kind, held.to_owned()),
            ];
            assert_eq!(of_row(&rows)[1..], after);
        }
    }

    #[test]
    fn a_cell_that_no_known_program_writes_is_left() {
        for cell in [
            "<c><v>1</v></c>",
            "<c r=\"A2\"><v>1</v></c>",
            "<c r=\"a1\"><v>1</v></c>",
            "<c r=\"A01\"><v>1</v></c>",
            "<c r=\"AAA1\"><v>1</v></c>",
            "<c r=\"1\"><v>1</v></c>",
            "<c r='A1'><v>1</v></c>",
            "<c r=\"A1\" ><v>1</v></c>",
            "<c r=\"A1\" cm=\"1\"><v>1</v></c>",
            "<c r=\"A1\" s=\"3\"><v>1</v></c>",
            "<c r=\"A1\" s=\"\"><v>1</v></c>",
            "<c r=\"A1\" s=\"1\" s=\"1\"><v>1</v></c>",
            "<c r=\"A1\" s=\"x\"/>",
            "<c r=\"A1\" t=\"&x;\"/>",
            "<c r=\"A1\"><f>1</f></c>",
            "<c r=\"A1\"><f>1</f><v></v></c>",
            "<c r=\"A1\"><f>1</f> <v>1</v></c>",
            "<c r=\"A1\"><f>1</b><v>1</v></c>",
            "<c r=\"A1\"><f>&x;</f><v>1</v></c>",
            "<c r=\"A1\"><f><!-- --></f><v>1</v></c>",
            "<c r=\"A1\"><f ca=1>1</f><v>1</v></c>",
            "<c r=\"A1\"><f ca=\"1\" ca=\"1\">1</f><v>1</v></c>",
            "<c r=\"A1\"><f t=\"shared\">1</f><v>1</v></c>",
            "<c r=\"A1\"><f t=\"shared\" si=\"1000000\"/><v>1</v></c>",
            "<c r=\"A1\"><f t=\"shared\" ref=\"A1:x\" si=\"0\">1</f><v>1</v></c>",
            "<c r=\"A1\"><fx>1</fx><v>1</v></c>",
            "<c r=\"A1\"><v/></c>",
            "<c r=\"A1\"><v></v></c>",
            "<c r=\"A1\" t=\"s\"><v></v></c>",
            "<c r=\"A1\"><v>1</v> </c>",
            "<c r=\"A1\"><v>1</b></c>",
            "<c r=\"A1\"><v>1",
            "<c r=\"A1\" t=\"d\"><v>2024-01-01</v></c>",
            "<c r=\"A1\" t=\"inlineStr\"><v>1</v></c>",
            "<c r=\"A1\"><is><t>a</t></is></c>",
            "<c r=\"A1\" t=\"inlineStr\"><is><t>a</t></is><v>1</v></c>",
            "<c r=\"A1\" t=\"inlineStr\"><is><t>a</b></is></c>",
            "<c r=\"A1\" t=\"inlineStr\"><is><r><t>a</t></r></is><f/></c>",
            "<c r=\"A1\" t=\"inlineStr\"><is><!-- --></is></c>",
            "<c r=\"A1\" t=\"str\"><v>a</t></c>",
            "<x:c r=\"A1\"><x:v>1</x:v></x:c>",
            "text",
            "                 <c r=\"A1\"/>",
        ] {
            assert_eq!(
                cells(&format!("<row r=\"1\">{cell}</row>")),
                Err(GiveUp),
                "{cell}"
            );
        }
        let long = |len: usize| {
            let text = "1".repeat(len);
            let number = format!("<c r=\"A1\"><v>{text}</v></c>");
            let string = format!("<c r=\"B1\" t=\"str\"><v>{text}</v></c>");
            let inline = format!("<c r=\"C1\" t=\"inlineStr\"><is><t>{text}</t></is></c>");
            [number, string, inline]
                .map(|cell| cells(&format!("<row r=\"1\">{cell}</row>")).is_ok())
        };
        assert_eq!(long(100), [true; 3]);
        assert_eq!(long(101), [false; 3]);
    }

    #[test]
    fn cells_are_in_the_column_that_their_letters_say() {
        let names = ["A", "B", "Z", "AA", "AZ", "BA", "ZZ"];
        let columns = [0, 1, 25, 26, 51, 52, 701];
        for (at, name) in names.into_iter().enumerate() {
            let rest: String = names[at..]
                .iter()
                .map(|name| format!("<c r=\"{name}7\"/>"))
                .collect();
            let found = of_row(&format!("<row r=\"7\">{rest}</row>"));
            let found: Vec<usize> = found.into_iter().map(|(column, ..)| column).collect();
            assert_eq!(found, columns[at..]);
            assert_eq!(found[0] as u32, columns[at] as u32);
            let letters = super::super::super::xlsx::column_letters(columns[at] as u32);
            assert_eq!(letters, name);
        }
        for wrong in ["<c r=\"B1\"/><c r=\"A1\"/>", "<c r=\"B1\"/><c r=\"B1\"/>"] {
            assert_eq!(cells(&format!("<row r=\"1\">{wrong}</row>")), Err(GiveUp));
        }
    }

    #[test]
    fn rows_have_numbers_and_what_programs_say_about_them() {
        let numbers = |rows: &str| -> Vec<u32> {
            cells(rows)
                .unwrap()
                .into_iter()
                .map(|(row, ..)| row)
                .collect()
        };
        let row =
            |number: u32, tag: &str| format!("<row r=\"{number}\"{tag}><c r=\"A{number}\"/></row>");
        let excel = " spans=\"1:3\" x14ac:dyDescent=\"0.25\"";
        let rows = [
            row(1, ""),
            row(2, excel),
            row(9, excel),
            row(10, ""),
            row(11, " ht=\"15\""),
            row(1_048_576, excel),
        ];
        assert_eq!(numbers(&rows.concat()), [1, 2, 9, 10, 11, 1_048_576]);
        let lines = "<row r=\"1\">\n<c r=\"A1\"/>\n <c r=\"B1\"/></row>\r\n<row r=\"2\"/>\n<row r=\"3\" ht=\"1\" /><row r=\"4\"></row>\n";
        assert_eq!(numbers(lines), [1, 1]);
        let many: Vec<String> = (1..=300)
            .map(|at| row(at, &format!(" ht=\"{}\"", at % 90)))
            .collect();
        assert_eq!(numbers(&many.concat()), Vec::from_iter(1..=300));
        for wrong in [
            "<row r=\"0\"></row>",
            "<row r=\"01\"></row>",
            "<row r=\"\"></row>",
            "<row r=\"A1\"></row>",
            "<row r=\"12345678\"></row>",
            "<row r=\"1\" r=\"2\"></row>",
            "<row r=\"1\" ht=15></row>",
            "<row r=\"1\" ht='15'></row>",
            "<row r=\"1\" ht=\"&lt;\"></row>",
            "<row r=\"1\" ht=\"a>\"></row>",
            "<row r=\"1\"  ></row>",
            "<row r=\"1\"",
            "<row r=\"1\"><c r=\"A1\"/>",
            "<row r=\"1\"></row>                 <row r=\"2\"/>",
        ] {
            assert_eq!(cells(wrong), Err(GiveUp), "{wrong}");
        }
    }

    #[test]
    fn many_ways_to_write_a_cell_are_all_read() {
        let mut rows = String::new();
        for row in 1..=400 {
            let style = row % 97;
            rows += &format!(
                "<row r=\"{row}\"><c r=\"A{row}\" s=\"{style}\" t=\"s\"><v>{row}</v></c></row>"
            );
        }
        let found = cells(&rows).unwrap();
        for (at, (row, column, kind, held)) in (1..).zip(found) {
            assert_eq!(
                (row, column, kind, held),
                (at, 0, Kind::Shared, at.to_string())
            );
        }
    }

    #[test]
    fn the_extent_counts_every_cell_and_the_range_around_them() {
        let rows = "<row r=\"2\"><c r=\"A2\"/><c r=\"C2\"><v>1</v></c></row><row r=\"9\"/><row r=\"12\"><c r=\"B12\"/></row>";
        let mut text = rows.as_bytes().to_vec();
        text.resize(rows.len() + PADDING, 0);
        let mut finder = Finder::new(&[], 100);
        let (mut at, mut next) = (0, Number::new(1).unwrap());
        while at < rows.len() {
            let (number, has_cells) = finder.row(&text, &mut at, next).unwrap();
            next = number.next().unwrap();
            if has_cells {
                finder.cells(&text, &mut at, number, |_, _, _| ()).unwrap();
            }
        }
        let expected = Extent {
            cells: 3,
            rows: 12,
            columns: 3,
            ..Extent::default()
        };
        assert_eq!(finder.extent, expected);
        assert!(expected.fits(36) && !expected.fits(35));
        assert!(
            !Extent {
                cells: 40,
                ..expected
            }
            .fits(39)
        );
        let far = Extent {
            rows: usize::MAX,
            ..expected
        };
        assert!(!far.fits(usize::MAX));
    }
}
