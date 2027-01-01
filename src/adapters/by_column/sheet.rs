//! Read the rows of a workbook's sheet straight into columns.
//!
//! One thread expands the sheet, a piece of whole rows at a time, and the others read the
//! pieces that are there already. A program writes all rows of a sheet alike, so what stands
//! around a value is compared with what stood around the one above it, and is looked at
//! closely only when it differs. The cells of some rows are found first, and then the values
//! of one column after another are taken.
//!
//! The value of a cell with a formula is the result stored with it. A workbook with an error in
//! a cell that a field reads is read by `by_record` instead, and so is one that is written in a
//! way that no program known here writes.
pub(super) mod by_record;

use super::super::{
    formats::Formats, leave_out::NotRecords, xlsx::column_label, xlsx_place::Place,
    xlsx_settings::XlsxSettings,
};
use super::cell_finder::{Extent, Finder, Kind, Number, ROW, after_spaces};
use super::scan::{Digits, PADDING, word};
use super::shared_texts::{SharedTexts, put_beside};
use super::takes::{Take, Use, takes_of_columns};
use super::workbook::{Shows, texts_of};
use super::xml_text::{Start, start_of};
use super::{GiveUp, Read};
use crate::columns::{
    DateSystem, FilePlaces, Form, FromNumber, Numbered, Part, SheetColumn, Span, Spans,
};
use crate::model::*;
use calamine::{CellErrorType, Data, ExcelDateTime, ExcelDateTimeType};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Some whole rows of a sheet, as text. Zeros follow it.
#[derive(Default)]
pub(super) struct Piece {
    bytes: Vec<u8>,
    len: usize,
}

impl Piece {
    fn text(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// The text and what follows it, when each cell of it is valid text and can be found by
    /// a [`Span`].
    fn checked(&self) -> Read<&[u8]> {
        let valid = self.len <= Span::MOST && std::str::from_utf8(self.text()).is_ok();
        valid.then_some(&self.bytes[..]).ok_or(GiveUp)
    }

    /// Add up to `more` bytes. Whether there were as many.
    fn fill(&mut self, from: &mut dyn std::io::Read, more: usize) -> Read<bool> {
        let end = self.len + more;
        if self.bytes.len() < end + PADDING {
            self.bytes.resize(end + PADDING, 0);
        }
        while self.len < end {
            match from.read(&mut self.bytes[self.len..end]) {
                Ok(0) => break,
                Ok(read) => self.len += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(GiveUp),
            }
        }
        Ok(self.len == end)
    }

    /// Cut off what follows byte `at`, and put it into `rest`, which is empty.
    fn split(&mut self, at: usize, rest: &mut Self) {
        let after = &self.bytes[at..self.len];
        if rest.bytes.len() < after.len() + PADDING {
            rest.bytes.resize(after.len() + PADDING, 0);
        }
        rest.bytes[..after.len()].copy_from_slice(after);
        rest.len = after.len();
        self.len = at;
    }

    /// Where the last row starts, when at least `before` rows start before it.
    fn last_row(&self, before: usize) -> Option<usize> {
        let mut starts = self.text().windows(ROW.len());
        let last = starts.rposition(|window| window == ROW)?;
        let starts = self.text()[..last].windows(ROW.len());
        let earlier = starts.filter(|window| window == ROW).take(before).count();
        (earlier == before).then_some(last)
    }

    /// The same buffer without a text.
    pub(super) fn emptied(mut self) -> Self {
        self.len = 0;
        self
    }

    /// Let zeros follow the text.
    fn end(&mut self) {
        self.bytes[self.len..self.len + PADDING].fill(0);
    }
}

/// Give the sheet of `size` bytes that `from` expands to `take`, in pieces of about `part`
/// bytes, and say with each whether it is the last. The first has at least `header` rows,
/// when the sheet does. `empty` gives a piece to fill.
pub(super) fn pieces(
    from: &mut dyn std::io::Read,
    (size, part): (usize, usize),
    header: usize,
    empty: impl Fn() -> Piece,
    mut take: impl FnMut(Piece, bool) -> Read<()>,
) -> Read<()> {
    // One byte more than the sheet says it has shows that it says so wrongly.
    let mut from = from.take(size as u64 + 1);
    let mut piece = empty();
    let mut all = 0;
    let mut whole_rows = header;
    loop {
        let before = piece.len;
        let more = piece.fill(&mut from, part)?;
        all += piece.len - before;
        if !more {
            piece.end();
            take(piece, true)?;
            return if all == size { Ok(()) } else { Err(GiveUp) };
        }
        let Some(at) = piece.last_row(whole_rows) else {
            continue;
        };
        whole_rows = 1;
        let mut rest = empty();
        piece.split(at, &mut rest);
        piece.end();
        take(std::mem::replace(&mut piece, rest), false)?;
    }
}

/// What the cells of a sheet refer to.
pub(super) struct Book {
    pub(super) texts: SharedTexts,
    pub(super) styles: Vec<Shows>,
    pub(super) system: DateSystem,
    /// The bytes of the shared texts that the cells of fields have, each counted again for
    /// every cell. The columns hold such a text once, but the rows of an output do not.
    pub(super) referred: AtomicUsize,
    /// How many of them there may be.
    pub(super) most_referred: usize,
}

impl Book {
    /// Count the texts at `spans`. Past the most, reading by record says what is wrong.
    fn refer(&self, spans: &[Span]) -> Read<()> {
        let bytes: usize = spans.iter().map(|span| span.len()).sum();
        let before = self.referred.fetch_add(bytes, Ordering::Relaxed);
        match before.saturating_add(bytes) <= self.most_referred {
            true => Ok(()),
            false => Err(GiveUp),
        }
    }
}

/// Reads rows of one sheet.
pub(super) struct SheetReader<'a> {
    settings: &'a XlsxSettings,
    /// Which cells of the sheet are read.
    place: Arc<Place>,
    limits: &'a Limits,
    cancel: &'a AtomicBool,
    book: Arc<Book>,
    takes: Vec<CellTake<'a>>,
    /// The name of the column that each field is read from.
    names: Vec<&'a str>,
    /// What becomes of the values of each column.
    uses: Vec<Use>,
    /// The rows that the binding says are no records, if it names any.
    leaves_out: Option<Arc<NotRecords<'a>>>,
    /// About how many cells are found at a time.
    cells: usize,
}

