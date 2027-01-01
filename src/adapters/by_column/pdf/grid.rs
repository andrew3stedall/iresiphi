//! Make the grids of tables from the lines of a page: which lines belong together, and the cells
//! between them, each with the rows and columns that it covers. All places are whole numbers,
//! and nothing depends on the order in which the lines were drawn.
use super::super::super::{budgets::limit, check_cancel};
use super::rules::Rule;
use crate::model::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// How many steps are taken before looking whether the run is cancelled.
const STEPS: usize = 4096;

/// How exact the lines of a table are, in ten-thousandths of a point.
#[derive(Clone, Copy)]
pub(super) struct Exactness {
    pub(super) snap: i64,
    pub(super) join: i64,
    pub(super) intersection: i64,
    pub(super) min_length: i64,
}

/// A cell, with the rows and columns of the grid that it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) rows: Range<usize>,
    pub(super) columns: Range<usize>,
}

/// The cells of a table.
pub(super) struct Grid {
    /// The places of its upright and of its level lines, one more than it has columns or rows.
    pub(super) xs: Vec<i64>,
    pub(super) ys: Vec<i64>,
    pub(super) cells: Vec<Cell>,
    /// The cell at each place, row by row. None where the lines around it do not make a
    /// rectangle.
    places: Vec<Option<u32>>,
}

/// How much work the tables of a page may take.
pub(super) struct Work<'c> {
    pub(super) most: usize,
    pub(super) done: usize,
    pub(super) cancel: &'c AtomicBool,
}

impl Work<'_> {
    pub(super) fn add(&mut self, steps: usize) -> Result<()> {
        let before = self.done / STEPS;
        self.done = self.done.saturating_add(steps);
        limit(
            self.done <= self.most,
            "PDF tokens, with the places where the lines of its tables cross and the cells between them",
        )?;
        match self.done / STEPS > before {
            true => check_cancel(self.cancel),
            false => Ok(()),
        }
    }
}

/// The grids that `rules` make, from the top of the page down, and each row of them from the left.
/// `words` are the middles of the words on the page, from the top down.
pub(super) fn grids(
    rules: Vec<Rule>,
    words: &[(i64, i64)],
    exact: Exactness,
    work: &mut Work<'_>,
) -> Result<Vec<Grid>> {
    let rules = joined(rules, exact);
    let mut grids = Vec::new();
    for own in components(&rules, exact, work)? {
        let whole = own.len();
        let own = without_stripes(own);
        // Without them, what is left can be several tables.
        let sets = match own.len() < whole {
            true => components(&own, exact, work)?,
            false => vec![own],
        };
        for mut own in sets {
            close_sides(&mut own, words, exact);
            grids.extend(Grid::of(&own, exact, work)?);
        }
    }
    grids.sort_by_key(Grid::bounds_from_top);
    Ok(grids)
}

/// `rules` with those close beside each other at one place, and those that go on with each other
/// as one. What is too short after that is left out.
pub(super) fn joined(mut rules: Vec<Rule>, exact: Exactness) -> Vec<Rule> {
    rules.sort_unstable();
    // All that are near the first of them, so that many lines beside each other are not one.
    let near = |rule: &Rule, first: &Rule| {
        rule.is_level == first.is_level && rule.place - first.place <= exact.snap
    };
    let mut from = 0;
    while from < rules.len() {
        let first = rules[from];
        let count = rules[from..].iter().take_while(|rule| near(rule, &first));
        let to = from + count.count();
        let place = (first.place + rules[to - 1].place) / 2;
        rules[from..to]
            .iter_mut()
            .for_each(|rule| rule.place = place);
        from = to;
    }
    rules.sort_unstable_by_key(|rule| {
        let Rule {
            is_level,
            place,
            from,
            to,
            is_side,
        } = *rule;
        (is_level, place, is_side, from, to)
    });
    let mut whole: Vec<Rule> = Vec::new();
    for rule in rules {
        match whole.last_mut() {
            Some(last)
                if (last.is_level, last.place, last.is_side)
                    == (rule.is_level, rule.place, rule.is_side)
                    && rule.from - last.to <= exact.join =>
            {
                last.to = last.to.max(rule.to);
            }
            _ => whole.push(rule),
        }
    }
    whole.retain(|rule| rule.to - rule.from >= exact.min_length);
    whole
}

