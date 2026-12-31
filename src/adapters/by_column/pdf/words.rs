//! Put the glyphs of a page together into words, and the words into lines and blocks, in the
//! order a person reads them: from the top down, and each line from the left. Several columns
//! of text beside each other are read across, row by row.
use super::glyphs::Glyph;
use super::invalid;
use crate::model::*;
use hayro_interpret::kurbo::{Point, Rect, Vec2};
use std::collections::HashMap;

/// How far glyphs of one word may be apart, as parts of the size of the smaller one. A space
/// is about a quarter wide, but less than 0.15 in some justified text.
const WIDEST_GAP: f64 = 0.1;
/// How far a glyph may go back over the one drawn just before it.
const FURTHEST_BACK: f64 = 0.5;
/// The same for parts that are not drawn one after the other: numbers can overlap by chance.
const FURTHEST_BACK_APART: f64 = 0.1;
/// How far the baseline may move within a word, as for a sign that sits lower.
const BASELINE_STEP: f64 = 0.3;
/// The same where the size changes. A raised digit is not part of the word before it: `12.50`
/// with a note 2 must not be read as `12.502`.
const RESIZED_BASELINE_STEP: f64 = 0.1;
/// The cosine of the largest angle between glyphs of one word.
const SAME_DIRECTION: f64 = 0.98;
/// How far the baselines of the words of one line may be apart.
const LINE_STEP: f64 = 0.5;
/// How many times larger the text is that a raised or lowered word belongs to.
const RAISED_SIZES: std::ops::RangeInclusive<f64> = 1.2..=3.0;
/// How far from a raised word that text may be, as parts of its size.
const RAISED_GAP: f64 = 0.5;
/// How far apart two copies of a glyph may be that are drawn to make it bold.
const COPY_STEP: f64 = 0.1;

/// A word of a page. All numbers count from 1 within the page.
pub(super) struct Word {
    pub(super) block: u32,
    pub(super) line: u32,
    pub(super) word: u32,
    pub(super) text: String,
    /// Its left, top, right and bottom edges in hundredths of a point.
    pub(super) edges: [i32; 4],
}

/// The glyphs of a word so far.
struct Joined {
    text: String,
    bounds: Rect,
    /// Where its first glyph starts on the baseline.
    start: Point,
    /// Where its last one ends.
    end: Point,
    along: Vec2,
    size: f64,
    /// Whether a space was drawn after it, so that nothing else belongs to it.
    is_closed: bool,
}

struct Line {
    words: Vec<Joined>,
    bounds: Rect,
}

/// The words of a page whose `glyphs` come in the order they are drawn.
pub(super) fn in_order(glyphs: Vec<Glyph>) -> Result<Vec<Word>> {
    let is_placed = |glyph: &Glyph| {
        let (bounds, start, end) = (glyph.bounds, glyph.start, glyph.end);
        glyph.size.is_finite() && bounds.is_finite() && start.is_finite() && end.is_finite()
    };
    if !glyphs.iter().all(is_placed) {
        return Err(invalid("text has no place on the page"));
    }
    let lines = lines(joined(glyphs));
    let mut words = Vec::new();
    let (mut block, mut before) = (0, None::<Rect>);
    for (line, number) in lines.into_iter().zip(1..) {
        let height = |bounds: Rect| bounds.height();
        let starts_block = before.is_none_or(|before| {
            line.bounds.y0 - before.y1 > height(before).max(height(line.bounds))
        });
        block += u32::from(starts_block);
        before = Some(line.bounds);
        for word in line.words {
            words.push(Word {
                block,
                line: number,
                word: words.len() as u32 + 1,
                edges: edges(word.bounds)?,
                text: word.text,
            });
        }
    }
    Ok(words)
}

/// Whether nothing is to be seen where a glyph with this text is.
fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|char| char.is_whitespace() || char.is_control())
}

/// The words of `glyphs` in the order they are drawn.
fn joined(glyphs: Vec<Glyph>) -> Vec<Joined> {
    let mut words: Vec<Joined> = Vec::new();
    let mut drawn = Drawn::new();
    for glyph in glyphs {
        if is_blank(&glyph.text) {
            if let Some(word) = words.last_mut() {
                word.is_closed = true;
            }
            continue;
        }
        if is_copy(&glyph, &mut drawn) {
            continue;
        }
        let next = Joined {
            text: glyph.text,
            bounds: glyph.bounds,
            start: glyph.start,
            end: glyph.end,
            along: glyph.along,
            size: glyph.size,
            is_closed: false,
        };
        match words.last_mut() {
            Some(word) if word.goes_on_with(&next, FURTHEST_BACK) => word.append(next),
            _ => words.push(next),
        }
    }
    words
}

/// The first copy of each glyph, by its text, its size, and its place on a grid.
type Drawn = HashMap<(String, u64, i64, i64), Point>;

