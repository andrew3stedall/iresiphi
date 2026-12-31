//! Find the free space that divides the columns of a table without lines, from where its
//! headings and the texts below them are. Where the space leaves it open which column a text
//! belongs to, that is said, and nothing is guessed.
use super::grid::Work;
use super::headings::{Box4, Heading, Line, center};
use super::invalid;
use crate::model::Result;
use std::collections::BTreeSet;

/// A gap between columns is at least the height of the text divided by this.
const NARROWEST: i64 = 3;
/// How many heights of the text a word can be away from the outer columns and belong to them.
const REACH: i64 = 2;
/// How far a word may go over the place that divides two columns, as a part of its height.
pub(super) const OVERHANG: i64 = 5;

/// How many of `columns` have text in what is clearly a row. Some can be empty, but a total or a
/// table of another kind has text in fewer.
fn most_of(columns: usize) -> usize {
    columns - columns / 4
}

/// Whether two words that belong to different columns are so close that they can be one text.
pub(super) fn is_close(left: &Box4, right: &Box4) -> bool {
    let height = (left[3] - left[1]).min(right[3] - right[1]);
    (right[0] - left[2]) * NARROWEST < height
}

/// Whether a line with these words is a row of a table whose columns are between `edges`.
pub(super) fn is_row(edges: &[i64], words: &[Box4]) -> bool {
    let mut filled = BTreeSet::new();
    for word in words {
        let at = edges.partition_point(|edge| *edge <= center(word));
        if at == 0 || at == edges.len() {
            return false;
        }
        let over = (word[3] - word[1]) / OVERHANG;
        if word[0] + over < edges[at - 1] || word[2] - over > edges[at] {
            return false;
        }
        filled.insert(at);
    }
    filled.len() >= most_of(edges.len() - 1)
}

/// Where the columns of a table are: the places between them, and from where to where each has
/// text. Neither is all there is, as another page can have longer texts.
#[derive(Clone, Default)]
pub(super) struct Extent {
    pub(super) edges: Vec<i64>,
    spans: Vec<Option<(i64, i64)>>,
    /// The columns that are often empty, as their value stands in a row above.
    repeats: BTreeSet<usize>,
}

impl Extent {
    pub(super) fn new<'l>(
        edges: &[i64],
        lines: impl Iterator<Item = &'l Line>,
        repeats: BTreeSet<usize>,
    ) -> Self {
        let mut spans = vec![None::<(i64, i64)>; edges.len() - 1];
        for (_, word) in lines.flat_map(|line| &line.words) {
            let after = edges.partition_point(|edge| *edge <= center(word));
            let span = &mut spans[after.clamp(1, edges.len() - 1) - 1];
            let (from, to) = span.unwrap_or((word[0], word[2]));
            *span = Some((from.min(word[0]), to.max(word[2])));
        }
        Self {
            edges: edges.to_vec(),
            spans,
            repeats,
        }
    }

    /// The only column that has text above or below this one, or an error when several have.
    pub(super) fn column(&self, text: &Box4) -> std::result::Result<Option<usize>, ()> {
        let spans = self.spans.iter().enumerate();
        let mut own =
            spans.filter(|(_, span)| span.is_some_and(|(from, to)| text[0] < to && text[2] > from));
        let first = own.next().map(|(at, _)| at);
        match own.next() {
            Some(_) => Err(()),
            None => Ok(first),
        }
    }

    /// Whether a line with these texts is like a row of the table.
    pub(super) fn has_row(&self, texts: &[Box4]) -> bool {
        if is_row(&self.edges, texts) {
            return true;
        }
        let columns: std::result::Result<Vec<_>, ()> =
            texts.iter().map(|text| self.column(text)).collect();
        let Ok(columns) = columns else {
            return false;
        };
        let filled: BTreeSet<usize> = columns.into_iter().flatten().collect();
        let known = filled.union(&self.repeats).count();
        filled.len() > 1 && known >= most_of(self.edges.len() - 1)
    }

    /// Whether a line with these texts can be a row that lacks some, or the rest of one in a
    /// column that `goes_on`: each text starts or ends just where others of its column do.
    pub(super) fn may_have(&self, texts: &[Box4], goes_on: &BTreeSet<usize>) -> bool {
        let mut filled = BTreeSet::new();
        for text in texts {
            let Ok(Some(column)) = self.column(text) else {
                return false;
            };
            let (from, to) = self.spans[column].expect("it has text there");
            let near = (text[3] - text[1]) / 4;
            if (text[0] - from).abs() > near && (text[2] - to).abs() > near {
                return false;
            }
            filled.insert(column);
        }
        // Any other text of a page can start where the first column does.
        filled.len() > 1 || filled.iter().any(|at| *at > 0 && goes_on.contains(at))
    }
}

