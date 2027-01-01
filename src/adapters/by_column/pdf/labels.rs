//! Find the labels of a document on a page, such as `Invoice number`: by their text, where a text
//! of the page starts or ends with it. `values.rs` reads what stands beside or below each.
use super::super::super::label_settings::{Direction, Said};
use super::super::super::pdf_settings::Sought;
use super::grid::Work;
use super::headings::{Box4, Line};
use super::words::Word;
use crate::model::{Phase, Result};
use std::collections::BTreeMap;
use std::ops::Range;

/// What can stand between a label and its value.
const SEPARATORS: [char; 2] = [':', '#'];

/// The lines of a page, with the texts of each that have a wide gap between them.
pub(super) struct Texts<'w> {
    pub(super) lines: Vec<Line>,
    pub(super) runs: Vec<Vec<Range<usize>>>,
    words: &'w [Word],
}

impl<'w> Texts<'w> {
    pub(super) fn new(lines: Vec<Line>, words: &'w [Word]) -> Self {
        Self {
            runs: lines.iter().map(Line::texts).collect(),
            lines,
            words,
        }
    }

    pub(super) fn word(&self, line: usize, at: usize) -> &'w str {
        &self.words[self.lines[line].words[at].0].text
    }

    fn of(&self, line: usize, words: Range<usize>) -> Vec<&'w str> {
        words.map(|at| self.word(line, at)).collect()
    }

    /// The box around some words of a line.
    pub(super) fn bounds(&self, line: usize, words: &Range<usize>) -> Box4 {
        let own = self.lines[line].words[words.clone()].iter();
        let own = own.map(|(_, bounds)| *bounds);
        own.reduce(union).unwrap_or_default()
    }
}

pub(super) fn union(a: Box4, b: Box4) -> Box4 {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

pub(super) fn has_digit(text: &str) -> bool {
    text.chars().any(|char| char.is_ascii_digit())
}

/// A place in a text: a word, and a byte of that.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Spot {
    pub(super) word: usize,
    pub(super) byte: usize,
}

/// A label on a page.
pub(super) struct Label {
    /// The line with the last word of it, and the text there that it is in.
    pub(super) line: usize,
    pub(super) run: Range<usize>,
    /// The words of it on that line.
    pub(super) words: Range<usize>,
    /// Where more of the same text follows it.
    pub(super) rest: Option<Spot>,
    pub(super) bounds: Box4,
    pub(super) has_colon: bool,
    /// Whether it is clearly a label: something other than a space is between it and what follows.
    pub(super) is_set_off: bool,
}

/// Where a word starts a label that is looked for: the word after it, and whether a colon is there.
pub(super) type Known = BTreeMap<(usize, usize), (usize, bool)>;

/// A text of a label at a word, before it is known whether it is at a place for one.
struct Found {
    line: usize,
    run: Range<usize>,
    from: usize,
    /// The first line of a label on two lines.
    above: Option<Box4>,
    end: Spot,
    has_colon: bool,
    has_separator: bool,
}

/// How much of a label the words of a text say.
enum Match<'l> {
    Whole(Spot),
    /// All of them are of the label, which goes on.
    Part(&'l str),
}

/// Match a label with `texts` from the first one on. Spaces do not count.
fn literal<'l>(texts: &[&str], label: &'l str) -> Option<Match<'l>> {
    let mut left = label.trim_start();
    for (word, text) in texts.iter().enumerate() {
        for (byte, char) in text.char_indices() {
            if left.is_empty() {
                return (byte == 0 || ends_there(label, &text[byte..]))
                    .then_some(Match::Whole(Spot { word, byte }));
            }
            left = left.strip_prefix(char)?.trim_start();
        }
    }
    Some(match left.is_empty() {
        true => Match::Whole(Spot {
            word: texts.len(),
            byte: 0,
        }),
        false => Match::Part(left),
    })
}

/// Whether a label can end where `rest` follows it in the same word: `Invoice` is not in
/// `Invoices`, but in `Invoice:`, and `Invoice #` is in `Invoice #7`.
fn ends_there(label: &str, rest: &str) -> bool {
    let is_letter = |char: Option<char>| char.is_some_and(char::is_alphanumeric);
    rest.starts_with(SEPARATORS) || !is_letter(label.trim_end().chars().last())
}

