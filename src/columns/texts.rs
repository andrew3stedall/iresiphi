//! The texts of a column: one buffer of bytes, and where in it each record's text
//! stands. A text that repeats is held once.
use super::spans::{Placed, Spans};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// Bytes after the last text, so that a short text can be copied in blocks of this size.
pub(crate) const PADDING: usize = 32;

/// Where a text stands in an [`Arena`]: its start and its length in one word. In a column
/// whose repeated texts are held once, equal views are equal texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct View(u64);

impl View {
    const LENGTH_BITS: u32 = 24;
    const LONGEST: usize = (1 << Self::LENGTH_BITS) - 1;
    const FURTHEST: usize = (1 << (u64::BITS - Self::LENGTH_BITS)) - 1;

    /// None when the text is too long, or too far into the buffer, for one word.
    pub(crate) fn new(start: usize, len: usize) -> Option<Self> {
        let fits = len <= Self::LONGEST && start <= Self::FURTHEST - Self::LONGEST;
        fits.then_some(Self((start as u64) << Self::LENGTH_BITS | len as u64))
    }

    #[inline]
    pub(crate) fn start(self) -> usize {
        (self.0 >> Self::LENGTH_BITS) as usize
    }

    #[inline]
    pub(crate) fn len(self) -> usize {
        self.0 as usize & Self::LONGEST
    }

    /// The same text once `bytes` bytes stand before its buffer.
    #[inline]
    fn after(self, bytes: usize) -> Self {
        Self(self.0 + ((bytes as u64) << Self::LENGTH_BITS))
    }
}

/// The bytes of the texts of one or more columns.
#[derive(Debug, Default)]
pub(crate) struct Arena {
    /// Whole texts, each valid UTF-8, and then [`PADDING`] bytes.
    bytes: Vec<u8>,
    json: OnceLock<bool>,
    csv: OnceLock<bool>,
}