/// Whether the same glyph was `drawn` at this place before: to make it bold, or to give it an
/// outline.
fn is_copy(glyph: &Glyph, drawn: &mut Drawn) -> bool {
    let step = glyph.size * COPY_STEP;
    if step <= 0.0 {
        return false;
    }
    let cell = |value: f64| (value / step).floor() as i64;
    let (column, row) = (cell(glyph.start.x), cell(glyph.start.y));
    let mut key = (glyph.text.clone(), glyph.size.to_bits(), 0, 0);
    // A copy that is less than a step away can be in any of the cells around.
    for x in -1..=1 {
        for y in -1..=1 {
            (key.2, key.3) = (column.saturating_add(x), row.saturating_add(y));
            if (drawn.get(&key)).is_some_and(|first| first.distance(glyph.start) <= step) {
                return true;
            }
        }
    }
    (key.2, key.3) = (column, row);
    drawn.insert(key, glyph.start);
    false
}

impl Joined {
    /// Whether `next` starts where this ends, so that both are one word. It may start
    /// `furthest_back` before the end, as a part of the size.
    fn goes_on_with(&self, next: &Self, furthest_back: f64) -> bool {
        let size = self.size.min(next.size);
        let step = next.start - self.end;
        let (gap, shift) = (step.dot(self.along), step.cross(self.along).abs());
        let is_resized = (self.size - next.size).abs() > RESIZED_BASELINE_STEP * size;
        let most_shift = match is_resized {
            true => RESIZED_BASELINE_STEP,
            false => BASELINE_STEP,
        };
        !self.is_closed
            && self.along.dot(next.along) > SAME_DIRECTION
            && shift <= most_shift * size
            && (-furthest_back * size..=WIDEST_GAP * size).contains(&gap)
    }

    fn append(&mut self, next: Self) {
        self.text.push_str(&next.text);
        self.bounds = self.bounds.union(next.bounds);
        (self.end, self.along, self.size) = (next.end, next.along, next.size);
        self.is_closed = next.is_closed;
    }

    /// Whether this is raised or lowered text beside `other`, such as the number of a note.
    fn is_raised_beside(&self, other: &Self) -> bool {
        let middle = self.bounds.center().y;
        let gap = (other.bounds.x0 - self.bounds.x1).max(self.bounds.x0 - other.bounds.x1);
        RAISED_SIZES.contains(&(other.size / self.size))
            && (other.bounds.y0..=other.bounds.y1).contains(&middle)
            && gap <= RAISED_GAP * other.size
    }
}

/// The height of the line that each word is on. `words` come from the top down.
fn baselines(words: &[Joined]) -> Vec<f64> {
    let own = |word: &Joined| word.start.y;
    let baseline = |(index, word): (usize, &Joined)| {
        let near =
            |other: &&Joined| (own(other) - own(word)).abs() <= RAISED_SIZES.end() * word.size;
        let above = words[..index].iter().rev().take_while(near);
        let below = words[index + 1..].iter().take_while(near);
        let mut others = above.chain(below);
        let beside = others.find(|other| word.is_raised_beside(other));
        own(beside.unwrap_or(word))
    };
    words.iter().enumerate().map(baseline).collect()
}

/// The words by line, both in order. What is at the same place stays as it was drawn.
fn lines(mut words: Vec<Joined>) -> Vec<Line> {
    words.sort_by(|a, b| (a.start.y.total_cmp(&b.start.y)).then(a.start.x.total_cmp(&b.start.x)));
    let baselines = baselines(&words);
    let mut words: Vec<_> = baselines.into_iter().zip(words).collect();
    words.sort_by(|(a, _), (b, _)| a.total_cmp(b));
    let mut lines: Vec<Line> = Vec::new();
    // The baseline and size of the first word of the line.
    let mut first = None;
    for (baseline, word) in words {
        let is_on_line = first.is_some_and(|(top, size): (f64, f64)| {
            // A small line can be close below a large one.
            baseline - top <= LINE_STEP * size.min(word.size)
        });
        match lines.last_mut() {
            Some(line) if is_on_line || first.is_some_and(|(top, _)| top == baseline) => {
                line.bounds = line.bounds.union(word.bounds);
                line.words.push(word);
            }
            _ => {
                first = Some((baseline, word.size));
                lines.push(Line {
                    bounds: word.bounds,
                    words: vec![word],
                });
            }
        }
    }
    for line in &mut lines {
        let mut words = std::mem::take(&mut line.words);
        words.sort_by(|a, b| a.bounds.x0.total_cmp(&b.bounds.x0));
        // Parts of a word can be drawn at different times.
        for word in words {
            match line.words.last_mut() {
                Some(before) if before.goes_on_with(&word, FURTHEST_BACK_APART) => {
                    before.append(word)
                }
                _ => line.words.push(word),
            }
        }
    }
    lines
}

/// The edges of a box in hundredths of a point, each rounded once.
fn edges(bounds: Rect) -> Result<[i32; 4]> {
    let mut edges = [0; 4];
    for (edge, value) in edges
        .iter_mut()
        .zip([bounds.x0, bounds.y0, bounds.x1, bounds.y1])
    {
        let rounded = (value * 100.0).round();
        if rounded.abs() > f64::from(i32::MAX) {
            return Err(invalid("text is too far from the page"));
        }
        *edge = rounded as i32;
    }
    Ok(edges)
}
