//! Find the column names of a table that has no lines around them: the texts of each line of a
//! page, and the lines on which those texts are the names that are read. Names can take several
//! lines, and one name can be above others.
use super::area::box_of;
use super::grid::Work;
use super::rules::Rule;
use super::words::Word;
use crate::model::Result;
use std::collections::BTreeSet;
use std::ops::Range;

/// The left, top, right and bottom edges in ten-thousandths of a point.
pub(super) type Box4 = [i64; 4];

/// How many fifths of the height of the text a gap within one text can have. A space is up to
/// 0.77 of it, in a font whose letters are all equally wide.
const TEXT_GAP: i64 = 4;
/// The same where both parts together are a name.
const NAME_GAP: i64 = 6;

/// The words on one line of a page, from the left, by their position on the page.
#[derive(Clone)]
pub(super) struct Line {
    pub(super) number: u32,
    pub(super) words: Vec<(usize, Box4)>,
    pub(super) top: i64,
    pub(super) bottom: i64,
}

impl Line {
    fn new(number: u32, words: Vec<(usize, Box4)>) -> Self {
        let top = words.iter().map(|(_, bounds)| bounds[1]).min();
        let bottom = words.iter().map(|(_, bounds)| bounds[3]).max();
        Self {
            number,
            words,
            top: top.unwrap_or(0),
            bottom: bottom.unwrap_or(0),
        }
    }

    pub(super) fn middle(&self) -> i64 {
        self.top + (self.bottom - self.top) / 2
    }

    /// The height of its smallest text.
    pub(super) fn height(&self) -> i64 {
        let heights = self.words.iter().map(|(_, bounds)| height(bounds));
        heights.min().unwrap_or(0)
    }

    /// What is on it between two places. None when nothing is.
    pub(super) fn between(&self, from: i64, to: i64) -> Option<Self> {
        let words = self.words.iter();
        let words = words.filter(|(_, bounds)| (from..=to).contains(&center(bounds)));
        let words: Vec<_> = words.copied().collect();
        (!words.is_empty()).then(|| Self::new(self.number, words))
    }

    /// The texts of the line, which have a wide gap between them.
    pub(super) fn texts(&self) -> Vec<Range<usize>> {
        let mut texts: Vec<Range<usize>> = Vec::new();
        for (at, (_, bounds)) in self.words.iter().enumerate() {
            match texts.last_mut() {
                Some(text) if self.is_near(at - 1, bounds, TEXT_GAP) => text.end = at + 1,
                _ => texts.push(at..at + 1),
            }
        }
        texts
    }

    /// Whether the gap from the word at a position to the one with these bounds is small.
    fn is_near(&self, at: usize, next: &Box4, fifths: i64) -> bool {
        let before = &self.words[at].1;
        (next[0] - before[2]) * 5 <= height(before).min(height(next)) * fifths
    }

    pub(super) fn bounds(&self, text: &Range<usize>) -> (i64, i64) {
        let words = &self.words[text.clone()];
        let to = words.iter().map(|(_, bounds)| bounds[2]).max();
        (words[0].1[0], to.unwrap_or(0))
    }
}

pub(super) fn height(bounds: &Box4) -> i64 {
    bounds[3] - bounds[1]
}

pub(super) fn center(bounds: &Box4) -> i64 {
    bounds[0] + (bounds[2] - bounds[0]) / 2
}

/// The lines of `words` that `has` says are read, in the order of the page.
pub(super) fn lines(words: &[Word], has: impl Fn(Box4) -> bool) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut at = 0;
    for line in words.chunk_by(|a, b| a.line == b.line) {
        let own = (at..).zip(line.iter().map(box_of));
        let own: Vec<_> = own.filter(|(_, bounds)| has(*bounds)).collect();
        at += line.len();
        if !own.is_empty() {
            lines.push(Line::new(line[0].line, own));
        }
    }
    lines
}

/// The name of a column, and where the lowest part of it is.
#[derive(Clone)]
pub(super) struct Heading {
    pub(super) name: String,
    pub(super) from: i64,
    pub(super) to: i64,
    /// Where all of its parts are, and how many there are.
    covers: (i64, i64),
    levels: usize,
}

impl Heading {
    fn middle(&self) -> i64 {
        self.from + (self.to - self.from) / 2
    }
}