impl Arena {
    /// `bytes` holds the texts, one after another.
    pub(super) fn new(mut bytes: Vec<u8>) -> Self {
        bytes.resize(bytes.len() + PADDING, 0);
        Self {
            bytes,
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn text(&self, view: View) -> &str {
        let bytes = &self.bytes[view.start()..][..view.len()];
        // SAFETY: a view covers one whole text, which was checked when it was added.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    /// The texts and the [`PADDING`] bytes after them.
    pub(crate) fn padded(&self) -> &[u8] {
        &self.bytes
    }

    fn texts(&self) -> &[u8] {
        &self.bytes[..self.bytes.len().saturating_sub(PADDING)]
    }

    /// Whether no text has a character that JSON writes as an escape.
    pub(crate) fn plain_in_json(&self) -> bool {
        *self.json.get_or_init(|| {
            let (blocks, rest) = self.texts().as_chunks::<16>();
            let escapes = |block| crate::json_string::escape_mask(block) != 0;
            !blocks.iter().any(escapes)
                && !rest
                    .iter()
                    .any(|&byte| crate::json_string::needs_escape(byte))
        })
    }

    /// Whether every text can stand in a CSV file as it is: none has a comma, a quote, a
    /// line ending or a backslash.
    pub(crate) fn plain_in_csv(&self) -> bool {
        *self.csv.get_or_init(|| {
            let special = |byte: &u8| matches!(byte, b',' | b'"' | b'\n' | b'\r' | b'\\');
            // Without a way out in the middle, the compiler checks whole blocks at once.
            let blocks = self.texts().chunks(4096);
            !blocks.into_iter().any(|block| {
                let found = block
                    .iter()
                    .fold(false, |found, byte| found | special(byte));
                found
            })
        })
    }
}

/// The text of each record of a column.
#[derive(Debug, Clone)]
pub(crate) struct Texts {
    pub(crate) arena: Arc<Arena>,
    pub(crate) cells: TextCells,
}

#[derive(Debug, Clone)]
pub(crate) enum TextCells {
    /// Few texts, each held once: which one each record has.
    Coded {
        codes: Vec<u32>,
        values: Arc<Vec<View>>,
    },
    /// The text of each record. Texts that are equal may stand in several places.
    Viewed(Vec<View>),
}

impl Texts {
    pub(crate) fn len(&self) -> usize {
        match &self.cells {
            TextCells::Coded { codes, .. } => codes.len(),
            TextCells::Viewed(views) => views.len(),
        }
    }

    #[inline]
    pub(crate) fn view(&self, index: usize) -> View {
        match &self.cells {
            TextCells::Coded { codes, values } => values[codes[index] as usize],
            TextCells::Viewed(views) => views[index],
        }
    }

    #[inline]
    pub(crate) fn at(&self, index: usize) -> &str {
        self.arena.text(self.view(index))
    }

    /// One text for each of `texts`.
    #[cfg(test)]
    pub(crate) fn of<'a>(texts: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut filling = Filling::default();
        for text in texts {
            filling.push(text.as_bytes())?;
        }
        Some(Self::join(vec![filling]))
    }

    /// The texts of `parts` one after another.
    pub(crate) fn join(parts: Vec<Filling>) -> Self {
        let rows: usize = parts.iter().map(Filling::len).sum();
        let starts: Vec<usize> = parts
            .iter()
            .scan(0, |end, part| {
                let start = *end;
                *end += part.bytes.len();
                Some(start)
            })
            .collect();
        let size = parts.iter().map(|part| part.bytes.len()).sum::<usize>();
        let mut bytes = Vec::with_capacity(size + PADDING);
        for part in &parts {
            bytes.extend_from_slice(&part.bytes);
        }
        let arena = Arc::new(Arena::new(bytes));
        if let Some((values, codes)) = shared_codes(&parts, &starts, &arena, rows) {
            let mut all = Vec::with_capacity(rows);
            for (part, codes) in parts.iter().zip(codes) {
                let Cells::Coded(own) = &part.cells else {
                    unreachable!("every part has codes")
                };
                all.extend(own.iter().map(|&code| codes[code as usize]));
            }
            let values = Arc::new(values);
            return Self {
                arena,
                cells: TextCells::Coded { codes: all, values },
            };
        }
        let mut views = Vec::with_capacity(rows);
        for (part, &start) in parts.iter().zip(&starts) {
            match &part.cells {
                Cells::Coded(codes) => {
                    let values: Vec<_> = part.values.iter().map(|v| v.after(start)).collect();
                    views.extend(codes.iter().map(|&code| values[code as usize]));
                }
                Cells::Viewed(own) => views.extend(own.iter().map(|view| view.after(start))),
            }
        }
        Self {
            arena,
            cells: TextCells::Viewed(views),
        }
    }
}

/// The texts of `parts` with one code for each, and what the codes of each part become.
/// None when a part has no codes, or when together they have too many texts.
fn shared_codes(
    parts: &[Filling],
    starts: &[usize],
    arena: &Arena,
    rows: usize,
) -> Option<(Vec<View>, Vec<Vec<u32>>)> {
    if !parts
        .iter()
        .all(|part| matches!(part.cells, Cells::Coded(_)))
    {
        return None;
    }
    let mut known = Known::default();
    let mut values = Vec::new();
    let mut codes = Vec::with_capacity(parts.len());
    for (part, &start) in parts.iter().zip(starts) {
        let mut own = Vec::with_capacity(part.values.len());
        for view in &part.values {
            let view = view.after(start);
            let text = arena.text(view).as_bytes();
            let key = Known::key(text);
            let same = |code: u32| arena.text(values[code as usize]).as_bytes() == text;
            own.push(match known.find(key, same) {
                Ok(code) => code,
                Err(slot) => {
                    if too_many(values.len(), rows) {
                        return None;
                    }
                    values.push(view);
                    known.add(slot, key)
                }
            });
        }
        codes.push(own);
    }
    Some((values, codes))
}

/// Most different texts of a column that are looked up even when few of them are repeated.
pub(super) const MOST_CODES: usize = 4096;

/// Whether to stop looking up each text of a column, of which there are `values` different
/// ones among the first `rows`, because too few of them are repeated.
fn too_many(values: usize, rows: usize) -> bool {
    if values < 1024 || values <= rows / 4 {
        return false;
    }
    // When all texts are as common as each other, so many repeats among so many rows mean
    // that there are about this many. Asked once, it tells names from numbers of records
    // long before each has been seen.
    let expected = rows.saturating_mul(rows) / (2 * (rows - values)).max(1);
    values >= MOST_CODES || values == 1024 && expected > MOST_CODES
}

/// The texts one thread adds to a column.
#[derive(Debug, Default)]
pub(crate) struct Filling {
    bytes: Vec<u8>,
    cells: Cells,
    /// The text of each code.
    values: Vec<View>,
    known: Known,
}

#[derive(Debug)]
enum Cells {
    Coded(Vec<u32>),
    Viewed(Vec<View>),
}

impl Default for Cells {
    fn default() -> Self {
        Self::Coded(Vec::new())
    }
}

impl Filling {
    pub(crate) fn len(&self) -> usize {
        match &self.cells {
            Cells::Coded(codes) => codes.len(),
            Cells::Viewed(views) => views.len(),
        }
    }

    /// The memory its texts take.
    pub(super) fn held_bytes(&self) -> usize {
        let cells = match &self.cells {
            Cells::Coded(codes) => size_of_val(&**codes),
            Cells::Viewed(views) => size_of_val(&**views),
        };
        cells + self.bytes.len() + size_of_val(&*self.values)
    }

    /// The least memory its texts take in a column with others. With few different ones there
    /// is only a code for each record, and the texts themselves may be there already.
    pub(super) fn least_held(&self) -> usize {
        let codes = self.len() * size_of::<u32>();
        let Cells::Viewed(views) = &self.cells else {
            return codes;
        };
        let mut different = HashSet::with_hasher(ahash::RandomState::new());
        let too_many = views.iter().any(|view| {
            different.insert(&self.bytes[view.start()..][..view.len()]);
            different.len() > MOST_CODES
        });
        match too_many {
            true => size_of_val(&**views) + views.iter().map(|view| view.len()).sum::<usize>(),
            false => codes,
        }
    }

    /// Add the text of the next record, which is valid UTF-8. None when it is too long.
    #[inline]
    pub(crate) fn push(&mut self, text: &[u8]) -> Option<()> {
        let Self {
            bytes,
            cells,
            values,
            known,
        } = self;
        match cells {
            Cells::Coded(codes) => {
                let key = Known::key(text);
                match known.find(key, |code| is_text(bytes, values[code as usize], text)) {
                    Ok(code) => codes.push(code),
                    Err(slot) => return self.add(slot, key, text),
                }
            }
            Cells::Viewed(views) => {
                let last = *views.last().expect("a column starts with codes");
                let same = last.len() == text.len() && &bytes[last.start()..][..last.len()] == text;
                views.push(if same { last } else { append(bytes, text)? });
            }
        }
        Some(())
    }

    /// [`Filling::push`] for a text that is an entry of a dictionary. `known` is zero until
    /// the entry has a code here, and then it is that code and one.
    #[inline]
    pub(crate) fn push_entry(&mut self, known: &mut u32, text: &[u8]) -> Option<()> {
        if let (Cells::Coded(codes), Some(code)) = (&mut self.cells, known.checked_sub(1)) {
            codes.push(code);
            return Some(());
        }
        self.push(text)?;
        if let Cells::Coded(codes) = &self.cells {
            *known = codes.last()? + 1;
        }
        Some(())
    }

    /// Add `texts` up to the first that [`Spans::plain`] leaves, or that starts with a
    /// backslash. Gives how many.
    pub(super) fn push_spans(&mut self, texts: Spans<'_>, leave: u32) -> Option<usize> {
        let mut texts = texts.plain(leave).take_while(|text| !text.is_escaped());
        let mut added = 0;
        while let Self {
            bytes,
            cells: Cells::Coded(codes),
            values,
            known,
        } = &mut *self
        {
            let mut other = None;
            for text in &mut texts {
                added += 1;
                let key = text.key();
                let same = |code| is_text(bytes, values[code as usize], text.bytes());
                match known.find(key, same) {
                    Ok(code) => codes.push(code),
                    Err(slot) => {
                        other = Some((slot, key, text));
                        break;
                    }
                }
            }
            let Some((slot, key, text)) = other else {
                return Some(added);
            };
            self.add(slot, key, text.bytes())?;
        }
        let Cells::Viewed(views) = &mut self.cells else {
            unreachable!("the loop ends with views")
        };
        let mut last = *views.last().expect("a column starts with codes");
        let mut last_key = Known::key(&self.bytes[last.start()..][..last.len()]);
        for text in texts {
            added += 1;
            let key = text.key();
            if key != last_key || !is_text(&self.bytes, last, text.bytes()) {
                last = View::new(self.bytes.len(), text.len())?;
                last_key = key;
                text.append_to(&mut self.bytes);
            }
            views.push(last);
        }
        Some(added)
    }

    #[cold]
    fn add(&mut self, slot: usize, key: Key, text: &[u8]) -> Option<()> {
        let view = append(&mut self.bytes, text)?;
        let Cells::Coded(codes) = &mut self.cells else {
            unreachable!("only codes are looked up")
        };
        if too_many(self.values.len(), codes.len()) {
            let values = &self.values;
            let mut views: Vec<_> = codes.iter().map(|&code| values[code as usize]).collect();
            views.push(view);
            self.cells = Cells::Viewed(views);
            self.values = Vec::new();
            self.known = Known::default();
            return Some(());
        }
        self.values.push(view);
        codes.push(self.known.add(slot, key));
        Some(())
    }

    /// The text of the record at `index`.
    pub(super) fn text(&self, index: usize) -> &str {
        let view = match &self.cells {
            Cells::Coded(codes) => self.values[codes[index] as usize],
            Cells::Viewed(views) => views[index],
        };
        std::str::from_utf8(&self.bytes[view.start()..][..view.len()])
            .expect("only valid UTF-8 is added")
    }

    /// Give the next `count` records the text of the last one.
    pub(crate) fn repeat(&mut self, count: usize) {
        match &mut self.cells {
            Cells::Coded(codes) => repeat_last(codes, count),
            Cells::Viewed(views) => repeat_last(views, count),
        }
    }
}

/// Whether `text` is the one at `view` of `bytes`, when both have the same key.
#[inline(always)]
fn is_text(bytes: &[u8], view: View, text: &[u8]) -> bool {
    view.len() == text.len() && (text.len() <= 16 || &bytes[view.start()..][..text.len()] == text)
}

impl Placed<'_> {
    /// [`Known::key`] of the text.
    #[inline(always)]
    fn key(self) -> Key {
        let last = if self.len() > 8 {
            last_word(self.bytes())
        } else {
            0
        };
        Known::key_of(self.first_word(), last, self.len())
    }

    /// Whether the text starts with a backslash.
    #[inline(always)]
    fn is_escaped(&self) -> bool {
        self.first_word() as u8 == b'\\'
    }

    #[inline(always)]
    fn append_to(self, bytes: &mut Vec<u8>) {
        if self.len() > 16 {
            bytes.extend_from_slice(self.bytes());
            return;
        }
        // A copy of a known size takes no call.
        let len = bytes.len() + self.len();
        bytes.extend_from_slice(self.block());
        bytes.truncate(len);
    }
}

/// Add the last of `items` another `count` times.
pub(crate) fn repeat_last<T: Copy>(items: &mut Vec<T>, count: usize) {
    if let Some(&last) = items.last() {
        items.resize(items.len() + count, last);
    }
}

#[inline]
pub(super) fn append(bytes: &mut Vec<u8>, text: &[u8]) -> Option<View> {
    let view = View::new(bytes.len(), text.len())?;
    bytes.extend_from_slice(text);
    Some(view)
}

/// The first eight bytes of a text, or all of them and then zeros.
#[inline]
pub(crate) fn first_word(text: &[u8]) -> u64 {
    let four = |at: usize| {
        u64::from(u32::from_le_bytes([
            text[at],
            text[at + 1],
            text[at + 2],
            text[at + 3],
        ]))
    };
    match text.len() {
        0 => 0,
        // The middle byte is the first or the last when there are fewer than three.
        len @ 1..=3 => {
            u64::from(text[0])
                | u64::from(text[len / 2]) << (8 * (len / 2))
                | u64::from(text[len - 1]) << (8 * (len - 1))
        }
        len @ 4..=7 => four(0) | four(len - 4) << (8 * (len - 4)),
        _ => four(0) | four(4) << 32,
    }
}

/// The last eight bytes of a text of at least eight.
#[inline]
fn last_word(text: &[u8]) -> u64 {
    let word = text.last_chunk::<8>().expect("the text has eight bytes");
    u64::from_le_bytes(*word)
}

/// The different ones of some texts, numbered from zero in the order they come.
pub(crate) struct Different {
    arena: Arc<Arena>,
    texts: Vec<View>,
    known: Known,
}

impl Different {
    /// The different texts among those at `views` in `arena`, and the number of each. None
    /// when there are more than `most`.
    pub(super) fn of(arena: &Arc<Arena>, views: &[View], most: usize) -> Option<(Self, Vec<u32>)> {
        let mut different = Self {
            arena: Arc::clone(arena),
            texts: Vec::new(),
            known: Known::default(),
        };
        let mut numbers = Vec::with_capacity(views.len());
        for view in views {
            let text = arena.text(*view).as_bytes();
            let key = Known::key(text);
            numbers.push(match different.search(key, text) {
                Ok(number) => number,
                Err(slot) => {
                    if different.texts.len() == most {
                        return None;
                    }
                    different.texts.push(*view);
                    different.known.add(slot, key)
                }
            });
        }
        Some((different, numbers))
    }

