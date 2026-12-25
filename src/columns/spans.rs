//! Texts of many records at once, by where each stands in a file, and the numbers and dates
//! that short ones say. A text of up to 16 bytes is taken as one word, so reading it asks
//! nothing that a processor would have to guess, such as how long it is.
use super::Day;

/// Bytes that must follow the texts, so that a whole word can be read from where each starts.
const AFTER: usize = 16;

/// Where a text stands, in the text of a file or in one beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Span {
    start: u32,
    len: u32,
}

/// Set in the start of a text that stands beside the text of the file.
const BESIDE: u32 = 1 << 31;

impl Span {
    /// How far into a text a span can start.
    pub(crate) const MOST: usize = BESIDE as usize - 1;

    /// `len` bytes from `start` on, both at most [`Span::MOST`].
    #[inline(always)]
    pub(crate) fn new(start: usize, len: usize) -> Self {
        debug_assert!(start <= Self::MOST && len <= Self::MOST);
        Self {
            start: start as u32,
            len: len as u32,
        }
    }

    /// The same in the text that stands beside that of the file.
    pub(crate) fn beside(start: usize, len: usize) -> Self {
        let own = Self::new(start, len);
        Self {
            start: own.start | BESIDE,
            ..own
        }
    }

    #[inline(always)]
    pub(crate) fn start(self) -> usize {
        self.start as usize
    }

    #[inline(always)]
    pub(crate) fn len(self) -> usize {
        self.len as usize
    }

    #[inline(always)]
    pub(crate) fn end(self) -> usize {
        self.start() + self.len()
    }

    #[inline(always)]
    fn is_beside(self) -> bool {
        self.start & BESIDE != 0
    }
}

/// The texts of one column of some records.
#[derive(Clone, Copy)]
pub(crate) struct Spans<'t> {
    /// The text of a file, with 16 bytes or more after the last of these.
    text: &'t [u8],
    /// Texts that do not stand in the file the way they are.
    beside: &'t [u8],
    /// The spans of all columns, one record's after another's. The first is of this column.
    spans: &'t [Span],
    columns: usize,
}

impl<'t> Spans<'t> {
    /// The texts at the first of `spans`, and at every one that is `columns` after it.
    pub(crate) fn new(text: &'t [u8], beside: &'t [u8], spans: &'t [Span], columns: usize) -> Self {
        Self {
            text,
            beside,
            spans,
            columns,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.spans.len().div_ceil(self.columns)
    }

    /// The same from text `nth` on.
    pub(crate) fn after(self, nth: usize) -> Self {
        let spans = self.spans.get(nth * self.columns..).unwrap_or_default();
        Self { spans, ..self }
    }

    /// Only the first `count` texts.
    pub(crate) fn first(self, count: usize) -> Self {
        let end = self.spans.len().min(count * self.columns);
        let spans = &self.spans[..end];
        Self { spans, ..self }
    }

    pub(crate) fn text(&self, nth: usize) -> &'t [u8] {
        let span = self.spans[nth * self.columns];
        match span.is_beside() {
            true => &self.beside[(span.start & !BESIDE) as usize..][..span.len()],
            false => &self.text[span.start()..span.end()],
        }
    }

    /// The length of the longest.
    pub(crate) fn longest(&self) -> usize {
        let spans = self.spans.iter().step_by(self.columns);
        spans.map(|span| span.len()).max().unwrap_or(0)
    }

    /// The signed numbers that they are, as up to eight bytes with the highest one first.
    pub(crate) fn numbers(self) -> impl Iterator<Item = i64> {
        let spans = self.spans.iter().step_by(self.columns);
        spans.map(move |span| {
            let (text, start) = match span.is_beside() {
                true => (self.beside, (span.start & !BESIDE) as usize),
                false => (self.text, span.start()),
            };
            let word = text[start..]
                .first_chunk()
                .expect("sixteen bytes follow every text");
            let unused = 64 - 8 * span.len.clamp(1, 8);
            i64::from_be_bytes(*word) >> unused
        })
    }