/// Where a pattern matches a text, as its first word and the place after it.
fn pattern(texts: &[&str], pattern: &regex::Regex, direction: Direction) -> Option<(usize, Spot)> {
    let whole = texts.join(" ");
    let found = pattern.find(&whole).filter(|found| !found.is_empty())?;
    let mut starts = Vec::with_capacity(texts.len());
    let mut start = 0;
    for text in texts {
        starts.push(start);
        start += text.len() + 1;
    }
    let from = starts.binary_search(&found.start()).ok()?;
    if direction != Direction::Right || found.end() == whole.len() {
        let word = texts.len();
        return Some((from, Spot { word, byte: 0 }));
    }
    let word = starts.partition_point(|start| *start <= found.end()) - 1;
    let byte = found.end() - starts[word];
    let rest = texts[word].get(byte..)?;
    let is_end = byte == 0 || rest.is_empty() || ends_there(found.as_str(), rest);
    let (word, byte) = match rest.is_empty() {
        true => (word + 1, 0),
        false => (word, byte),
    };
    is_end.then_some((from, Spot { word, byte }))
}

/// Go over what is between a label that ends at a place and its value, and say whether there is
/// a colon, or anything.
fn separated(texts: &[&str], mut at: Spot) -> (Spot, bool, bool) {
    let (mut has_colon, mut has_any) = (false, false);
    while let Some(text) = texts.get(at.word) {
        let rest = &text[at.byte..];
        let after = rest.trim_start_matches(SEPARATORS);
        let own = &rest[..rest.len() - after.len()];
        // A sign directly before a number is of that.
        let is_of_value = at.byte == 0 && !after.is_empty() && !own.contains(':');
        if own.is_empty() || is_of_value {
            break;
        }
        (has_colon, has_any) = (has_colon | own.contains(':'), true);
        if !after.is_empty() {
            at.byte += own.len();
            break;
        }
        at = Spot {
            word: at.word + 1,
            byte: 0,
        };
    }
    (at, has_colon, has_any)
}

/// The labels of a page, in its order, for each of those that are `sought`.
pub(super) fn find(
    texts: &Texts<'_>,
    sought: &[Sought],
    work: &mut Work<'_>,
) -> Result<(Vec<Vec<Label>>, Known)> {
    let mut labels: Vec<Vec<Label>> = sought.iter().map(|_| Vec::new()).collect();
    let mut known = Known::new();
    for line in 0..texts.lines.len() {
        for run in &texts.runs[line] {
            let own = texts.of(line, run.clone());
            let mut patterns = Vec::new();
            for (at, label) in sought.iter().enumerate() {
                if let Said::Pattern(own_pattern) = &label.rule.said {
                    let direction = label.rule.direction();
                    let regex = own_pattern.regex(Phase::Source)?;
                    patterns
                        .extend(pattern(&own, regex, direction).map(|(from, end)| (at, from, end)));
                }
            }
            for from in 0..own.len() {
                work.add(sought.len())?;
                let mut here: Vec<(usize, Found)> = Vec::new();
                let ended = |end: Spot, has_own: bool| {
                    let (end, has_colon, has_any) = separated(&own, end);
                    Found {
                        line,
                        run: run.clone(),
                        from: run.start + from,
                        above: None,
                        end: Spot {
                            word: run.start + end.word,
                            ..end
                        },
                        has_colon: has_colon || has_own,
                        has_separator: has_any || has_own,
                    }
                };
                let starts = patterns.iter().filter(|(_, start, _)| *start == from);
                here.extend(starts.map(|(at, _, end)| (*at, ended(*end, false))));
                for (at, label) in sought.iter().enumerate() {
                    let Said::Texts(all) = &label.rule.said else {
                        continue;
                    };
                    for text in all {
                        let found = match literal(&own[from..], text) {
                            None => continue,
                            Some(Match::Whole(end)) => {
                                let end = Spot {
                                    word: from + end.word,
                                    ..end
                                };
                                Some(ended(end, text.trim_end().ends_with(':')))
                            }
                            Some(Match::Part(rest)) if from == 0 => {
                                on_next_line(texts, (line, run), rest, work)?
                            }
                            Some(Match::Part(_)) => None,
                        };
                        here.extend(found.map(|found| (at, found)));
                    }
                }
                // A label that others start with is not one of those.
                let reach = |found: &Found| (found.line, found.end);
                let Some(longest) = here.iter().map(|(_, found)| reach(found)).max() else {
                    continue;
                };
                here.retain(|(_, found)| reach(found) == longest);
                here.dedup_by_key(|(at, _)| *at);
                for (at, found) in here {
                    let entry = known.entry((line, found.from)).or_insert((0, false));
                    if found.above.is_none() {
                        entry.0 = entry.0.max(found.end.word);
                    }
                    entry.1 |= found.has_colon;
                    let before = from.checked_sub(1).map(|before| own[before]);
                    let direction = sought[at].rule.direction();
                    labels[at].extend(placed(texts, found, before, direction));
                }
            }
        }
    }
    Ok((labels, known))
}

