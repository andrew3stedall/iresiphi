//! Find the cells of many records of a CSV file at once, so that its reader can take the
//! values of one column after another.
//!
//! The bytes that matter are marked 64 at a time. Whether quotes are open at a byte follows
//! from the marks of all quotes before it, and so does whether each quote may stand where it
//! does. Only a cell that says a quote is looked at byte by byte.
use super::scan::each_of_64;
use super::{GiveUp, Read};
use crate::columns::{Span, Spans, part_of};
use std::ops::Range;

/// About how many cells are found at a time. Their text is then mostly still in the
/// processor's cache when they are read.
const CELLS: usize = 4096;

/// The bytes that end cells and hold them together.
#[derive(Clone, Copy)]
pub(super) struct Syntax {
    pub(super) delimiter: u8,
    pub(super) quote: u8,
}

/// Goes through the records of a file, many of them at a time.
pub(super) struct CellFinder<'t> {
    /// The first `len` bytes are the file. [`super::scan::PADDING`] zeros follow.
    text: &'t [u8],
    len: usize,
    /// Where the last record to find ends.
    end: usize,
    syntax: Syntax,
    columns: usize,
    /// How many cells to find at a time, at least those of one record.
    most: usize,
    /// Where the bytes start that were not looked at yet.
    next: usize,
    /// Where the cell starts whose end was not found yet.
    cell: usize,
    /// All ones when quotes are open before `next`, and otherwise zero.
    open: u64,
    /// One when the byte before `next` ended a cell, closed quotes or was a carriage return
    /// outside quotes, and otherwise zero.
    ended: u64,
    closed: u64,
    returned: u64,
    /// Whether all bytes were looked at.
    finished: bool,
    /// What the bytes had that were looked at for these records, and for those before.
    seen: [Seen; 2],
    /// Where the text starts in which the spans are places.
    base: usize,
    cells: Vec<Span>,
    /// How many of them are of the records found last.
    taken: usize,
    /// The cells that say a quote.
    beside: Vec<u8>,
}

#[derive(Default, Clone, Copy)]
struct Seen {
    quotes: bool,
    /// Two quotes that stand for one.
    doubled: bool,
    returns: bool,
}

/// The cells of some records that follow each other.
pub(super) struct Found<'f> {
    pub(super) records: usize,
    text: &'f [u8],
    beside: &'f [u8],
    cells: &'f [Span],
    columns: usize,
}

impl Found<'_> {
    pub(super) fn column(&self, column: usize) -> Spans<'_> {
        Spans::new(self.text, self.beside, &self.cells[column..], self.columns)
    }

    /// How many bytes the longest cell has.
    pub(super) fn longest(&self) -> usize {
        self.cells.iter().map(|cell| cell.len()).max().unwrap_or(0)
    }
}

/// For each bit, whether an odd number of bits is set up to and with it.
#[inline(always)]
fn odd_up_to(bits: u64) -> u64 {
    [1, 2, 4, 8, 16, 32]
        .into_iter()
        .fold(bits, |bits, by| bits ^ bits << by)
}

impl<'t> CellFinder<'t> {
    /// Find the records in `range` of a file of `len` bytes, each of so many `columns`. The
    /// range has to be of whole records.
    pub(super) fn new(
        text: &'t [u8],
        len: usize,
        range: Range<usize>,
        syntax: Syntax,
        columns: usize,
    ) -> Self {
        let most = (part_of(CELLS) / columns).max(1) * columns;
        Self {
            text,
            len,
            end: range.end,
            syntax,
            columns,
            most,
            next: range.start,
            cell: range.start,
            open: 0,
            ended: 1,
            closed: 0,
            returned: 0,
            finished: range.is_empty(),
            seen: Default::default(),
            base: range.start,
            cells: Vec::with_capacity(most + 64),
            taken: 0,
            beside: Vec::new(),
        }
    }