/// The names that are looked for.
pub(super) struct Names<'a> {
    pub(super) wanted: &'a BTreeSet<&'a str>,
    /// These, and the parts of those that are below each other.
    known: BTreeSet<&'a str>,
    /// How many words the longest has.
    longest: usize,
}

impl<'a> Names<'a> {
    pub(super) fn new(wanted: &'a BTreeSet<&'a str>) -> Self {
        let parts = wanted.iter().flat_map(|name| name.split(" / "));
        let known: BTreeSet<&str> = wanted.iter().copied().chain(parts).collect();
        let words = known.iter().map(|name| name.split(' ').count());
        Self {
            wanted,
            longest: words.max().unwrap_or(0),
            known,
        }
    }

    fn has(&self, name: &str) -> bool {
        self.wanted.contains(name)
    }
}

pub(super) fn text_of(line: &Line, text: &Range<usize>, words: &[Word]) -> String {
    let own = line.words[text.clone()].iter();
    let own = own.map(|(at, _)| words[*at].text.as_str());
    own.collect::<Vec<_>>().join(" ")
}

/// The texts of a line that can have names. One that is only made of names beside each other, in
/// one way, is divided, and parts that are a name together are joined.
fn named_texts(
    line: &Line,
    names: &Names<'_>,
    words: &[Word],
    work: &mut Work<'_>,
) -> Result<Vec<Range<usize>>> {
    let mut found: Vec<Range<usize>> = Vec::new();
    for text in line.texts() {
        let own = text_of(line, &text, words);
        if !names.known.contains(own.as_str()) {
            if let Some(before) = found.last()
                && line.is_near(text.start - 1, &line.words[text.start].1, NAME_GAP)
            {
                let both = before.start..text.end;
                if names.known.contains(text_of(line, &both, words).as_str()) {
                    found.pop();
                    found.push(both);
                    continue;
                }
            }
            if let Some(parts) = divided(line, &text, names, words, work)? {
                found.extend(parts);
                continue;
            }
        }
        found.push(text);
    }
    Ok(found)
}

/// The names that a text is made of, when there is one way to do so.
fn divided(
    line: &Line,
    text: &Range<usize>,
    names: &Names<'_>,
    words: &[Word],
    work: &mut Work<'_>,
) -> Result<Option<Vec<Range<usize>>>> {
    // How many ways lead to each place, up to two, and where the last name of one starts.
    let mut ways = vec![(0u8, 0usize); text.len() + 1];
    ways[0].0 = 1;
    for from in 0..text.len() {
        if ways[from].0 == 0 {
            continue;
        }
        let mut name = String::new();
        for to in from + 1..=text.len().min(from + names.longest) {
            work.add(1)?;
            let (at, _) = line.words[text.start + to - 1];
            if to > from + 1 {
                name.push(' ');
            }
            name.push_str(&words[at].text);
            if names.known.contains(name.as_str()) {
                ways[to] = ((ways[to].0 + ways[from].0).min(2), from);
            }
        }
    }
    if ways[text.len()].0 != 1 {
        return Ok(None);
    }
    let mut parts = Vec::new();
    let mut to = text.len();
    while to > 0 {
        let from = ways[to].1;
        parts.push(text.start + from..text.start + to);
        to = from;
    }
    parts.reverse();
    Ok(Some(parts))
}