    pub(super) fn count(&self) -> usize {
        self.texts.len()
    }

    /// The memory the texts themselves take, each once.
    pub(super) fn held_bytes(&self) -> usize {
        let bytes = self.texts.iter().map(|view| view.len());
        size_of_val(&*self.texts) + bytes.sum::<usize>()
    }

    /// The number of `text`, which `key` is of, or the slot that is free for it.
    #[inline]
    fn search(&self, key: Key, text: &[u8]) -> Result<u32, usize> {
        let bytes = &self.arena.bytes;
        let same = |number: u32| is_text(bytes, self.texts[number as usize], text);
        self.known.find(key, same)
    }

    #[inline]
    pub(super) fn find(&self, text: &str) -> Option<u32> {
        let text = text.as_bytes();
        self.search(Known::key(text), text).ok()
    }
}

/// A number for each of the texts of two columns at these views, the same for equal texts of
/// either, and how many different ones there are.
pub(super) fn numbers_of_both(sides: [(&Arc<Arena>, &[View]); 2]) -> ([Vec<u64>; 2], u32) {
    let of = |(arena, views): (&Arc<Arena>, &[View])| {
        Different::of(arena, views, usize::MAX).expect("no more texts than can be counted")
    };
    let (own, numbers) = of(sides[0]);
    let (arena, views) = sides[1];
    let known: Vec<_> = views
        .iter()
        .map(|view| own.find(arena.text(*view)))
        .collect();
    // The others get numbers after those.
    let rest = views
        .iter()
        .zip(&known)
        .filter(|(_, known)| known.is_none());
    let rest: Vec<View> = rest.map(|(view, _)| *view).collect();
    let (others, rest) = of((arena, &rest));
    let before = own.count() as u32;
    let mut rest = rest.into_iter().map(|number| before + number);
    let known = known.into_iter();
    let known = known.map(|known| known.or_else(|| rest.next()).expect("one of the rest"));
    let numbers = [
        numbers.into_iter().map(u64::from).collect(),
        known.map(u64::from).collect(),
    ];
    (numbers, before + others.count() as u32)
}

/// Finds the code of a text seen before.
#[derive(Debug, Default)]
struct Known {
    /// The code of a text and one, at the place its hash gives or after it; zero when free.
    slots: Vec<u32>,
    /// The key of each code's text.
    keys: Vec<Key>,
}

/// What the first bytes, the length and the last bytes of a text give. For texts of up to 16
/// bytes that have the same length it is the same only when they are.
type Key = (u64, u64);

impl Known {
    fn key(text: &[u8]) -> Key {
        let last = if text.len() > 8 { last_word(text) } else { 0 };
        Self::key_of(first_word(text), last, text.len())
    }

