//! The part of a page that a binding reads. Words are kept or left out whole, and
//! lines are cut.
use super::super::super::page_area::PageArea;
use super::frame::{Frame, ticks};
use super::rules::Rule;
use super::words::Word;
use crate::columns::PageUnits;

/// Boxes with their left, top, right and bottom edges in ten-thousandths of a point.
pub(super) struct Area {
    crop: Option<[i64; 4]>,
    within: Option<[i64; 4]>,
    outside: Option<[i64; 4]>,
}

/// The box of a word in the same places.
pub(super) fn box_of(word: &Word) -> [i64; 4] {
    let bounds = word.bounds;
    [bounds.x0, bounds.y0, bounds.x1, bounds.y1].map(ticks)
}

/// Whether the center of a word falls in the given box.
pub(super) fn contains_center(bounds: [i64; 4], word: [i64; 4]) -> bool {
    let (x, y) = middle(word);
    (bounds[0]..=bounds[2]).contains(&x) && (bounds[1]..=bounds[3]).contains(&y)
}

/// The middle of a box.
pub(super) fn middle([x0, y0, x1, y1]: [i64; 4]) -> (i64, i64) {
    (x0 + (x1 - x0) / 2, y0 + (y1 - y0) / 2)
}

impl Area {
    pub(super) fn new(frame: &Frame, settings: &PageArea, units: PageUnits) -> Self {
        let place = |edges| frame.ticks_of(edges, units);
        Self {
            crop: settings.crop.map(place),
            within: settings.within.map(place),
            outside: settings.outside.map(place),
        }
    }

    /// Whether a word with this box is read.
    pub(super) fn has(&self, word: [i64; 4]) -> bool {
        let (x, y) = middle(word);
        let is_in = |[x0, y0, x1, y1]: [i64; 4]| x >= x0 && x <= x1 && y >= y0 && y <= y1;
        let is_whole = |[x0, y0, x1, y1]: [i64; 4]| {
            word[0] >= x0 && word[1] >= y0 && word[2] <= x1 && word[3] <= y1
        };
        let is_apart = |[x0, y0, x1, y1]: [i64; 4]| {
            word[2] <= x0 || word[0] >= x1 || word[3] <= y0 || word[1] >= y1
        };
        self.crop.is_none_or(is_in)
            && self.within.is_none_or(is_whole)
            && self.outside.is_none_or(is_apart)
    }

    /// What is read of a line.
    pub(super) fn cut(&self, mut rule: Rule) -> Option<Rule> {
        // The edges across the line, and along it.
        let turned = |[x0, y0, x1, y1]: [i64; 4]| match rule.is_level {
            true => ((y0, y1), (x0, x1)),
            false => ((x0, x1), (y0, y1)),
        };
        if let Some(((near, far), (start, end))) = self.outside.map(turned)
            && rule.place > near
            && rule.place < far
            && rule.from < end
            && rule.to > start
        {
            return None;
        }
        if let Some(((near, far), (start, end))) = self.within.map(turned)
            && (rule.place < near || rule.place > far || rule.from < start || rule.to > end)
        {
            return None;
        }
        if let Some(((near, far), (start, end))) = self.crop.map(turned) {
            if rule.place < near || rule.place > far {
                return None;
            }
            (rule.from, rule.to) = (rule.from.max(start), rule.to.min(end));
        }
        (rule.from < rule.to).then_some(rule)
    }
}