/// The `rules` of a table without the sides of colored areas at places where lines are drawn
/// through most of the table. There the lines say what is divided, and a merged cell on striped
/// rows is not. Where only a part has a line, such as one above a total, the sides count.
fn without_stripes(mut rules: Vec<Rule>) -> Vec<Rule> {
    let mut drawn: BTreeMap<(bool, i64), i64> = BTreeMap::new();
    let mut extents = [(i64::MAX, i64::MIN); 2];
    for rule in &rules {
        let extent = &mut extents[usize::from(rule.is_level)];
        *extent = (extent.0.min(rule.from), extent.1.max(rule.to));
        if !rule.is_side {
            *drawn.entry((rule.is_level, rule.place)).or_default() += rule.to - rule.from;
        }
    }
    rules.retain(|rule| {
        let (from, to) = extents[usize::from(rule.is_level)];
        let length = drawn.get(&(rule.is_level, rule.place));
        !rule.is_side || length.is_none_or(|length| length * 2 <= to - from)
    });
    rules
}

/// The rules that are connected by crossings, each set by itself.
fn components(rules: &[Rule], exact: Exactness, work: &mut Work<'_>) -> Result<Vec<Vec<Rule>>> {
    /// In the order in which they count at the same height.
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Event {
        Starts,
        Level,
        Ends,
    }
    let mut events = Vec::new();
    for (at, rule) in rules.iter().enumerate() {
        if rule.is_level {
            events.push((rule.place, Event::Level, at));
        } else {
            events.push((rule.from - exact.intersection, Event::Starts, at));
            events.push((rule.to + exact.intersection, Event::Ends, at));
        }
    }
    events.sort_unstable();
    let mut roots: Vec<usize> = (0..rules.len()).collect();
    let mut crosses = vec![false; rules.len()];
    // The upright ones at the height of the event, from the left.
    let mut upright = BTreeSet::new();
    for (step, (_, event, at)) in events.into_iter().enumerate() {
        if step % STEPS == 0 {
            check_cancel(work.cancel)?;
        }
        let rule = rules[at];
        match event {
            Event::Starts => drop(upright.insert((rule.place, at))),
            Event::Ends => drop(upright.remove(&(rule.place, at))),
            Event::Level => {
                let from = (rule.from - exact.intersection, 0);
                let to = (rule.to + exact.intersection, usize::MAX);
                for (_, other) in upright.range(from..=to) {
                    work.add(1)?;
                    (crosses[at], crosses[*other]) = (true, true);
                    let (a, b) = (root(&mut roots, at), root(&mut roots, *other));
                    roots[a.max(b)] = a.min(b);
                }
            }
        }
    }
    let mut sets: BTreeMap<usize, Vec<Rule>> = BTreeMap::new();
    for (at, rule) in rules.iter().enumerate().filter(|(at, _)| crosses[*at]) {
        let root = root(&mut roots, at);
        sets.entry(root).or_default().push(*rule);
    }
    Ok(sets.into_values().collect())
}

fn root(roots: &mut [usize], mut at: usize) -> usize {
    while roots[at] != at {
        roots[at] = roots[roots[at]];
        at = roots[at];
    }
    at
}