/// A field, and what it makes of the numbers in its column.
struct CellTake<'a> {
    take: Take<'a>,
    number: Option<FromNumber>,
}

/// What a piece has beside the values of its records.
pub(super) struct Rows {
    /// The numbers of the rows that are records, and of all, some of which may be missing.
    pub(super) records: Range<u32>,
    pub(super) all: Range<u32>,
    pub(super) extent: Extent,
    /// Whether a cell has a formula.
    pub(super) has_formulas: bool,
    /// What stands after the rows, in the last piece.
    pub(super) after: Vec<u8>,
}

/// What a sheet has up to its records.
pub(super) struct Top {
    /// The row that has the names of the columns, from zero.
    pub(super) row: u32,
    /// What stands before the rows.
    pub(super) before: Vec<u8>,
    pub(super) extent: Extent,
    pub(super) has_formulas: bool,
    pub(super) headers: Vec<String>,
    /// Where the row after the one with the names starts.
    pub(super) next: usize,
}

impl<'a> SheetReader<'a> {
    pub(super) fn new(
        (source, formats): (&'a Source, &'a Formats),
        (settings, place): (&'a XlsxSettings, Place),
        (limits, cancel): (&'a Limits, &'a AtomicBool),
        cells: usize,
        book: Arc<Book>,
    ) -> Self {
        let (takes, names) = takes_of_columns(source, Adapter::Xlsx, formats);
        let takes = takes.into_iter().map(|take| CellTake {
            number: take.from_number(settings, book.system),
            take,
        });
        Self {
            settings,
            place: Arc::new(place),
            limits,
            cancel,
            takes: takes.collect(),
            book,
            names,
            uses: Vec::new(),
            leaves_out: None,
            cells,
        }
    }

    /// A reader of the same sheet that has read no rows yet.
    pub(super) fn copy(&self) -> Self {
        let takes = self.takes.iter().map(|own| CellTake {
            take: own.take.again(),
            number: own.number,
        });
        Self {
            takes: takes.collect(),
            place: Arc::clone(&self.place),
            book: Arc::clone(&self.book),
            names: self.names.clone(),
            uses: self.uses.clone(),
            leaves_out: self.leaves_out.clone(),
            ..*self
        }
    }

    /// Read the start of a sheet: its first piece up to the row that has the names of the
    /// columns.
    pub(super) fn top(&mut self, piece: &Piece) -> Read<Top> {
        let row = self.place.header_row + 1;
        let text = piece.checked()?;
        let Start::Open(start) = start_of(piece.text(), "sheetData", check_range)? else {
            return Err(GiveUp);
        };
        let book = Arc::clone(&self.book);
        let mut finder = Finder::new(&book.styles, self.limits.field_bytes);
        let mut at = after_spaces(text, start)?;
        let mut last = 0;
        let (mut columns, mut kinds, mut spans) = (Vec::new(), Vec::new(), Vec::new());
        // Where the cells of the last row start among all of them.
        let mut of_last = 0;
        while last < row {
            let (number, has_cells) = finder.row(text, &mut at, Number::new(last + 1)?)?;
            if !(last + 1..=row).contains(&number.number) {
                return Err(GiveUp);
            }
            last = number.number;
            of_last = kinds.len();
            if has_cells {
                finder.cells(text, &mut at, number, |column, kind, span| {
                    columns.push(column);
                    kinds.push(kind);
                    spans.push(span);
                })?;
            }
        }
        self.ask(&mut finder, text, &mut kinds, &mut spans)?;
        self.found(text, &finder.beside, &kinds, &spans).check()?;
        let mut names: BTreeMap<String, usize> = BTreeMap::new();
        for nth in of_last..kinds.len() {
            if !self.place.has_column(columns[nth] as u32) {
                continue;
            }
            let span = &spans[nth..nth + 1];
            let name = match kinds[nth] {
                Kind::Text => Spans::new(text, &finder.beside, span, 1).text(0),
                Kind::Shared => book.texts.text(index(text, spans[nth])?).ok_or(GiveUp)?,
                // Only a text is a name.
                _ => continue,
            };
            let name = String::from_utf8(name.to_vec()).map_err(|_| GiveUp)?;
            // Which of two columns with one name a field reads is not known.
            if names.insert(name, columns[nth]).is_some() {
                return Err(GiveUp);
            }
        }
        let count = names.values().max().map_or(0, |column| column + 1);
        let position = |name: &str| names.get(name).copied();
        self.uses = Use::of_columns(count, position, &self.names).ok_or(GiveUp)?;
        let rules = &self.settings.leave_out;
        self.leaves_out = match rules.columns().next() {
            Some(_) => Some(Arc::new(rules.locate(position).map_err(|_| GiveUp)?)),
            None => None,
        };
        Ok(Top {
            row: self.place.header_row,
            before: text[..start].to_vec(),
            extent: finder.extent,
            has_formulas: finder.has_formulas,
            headers: names.into_keys().collect(),
            next: at,
        })
    }

    /// What the cells of the column of each field have in common, once the names of the
    /// columns are known.
    pub(super) fn columns(&self) -> Vec<SheetColumn> {
        let mut labels = vec![(0, String::new()); self.takes.len()];
        for (column, uses) in (0..).zip(&self.uses) {
            let label = (column, column_label(&self.place.sheet, column));
            let mut positions: Vec<usize> = (0..self.takes.len()).collect();
            let set: Read<()> = uses.try_each(&mut positions, |field| {
                labels[*field].clone_from(&label);
                Ok(())
            });
            debug_assert_eq!(set, Ok(()));
        }
        let labels = labels.into_iter().zip(&self.takes);
        let columns = labels.map(|((position, label), own)| {
            let quantization = self.settings.quantization.get(own.take.name);
            SheetColumn {
                position,
                label,
                system: self.book.system,
                quantization: serde_json::json!(quantization),
            }
        });
        columns.collect()
    }

    /// Whether the binding says that rows without any value are no records.
    pub(super) fn leaves_out_blank(&self) -> bool {
        let rules = self.leaves_out.as_ref();
        rules.is_some_and(|rules| rules.has(|_| Some("")))
    }

    /// Whether the binding says that the last row that was put into `block` is no record.
    fn is_left_out(&self, block: &mut Block, finder: &mut Finder<'_>, text: &[u8]) -> Read<bool> {
        let Some(rules) = &self.leaves_out else {
            return Ok(false);
        };
        let (room, row) = (block.room, block.rows);
        let place = |column: usize| column * room + row;
        let mut asked = rules.positions().map(|column| block.kinds[place(column)]);
        if asked.any(|kind| kind == Kind::Asked) {
            self.ask(finder, text, &mut block.kinds, &mut block.spans)?;
        }
        let block = &*block;
        Ok(rules.has(|column| {
            let at = place(column);
            // The result of a formula may be missing, and would then pass for a blank cell.
            if finder.formulas.contains(&column) {
                return None;
            }
            let span = block.spans[at];
            let text = match block.kinds[at] {
                Kind::Blank => &[],
                Kind::Text => Spans::new(text, &finder.beside, &block.spans[at..=at], 1).text(0),
                Kind::Shared => self.book.texts.text(index(text, span).ok()?)?,
                _ => return None,
            };
            std::str::from_utf8(text).ok()
        }))
    }

    /// Read the rows of `piece` from byte `at` on, and in the `last` piece what follows them.
    pub(super) fn rows(
        &mut self,
        piece: &Piece,
        at: usize,
        last: bool,
        file: usize,
    ) -> Read<(Rows, Part)> {
        let text = piece.checked()?;
        let book = Arc::clone(&self.book);
        let mut finder = Finder::new(&book.styles, self.limits.field_bytes);
        let mut block = Block::new(self.uses.len(), self.cells);
        let mut at = at;
        let mut next = Number::new(1)?;
        let (mut all, mut records) = (None, None);
        let leaves_out_blank = self.leaves_out_blank();
        let place = Arc::clone(&self.place);
        let mut rows = 0;
        let mut numbered = Numbered::default();
        while text[at..].starts_with(ROW) {
            let (row, has_cells) = finder.row(text, &mut at, next)?;
            next = row.next()?;
            let all = all.get_or_insert(row.number..row.number);
            if row.number < all.end {
                return Err(GiveUp);
            }
            all.end = row.number + 1;
            if !has_cells {
                continue;
            }
            if block.rows == block.room {
                self.take(&mut block, &mut finder, text)?;
            }
            let mut has_value = false;
            let is_inside = row.number - 1 <= place.last_row;
            finder.cells(text, &mut at, row, |column, kind, span| {
                if !is_inside || !place.has_column(column as u32) {
                    return block.strays.push((kind, span));
                }
                has_value |= kind != Kind::Blank;
                block.put(column, kind, span);
            })?;
            self.check_strays(&mut block, &finder, text)?;
            if !has_value {
                continue;
            }
            // Blank rows after all others are no records. One before others is a record
            // without an identity, or one to leave out, which reading by record tells.
            let records: &mut Range<u32> = records.get_or_insert(row.number..row.number);
            if row.number != records.end && !leaves_out_blank {
                return Err(GiveUp);
            }
            records.end = row.number + 1;
            if self.is_left_out(&mut block, &mut finder, text)? {
                block.empty_last();
                continue;
            }
            numbered.push(rows, row.number.into());
            rows += 1;
            block.rows += 1;
        }
        self.take(&mut block, &mut finder, text)?;
        // In the last piece this is checked together with what stands before the rows.
        let after = piece.text()[at..].to_vec();
        if !(last && after.starts_with(b"</sheetData>") || !last && after.is_empty()) {
            return Err(GiveUp);
        }
        let records = records.unwrap_or(0..0);
        let places = FilePlaces {
            file,
            rows,
            elements: records.len() as u32,
            numbered,
            left_out: records.len() - rows,
            ..FilePlaces::default()
        };
        let takes = self.takes.iter_mut();
        let part = Part {
            columns: takes.map(|own| own.take.filled()).collect(),
            files: vec![places],
        };
        let rows = Rows {
            records,
            all: all.unwrap_or(0..0),
            extent: finder.extent,
            has_formulas: finder.has_formulas,
            after,
        };
        Ok((rows, part))
    }

    fn found<'f>(
        &'f self,
        file: &'f [u8],
        beside: &'f [u8],
        kinds: &'f [Kind],
        spans: &'f [Span],
    ) -> Found<'f> {
        Found {
            file,
            beside,
            kinds,
            spans,
            book: &self.book,
        }
    }

    /// Check the cells that stand to the right of the named columns, or outside of the range.
    #[inline(always)]
    fn check_strays(&self, block: &mut Block, finder: &Finder<'_>, text: &[u8]) -> Read<()> {
        if block.strays.is_empty() {
            return Ok(());
        }
        for (kind, span) in block.strays.drain(..) {
            self.found(text, &finder.beside, &[kind], &[span]).check()?;
        }
        Ok(())
    }

    /// Add the values of the rows of a block, and go on with none.
    fn take(&mut self, block: &mut Block, finder: &mut Finder<'_>, text: &[u8]) -> Read<()> {
        if block.rows == 0 {
            return Ok(());
        }
        let Block { kinds, spans, .. } = block;
        self.ask(finder, text, kinds, spans)?;
        let Self {
            takes,
            uses,
            book,
            settings,
            ..
        } = self;
        for (column, to) in uses.iter().enumerate() {
            let from = column * block.room;
            let own = from..from + block.rows;
            let found = Found {
                file: text,
                beside: &finder.beside,
                kinds: &block.kinds[own.clone()],
                spans: &block.spans[own.clone()],
                book,
            };
            match to {
                Use::Pass => found.check()?,
                _ => to.try_each(takes, |own| own.add(found, settings))?,
            }
            block.kinds[own].fill(Kind::Blank);
        }
        block.rows = 0;
        finder.beside.clear();
        Ok(())
    }

    /// Have Calamine read those of these texts that take more than what is done here.
    fn ask(
        &self,
        finder: &mut Finder<'_>,
        text: &[u8],
        kinds: &mut [Kind],
        spans: &mut [Span],
    ) -> Read<()> {
        if !std::mem::take(&mut finder.asks) {
            return Ok(());
        }
        let asked = (0..kinds.len()).filter(|nth| kinds[*nth] == Kind::Asked);
        let asked: Vec<usize> = asked.collect();
        let all = Spans::new(text, &finder.beside, spans, 1);
        let items = asked.iter().map(|nth| all.text(*nth));
        let texts = texts_of(items, self.limits, self.cancel)?;
        for (nth, text) in asked.into_iter().zip(texts) {
            kinds[nth] = Kind::Text;
            spans[nth] = put_beside(&mut finder.beside, text.as_bytes())?;
        }
        Ok(())
    }
}