/// The outer edges of the columns below `headings`, and the places between them.
pub(super) fn edges(
    headings: &[Heading],
    body: &[Line],
    wanted: &BTreeSet<&str>,
    work: &mut Work<'_>,
) -> Result<Vec<i64>> {
    // A row can lack some texts. A total has few, which are often between two columns.
    let texts = body.iter().map(|line| line.texts().len());
    let most = texts.max().unwrap_or(0).min(headings.len());
    let least = most_of(most);
    let (full, others): (Vec<&Line>, Vec<&Line>) =
        body.iter().partition(|line| line.texts().len() >= least);
    let (full, others) = match full.is_empty() {
        true => (others, full),
        false => (full, others),
    };
    let texts: Vec<Vec<(i64, i64)>> = full
        .iter()
        .map(|line| line.texts().iter().map(|text| line.bounds(text)).collect())
        .collect();
    let heights = full.iter().map(|line| line.height());
    let height = heights.min().unwrap_or(0);
    let count: usize = body.iter().map(|line| line.words.len()).sum();
    let mut cuts: Vec<i64> = Vec::with_capacity(headings.len() + 1);
    for (at, pair) in headings.windows(2).enumerate() {
        work.add(count)?;
        let (left, right) = (&pair[0], &pair[1]);
        let said = |heading: &Heading, number: usize| match wanted.contains(heading.name.as_str()) {
            true => heading.name.clone(),
            false => format!("column {number}"),
        };
        let wrong = |why: &str| {
            let (left, right) = (said(left, at + 1), said(right, at + 2));
            invalid(&format!("{why} between {left} and {right}")).with_remediation(
                "Look at the page there. If it is a table, say where its columns are with vertical_strategy explicit and explicit_vertical_lines. Leave out what is no part of it with crop.",
            )
        };
        let mut free = strips(&full, left.to, right.from, height);
        if free.is_empty() {
            // Texts can go on under the heading beside them.
            free = strips(&full, left.from, right.to, height);
        }
        let before = cuts.last().copied().unwrap_or(i64::MIN);
        let after = headings.get(at + 2).map_or(i64::MAX, |next| next.from);
        work.add(texts.len().saturating_mul(free.len()))?;
        // Best is where the most rows have one text in each column, and none is empty.
        let score = |(from, to): &(i64, i64)| {
            let cut = from + (to - from) / 2;
            let (mut several, mut has_left, mut has_right) = (0, false, false);
            for line in &texts {
                let middles = line.iter().map(|(from, to)| from + (to - from) / 2);
                let (mut lefts, mut rights) = (0usize, 0usize);
                for middle in middles.filter(|middle| (before..after).contains(middle)) {
                    match middle < cut {
                        true => lefts += 1,
                        false => rights += 1,
                    }
                }
                several += lefts.saturating_sub(1) + rights.saturating_sub(1);
                has_left |= lefts > 0;
                has_right |= rights > 0;
            }
            (several, usize::from(!has_left) + usize::from(!has_right))
        };
        let scores: Vec<_> = free.iter().map(score).collect();
        let Some(best) = scores.iter().min() else {
            return Err(wrong("there is no free space"));
        };
        let mut best: Vec<_> = (free.iter().zip(&scores))
            .filter(|(_, score)| *score == best)
            .map(|(strip, _)| *strip)
            .collect();
        best.sort_by_key(|(from, to)| (from - to, *from));
        if let [first, second, ..] = best[..]
            && (second.1 - second.0) * 2 > first.1 - first.0
        {
            return Err(wrong(
                "it is not clear which of several free spaces is the one",
            ));
        }
        let (mut from, mut to) = best[0];
        // A text that starts in one column and ends before the other is of the first with all of
        // its words, also those far from where the others end.
        let sparse = others.iter().flat_map(|line| {
            let texts = line.texts().into_iter();
            texts.map(|text| line.bounds(&text))
        });
        let mut sparse: Vec<_> = sparse.collect();
        sparse.sort_unstable();
        for (start, end) in &sparse {
            let is_left = *start <= from && *end > from && *end < to;
            if is_left && (to - end) * NARROWEST >= height {
                from = *end;
            }
        }
        sparse.sort_unstable_by_key(|(_, end)| std::cmp::Reverse(*end));
        for (start, end) in &sparse {
            let is_right = *end >= to && *start < to && *start > from;
            if is_right && (start - from) * NARROWEST >= height {
                to = *start;
            }
        }
        let cut = from + (to - from) / 2;
        // Where a space in the texts is as wide, a word at the end of one can be cut off.
        work.add(count)?;
        let space = widest_space(body, before, cut).max(widest_space(body, cut, after));
        if (to - from) * 10 <= space * 11 {
            return Err(wrong("the free space is not wider than one within a text"));
        }
        cuts.push(cut);
    }
    let first = headings.iter().map(|heading| heading.from).min();
    let last = headings.iter().map(|heading| heading.to).max();
    let (mut first, mut last) = (first.unwrap_or(0), last.unwrap_or(0));
    let (left, right) = (
        cuts.first().copied().unwrap_or(first),
        cuts.last().copied().unwrap_or(last),
    );
    for (is_full, line) in
        (full.iter().map(|line| (true, line))).chain(others.iter().map(|line| (false, line)))
    {
        // The word nearest to the inner columns belongs to the outer one, however far it is from
        // the heading. What is far from it does not.
        let mut end = if is_full { i64::MAX } else { last };
        for (_, word) in line.words.iter().filter(|(_, word)| center(word) >= right) {
            if end != i64::MAX && word[0] - end > REACH * height {
                break;
            }
            end = if end == i64::MAX {
                word[2]
            } else {
                end.max(word[2])
            };
            last = last.max(end);
        }
        let mut start = if is_full { i64::MIN } else { first };
        let words = line.words.iter().rev();
        for (_, word) in words.filter(|(_, word)| center(word) < left) {
            if start != i64::MIN && start - word[2] > REACH * height {
                break;
            }
            start = if start == i64::MIN {
                word[0]
            } else {
                start.min(word[0])
            };
            first = first.min(start);
        }
    }
    let mut edges = vec![first];
    edges.extend(cuts);
    edges.push(last);
    match edges.is_sorted_by(|a, b| a < b) {
        true => Ok(edges),
        false => Err(invalid("the headings are not beside each other")),
    }
}

/// The widest space between words of one text, of the texts between two places.
fn widest_space(lines: &[Line], from: i64, to: i64) -> i64 {
    let spaces = lines.iter().flat_map(|line| {
        let texts = line.texts().into_iter();
        texts.flat_map(|text| {
            let words = line.words[text].windows(2);
            words.map(|pair| (pair[0].1[2], pair[1].1[0]))
        })
    });
    let own = spaces.filter(|(left, right)| *left >= from && *right <= to);
    own.map(|(left, right)| right - left).max().unwrap_or(0)
}

/// The parts between two places that no word of `lines` is in.
fn strips(lines: &[&Line], from: i64, to: i64, height: i64) -> Vec<(i64, i64)> {
    if from >= to {
        return Vec::new();
    }
    let words = lines.iter().flat_map(|line| &line.words);
    let words = words.map(|(_, word)| (word[0], word[2]));
    let mut words: Vec<_> = words.filter(|word| word.0 < to && word.1 > from).collect();
    words.sort_unstable();
    words.push((to, to));
    let (mut free, mut start) = (Vec::new(), from);
    for (left, right) in words {
        if left > start && (left - start) * NARROWEST >= height {
            free.push((start, left));
        }
        start = start.max(right);
    }
    free
}