/// Close the sides that a table leaves open, as many invoices do: where two or more lines go
/// beyond the outermost one across them, and end at the same place. One line is enough where there
/// is text beside it, which would be left out otherwise.
pub(super) fn close_sides(rules: &mut Vec<Rule>, words: &[(i64, i64)], exact: Exactness) {
    let beyond = exact.min_length.max(exact.snap);
    let extent = |is_level: bool| {
        let own = || rules.iter().filter(|rule| rule.is_level == is_level);
        let from = own().map(|rule| rule.from).min().unwrap_or(0);
        (from, own().map(|rule| rule.to).max().unwrap_or(0))
    };
    let (across, down) = (extent(true), extent(false));
    // Whether there is a word between two places in one direction, within the table in the other.
    let has_text = |is_level: bool, from: i64, to: i64| {
        let (xs, ys) = if is_level {
            (across, (from, to))
        } else {
            ((from, to), down)
        };
        let near = &words[words.partition_point(|(_, y)| *y < ys.0)..];
        let mut near = near.iter().take_while(|(_, y)| *y < ys.1);
        near.any(|(x, _)| (xs.0..xs.1).contains(x))
    };
    // The first and the last place of the lines in one direction, with where those across from
    // them all end beyond that.
    let ends = |is_level: bool| {
        let own = || rules.iter().filter(|rule| rule.is_level == is_level);
        let across = || rules.iter().filter(|rule| rule.is_level != is_level);
        let places = || own().map(|rule| rule.place);
        let first = places().min().unwrap_or(0);
        let last = places().max().unwrap_or(0);
        let from = across().map(|rule| rule.from).min().unwrap_or(first);
        let to = across().map(|rule| rule.to).max().unwrap_or(last);
        let starts = across().filter(|rule| rule.from - from <= exact.snap);
        let stops = across().filter(|rule| to - rule.to <= exact.snap);
        let opens =
            first - from > beyond && (starts.count() > 1 || has_text(is_level, from, first));
        let stays_open = to - last > beyond && (stops.count() > 1 || has_text(is_level, last, to));
        (
            (if opens { from } else { first }, opens),
            (if stays_open { to } else { last }, stays_open),
        )
    };
    let (left, right) = ends(false);
    let (top, bottom) = ends(true);
    let mut close = |is_level, (place, opens): (i64, bool), from: i64, to: i64| {
        if opens {
            rules.push(Rule {
                is_level,
                place,
                from,
                to,
                is_side: false,
            });
        }
    };
    for side in [left, right] {
        close(false, side, top.0, bottom.0);
    }
    for side in [top, bottom] {
        close(true, side, left.0, right.0);
    }
}

/// What a place of the grid belongs to while the cells are looked for.
const OPEN: u32 = 0;
const UNKNOWN: u32 = u32::MAX;

