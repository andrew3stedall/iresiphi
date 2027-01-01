//! Read the value of a label from the texts beside, below or above it. What can also be another
//! label, or the value of one, is not taken: the reader says that it is not clear, and why.
use super::super::super::budgets::limit;
use super::super::super::label_settings::Direction;
use super::super::super::pdf_settings::Sought;
use super::area::{contains_center, middle};
use super::frame::{Frame, TICKS_IN_POINT};
use super::grid::Work;
use super::headings::Box4;
use super::labels::{Known, Label, Spot, Texts, has_digit, union};
use crate::columns::PageUnits;
use crate::model::{Error, Phase, Result};
use std::ops::Range;

/// How far to the side of its label a value can be, when the binding does not say: three inches.
const REACH: i64 = 216 * TICKS_IN_POINT;
/// How many heights of the text can be between a label and a value below it.
const FIRST_GAP: i64 = 2;

const BESIDE_OR_BELOW: &str = "the value can be to the right of it or below it, as texts without a digit are there and other texts are below";
const LONGER: &str =
    "the text after it can be the rest of a longer label, as nothing but a space is between them";
const SEVERAL: &str = "several texts are where its value can be";
const ACROSS: &str = "the text there is also below or above another text beside the label";
const RUNS_ON: &str =
    "another label seems to follow the value in the same text, and where it starts is not clear";
const MATCHES: &str = "value_regex matches its value more than once";

/// A value, and where each line of it is.
#[derive(Clone)]
pub(super) struct Value {
    pub(super) text: String,
    pub(super) places: Vec<Box4>,
}

/// What a label has.
pub(super) struct Got {
    pub(super) value: std::result::Result<Option<Value>, &'static str>,
    /// Where it was looked for.
    pub(super) searched: Box4,
    /// Whether text is directly below the label.
    pub(super) is_above_text: bool,
    /// Lines that go on below or above the value and are not read.
    pub(super) more_lines: usize,
}

/// Some words of a line, of which the first is only read from a byte on.
type Piece = (usize, Range<usize>, usize);

/// What is needed to read the values of a page.
pub(super) struct Reader<'a, 'c> {
    pub(super) texts: &'a Texts<'a>,
    pub(super) known: &'a Known,
    pub(super) frame: &'a Frame,
    pub(super) units: PageUnits,
    pub(super) longest: usize,
    pub(super) count_more: bool,
    pub(super) work: &'a mut Work<'c>,
}

/// The lines that a value was found on, and how many more there are.
type Lines = std::result::Result<(Vec<Piece>, usize), ReadError>;

enum ReadError {
    Unclear(&'static str),
    Aborted(Error),
}

impl From<&'static str> for ReadError {
    fn from(reason: &'static str) -> Self {
        Self::Unclear(reason)
    }
}

fn overlaps(a: &Box4, b: &Box4) -> bool {
    a[0] < b[2] && a[2] > b[0]
}

fn height(bounds: &Box4) -> i64 {
    bounds[3] - bounds[1]
}

impl Reader<'_, '_> {
    pub(super) fn read(&mut self, label: &Label, sought: &Sought) -> Result<Got> {
        self.work.add(1 + self.texts.lines.len())?;
        let direction = sought.rule.direction();
        let searched = self.searched(label, sought);
        let found = match (&sought.rule.offsets, direction) {
            (Some(_), _) => self.in_box(label, sought, searched),
            (None, Direction::Right) => self.right(label, sought),
            (None, Direction::Left) => self.left(label, sought),
            (None, Direction::Below | Direction::Above) => self.upright(label, sought, direction),
        };
        let below = self.nearest(&label.bounds, Direction::Below, label);
        let (value, more_lines) = match found {
            Err(ReadError::Unclear(why)) => (Err(why), 0),
            Err(ReadError::Aborted(error)) => return Err(error),
            Ok((lines, more)) => (self.value(&lines, sought)?, more),
        };
        Ok(Got {
            value,
            searched,
            is_above_text: below.is_some(),
            more_lines,
        })
    }