/// Check what a sheet says of the range of its cells, which Calamine reads.
fn check_range(element: &quick_xml::events::BytesStart<'_>) -> Read<()> {
    if element.local_name().as_ref() != "dimension" {
        return Ok(());
    }
    let range = element.try_get_attribute("ref").map_err(|_| GiveUp)?;
    let range = range.ok_or(GiveUp)?.value;
    match is_range(range.as_bytes()) {
        true => Ok(()),
        false => Err(GiveUp),
    }
}

/// Whether `range` is a cell or a range of cells that Calamine reads, such as `A1:C5`.
pub(super) fn is_range(range: &[u8]) -> bool {
    let corner = |text: &str| {
        let letters = text.bytes().take_while(u8::is_ascii_uppercase).count();
        let (column, row) = text.split_at(letters);
        let digits = (1..=7).contains(&row.len()) && row.bytes().all(|b| b.is_ascii_digit());
        let known = (1..=3).contains(&letters) && digits && !row.starts_with('0');
        // A name of fewer letters comes before one of more.
        known.then(|| ((letters, column.to_owned()), row.parse::<u32>()))
    };
    let Ok(range) = std::str::from_utf8(range) else {
        return false;
    };
    let (first, last) = range.split_once(':').unwrap_or((range, range));
    let corners = corner(first).zip(corner(last));
    corners.is_some_and(|(first, last)| first.0 <= last.0 && first.1.ok() <= last.1.ok())
}