/// The names on the lines of `band`, which are all of their headings, from the left.
///
/// A text above others is part of the name of each that it covers: of those above which a line
/// is drawn below it, else of those that it is above, else of the two that it is between. Where
/// the names that are read leave no doubt, they count first.
pub(super) fn headings(
    band: &[Line],
    names: &Names<'_>,
    drawn: &[Rule],
    words: &[Word],
    work: &mut Work<'_>,
) -> Result<Vec<Heading>> {
    let mut found: Vec<Heading> = Vec::new();
    for (at, line) in band.iter().enumerate().rev() {
        work.add(line.words.len())?;
        let texts = named_texts(line, names, words, work)?;
        let places: Vec<_> = texts.iter().map(|text| line.bounds(text)).collect();
        work.add(found.len().saturating_mul(places.len()))?;
        let middle = |(from, to): (i64, i64)| from + (to - from) / 2;
        // The text of this line that is nearest to each heading below it.
        let nearest: Vec<Option<usize>> = found
            .iter()
            .map(|below| {
                let away = |place: &(i64, i64)| (middle(*place) - below.middle()).abs();
                let places = places.iter().enumerate();
                places
                    .min_by_key(|(_, place)| away(place))
                    .map(|(at, _)| at)
            })
            .collect();
        let mut added = Vec::new();
        for (own, (text, place)) in texts.iter().zip(&places).enumerate() {
            let name = text_of(line, text, words);
            let is_above = |below: &Heading| below.covers.0 < place.1 && below.covers.1 > place.0;
            let mut covered: Vec<usize> = (0..found.len())
                .filter(|below| {
                    nearest[*below] == Some(own)
                        && names.has(&format!("{name} / {}", found[*below].name))
                })
                .collect();
            if covered.is_empty() {
                let next = band.get(at + 1).map_or(line.bottom, |next| next.top);
                covered = under_line(line, next, &places, own, drawn, &found);
            }
            if covered.is_empty() {
                covered = (0..found.len())
                    .filter(|at| is_above(&found[*at]))
                    .collect();
            }
            if covered.is_empty() && !names.has(&name) {
                let before = found.iter().rposition(|below| below.covers.1 <= place.0);
                let after = found.iter().position(|below| below.covers.0 >= place.1);
                if let (Some(before), Some(after)) = (before, after)
                    && after == before + 1
                    && nearest[before] == Some(own)
                    && nearest[after] == Some(own)
                {
                    covered = vec![before, after];
                }
            }
            if covered.is_empty() {
                added.push(Heading {
                    name,
                    from: place.0,
                    to: place.1,
                    covers: *place,
                    levels: 1,
                });
                continue;
            }
            let is_one = covered.len() == 1;
            for below in covered {
                let below = &mut found[below];
                let apart = format!("{name} / {}", below.name);
                below.name = match is_one && !names.has(&apart) {
                    true => format!("{name} {}", below.name),
                    false => apart,
                };
                below.levels += 1;
                if is_one {
                    below.covers.0 = below.covers.0.min(place.0);
                    below.covers.1 = below.covers.1.max(place.1);
                }
            }
        }
        found.extend(added);
        found.sort_by_key(|heading| (heading.from, heading.to));
    }
    Ok(found)
}

/// The headings above which a line is drawn that is below the text at a position.
fn under_line(
    line: &Line,
    next: i64,
    places: &[(i64, i64)],
    own: usize,
    drawn: &[Rule],
    found: &[Heading],
) -> Vec<usize> {
    let middle = |at: usize| places[at].0 + (places[at].1 - places[at].0) / 2;
    let near = line.height() / 2;
    let mut rules = drawn.iter().filter(|rule| {
        let has = |place: i64| (rule.from..=rule.to).contains(&place);
        rule.is_level
            && (line.bottom - near..=next + near).contains(&rule.place)
            && has(middle(own))
            && (0..places.len()).all(|other| other == own || !has(middle(other)))
    });
    let Some(rule) = rules.next() else {
        return Vec::new();
    };
    let is_under = |at: &usize| (rule.from..=rule.to).contains(&found[*at].middle());
    let covered: Vec<_> = (0..found.len()).filter(is_under).collect();
    // One through the whole table only divides the two lines.
    match covered.len() < found.len() {
        true => covered,
        false => Vec::new(),
    }
}

/// The first line below which names of `rows` lines end, with these, when `is_wanted` says so.
/// `from` is the first line that they can be on, and `to` the last.
#[allow(clippy::too_many_arguments)]
pub(super) fn band_that_ends_at(
    lines: &[Line],
    from: usize,
    to: usize,
    rows: usize,
    names: &Names<'_>,
    drawn: &[Rule],
    words: &[Word],
    work: &mut Work<'_>,
) -> Result<Option<(Range<usize>, Vec<Heading>)>> {
    // A name beside others can be between two of their lines.
    let most = rows.saturating_mul(2).saturating_sub(1);
    let first = from.max((to + 1).saturating_sub(most));
    for start in (first..=to).rev() {
        let found = headings(&lines[start..=to], names, drawn, words, work)?;
        let levels = found.iter().map(|heading| heading.levels).max();
        if levels > Some(rows) {
            break;
        }
        let has = |name: &&str| found.iter().any(|heading| heading.name == **name);
        if levels == Some(rows) && names.wanted.iter().all(has) {
            return Ok(Some((start..to + 1, found)));
        }
    }
    Ok(None)
}