    /// Read the lines formed by words in a fixed rectangle.
    pub(super) fn read_area(&self, bounds: Box4, sought: &Sought) -> Result<Got> {
        let mut lines = Vec::new();
        let mut more_lines = 0;
        for (at, line) in self.texts.lines.iter().enumerate() {
            let words = 0..line.words.len();
            let stop = sought.rule.stop_at.as_ref().and_then(|stop| {
                words
                    .clone()
                    .find(|first| self.says(at, *first..words.end, stop))
            });
            let end = stop.unwrap_or(words.end);
            if end > 0 {
                if lines.len() < sought.rule.lines {
                    lines.push((at, 0..end, 0));
                } else {
                    more_lines += 1;
                }
            }
            if stop.is_some() {
                break;
            }
        }
        Ok(Got {
            value: self.value(&lines, sought)?,
            searched: bounds,
            is_above_text: false,
            more_lines,
        })
    }

    fn searched(&self, label: &Label, sought: &Sought) -> Box4 {
        let [x0, y0, x1, y1] = label.bounds;
        let height = FIRST_GAP * height(&label.bounds);
        let direction = sought.rule.direction();
        let Some(offsets) = sought.rule.offsets else {
            return match direction {
                Direction::Right => [x1, y0, x1 + REACH, y1],
                Direction::Left => [x0 - REACH, y0, x0, y1],
                Direction::Below => [x0, y1, x1, y1 + height],
                Direction::Above => [x0, y0 - height, x1, y0],
            };
        };
        let [near, far, from, to] = offsets;
        // Each is counted along its own side of the page.
        match direction {
            Direction::Right | Direction::Left => {
                let [near, from, far, to] = self.frame.ticks_of([near, from, far, to], self.units);
                match direction {
                    Direction::Right => [x1 + near, y0 + from, x1 + far, y0 + to],
                    _ => [x0 - far, y0 + from, x0 - near, y0 + to],
                }
            }
            Direction::Below | Direction::Above => {
                let [from, near, to, far] = self.frame.ticks_of([from, near, to, far], self.units);
                match direction {
                    Direction::Below => [x0 + from, y1 + near, x0 + to, y1 + far],
                    _ => [x0 + from, y0 - far, x0 + to, y0 - near],
                }
            }
        }
    }