/// The cells of some rows that follow each other, one column's after another's.
struct Block {
    /// How many rows it has room for.
    room: usize,
    columns: usize,
    /// How many it has. The cells of the next one are blank until they are put in.
    rows: usize,
    kinds: Vec<Kind>,
    spans: Vec<Span>,
    /// The cells of the last row that no column has room for, or that are not to be read.
    strays: Vec<(Kind, Span)>,
}

impl Block {
    fn new(columns: usize, cells: usize) -> Self {
        let room = (cells / columns.max(1)).max(1);
        Self {
            room,
            columns,
            rows: 0,
            kinds: vec![Kind::Blank; room * columns],
            spans: vec![Span::default(); room * columns],
            strays: Vec::new(),
        }
    }

    /// Make the cells of the row after the last blank again.
    fn empty_last(&mut self) {
        for column in 0..self.columns {
            self.kinds[column * self.room + self.rows] = Kind::Blank;
        }
    }

    /// Add a cell to the row after the last.
    #[inline(always)]
    fn put(&mut self, column: usize, kind: Kind, span: Span) {
        if column >= self.columns {
            self.strays.push((kind, span));
            return;
        }
        let at = column * self.room + self.rows;
        self.kinds[at] = kind;
        self.spans[at] = span;
    }
}

/// The cells of some rows in one column.
#[derive(Clone, Copy)]
struct Found<'f> {
    /// What their spans are places in, or in the texts beside it.
    file: &'f [u8],
    beside: &'f [u8],
    kinds: &'f [Kind],
    spans: &'f [Span],
    book: &'f Book,
}