    /// Whether each of them is valid UTF-8.
    pub(crate) fn are_valid(&self) -> bool {
        let ascii = |placed: Placed<'_>| match placed.len() {
            0..=AFTER => {
                let unused = 128 - 8 * placed.len() as u32;
                let own = u128::MAX.checked_shr(unused).unwrap_or(0);
                placed.word() & own & all(0x80) == 0
            }
            _ => placed.bytes().is_ascii(),
        };
        let spans = self.spans.iter().step_by(self.columns);
        spans.enumerate().all(|(nth, span)| {
            let placed = Placed {
                text: self.text,
                span: *span,
            };
            (!span.is_beside() && ascii(placed)) || std::str::from_utf8(self.text(nth)).is_ok()
        })
    }

    /// The texts up to the first that stands beside the file, or whose length `leave` has a
    /// bit for: the last bit is for all lengths from 31 on.
    #[inline(always)]
    pub(super) fn plain(self, leave: u32) -> impl Iterator<Item = Placed<'t>> {
        let Self { text, columns, .. } = self;
        let spans = self.spans.iter().step_by(columns);
        spans.map_while(move |span| {
            let left = leave >> span.len.min(31) & 1 != 0;
            (!left && !span.is_beside()).then_some(Placed { text, span: *span })
        })
    }
}

/// A text at its place in a file, whose bytes go on after it.
#[derive(Clone, Copy)]
pub(super) struct Placed<'t> {
    text: &'t [u8],
    span: Span,
}

impl<'t> Placed<'t> {
    #[inline(always)]
    pub(super) fn len(self) -> usize {
        self.span.len()
    }

    #[inline(always)]
    pub(super) fn bytes(self) -> &'t [u8] {
        &self.text[self.span.start()..self.span.end()]
    }

    /// The 16 bytes from its start on, whether they are its own or not.
    #[inline(always)]
    pub(super) fn block(self) -> &'t [u8; AFTER] {
        let block = &self.text[self.span.start()..][..AFTER];
        block.try_into().expect("sixteen bytes follow every text")
    }

    /// Its first eight bytes, and zeros where it has fewer.
    #[inline(always)]
    pub(super) fn first_word(self) -> u64 {
        let word = self.block().first_chunk().expect("a block has eight bytes");
        let unused = 64 - 8 * self.span.len.min(8);
        u64::from_le_bytes(*word) & u64::MAX.checked_shr(unused).unwrap_or(0)
    }

    #[inline(always)]
    fn word(self) -> u128 {
        u128::from_le_bytes(*self.block())
    }

    /// The integer it says. None when it is written in another way than integers are here, and
    /// for one of more than 16 bytes.
    #[inline(always)]
    pub(super) fn integer(self) -> Option<i64> {
        let (word, len, negative) = signed(self.word(), self.span.len)?;
        let value = number(word, len)?;
        let first = word as u8;
        let plain = (first != b'0') | ((len == 1) & !negative);
        plain.then_some(with_sign(value, negative))
    }

    /// The coefficient and the scale of the decimal it says. None as for an integer.
    #[inline(always)]
    pub(super) fn decimal(self) -> Option<(i64, u8)> {
        let (word, len, negative) = signed(self.word(), self.span.len)?;
        let point = first_point(word);
        let has_point = point < len;
        let whole = point.min(len);
        if whole == 0 {
            return None;
        }
        // Without the point, the places follow the digits before it.
        let bits = 8 * (point % 16);
        let digits = match has_point {
            true => word & ((1 << bits) - 1) | word >> bits >> 8 << bits,
            false => word,
        };
        let scale = (len - whole).saturating_sub(1);
        let value = number(digits, len - u32::from(has_point))?;
        // A point has digits on both sides, and a zero comes first only alone.
        let plain = ((word as u8 != b'0') | (whole == 1))
            & (has_point == (scale > 0))
            & !(negative & (value == 0));
        plain.then_some((with_sign(value, negative), scale as u8))
    }

    /// The date it says, when it is written as `YYYY-MM-DD`.
    #[inline(always)]
    pub(super) fn day(self) -> Option<Day> {
        match self.span.len {
            10 => Day::of_word(self.word()),
            _ => None,
        }
    }
}