    /// The part of some words that is of a value: up to the next label, or to the text that ends it. The
    /// first word is only read from a `byte` on.
    fn cut(
        &self,
        line: usize,
        words: Range<usize>,
        byte: usize,
        sought: &Sought,
    ) -> std::result::Result<Range<usize>, &'static str> {
        let from = words.start;
        for at in words.clone() {
            // The label itself is the start of the word that the value is in.
            if at == from && byte > 0 {
                continue;
            }
            let text = self.texts.word(line, at);
            if let Some(stop) = &sought.rule.stop_at
                && self.says(line, at..words.end, stop)
            {
                return Ok(from..at);
            }
            let known = self.known.get(&(line, at));
            let is_named = known.is_some_and(|(_, has_colon)| *has_colon);
            if is_named || (at == from && known.is_some()) {
                return Ok(from..at);
            }
            // A pattern says itself what is of the value.
            if sought.rule.value.is_some() || (known.is_none() && !text.ends_with(':')) {
                continue;
            }
            return match at == from || has_digit(self.texts.word(line, at - 1)) {
                true => Ok(from..at),
                false => Err(RUNS_ON),
            };
        }
        Ok(words)
    }

    /// Whether some words of a line start with a text. Spaces do not count.
    fn says(&self, line: usize, words: Range<usize>, text: &str) -> bool {
        let mut left = text.trim_start();
        for at in words {
            for char in self.texts.word(line, at).chars() {
                if left.is_empty() {
                    return true;
                }
                match left.strip_prefix(char) {
                    Some(rest) => left = rest.trim_start(),
                    None => return false,
                }
            }
        }
        left.is_empty()
    }

    /// The lines whose middle is beside the label, with that of the label first.
    fn beside(&self, label: &Label) -> Vec<usize> {
        let [_, top, _, bottom] = label.bounds;
        let lines = self.texts.lines.iter().enumerate();
        let own = lines.filter(|(_, line)| (top..=bottom).contains(&line.middle()));
        own.map(|(at, _)| at).collect()
    }

    fn right(&mut self, label: &Label, sought: &Sought) -> Lines {
        let has_pattern = sought.rule.value.is_some();
        let edge = label.bounds[2];
        let reaches = |line: usize, run: &Range<usize>| {
            let from = self.texts.bounds(line, run)[0];
            from >= edge && from - edge <= REACH
        };
        let (line, first, byte) = match label.rest {
            Some(Spot { word, byte }) => (label.line, word..label.run.end, byte),
            None => {
                let next = |line: usize| {
                    let run = self.texts.runs[line].iter().find(|run| reaches(line, run));
                    run.map(|run| (line, run.clone(), 0))
                };
                let is_one_line = self.texts.bounds(label.line, &label.words) == label.bounds;
                let own = next(label.line).filter(|_| is_one_line);
                let mut all = match own {
                    Some(own) => vec![own],
                    None => self.beside(label).into_iter().filter_map(next).collect(),
                };
                let Some(one) = all.pop() else {
                    return Ok((Vec::new(), 0));
                };
                if !all.is_empty() {
                    return Err(SEVERAL.into());
                }
                one
            }
        };
        let words = match has_pattern {
            true => {
                let runs = self.texts.runs[line].iter();
                let last = runs.filter(|run| run.start >= first.start && reaches(line, run));
                first.start..last.map(|run| run.end).max().unwrap_or(0).max(first.end)
            }
            false => first,
        };
        let end = words.end;
        let words = self.cut(line, words, byte, sought)?;
        if words.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let place = self.texts.bounds(line, &words);
        let is_open = sought.rule.direction.is_none() && sought.is_text && !has_pattern;
        if is_open
            && label.rest.is_none()
            && !label.has_colon
            && !words.clone().any(|at| has_digit(self.texts.word(line, at)))
            && self.can_be_heading(label, &place)
        {
            return Err(BESIDE_OR_BELOW.into());
        }
        if is_open && !label.is_set_off && !has_digit(&self.texts.word(line, words.start)[byte..]) {
            return Err(LONGER.into());
        }
        let stopped = self.is_stop(line, words.end..end, sought);
        let mut lines = vec![(line, words, byte)];
        let more = if stopped {
            0
        } else {
            self.go_on(&mut lines, place, Direction::Below, label, sought)?
        };
        Ok((lines, more))
    }

    /// Whether a label and the text beside it can be headings with their values below them. Not
    /// when another label is below it, as in a list of them.
    fn can_be_heading(&self, label: &Label, beside: &Box4) -> bool {
        let below = self.nearest(&label.bounds, Direction::Below, label);
        let Some((line, runs)) = below else {
            return self.nearest(beside, Direction::Below, label).is_some();
        };
        let mut words = runs.iter().cloned().flatten();
        let is_label = runs
            .iter()
            .any(|run| self.known.contains_key(&(line, run.start)));
        !is_label && !words.any(|at| self.texts.word(line, at).ends_with(':'))
    }

    fn left(&self, label: &Label, sought: &Sought) -> Lines {
        let edge = label.bounds[0];
        let (line, words) = if label.words.start > label.run.start {
            (label.line, label.run.start..label.words.start)
        } else {
            let next = |line: usize| {
                let own = |run: &&Range<usize>| {
                    let to = self.texts.bounds(line, run)[2];
                    to <= edge && edge - to <= REACH
                };
                let mut runs = self.texts.runs[line].iter().filter(own);
                let last = runs.next_back()?.clone();
                // A pattern can go over a wide gap.
                let first = match sought.rule.value.is_some() {
                    true => runs.next().map_or(last.start, |run| run.start),
                    false => last.start,
                };
                Some((line, first..last.end))
            };
            let is_one_line = self.texts.bounds(label.line, &label.words) == label.bounds;
            let own = next(label.line).filter(|_| is_one_line);
            let mut all: Vec<_> = match own {
                Some(own) => vec![own],
                None => self.beside(label).into_iter().filter_map(next).collect(),
            };
            let Some(one) = all.pop() else {
                return Ok((Vec::new(), 0));
            };
            if !all.is_empty() {
                return Err(SEVERAL.into());
            }
            one
        };
        // What another label has starts after that.
        let mut from = words.start;
        for at in words.clone() {
            if let Some((end, _)) = self.known.get(&(line, at)) {
                from = from.max(*end);
            }
            if self.texts.word(line, at).ends_with(':') {
                from = from.max(at + 1);
            }
            if let Some(stop) = &sought.rule.stop_at
                && self.says(line, at..words.end, stop)
            {
                from = at + 1;
            }
        }
        let own = from.min(words.end)..words.end;
        if own.is_empty() {
            return Ok((Vec::new(), 0));
        }
        Ok((vec![(line, own, 0)], 0))
    }

    /// The nearest line below or above a box that has texts over or under it, and those.
    fn nearest(
        &self,
        bounds: &Box4,
        direction: Direction,
        label: &Label,
    ) -> Option<(usize, Vec<Range<usize>>)> {
        let is_below = direction == Direction::Below;
        let count = self.texts.lines.len();
        let mut lines: Box<dyn Iterator<Item = usize>> = match is_below {
            true => Box::new(0..count),
            false => Box::new((0..count).rev()),
        };
        lines.find_map(|line| {
            let runs = self.texts.runs[line].iter().filter(|run| {
                let own = self.texts.bounds(line, run);
                let is_label = line == label.line && **run == label.run;
                let (gap, is_past) = match is_below {
                    true => (own[1] - bounds[3], middle(own).1 > bounds[3]),
                    false => (bounds[1] - own[3], middle(own).1 < bounds[1]),
                };
                let least = height(&own).min(height(bounds));
                !is_label && is_past && gap <= FIRST_GAP * least && overlaps(&own, bounds)
            });
            let runs: Vec<_> = runs.cloned().collect();
            (!runs.is_empty()).then_some((line, runs))
        })
    }

    fn upright(&mut self, label: &Label, sought: &Sought, direction: Direction) -> Lines {
        let Some((line, runs)) = self.nearest(&label.bounds, direction, label) else {
            return Ok((Vec::new(), 0));
        };
        let words = match (&runs[..], &sought.rule.value) {
            ([one], _) => one.clone(),
            ([first, .., last], Some(_)) => first.start..last.end,
            _ => return Err(SEVERAL.into()),
        };
        let place = self.texts.bounds(line, &words);
        let others = self.texts.runs[label.line].iter();
        let mut others = others.filter(|run| **run != label.run);
        if others.any(|run| overlaps(&self.texts.bounds(label.line, run), &place)) {
            return Err(ACROSS.into());
        }
        let end = words.end;
        let words = self.cut(line, words, 0, sought)?;
        if words.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let stopped = self.is_stop(line, words.end..end, sought);
        let mut lines = vec![(line, words, 0)];
        let over = [
            place[0].min(label.bounds[0]),
            place[1],
            place[2].max(label.bounds[2]),
            place[3],
        ];
        let more = if stopped {
            0
        } else {
            self.go_on(&mut lines, over, direction, label, sought)?
        };
        if direction == Direction::Above {
            lines.reverse();
        }
        Ok((lines, more))
    }

    fn is_stop(&self, line: usize, remaining: Range<usize>, sought: &Sought) -> bool {
        !remaining.is_empty()
            && sought
                .rule
                .stop_at
                .as_ref()
                .is_some_and(|stop| self.says(line, remaining, stop))
    }

    /// Add the lines on which a value goes on, up to as many as it has, and give the number of the
    /// others. `place` is the first line of it.
    fn go_on(
        &mut self,
        lines: &mut Vec<Piece>,
        mut place: Box4,
        direction: Direction,
        label: &Label,
        sought: &Sought,
    ) -> std::result::Result<usize, ReadError> {
        let mut more = 0;
        // When reading an unconfigured field to the right, nearby body text is common.
        let can_count =
            self.count_more && (sought.rule.direction.is_some() || sought.rule.lines > 1);
        while can_count || lines.len() < sought.rule.lines {
            self.work
                .add(1 + self.texts.lines.len())
                .map_err(ReadError::Aborted)?;
            let Some((line, runs)) = self.nearest(&place, direction, label) else {
                break;
            };
            let own = self.texts.bounds(line, &runs[0]);
            let gap = match direction {
                Direction::Below => own[1] - place[3],
                _ => place[1] - own[3],
            };
            if 2 * gap > 3 * height(&own).min(height(&place)) {
                break;
            }
            let [run] = &runs[..] else {
                if lines.len() < sought.rule.lines {
                    return Err(SEVERAL.into());
                }
                break;
            };
            let words = match self.cut(line, run.clone(), 0, sought) {
                Ok(words) => words,
                Err(_) if lines.len() >= sought.rule.lines => run.clone(),
                Err(why) => return Err(why.into()),
            };
            if words.is_empty() {
                break;
            }
            let stopped = self.is_stop(line, words.end..run.end, sought);
            match lines.len() < sought.rule.lines {
                true => lines.push((line, words, 0)),
                false => more += 1,
            }
            if stopped {
                break;
            }
            // The next line is below this one, and still as wide as what is read.
            place = [place[0], own[1], place[2], own[3]];
        }
        Ok(more)
    }

    fn in_box(&self, label: &Label, sought: &Sought, bounds: Box4) -> Lines {
        let direction = sought.rule.direction();
        let has_pattern = sought.rule.value.is_some();
        let is_in = |line: usize, at: usize| {
            let is_label = line == label.line && label.words.contains(&at);
            !is_label && contains_center(bounds, self.texts.lines[line].words[at].1)
        };
        // Text that is in one word with the label is of the value, wherever the box starts.
        let attached = label.rest.filter(|rest| rest.byte > 0);
        let order: Vec<usize> = match direction {
            Direction::Above => (0..self.texts.lines.len()).rev().collect(),
            _ => (0..self.texts.lines.len()).collect(),
        };
        let mut more = 0;
        let mut lines = Vec::new();
        for line in order {
            let count = self.texts.lines[line].words.len();
            let mut runs: Vec<Range<usize>> = Vec::new();
            for run in &self.texts.runs[line] {
                let mut own = run.clone().filter(|at| is_in(line, *at));
                if let Some(first) = own.next() {
                    runs.push(first..own.last().unwrap_or(first) + 1);
                }
            }
            let mut byte = 0;
            if let Some(rest) = attached
                && line == label.line
            {
                byte = rest.byte;
                match runs.first_mut() {
                    Some(first) if first.start == rest.word + 1 => first.start = rest.word,
                    _ => runs.insert(0, rest.word..rest.word + 1),
                }
            }
            if runs.is_empty() {
                continue;
            }
            // Stop cleanly before a multi-column line (such as a table header) that begins with
            // `stop_at`, rather than failing with SEVERAL on text after the value.
            if runs.len() > 1
                && let Some(stop) = &sought.rule.stop_at
                && self.says(line, runs[0].clone(), stop)
            {
                break;
            }
            let words = match (&runs[..], direction) {
                ([one], _) => one.clone(),
                ([first, .., last], _) if has_pattern => first.start..last.end.min(count),
                ([first, ..], Direction::Right) => first.clone(),
                ([.., last], Direction::Left) => last.clone(),
                _ if lines.len() >= sought.rule.lines => break,
                _ => return Err(SEVERAL.into()),
            };
            let cut = self.cut(line, words.clone(), byte, sought);
            let taken = match cut {
                Err(_) if lines.len() >= sought.rule.lines => words.clone(),
                cut => cut?,
            };
            if taken.is_empty() {
                break;
            }
            if lines.len() < sought.rule.lines {
                lines.push((line, taken.clone(), byte));
            } else {
                more += 1;
            }
            if self.is_stop(line, taken.end..words.end, sought) {
                break;
            }
        }
        if direction == Direction::Above {
            lines.reverse();
        }
        Ok((lines, more))
    }

    /// The text of these lines, or what the pattern of the binding picks of it.
    fn value(
        &self,
        lines: &[Piece],
        sought: &Sought,
    ) -> Result<std::result::Result<Option<Value>, &'static str>> {
        let mut text = String::new();
        // Where each word is in it.
        let mut words: Vec<(Range<usize>, usize, Box4)> = Vec::new();
        for (nth, (line, own, byte)) in lines.iter().enumerate() {
            for at in own.clone() {
                if !text.is_empty() {
                    text.push(if at == own.start { '\n' } else { ' ' });
                }
                let word = self.texts.word(*line, at);
                let word = if at == own.start {
                    &word[*byte..]
                } else {
                    word
                };
                limit(text.len() + word.len() <= self.longest, "PDF field bytes")?;
                let from = text.len();
                text.push_str(word);
                words.push((from..text.len(), nth, self.texts.lines[*line].words[at].1));
            }
        }
        let picked = match &sought.rule.value {
            None => 0..text.len(),
            Some(pattern) => {
                let pattern = pattern.regex(Phase::Source)?;
                let mut all = pattern.captures_iter(&text);
                let first = all.next();
                if all.next().is_some() {
                    return Ok(Err(MATCHES));
                }
                let own = first.and_then(|found| found.iter().last().flatten());
                own.map_or(0..0, |own| own.range())
            }
        };
        if text[picked.clone()].trim().is_empty() {
            return Ok(Ok(None));
        }
        let mut places: Vec<(usize, Box4)> = Vec::new();
        let own = words
            .iter()
            .filter(|(at, ..)| at.start < picked.end && at.end > picked.start);
        for (_, nth, bounds) in own {
            match places.last_mut() {
                Some((line, place)) if line == nth => *place = union(*place, *bounds),
                _ => places.push((*nth, *bounds)),
            }
        }
        Ok(Ok(Some(Value {
            text: text[picked].to_owned(),
            places: places.into_iter().map(|(_, place)| place).collect(),
        })))
    }
}