impl<'f> Found<'f> {
    /// The cells from the first on that are all of one kind, and those after them.
    fn split(self) -> Option<(Kind, Self, Self)> {
        let kind = *self.kinds.first()?;
        let other = self.kinds.iter().position(|own| *own != kind);
        let count = other.unwrap_or(self.kinds.len());
        let (kinds, more_kinds) = self.kinds.split_at(count);
        let (spans, more_spans) = self.spans.split_at(count);
        let first = Self {
            kinds,
            spans,
            ..self
        };
        let rest = Self {
            kinds: more_kinds,
            spans: more_spans,
            ..self
        };
        Some((kind, first, rest))
    }

    fn texts(self) -> impl Iterator<Item = &'f [u8]> {
        let all = Spans::new(self.file, self.beside, self.spans, 1);
        (0..self.spans.len()).map(move |nth| all.text(nth))
    }

    /// Check cells that no field reads. Calamine reads them too, and fails when one is wrong.
    fn check(self) -> Read<()> {
        let mut rest = self;
        while let Some((kind, own, more)) = rest.split() {
            rest = more;
            let known = match kind {
                Kind::Blank | Kind::Text => true,
                // One that no field can read.
                Kind::Asked => false,
                Kind::Shared => {
                    let count = own.book.texts.len();
                    let mut indexes = own.spans.iter().map(|span| index(own.file, *span));
                    indexes.all(|index| index.is_ok_and(|index| index < count))
                }
                Kind::Number | Kind::Date | Kind::Duration => {
                    own.texts().all(|text| number(text).is_ok())
                }
                Kind::Boolean => own.texts().all(|text| boolean(text).is_ok()),
                Kind::Error => own.texts().all(is_error),
            };
            if !known {
                return Err(GiveUp);
            }
        }
        Ok(())
    }
}