/// The rest of a label whose first words are all of a text, on the line below that.
fn on_next_line(
    texts: &Texts<'_>,
    (line, run): (usize, &Range<usize>),
    rest: &str,
    work: &mut Work<'_>,
) -> Result<Option<Found>> {
    let above = texts.bounds(line, run);
    for below in line + 1..texts.lines.len() {
        let own = &texts.lines[below];
        work.add(1)?;
        let height = (above[3] - above[1]).min(own.height());
        if 2 * (own.top - above[3]) > 3 * height {
            break;
        }
        let over = |run: &&Range<usize>| {
            let bounds = texts.bounds(below, run);
            bounds[0] < above[2] && bounds[2] > above[0]
        };
        let Some(run) = texts.runs[below].iter().find(over) else {
            continue;
        };
        let own = texts.of(below, run.clone());
        let Some(Match::Whole(end)) = literal(&own, rest) else {
            return Ok(None);
        };
        let (end, has_colon, has_any) = separated(&own, end);
        let has_own = rest.trim_end().ends_with(':');
        return Ok(Some(Found {
            line: below,
            run: run.clone(),
            from: run.start,
            above: Some(above),
            end: Spot {
                word: run.start + end.word,
                ..end
            },
            has_colon: has_colon || has_own,
            has_separator: has_any || has_own,
        }));
    }
    Ok(None)
}

/// The label that was found, if it is where one with its value in a `direction` can be. `before`
/// is the word before it in the same text.
fn placed(
    texts: &Texts<'_>,
    found: Found,
    before: Option<&str>,
    direction: Direction,
) -> Option<Label> {
    let is_end = found.end.word == found.run.end;
    let is_there = match direction {
        // In a text, the value of another one can end where a label starts. Without a digit
        // before it, it is not clear that the label does not start earlier, as in `Due date:`.
        Direction::Right => before.is_none_or(|before| found.has_colon && has_digit(before)),
        Direction::Below | Direction::Above => before.is_none() && is_end,
        Direction::Left => is_end,
    };
    if !is_there {
        return None;
    }
    let last = found.end.word + usize::from(found.end.byte > 0);
    let words = found.from..last;
    let own = texts.bounds(found.line, &words);
    Some(Label {
        line: found.line,
        bounds: found.above.map_or(own, |above| union(above, own)),
        words,
        rest: (!is_end).then_some(found.end),
        is_set_off: found.has_separator || is_end,
        has_colon: found.has_colon,
        run: found.run,
    })
}

/// Every occurrence of any text in `choices` on the page, for bounding a dynamic region.
/// Matches follow the same word-boundary and multi-line rules as printed labels.
pub(super) fn find_landmark(
    texts: &Texts<'_>,
    choices: &[String],
    work: &mut Work<'_>,
) -> Result<Vec<Box4>> {
    let mut found = Vec::new();
    for line in 0..texts.lines.len() {
        for run in &texts.runs[line] {
            let own = texts.of(line, run.clone());
            // Skip words already covered by a match earlier in the same run so overlapping
            // alternatives do not double-count one occurrence.
            let mut covered_until = 0;
            for from in 0..own.len() {
                if from < covered_until {
                    continue;
                }
                work.add(choices.len())?;
                let mut best: Option<(usize, Spot, Option<Box4>)> = None;
                for text in choices {
                    let matched = match literal(&own[from..], text) {
                        None => None,
                        Some(Match::Whole(end)) => {
                            let end = Spot {
                                word: from + end.word,
                                ..end
                            };
                            let (end, ..) = separated(&own, end);
                            Some((
                                line,
                                Spot {
                                    word: run.start + end.word,
                                    ..end
                                },
                                None,
                            ))
                        }
                        Some(Match::Part(rest)) if from == 0 => {
                            on_next_line(texts, (line, run), rest, work)?
                                .map(|part| (part.line, part.end, part.above))
                        }
                        Some(Match::Part(_)) => None,
                    };
                    if let Some((end_line, end_spot, above)) = matched {
                        let reach = (end_line, end_spot);
                        if best.as_ref().is_none_or(|(best_line, best_spot, _)| {
                            reach > (*best_line, *best_spot)
                        }) {
                            best = Some((end_line, end_spot, above));
                        }
                    }
                }
                if let Some((end_line, end_spot, above)) = best {
                    let last = end_spot.word + usize::from(end_spot.byte > 0);
                    let start = if above.is_some() {
                        texts.runs[end_line]
                            .iter()
                            .find(|r| r.start <= end_spot.word && end_spot.word <= r.end)
                            .map_or(0, |r| r.start)
                    } else {
                        run.start + from
                    };
                    let words = start..last.max(start + 1);
                    let own_bounds = texts.bounds(end_line, &words);
                    let bounds = above.map_or(own_bounds, |top| union(top, own_bounds));
                    found.push(bounds);
                    if above.is_none() {
                        covered_until = last.saturating_sub(run.start);
                    }
                }
            }
        }
    }
    Ok(found)
}
