//! Say which lines of text are the rows of a table without lines between them: where the table
//! ends, and which lines go on with a cell of the row above or below them.
use super::grid::Work;
use super::headings::{Line, center};
use super::invalid;
use crate::model::Result;
use std::collections::BTreeSet;

/// How many heights of the text a gap must have to end a table.
const END_GAP: i64 = 3;

/// The lines of a row, by their position.
pub(super) type Row = Vec<usize>;

/// How many of the `lines` that follow `before`, if anything does, are of the table: up to the
/// first gap that is clearly wider than all before it.
pub(super) fn end(before: Option<&Line>, lines: &[Line]) -> usize {
    let mut last = before;
    let mut widest = 0;
    let mut has_rows = false;
    for (at, line) in lines.iter().enumerate() {
        if let Some(above) = last {
            let gap = line.middle() - above.middle();
            // The first row can be far below the headings.
            if at > 0 {
                let height = above.height().min(line.height());
                if gap > (widest * 9 / 5).max(END_GAP * height) {
                    return at;
                }
                widest = if has_rows { widest.max(gap) } else { gap };
                has_rows = true;
            } else {
                widest = gap;
            }
        }
        last = Some(line);
    }
    lines.len()
}

/// What is known of a line before it is part of a row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// It starts a row of its own.
    Main,
    /// The binding leaves it out by its text.
    LeftOut,
    /// It only has text in columns whose text can go on.
    Rest,
}

/// The rows that lines of text make.
pub(super) struct Rows {
    pub(super) rows: Vec<Row>,
    /// Those with text in one column only, where the binding does not say whether that goes on
    /// with another row.
    pub(super) alone: BTreeSet<usize>,
    /// Whether the first row starts with a line that has only text that can go on, and whether
    /// another row has such a line above its own.
    pub(super) leads: bool,
    pub(super) has_above: bool,
}