/// `word`, a text of `len` bytes, and its length without a minus sign before it, and whether
/// there was one. None when nothing is left, or when it is longer than the word.
#[inline(always)]
fn signed(word: u128, len: u32) -> Option<(u128, u32, bool)> {
    if len.wrapping_sub(1) >= AFTER as u32 {
        return None;
    }
    let negative = word as u8 == b'-';
    let word = if negative { word >> 8 } else { word };
    let len = len - u32::from(negative);
    (len > 0).then_some((word, len, negative))
}

#[inline(always)]
fn with_sign(value: i64, negative: bool) -> i64 {
    if negative { -value } else { value }
}

/// `byte` sixteen times.
const fn all(byte: u8) -> u128 {
    u128::from_le_bytes([byte; 16])
}

/// How many bytes stand before the first point: 16 when there is none.
#[inline(always)]
fn first_point(word: u128) -> u32 {
    let other = word ^ all(b'.');
    // The high bit of the lowest byte that is zero, and maybe of some after it.
    let zero = other.wrapping_sub(all(1)) & !other & all(0x80);
    zero.trailing_zeros() / 8
}

/// The number that the first `len` bytes of `word` say, one to sixteen. None when one is no
/// digit.
#[inline(always)]
fn number(word: u128, len: u32) -> Option<i64> {
    // As though zeros stood before them.
    let digits = (word ^ all(b'0')) << (128 - 8 * len);
    let other = (digits.wrapping_add(all(0x76)) | digits) & all(0x80);
    let (first, last) = (eight(digits as u64), eight((digits >> 64) as u64));
    (other == 0).then_some(first * 100_000_000 + last)
}