    /// The cells of the next records. None when there are no more.
    pub(super) fn next(&mut self) -> Read<Option<Found<'_>>> {
        self.forget();
        while self.cells.len() < self.most && self.next < self.end {
            self.look()?;
        }
        let mut unended = 0;
        if self.next >= self.end && !self.finished {
            self.finished = true;
            if self.open != 0 || self.returned != 0 {
                return Err(GiveUp);
            }
            if self.cell < self.end || self.text[self.end - 1] != b'\n' {
                // Only the last record of a file can do without a line ending.
                if self.end != self.len {
                    return Err(GiveUp);
                }
                self.end_cell(self.end);
                unended = 1;
            }
        }
        let records = self.cells.len() / self.columns;
        self.taken = records * self.columns;
        if self.finished && self.taken != self.cells.len() {
            return Err(GiveUp);
        }
        if records == 0 {
            return Ok(None);
        }
        let text = &self.text[self.base..];
        let cells = &mut self.cells[..self.taken];
        // Each cell but the last of a record ends at a delimiter, and that one with the line.
        let mut wrong = 0;
        for record in cells.chunks_exact(self.columns) {
            for cell in &record[..self.columns - 1] {
                wrong += usize::from(text[cell.end()] == b'\n');
            }
            wrong += usize::from(text[record[self.columns - 1].end()] != b'\n');
        }
        if wrong != unended {
            return Err(GiveUp);
        }
        let seen = |what: fn(&Seen) -> bool| self.seen.iter().any(what);
        if seen(|seen| seen.returns) {
            for cell in cells
                .iter_mut()
                .skip(self.columns - 1)
                .step_by(self.columns)
            {
                if text[cell.start()..cell.end()].last() == Some(&b'\r') {
                    *cell = Span::new(cell.start(), cell.len() - 1);
                }
            }
        }
        if seen(|seen| seen.quotes) {
            let quote = self.syntax.quote;
            let doubled = seen(|seen| seen.doubled);
            for cell in cells.iter_mut().filter(|cell| cell.len() > 0) {
                if text[cell.start()] != quote {
                    continue;
                }
                *cell = Span::new(cell.start() + 1, cell.len() - 2);
                let own = &text[cell.start()..cell.end()];
                if doubled && own.contains(&quote) {
                    *cell = without_doubled(own, quote, &mut self.beside);
                }
            }
        }
        Ok(Some(Found {
            records,
            text,
            beside: &self.beside,
            cells,
            columns: self.columns,
        }))
    }

    /// Where the first record starts that was not given yet.
    pub(super) fn start(&self) -> usize {
        let next = self.cells.get(self.taken);
        next.map_or(self.cell, |cell| self.base + cell.start())
    }

    /// Go on without the cells found last.
    fn forget(&mut self) {
        self.cells.copy_within(self.taken.., 0);
        self.cells.truncate(self.cells.len() - self.taken);
        self.taken = 0;
        self.beside.clear();
        let first = self.cells.first().map(|cell| self.base + cell.start());
        let first = first.unwrap_or(self.cell);
        for cell in &mut self.cells {
            *cell = Span::new(self.base + cell.start() - first, cell.len());
        }
        self.base = first;
        // A record of which only a part was found has bytes that were looked at before.
        self.seen = [self.seen[1], Seen::default()];
    }

    /// Find the cells that end in the next 64 bytes.
    #[inline(always)]
    fn look(&mut self) -> Read<()> {
        let at = self.next;
        let (within, past) = match self.end - at {
            64.. => (u64::MAX, 0),
            rest => ((1 << rest) - 1, 1 << rest),
        };
        if at - self.base > Span::MOST - 64 {
            return Err(GiveUp);
        }
        let Syntax { delimiter, quote } = self.syntax;
        let marks = each_of_64(self.text, at, [delimiter, b'\n', quote, b'\r']);
        let [delimiters, lines, quotes, returns] = marks.map(|marks| marks & within);
        let mut ends = delimiters | lines;
        if quotes | returns | self.open | self.closed | self.returned != 0 {
            ends = self.outside_quotes(ends, lines, [quotes, returns], past)?;
        }
        self.ended = ends >> 63;
        self.next = at + 64;
        while ends != 0 {
            self.end_cell(at + ends.trailing_zeros() as usize);
            ends &= ends - 1;
        }
        Ok(())
    }

    #[inline(always)]
    fn end_cell(&mut self, end: usize) {
        let cell = Span::new(self.cell - self.base, end - self.cell);
        self.cells.push(cell);
        self.cell = end + 1;
    }

    /// The ones of `ends` outside quotes. Gives up when a quote stands where none may, or a
    /// carriage return does not come before one of `lines`. `past` marks the first byte that
    /// is no longer looked at.
    fn outside_quotes(
        &mut self,
        ends: u64,
        lines: u64,
        [quotes, returns]: [u64; 2],
        past: u64,
    ) -> Read<u64> {
        // From each opening quote up to the byte before the closing one.
        let inside = odd_up_to(quotes) ^ self.open;
        let (opening, closing) = (quotes & inside, quotes & !inside);
        let (ends, returns) = (ends & !inside, returns & !inside);
        let after_end = ends << 1 | self.ended;
        let after_closing = closing << 1 | self.closed;
        let after_return = returns << 1 | self.returned;
        // Quotes open where a cell starts, and close where it ends. Those that open right
        // after they closed are two that stand for one.
        let wrong = opening & !(after_end | after_closing)
            | after_closing & !(ends | returns | opening | past)
            | after_return & !lines;
        if wrong != 0 {
            return Err(GiveUp);
        }
        self.open = (inside >> 63).wrapping_neg();
        self.closed = closing >> 63;
        self.returned = returns >> 63;
        let seen = &mut self.seen[1];
        seen.quotes |= quotes != 0;
        seen.doubled |= opening & after_closing != 0;
        seen.returns |= returns != 0;
        Ok(ends)
    }
}