/// The rows that `lines` make in columns between `edges`. Where they are a part of a table that
/// started on a page before, text at the top that can go on stays a row of its own.
pub(super) fn rows(
    lines: &[Line],
    edges: &[i64],
    wrapped: Option<&BTreeSet<usize>>,
    is_left_out: impl Fn(&Line) -> bool,
    is_part: bool,
    work: &mut Work<'_>,
) -> Result<Rows> {
    let mut roles = Vec::with_capacity(lines.len());
    let mut alone = BTreeSet::new();
    let mut is_single = false;
    for (at, line) in lines.iter().enumerate() {
        work.add(line.words.len())?;
        is_single = false;
        let filled = line
            .words
            .iter()
            .map(|(_, word)| column(edges, center(word)));
        let filled: BTreeSet<usize> = filled.collect();
        roles.push(if is_left_out(line) {
            Role::LeftOut
        } else if wrapped.is_some_and(|own| filled.is_subset(own)) {
            Role::Rest
        } else {
            if wrapped.is_none() && filled.len() == 1 && edges.len() > 2 {
                alone.insert(at);
            }
            is_single = filled.len() == 1 && edges.len() > 2;
            Role::Main
        });
    }
    let gap = |at: usize| lines[at + 1].middle() - lines[at].middle();
    // One text further below than any row can as well be the foot of the page.
    if is_single && let Some(last) = lines.len().checked_sub(2) {
        let widest = (0..last).map(gap).max();
        if widest.is_some_and(|widest| gap(last) * 4 > widest * 5) {
            alone.insert(last + 1);
        }
    }
    let mains: Vec<usize> = (0..lines.len())
        .filter(|at| roles[*at] != Role::Rest)
        .collect();
    let takes = |at: usize| roles[at] == Role::Main;
    // The main line that each line belongs to, which is itself for one that belongs to none.
    let mut owner: Vec<usize> = (0..lines.len()).collect();
    // The widest gap within a row, and the least from one to the next.
    let (mut inner, mut pitch) = (None::<i64>, None::<i64>);
    for pair in mains.windows(2) {
        let (above, below) = (pair[0], pair[1]);
        if below == above + 1 {
            pitch = Some(pitch.map_or(gap(above), |least| least.min(gap(above))));
            continue;
        }
        let divide = match (takes(above), takes(below)) {
            (true, true) => {
                let widest = (above..below).map(gap).max().unwrap_or(0);
                let wide: Vec<_> = (above..below)
                    .filter(|at| gap(*at) * 6 > widest * 5)
                    .collect();
                if wide.len() == below - above {
                    // All are as far apart, as in a tight list. The text goes on from above.
                    below - 1
                } else if let [one] = wide[..] {
                    one
                } else {
                    return Err(invalid(
                        "it is not clear which row a line belongs to that only has text in wrapped_columns",
                    )
                    .with_remediation("Look at the page there. Say where the rows are with horizontal_strategy explicit and explicit_horizontal_lines, or take each line as a row with wrapped_columns []."));
                }
            }
            (true, false) => below - 1,
            (false, true) => above,
            (false, false) => continue,
        };
        for (at, own) in owner.iter_mut().enumerate().take(below).skip(above + 1) {
            *own = if at <= divide { above } else { below };
        }
        for at in (above..below).filter(|at| *at != divide) {
            inner = Some(inner.unwrap_or(0).max(gap(at)));
        }
    }
    // Before the first and after the last there is no other row, but text that is no part of one.
    if let (Some(first), Some(last)) = (mains.first().copied(), mains.last().copied()) {
        let near = |at: usize| {
            let height = lines[at].height().min(lines[at + 1].height());
            let most = inner.map(|gap| gap * 6 / 5);
            let most = most.unwrap_or_else(|| pitch.unwrap_or(i64::MAX).min(2 * height));
            gap(at) <= most
        };
        if takes(first) {
            for at in (0..first).rev().take_while(|at| near(*at)) {
                owner[at] = first;
            }
        }
        if takes(last) {
            for at in (last + 1..lines.len()).take_while(|at| near(at - 1)) {
                owner[at] = last;
            }
        }
    }
    // Rows that are left out say nothing of what is above them.
    let first = roles.iter().position(|role| *role == Role::Main);
    let first = first.unwrap_or(lines.len());
    let leads = (0..first).any(|at| roles[at] == Role::Rest && owner[at] == first);
    let has_above = (first + 1..lines.len()).any(|at| owner[at] > at);
    if is_part {
        let mut lead = None;
        for at in 0..first {
            if roles[at] == Role::Rest {
                owner[at] = *lead.get_or_insert(at);
            }
        }
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut before = None;
    for (at, own) in owner.into_iter().enumerate() {
        match rows.last_mut() {
            Some(row) if before == Some(own) => row.push(at),
            _ => rows.push(vec![at]),
        }
        before = Some(own);
    }
    let lone = |(at, row): (usize, &Row)| match row[..] {
        [line] => (alone.contains(&line) || roles[line] == Role::Rest).then_some(at),
        _ => None,
    };
    let alone = rows.iter().enumerate().filter_map(lone).collect();
    Ok(Rows {
        rows,
        alone,
        leads,
        has_above,
    })
}

/// The column that a place is in. One beside the table counts as in the outer column.
pub(super) fn column(edges: &[i64], place: i64) -> usize {
    let after = edges.partition_point(|edge| *edge <= place);
    after.clamp(1, edges.len() - 1) - 1
}

/// The places that divide rows of lines with these tops and bottoms.
pub(super) fn dividers(rows: &[(i64, i64)]) -> Vec<i64> {
    let mut places: Vec<i64> = Vec::with_capacity(rows.len() + 1);
    places.extend(rows.first().map(|(top, _)| *top));
    for pair in rows.windows(2) {
        places.push(pair[0].1 + (pair[1].0 - pair[0].1) / 2);
    }
    places.extend(rows.last().map(|(_, bottom)| *bottom));
    // Lines so close that their boxes overlap much still are rows of their own.
    for at in 1..places.len() {
        places[at] = places[at].max(places[at - 1] + 1);
    }
    places
}