impl CellTake<'_> {
    fn blank(&mut self, count: usize) -> Read<()> {
        self.take.missing(None)?;
        self.take.filling.repeat(count - 1);
        Ok(())
    }

    /// Add the values of cells.
    fn add(&mut self, cells: Found<'_>, settings: &XlsxSettings) -> Read<()> {
        let mut rest = cells;
        while let Some((kind, own, more)) = rest.split() {
            rest = more;
            match kind {
                Kind::Blank => self.blank(own.spans.len())?,
                Kind::Text => {
                    let texts = Spans::new(own.file, own.beside, own.spans, 1);
                    self.texts(texts)?;
                }
                Kind::Shared => {
                    let texts = &own.book.texts;
                    let span = |span: &Span| texts.span(index(own.file, *span)?).ok_or(GiveUp);
                    let spans = own.spans.iter().map(span).collect::<Read<Vec<Span>>>()?;
                    own.book.refer(&spans)?;
                    self.texts(texts.at(&spans))?;
                }
                Kind::Number | Kind::Date | Kind::Duration => self.numbers(kind, own, settings)?,
                Kind::Boolean => {
                    for text in own.texts() {
                        self.take.boolean(boolean(text)?)?;
                    }
                }
                // Reading by record says which cell it is.
                Kind::Error => return Err(GiveUp),
                Kind::Asked => unreachable!("these texts were read before"),
            }
        }
        Ok(())
    }

    fn texts(&mut self, texts: Spans<'_>) -> Read<()> {
        let mut at = 0;
        while at < texts.len() {
            at += self.take.texts(texts.after(at), 0).ok_or(GiveUp)?;
            if at < texts.len() {
                self.take.text(texts.text(at), Form::Text)?;
                at += 1;
            }
        }
        Ok(())
    }

    fn numbers(&mut self, kind: Kind, cells: Found<'_>, settings: &XlsxSettings) -> Read<()> {
        let system = cells.book.system;
        let form = match kind {
            Kind::Number => Form::Number,
            _ => Form::Serial,
        };
        // A number that is shown as a date is one for a date only.
        let into = self.number.filter(|into| match kind {
            Kind::Number => true,
            Kind::Date => matches!(into, FromNumber::Day(_)),
            _ => false,
        });
        let texts = Spans::new(cells.file, cells.beside, cells.spans, 1);
        let mut at = 0;
        while at < texts.len() {
            if let Some(into) = into {
                at += self.take.filling.push_numbers(texts.after(at), into, form);
            }
            if at < texts.len() {
                let number = number(texts.text(at))?;
                let from_1904 = system == DateSystem::From1904;
                let shown = |shown| Data::DateTime(ExcelDateTime::new(number, shown, from_1904));
                let held = match kind {
                    Kind::Number => Data::Float(number),
                    Kind::Date => shown(ExcelDateTimeType::DateTime),
                    _ => shown(ExcelDateTimeType::TimeDelta),
                };
                self.take.cell(&held, settings, system)?;
                at += 1;
            }
        }
        Ok(())
    }
}