impl Grid {
    /// The grid of connected `rules`. None for one without two cells, which is a frame.
    pub(super) fn of(
        rules: &[Rule],
        exact: Exactness,
        work: &mut Work<'_>,
    ) -> Result<Option<Self>> {
        let places = |is_level: bool| -> Vec<i64> {
            let own = rules.iter().filter(|rule| rule.is_level == is_level);
            own.map(|rule| rule.place)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        let (xs, ys) = (places(false), places(true));
        if xs.len() < 2 || ys.len() < 2 {
            return Ok(None);
        }
        let (columns, rows) = (xs.len() - 1, ys.len() - 1);
        work.add(columns.saturating_mul(rows))?;
        // Whether there is a line left of each place and right of the last, and above and below.
        let mut left = vec![false; (columns + 1) * rows];
        let mut above = vec![false; columns * (rows + 1)];
        for rule in rules {
            let (own, across) = if rule.is_level {
                (&ys, &xs)
            } else {
                (&xs, &ys)
            };
            let at = own.partition_point(|place| *place < rule.place);
            let from = across.partition_point(|place| *place < rule.from - exact.intersection);
            let to = across.partition_point(|place| *place <= rule.to + exact.intersection);
            for side in from..to.saturating_sub(1) {
                match rule.is_level {
                    true => above[at * columns + side] = true,
                    false => left[side * (columns + 1) + at] = true,
                }
            }
        }
        let (regions, cells) = regions(columns, rows, &left, &above, work.cancel)?;
        Ok(Self::of_regions(&xs, &ys, &regions, &cells))
    }

    /// Leave out the lines that divide nothing, so that one that ends within a cell makes no row
    /// or column of its own.
    fn of_regions(xs: &[i64], ys: &[i64], regions: &[u32], cells: &[Option<Cell>]) -> Option<Self> {
        let (columns, rows) = (xs.len() - 1, ys.len() - 1);
        let region = |row: usize, column: usize| regions[row * columns + column];
        let divides_columns = |at: usize| {
            (0..rows).any(|row| match at {
                0 => region(row, 0) != OPEN,
                at if at == columns => region(row, at - 1) != OPEN,
                at => region(row, at - 1) != region(row, at),
            })
        };
        let divides_rows = |at: usize| {
            (0..columns).any(|column| match at {
                0 => region(0, column) != OPEN,
                at if at == rows => region(at - 1, column) != OPEN,
                at => region(at - 1, column) != region(at, column),
            })
        };
        let kept_x: Vec<usize> = (0..=columns).filter(|at| divides_columns(*at)).collect();
        let kept_y: Vec<usize> = (0..=rows).filter(|at| divides_rows(*at)).collect();
        // The sides of a cell divide it from what is around it, so they are among those.
        let place = |kept: &[usize], range: &Range<usize>| {
            let at = |wanted: usize| kept.partition_point(|at| *at < wanted);
            at(range.start)..at(range.end)
        };
        let mut numbers = vec![None; cells.len()];
        let mut found = Vec::new();
        for (number, cell) in numbers.iter_mut().zip(cells) {
            if let Some(cell) = cell {
                *number = Some(found.len() as u32);
                found.push(Cell {
                    rows: place(&kept_y, &cell.rows),
                    columns: place(&kept_x, &cell.columns),
                });
            }
        }
        if found.len() < 2 {
            return None;
        }
        let (down, across) = (&kept_y[..kept_y.len() - 1], &kept_x[..kept_x.len() - 1]);
        let places = down.iter().flat_map(|row| {
            across.iter().map(|column| match region(*row, *column) {
                OPEN => None,
                region => numbers[region as usize - 1],
            })
        });
        Some(Self {
            places: places.collect(),
            cells: found,
            xs: kept_x.iter().map(|at| xs[*at]).collect(),
            ys: kept_y.iter().map(|at| ys[*at]).collect(),
        })
    }

    pub(super) fn columns(&self) -> usize {
        self.xs.len() - 1
    }

    pub(super) fn rows(&self) -> usize {
        self.ys.len() - 1
    }

    /// The number of the cell at a place.
    pub(super) fn cell(&self, row: usize, column: usize) -> Option<usize> {
        self.places[row * self.columns() + column].map(|cell| cell as usize)
    }

    /// The left, top, right and bottom edges.
    pub(super) fn bounds(&self, rows: &Range<usize>, columns: &Range<usize>) -> [i64; 4] {
        [
            self.xs[columns.start],
            self.ys[rows.start],
            self.xs[columns.end],
            self.ys[rows.end],
        ]
    }

    fn bounds_from_top(&self) -> [i64; 4] {
        let [left, top, right, bottom] = self.bounds(&(0..self.rows()), &(0..self.columns()));
        [top, left, bottom, right]
    }
}

/// What each place of a grid belongs to: what is outside of it, which is `OPEN`, or a region with
/// a number from 1. Of each region the cell that it is, unless it is no rectangle.
fn regions(
    columns: usize,
    rows: usize,
    left: &[bool],
    above: &[bool],
    cancel: &AtomicBool,
) -> Result<(Vec<u32>, Vec<Option<Cell>>)> {
    let mut regions = vec![UNKNOWN; columns * rows];
    let has_left = |row: usize, column: usize| left[row * (columns + 1) + column];
    let has_above = |row: usize, column: usize| above[row * columns + column];
    let mut steps = 0;
    // Give all places that are not divided from those in `next` the same number.
    let mut spread = |regions: &mut [u32], mut next: Vec<(usize, usize)>, number: u32| {
        let (mut count, mut last) = (0, (0, 0));
        let mut first = (usize::MAX, usize::MAX);
        while let Some((row, column)) = next.pop() {
            steps += 1;
            if steps % STEPS == 0 {
                check_cancel(cancel)?;
            }
            count += 1;
            first = (first.0.min(row), first.1.min(column));
            last = (last.0.max(row + 1), last.1.max(column + 1));
            let mut reach = |is_there: bool, row: usize, column: usize| {
                if is_there && regions[row * columns + column] == UNKNOWN {
                    regions[row * columns + column] = number;
                    next.push((row, column));
                }
            };
            reach(
                column > 0 && !has_left(row, column),
                row,
                column.wrapping_sub(1),
            );
            reach(
                column + 1 < columns && !has_left(row, column + 1),
                row,
                column + 1,
            );
            reach(
                row > 0 && !has_above(row, column),
                row.wrapping_sub(1),
                column,
            );
            reach(
                row + 1 < rows && !has_above(row + 1, column),
                row + 1,
                column,
            );
        }
        let is_whole = count > 0 && (last.0 - first.0) * (last.1 - first.1) == count;
        let cell = is_whole.then(|| Cell {
            rows: first.0..last.0,
            columns: first.1..last.1,
        });
        Ok::<_, crate::model::Error>(cell)
    };
    let mut outer = Vec::new();
    for row in 0..rows {
        for (column, side) in [(0, 0), (columns - 1, columns)] {
            if !has_left(row, side) {
                outer.push((row, column));
            }
        }
    }
    for column in 0..columns {
        for (row, side) in [(0, 0), (rows - 1, rows)] {
            if !has_above(side, column) {
                outer.push((row, column));
            }
        }
    }
    for (row, column) in &outer {
        regions[row * columns + column] = OPEN;
    }
    spread(&mut regions, outer, OPEN)?;
    let mut cells = Vec::new();
    for at in 0..regions.len() {
        if regions[at] == UNKNOWN {
            let number = cells.len() as u32 + 1;
            regions[at] = number;
            cells.push(spread(
                &mut regions,
                vec![(at / columns, at % columns)],
                number,
            )?);
        }
    }
    Ok((regions, cells))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXACT: Exactness = Exactness {
        snap: 3,
        join: 3,
        intersection: 3,
        min_length: 3,
    };

    fn level(place: i64, from: i64, to: i64) -> Rule {
        Rule {
            is_level: true,
            place,
            from,
            to,
            is_side: false,
        }
    }

    fn upright(place: i64, from: i64, to: i64) -> Rule {
        Rule {
            is_level: false,
            ..level(place, from, to)
        }
    }

    fn of(rules: &[Rule]) -> Vec<Grid> {
        let never = AtomicBool::new(false);
        let mut work = Work {
            most: 10_000,
            done: 0,
            cancel: &never,
        };
        grids(rules.to_vec(), &[], EXACT, &mut work).unwrap()
    }

    #[test]
    fn a_line_that_ends_within_a_cell_divides_nothing() {
        let rules = [
            level(0, 0, 200),
            level(50, 0, 200),
            level(100, 0, 200),
            upright(0, 0, 100),
            upright(100, 0, 100),
            upright(200, 0, 100),
        ];
        let whole = of(&rules);
        let with_end = of(&[&rules[..], &[level(75, 0, 40)]].concat());
        assert_eq!(whole[0].cells.len(), 4);
        assert_eq!(whole[0].cells, with_end[0].cells);
        assert_eq!(whole[0].ys, with_end[0].ys);
    }

    #[test]
    fn a_region_that_is_no_rectangle_is_no_cell() {
        // The lower right place has no line to those left of it and above it.
        let rules = [
            level(0, 0, 200),
            level(50, 0, 100),
            level(100, 0, 200),
            upright(0, 0, 100),
            upright(100, 0, 50),
            upright(200, 0, 100),
        ];
        assert!(of(&rules).is_empty(), "one cell is no table");
        let below = [level(150, 0, 200), upright(0, 0, 150), upright(200, 0, 150)];
        let grid = &of(&[&rules[..], &below].concat())[0];
        let cells = [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)];
        let cells = cells.map(|(row, column)| grid.cell(row, column));
        assert_eq!(cells, [Some(0), None, None, None, Some(1), Some(1)]);
    }

    #[test]
    fn the_order_of_the_lines_does_not_matter() {
        let mut rules: Vec<Rule> = (0..5).map(|row| level(row * 20, 0, 90)).collect();
        rules.extend((0..4).map(|column| upright(column * 30, 0, 80)));
        let one = of(&rules);
        rules.reverse();
        let other = of(&rules);
        assert_eq!(one[0].cells, other[0].cells);
        assert_eq!(one[0].cells.len(), 12);
    }
}