/// Add `cell` to `beside` with one quote for every two.
fn without_doubled(cell: &[u8], quote: u8, beside: &mut Vec<u8>) -> Span {
    let start = beside.len();
    let mut parts = cell.split(|byte| *byte == quote);
    beside.extend(parts.next().into_iter().flatten());
    // Nothing stands between the two.
    while let Some([]) = parts.next() {
        beside.push(quote);
        beside.extend(parts.next().into_iter().flatten());
    }
    Span::beside(start, beside.len() - start)
}

#[cfg(test)]
mod tests {
    use super::super::scan::PADDING;
    use super::*;

    const SYNTAX: Syntax = Syntax {
        delimiter: b',',
        quote: b'"',
    };

    /// The cells of `text` when it is written as RFC 4180 says, found byte by byte.
    fn one_by_one(text: &[u8], columns: usize) -> Option<Vec<Vec<u8>>> {
        let mut cells = Vec::new();
        let mut at = 0;
        while at < text.len() {
            for column in 1..=columns {
                let mut cell = Vec::new();
                if text.get(at) == Some(&b'"') {
                    at += 1;
                    while text[at..].starts_with(b"\"\"") || *text.get(at)? != b'"' {
                        cell.push(text[at]);
                        at += if text[at] == b'"' { 2 } else { 1 };
                    }
                    at += 1;
                } else {
                    let own = text[at..].iter().take_while(|b| !b",\r\n\"".contains(b));
                    cell.extend(own);
                    at += cell.len();
                }
                cells.push(cell);
                let last = column == columns;
                at += match &text[at..] {
                    [b',', ..] if !last => 1,
                    [b'\n', ..] if last => 1,
                    [b'\r', b'\n', ..] if last => 2,
                    [] if last => 0,
                    _ => return None,
                };
            }
        }
        Some(cells)
    }

    /// What a finder gives that takes about `most` cells at a time.
    fn found(text: &[u8], columns: usize, most: usize) -> Option<Vec<Vec<u8>>> {
        let mut padded = text.to_vec();
        padded.resize(text.len() + PADDING, 0);
        let mut finder = CellFinder::new(&padded, text.len(), 0..text.len(), SYNTAX, columns);
        finder.most = most.next_multiple_of(columns);
        let mut cells = Vec::new();
        while let Some(found) = finder.next().ok()? {
            let of = |column| found.column(column);
            assert!((0..columns).all(|column| of(column).len() == found.records));
            let before = cells.len();
            for nth in 0..found.records {
                cells.extend((0..columns).map(|column| of(column).text(nth).to_vec()));
            }
            let longest = cells[before..].iter().map(Vec::len).max();
            assert_eq!(Some(found.longest()), longest);
        }
        Some(cells)
    }

    #[test]
    fn cells_are_those_found_byte_by_byte() {
        // Every short text of the bytes that matter, across the end of a block and not.
        let mut texts = vec![Vec::new()];
        let mut from = 0;
        for _ in 0..6 {
            let to = texts.len();
            for at in from..to {
                let before = texts[at].clone();
                texts.extend(b"a,\"\n\r".map(|byte| [&before[..], &[byte]].concat()));
            }
            from = to;
        }
        let mut valid = 0;
        for columns in 1..=3 {
            for before in [0, 60, 62, 63, 64] {
                // Records before the text that take so many bytes.
                let record = [&b",".repeat(columns - 1)[..], b"\n"].concat();
                let mut start = record.repeat(before / columns);
                start.splice(0..0, vec![b'a'; before - start.len()]);
                for text in &texts {
                    let text = [&start[..], text].concat();
                    let expected = one_by_one(&text, columns);
                    valid += usize::from(expected.is_some());
                    for most in [1, 1000] {
                        let found = found(&text, columns, most);
                        assert_eq!(found, expected, "{:?}", String::from_utf8_lossy(&text));
                    }
                }
            }
        }
        assert!(valid > 9000, "{valid}");
    }

    #[test]
    fn long_cells_and_many_records_are_found() {
        let mut state = 1u64;
        let mut below = |most: u64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            (state >> 33) % most
        };
        for round in 0..400 {
            let columns = 1 + below(9) as usize;
            let mut text = Vec::new();
            for _ in 0..below(60) {
                for column in 1..=columns {
                    let len = match below(5) {
                        0 => below(200),
                        _ => below(12),
                    };
                    let quoted = round % 3 > 0 && below(4) == 0;
                    let mut cell: Vec<u8> =
                        (0..len).map(|_| b"abc def"[below(7) as usize]).collect();
                    if quoted {
                        let special: [&[u8]; 5] = [b"\"\"", b",", b"\r\n", b"\n", b"\r"];
                        for _ in 0..below(4) {
                            cell.splice(0..0, special[below(5) as usize].iter().copied());
                        }
                        cell = [b"\"", &cell[..], b"\""].concat();
                    }
                    text.extend(cell);
                    text.extend(match column == columns {
                        false => &b","[..],
                        true if round % 2 == 0 => b"\n",
                        true => b"\r\n",
                    });
                }
            }
            let expected = one_by_one(&text, columns);
            assert!(expected.is_some());
            for most in [1, 20, 5000] {
                assert_eq!(found(&text, columns, most), expected);
            }
        }
    }
}