    /// The key of a text of `len` bytes, by its first eight and its last eight, which are
    /// zero when it has no more than eight.
    #[inline(always)]
    fn key_of(first: u64, last: u64, len: usize) -> Key {
        (first, last.rotate_left(29) ^ len as u64)
    }

    #[inline]
    fn hash((word, end): Key) -> u64 {
        let mixed =
            (word ^ end.wrapping_mul(0x9e37_79b9_7f4a_7c15)) as u128 * 0xa076_1d64_78bd_642f_u128;
        (mixed >> 64) as u64 ^ mixed as u64
    }

    /// The code of the text that `key` is of, or the slot that is free for it. `same`
    /// compares it in full with the text of a code that has the same key.
    #[inline]
    fn find(&self, key: Key, same: impl Fn(u32) -> bool) -> Result<u32, usize> {
        if self.slots.is_empty() {
            return Err(0);
        }
        let mask = self.slots.len() - 1;
        let mut slot = Self::hash(key) as usize & mask;
        loop {
            match self.slots[slot] {
                0 => return Err(slot),
                code if self.keys[code as usize - 1] == key && same(code - 1) => {
                    return Ok(code - 1);
                }
                _ => slot = (slot + 1) & mask,
            }
        }
    }

    /// Give the text that `key` is of the next code, at the slot that [`Known::find`] found
    /// free.
    fn add(&mut self, slot: usize, key: Key) -> u32 {
        self.keys.push(key);
        let code = self.keys.len() as u32;
        if self.keys.len() * 2 > self.slots.len() {
            let size = (self.slots.len() * 2).max(64);
            self.slots = vec![0; size];
            for (code, key) in (1..).zip(&self.keys) {
                let mut slot = Self::hash(*key) as usize & (size - 1);
                while self.slots[slot] != 0 {
                    slot = (slot + 1) & (size - 1);
                }
                self.slots[slot] = code;
            }
        } else {
            self.slots[slot] = code;
        }
        code - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(texts: &[&str]) -> Filling {
        let mut filling = Filling::default();
        for text in texts {
            filling.push(text.as_bytes()).unwrap();
        }
        filling
    }

    #[test]
    fn repeated_texts_are_held_once_also_when_parts_are_joined() {
        let long = "a text longer than sixteen bytes";
        let first = [
            "",
            "a",
            "ab",
            "abc",
            "abcd",
            "abcdefgh",
            "abcdefghi",
            long,
            "a",
            long,
        ];
        let second = ["abc", long, "ü", "", "a text longer than sixteen byteS"];
        let joined = Texts::join(vec![filled(&first), filled(&second), filled(&[])]);
        let all: Vec<&str> = (0..joined.len()).map(|i| joined.at(i)).collect();
        assert_eq!(all, [&first[..], &second[..]].concat());
        let TextCells::Coded { values, .. } = &joined.cells else {
            panic!("so few texts have codes");
        };
        assert_eq!(values.len(), 10);
        assert_eq!(joined.view(2 + 1), joined.view(first.len()));
    }

    #[test]
    fn texts_of_different_lengths_are_never_taken_for_each_other() {
        // What the lookup compares first is the same for both.
        let pair = ["X\0\0\0\0\u{8}\0\0", "X\0\0\0\0\u{8}\0\0\0"];
        let keys = pair.map(|text| Known::key(text.as_bytes()));
        assert_eq!(keys[0], keys[1]);
        let twice = [pair[0], pair[1], pair[1], pair[0]];
        let texts = Texts::join(vec![filled(&twice), filled(&twice)]);
        let all: Vec<&str> = (0..texts.len()).map(|i| texts.at(i)).collect();
        assert_eq!(all, [twice, twice].concat());
    }

    #[test]
    fn many_different_texts_have_no_codes() {
        let texts: Vec<String> = (0..10_000).map(|i| format!("text {}", i / 2)).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let few = ["one", "two", "one"];
        let joined = Texts::join(vec![filled(&few), filled(&texts)]);
        assert!(matches!(joined.cells, TextCells::Viewed(_)));
        let all: Vec<&str> = (0..joined.len()).map(|i| joined.at(i)).collect();
        assert_eq!(all, [&few[..], &texts[..]].concat());
        // A text that follows itself is held once.
        assert_eq!(joined.view(4003), joined.view(4004));
    }

    #[test]
    fn how_often_texts_repeat_says_whether_they_get_codes() {
        // Whether so many texts have codes when each is one of `different`.
        let coded = |count: usize, different: usize| {
            let mut state = 1u64;
            let texts = (0..count).map(|_| {
                state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
                format!("text {}", (state >> 33) as usize % different)
            });
            let texts: Vec<String> = texts.collect();
            let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
            let half = count / 2;
            let filled = [&texts[..half], &texts[half..]].map(filled);
            let ways = filled
                .each_ref()
                .map(|part| matches!(part.cells, Cells::Coded(_)));
            let joined = Texts::join(filled.into());
            let all: Vec<&str> = (0..joined.len()).map(|i| joined.at(i)).collect();
            assert_eq!(all, texts);
            (ways, matches!(joined.cells, TextCells::Coded { .. }))
        };
        assert_eq!(coded(4000, 100), ([true; 2], true));
        assert_eq!(coded(4000, 2000), ([true; 2], true));
        assert_eq!(coded(4000, 1_000_000), ([false; 2], false));
        assert_eq!(coded(40_000, 3000), ([true; 2], true));
        assert_eq!(coded(40_000, 30_000), ([false; 2], false));
    }

    #[test]
    fn a_text_can_be_repeated() {
        let mut filling = filled(&["x", "y"]);
        filling.repeat(3);
        let texts = Texts::join(vec![filling]);
        let all: Vec<&str> = (0..texts.len()).map(|i| texts.at(i)).collect();
        assert_eq!(all, ["x", "y", "y", "y", "y"]);
    }

    #[test]
    fn entries_of_a_dictionary_are_the_texts_they_stand_for() {
        // Each dictionary has a text of the one before, and the last one has so many that
        // the texts have no codes any more.
        let many: Vec<String> = (0..3000).map(|i| format!("text {i}")).collect();
        let dictionaries = [&many[..3], &many[2..5], &many[..]];
        let mut filling = filled(&["text 1"]);
        let mut expected = vec!["text 1"];
        for (nth, texts) in dictionaries.iter().enumerate() {
            let mut known = vec![0; texts.len()];
            for entry in (0..texts.len()).chain((0..texts.len()).rev()) {
                let text = &texts[entry];
                let known = &mut known[entry];
                filling.push_entry(known, text.as_bytes()).unwrap();
                expected.push(text);
            }
            assert_eq!(matches!(filling.cells, Cells::Coded(_)), nth < 2);
            // Texts may come between the entries.
            filling.push(b"text 4").unwrap();
            expected.push("text 4");
        }
        let texts = Texts::join(vec![filling]);
        let all: Vec<&str> = (0..texts.len()).map(|i| texts.at(i)).collect();
        assert_eq!(all, expected);
    }

    #[test]
    fn a_buffer_knows_whether_its_texts_need_escapes() {
        let plain = |texts: &[&str]| {
            let arena = Texts::of(texts.iter().copied()).unwrap().arena;
            (arena.plain_in_json(), arena.plain_in_csv())
        };
        assert_eq!(plain(&["plain", "ü and more than sixteen"]), (true, true));
        assert_eq!(plain(&["a,b"]), (true, false));
        assert_eq!(plain(&["a text of seventeen \u{1}"]), (false, true));
        assert_eq!(plain(&["\\N"]), (false, false));
    }

    #[test]
    fn the_first_word_tells_short_texts_apart() {
        let mut words: Vec<_> = (0..=8).map(|len| first_word(&b"abcdefgh"[..len])).collect();
        let expected = u64::from_le_bytes(*b"abcdefgh");
        assert_eq!(words[8], expected);
        for (len, word) in words.iter().enumerate().take(8) {
            assert_eq!(*word, expected & ((1u64 << (8 * len)) - 1), "{len}");
        }
        words.dedup();
        assert_eq!(words.len(), 9);
    }
}