/// The number of eight digits, each in one byte and the first in the lowest.
#[inline(always)]
fn eight(digits: u64) -> i64 {
    let pairs = digits.wrapping_mul(10).wrapping_add(digits >> 8);
    let hundreds = (pairs & 0x0000_00ff_0000_00ff).wrapping_mul(0x000f_4240_0000_0064);
    let ones = (pairs >> 16 & 0x0000_00ff_0000_00ff).wrapping_mul(0x0000_2710_0000_0001);
    (hundreds.wrapping_add(ones) >> 32) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::Decimal;

    /// `text` at a place in a file where `after` follows it.
    fn placed(text: &str, after: &str, with: impl FnOnce(Placed<'_>)) {
        let mut file = format!("before{text}{after}").into_bytes();
        file.resize(file.len() + AFTER, 0);
        let spans = [Span::new(6, text.len())];
        let spans = Spans::new(&file, &[], &spans, 1);
        assert_eq!(spans.text(0), text.as_bytes());
        with(spans.plain(0).next().unwrap());
    }

    /// Every text of up to `len` of these characters.
    fn texts(characters: &str, len: usize) -> Vec<String> {
        let mut all = vec![String::new()];
        let mut from = 0;
        for _ in 0..len {
            let to = all.len();
            for at in from..to {
                let before = all[at].clone();
                all.extend(characters.chars().map(|c| format!("{before}{c}")));
            }
            from = to;
        }
        all
    }

    /// Whether `text` is an integer or a decimal the way they are written here.
    fn is_plain(text: &str) -> bool {
        Decimal::parse(text).is_ok_and(|value| value.to_string() == text)
    }

    #[test]
    fn numbers_are_those_that_the_text_says() {
        let short = texts("-+.0179", 5);
        let long = ["1234567890123456", "123456789012345", "9999999999999999"];
        let long = long.into_iter().flat_map(|digits| {
            let points =
                (0..=digits.len()).map(|at| format!("{}.{}", &digits[..at], &digits[at..]));
            points
                .chain([digits.to_owned()])
                .flat_map(|text| [format!("-{text}"), text])
        });
        let odd = [
            "1:2", "1/2", "12a", "1 ", " 1", "1é", "\u{ff}", "1..2", "1.2.3", "١",
        ];
        let odd = odd.into_iter().map(str::to_owned);
        let mut found = 0;
        for text in short.into_iter().chain(long).chain(odd) {
            for after in ["", "7", ".5", ",9999999999999999", "\n-"] {
                placed(&text, after, |placed| {
                    let fits = is_plain(&text) && text.len() <= AFTER;
                    let expected = fits.then(|| Decimal::parse(&text).unwrap());
                    let decimal = placed.decimal();
                    let value = decimal.map(|(coefficient, scale)| Decimal {
                        coefficient: coefficient.into(),
                        scale,
                    });
                    assert_eq!(value, expected, "{text:?} before {after:?}");
                    let whole = fits && !text.contains('.');
                    let expected = whole.then(|| text.parse::<i64>().unwrap());
                    assert_eq!(placed.integer(), expected, "{text:?} before {after:?}");
                    found += usize::from(fits);
                });
            }
        }
        assert!(found > 5000, "{found}");
    }

    #[test]
    fn dates_are_those_that_the_text_says() {
        let mut found = 0;
        for year in ["0000", "0001", "1900", "2000", "2023", "2024", "9999"] {
            for (month, day) in (0..=19).flat_map(|month| (0..=39).map(move |day| (month, day))) {
                let text = format!("{year}-{month:02}-{day:02}");
                let expected = Day::parse(text.as_bytes());
                found += usize::from(expected.is_some());
                placed(&text, "9-", |placed| {
                    assert_eq!(placed.day(), expected, "{text}")
                });
            }
        }
        assert!(found > 7 * 365 - 366, "{found}");
        // Any other byte at any place makes it no date.
        for (at, byte) in (0..10).flat_map(|at| (0..128u8).map(move |byte| (at, byte))) {
            let mut text = *b"2024-10-21";
            text[at] = byte;
            let expected = Day::parse(&text);
            let text = std::str::from_utf8(&text).unwrap();
            placed(text, "", |placed| {
                assert_eq!(placed.day(), expected, "{text:?}")
            });
        }
        for text in ["2024-10-2", "2024-10-211", ""] {
            placed(text, "1", |placed| assert_eq!(placed.day(), None));
        }
    }

    #[test]
    fn plain_texts_end_before_one_that_is_left() {
        let file = [b"abcde".as_slice(), &[0; AFTER]].concat();
        let own = |len: usize| Span::new(5 - len, len);
        // The first column of two.
        let all = [own(1), own(2), own(5), own(2), own(3)];
        let spans = Spans::new(&file, b"xyz", &all, 2);
        assert_eq!(spans.len(), 3);
        let texts = |spans: Spans<'_>, leave: u32| -> Vec<Vec<u8>> {
            let plain = spans.plain(leave);
            plain.map(|placed| placed.bytes().to_vec()).collect()
        };
        assert_eq!(texts(spans, 0), [&b"e"[..], b"abcde", b"cde"]);
        assert_eq!(texts(spans, 1 << 5), [b"e"]);
        assert_eq!(texts(spans.after(2), 1 << 5), [b"cde"]);
        assert!(texts(spans.after(3), 0).is_empty());
        let beside = [own(2), Span::beside(1, 2), own(2)];
        let spans = Spans::new(&file, b"xyz", &beside, 1);
        assert_eq!(texts(spans, 0), [b"de"]);
        assert_eq!([spans.text(1), spans.text(2)], [b"yz", b"de"]);
    }

    #[test]
    fn the_first_word_ends_where_the_text_does() {
        for len in 0..=9 {
            let text = &"abcdefghi"[..len];
            placed(text, "xyz", |placed| {
                assert_eq!(
                    placed.first_word(),
                    super::super::texts::first_word(text.as_bytes())
                );
            });
        }
    }
}