/// The number of a shared text, which stands at `span`.
#[inline(always)]
fn index(file: &[u8], span: Span) -> Read<usize> {
    let digits = Digits::of(word(file, span.start()));
    if span.len() > 7 || digits.count() != span.len() || span.len() == 0 {
        return Err(GiveUp);
    }
    Ok(digits.value() as usize)
}

/// The number that a cell holds, written as programs write numbers.
fn number(text: &[u8]) -> Read<f64> {
    let digits = |text: &[u8]| text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let mut rest = text.strip_prefix(b"-").unwrap_or(text);
    let mut part = |sign: bool| {
        if sign && let [b'-' | b'+', after @ ..] = rest {
            rest = after;
        }
        let count = digits(rest);
        let next = rest.get(count).copied();
        rest = rest.get(count + 1..).unwrap_or_default();
        (count > 0).then_some(next).ok_or(GiveUp)
    };
    let mut next = part(false)?;
    if next == Some(b'.') {
        next = part(false)?;
    }
    if matches!(next, Some(b'e' | b'E')) {
        next = part(true)?;
    }
    let text = std::str::from_utf8(text).map_err(|_| GiveUp)?;
    let number: f64 = text.parse().map_err(|_| GiveUp)?;
    (next.is_none() && number.is_finite())
        .then_some(number)
        .ok_or(GiveUp)
}

/// Whether this is an error that Calamine knows.
fn is_error(text: &[u8]) -> bool {
    let text = std::str::from_utf8(text);
    text.is_ok_and(|text| text.parse::<CellErrorType>().is_ok())
}

fn boolean(text: &[u8]) -> Read<bool> {
    match text {
        b"1" | b"true" => Ok(true),
        b"0" | b"false" => Ok(false),
        _ => Err(GiveUp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_those_that_programs_write() {
        let known = [
            ("0", 0.0),
            ("-0", -0.0),
            ("12", 12.0),
            ("1.5", 1.5),
            ("-1.5E-07", -1.5e-7),
            ("1e+3", 1000.0),
            ("1E22", 1e22),
        ];
        for (text, expected) in known {
            assert_eq!(number(text.as_bytes()), Ok(expected), "{text}");
        }
        for text in [
            "", "-", "+1", ".5", "5.", "1.", "1e", "1e+", "e5", "1.e5", "1e5.5", "1e400", "inf",
            "nan", "1 ", " 1", "1_0", "1,5", "--1", "1.2.3",
        ] {
            assert_eq!(number(text.as_bytes()), Err(GiveUp), "{text}");
        }
    }

    #[test]
    fn a_range_is_one_that_calamine_reads() {
        let check = |range: &str| {
            let element = quick_xml::events::BytesStart::from_content(
                format!("dimension ref=\"{range}\""),
                "dimension".len(),
            );
            check_range(&element)
        };
        for range in ["A1", "A1:C5", "B2:AA2", "Z9:AAA10", "A1:XFD1048576"] {
            assert_eq!(check(range), Ok(()), "{range}");
        }
        for range in [
            "", "A", "1", "A0", "a1", "C5:A1", "A5:C1", "AA1:B1", "A1:B2:C3", "A1:", "$A$1", "A01",
        ] {
            assert_eq!(check(range), Err(GiveUp), "{range}");
        }
        let other = quick_xml::events::BytesStart::from_content("dimension a=\"1\"", 9);
        assert_eq!(check_range(&other), Err(GiveUp));
        let other = quick_xml::events::BytesStart::from_content("cols ref=\"-\"", 4);
        assert_eq!(check_range(&other), Ok(()));
    }
}
