//! Find the tables of a page whose columns or rows are not both divided by drawn lines, but by
//! the space between texts or by places that the binding gives. Each becomes a grid like that of
//! drawn lines, with where its headings are and which lines of text are in each row.
//!
//! Where the columns have no lines, a table starts at the names that are read.
use super::super::super::table_settings::{Naming, TableSettings, TableStrategy};
use super::grid::{Exactness, Grid, Work, close_sides, joined};
use super::gutters::{edges, is_row};
use super::headings::{Box4, Heading, Line, Names, band_that_ends_at, headings, text_of};
use super::invalid;
use super::rules::Rule;
use super::text_rows::{column, dividers, end, rows};
use super::words::Word;
use crate::model::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// How many lines are tried as headings between two tables, for what `inspect` proposes.
const TRIES: usize = 16;

/// How a table is laid out.
pub(super) struct Shape {
    pub(super) grid: Grid,
    /// The names of its columns, and how many rows they take. None when the rows of the grid
    /// are to be asked.
    pub(super) names: Option<(Vec<Option<String>>, usize)>,
    /// The row of each line of text, by its number. None when lines or places divide the rows.
    pub(super) rows: Option<BTreeMap<u32, usize>>,
    /// The rows that may be a part of others.
    pub(super) alone: BTreeSet<usize>,
    /// Whether only space divides the columns.
    pub(super) is_spaced: bool,
    /// How many lines of text below it are not read.
    pub(super) below: usize,
    /// Whether nobody said what the names are.
    pub(super) is_proposed: bool,
}

impl Shape {
    /// A table whose cells are divided by drawn lines.
    pub(super) fn drawn(grid: Grid) -> Self {
        Self {
            grid,
            names: None,
            rows: None,
            alone: BTreeSet::new(),
            is_spaced: false,
            below: 0,
            is_proposed: false,
        }
    }
}

/// What the tables of a page are found from.
pub(super) struct Finder<'a, 'w, 'c> {
    pub(super) words: &'a [Word],
    pub(super) lines: Vec<Line>,
    /// What is drawn, of the axes for which that counts.
    pub(super) rules: Vec<Rule>,
    pub(super) settings: &'a TableSettings,
    pub(super) names: Names<'a>,
    /// The places that the binding gives.
    pub(super) upright: Vec<i64>,
    pub(super) level: Vec<i64>,
    pub(super) exact: Exactness,
    pub(super) work: &'w mut Work<'c>,
}

/// Where a table starts: the lines with its names, and these.
struct Start {
    lines: Range<usize>,
    headings: Vec<Heading>,
    /// Whether these are the texts of its first row, and the binding has the names.
    is_record: bool,
}

/// Lines through a whole table.
fn full(xs: &[i64], ys: &[i64]) -> Vec<Rule> {
    let (Some((left, right)), Some((top, bottom))) = (ends(xs), ends(ys)) else {
        return Vec::new();
    };
    let uprights = xs.iter().map(|place| rule(false, *place, top, bottom));
    let levels = ys.iter().map(|place| rule(true, *place, left, right));
    uprights.chain(levels).collect()
}

fn rule(is_level: bool, place: i64, from: i64, to: i64) -> Rule {
    Rule {
        is_level,
        place,
        from,
        to,
        is_side: false,
    }
}

fn ends(places: &[i64]) -> Option<(i64, i64)> {
    Some((*places.first()?, *places.last()?))
}

impl Finder<'_, '_, '_> {
    /// The tables from the top of the page down.
    pub(super) fn find(&mut self) -> Result<Vec<Shape>> {
        use TableStrategy::{Explicit, Text};
        self.rules = joined(std::mem::take(&mut self.rules), self.exact);
        match (self.settings.vertical, self.settings.horizontal) {
            (Text, Text) if self.is_open() => self.propose(),
            (Text, Text) => self.spaced(),
            (Text, Explicit) => self.spaced_in_rows(),
            (Text, _) => self.spaced_between_lines(),
            (Explicit, Text) => {
                let (left, right) = ends(&self.upright).unwrap_or((0, 0));
                let lines = self.lines.iter();
                let lines = lines.filter_map(|line| line.between(left, right)).collect();
                let edges = self.upright.clone();
                self.rows_in_columns(lines, &edges, false)
            }
            (_, Text) => self.rows_between_uprights(),
            _ => self.guided(),
        }
    }

    /// Whether nothing says which names the table has, as when `inspect` looks at it.
    fn is_open(&self) -> bool {
        self.names.wanted.is_empty() && matches!(self.settings.naming, Naming::Header { .. })
    }

    fn heading_rows(&self) -> usize {
        match self.settings.naming {
            Naming::Header { rows, .. } => rows,
            Naming::Columns(_) => 0,
        }
    }

    /// The next table that starts at one of `lines` from a position on.
    fn start(
        &mut self,
        lines: &[Line],
        from: usize,
        cuts: Option<&[i64]>,
    ) -> Result<Option<Start>> {
        if let Naming::Columns(names) = &self.settings.naming {
            for (at, line) in lines.iter().enumerate().skip(from) {
                self.work.add(line.words.len())?;
                let is_first = match cuts {
                    // Where lines are drawn beside them, all are rows.
                    Some(_) if self.settings.vertical.is_drawn() => true,
                    Some(edges) => is_row(edges, &boxes(line)),
                    None => line.texts().len() == names.len(),
                };
                if is_first {
                    let empty = BTreeSet::new();
                    let none = Names::new(&empty);
                    let band = std::slice::from_ref(line);
                    return Ok(Some(Start {
                        lines: at..at + 1,
                        headings: headings(band, &none, &[], self.words, self.work)?,
                        is_record: true,
                    }));
                }
            }
            return Ok(None);
        }
        if self.names.wanted.is_empty() {
            return Ok(None);
        }
        let rows = self.heading_rows();
        for to in from..lines.len() {
            let found = band_that_ends_at(
                lines,
                from,
                to,
                rows,
                &self.names,
                &self.rules,
                self.words,
                self.work,
            )?;
            // A name by itself is no table without lines beside it.
            if let Some((lines, headings)) = found
                && (cuts.is_some() || headings.len() > 1)
            {
                return Ok(Some(Start {
                    lines,
                    headings,
                    is_record: false,
                }));
            }
        }
        Ok(None)
    }

    /// Tables that have no lines at all.
    fn spaced(&mut self) -> Result<Vec<Shape>> {
        let lines = std::mem::take(&mut self.lines);
        let mut shapes = Vec::new();
        let mut next = self.start(&lines, 0, None)?;
        let mut from = 0;
        while let Some(start) = next.take() {
            let after = start.lines.end;
            let table;
            if start.is_record {
                let to = start.lines.start + end(None, &lines[start.lines.start..]);
                self.check_above(&lines[from..], &start, from)?;
                table = self.spaced_table(&lines, &start, to)?;
                from = to;
                next = self.start(&lines, to, None)?;
                let last = next.as_ref().map_or(lines.len(), |next| next.lines.start);
                shapes.push(self.with_below(table, &lines[to..last])?);
                continue;
            }
            next = self.start(&lines, after, None)?;
            let last = next.as_ref().map_or(lines.len(), |next| next.lines.start);
            let to = after + end(Some(&lines[after - 1]), &lines[after..last]);
            table = self.spaced_table(&lines, &start, to)?;
            shapes.push(self.with_below(table, &lines[to..last])?);
        }
        self.lines = lines;
        Ok(shapes)
    }

    /// Refuse a row just above the first one, whose texts are not as many as there are columns.
    fn check_above(&mut self, lines: &[Line], start: &Start, from: usize) -> Result<()> {
        let at = start.lines.start - from;
        let Some(above) = at.checked_sub(1).map(|at| &lines[at]) else {
            return Ok(());
        };
        let own = &lines[at];
        let height = above.height().min(own.height());
        let is_near = own.middle() - above.middle() <= 3 * height;
        match is_near && above.texts().len() > 1 {
            true => Err(invalid(&format!(
                "the first line with a text for each of the {} columns is below another line of texts",
                start.headings.len()
            ))
            .with_remediation("Leave out what is above the table with crop, or say where the columns are with vertical_strategy explicit and explicit_vertical_lines.")),
            false => Ok(()),
        }
    }

    /// The table whose last line is before `to`.
    fn spaced_table(
        &mut self,
        lines: &[Line],
        start: &Start,
        to: usize,
    ) -> Result<(Shape, Vec<i64>)> {
        let first = match start.is_record {
            true => start.lines.start,
            false => start.lines.end,
        };
        let body = &lines[first..to];
        let edges = edges(&start.headings, body, self.names.wanted, self.work)?;
        let names = self.names_of(start, &edges);
        let head = (!start.is_record).then(|| &lines[start.lines.clone()]);
        let shape = self.text_table(head, body, &edges, names, true)?;
        Ok((shape, edges))
    }

    /// The name of each column between `edges`.
    fn names_of(&self, start: &Start, edges: &[i64]) -> Vec<Option<String>> {
        if let Naming::Columns(names) = &self.settings.naming {
            return match names.len() == edges.len() - 1 {
                true => names.clone(),
                false => Vec::new(),
            };
        }
        let mut names = vec![None::<String>; edges.len() - 1];
        for heading in &start.headings {
            let middle = heading.from + (heading.to - heading.from) / 2;
            if middle < edges[0] || middle > edges[edges.len() - 1] {
                continue;
            }
            match &mut names[column(edges, middle)] {
                Some(name) => *name = format!("{name} {}", heading.name),
                name => *name = Some(heading.name.clone()),
            }
        }
        names
    }

    /// The table that lines of text make in columns between `edges`.
    fn text_table(
        &mut self,
        head: Option<&[Line]>,
        body: &[Line],
        edges: &[i64],
        names: Vec<Option<String>>,
        is_spaced: bool,
    ) -> Result<Shape> {
        let wrapped = self.settings.wrapped.as_ref().map(|wrapped| {
            let at = |name: &String| names.iter().position(|own| own.as_ref() == Some(name));
            wrapped.iter().filter_map(at).collect::<BTreeSet<_>>()
        });
        let place = |name: &str| names.iter().position(|own| own.as_deref() == Some(name));
        let leave_out = &self.settings.leave_out;
        let has_all = leave_out.columns().all(|name| place(name).is_some());
        let left_out = has_all.then(|| leave_out.locate(place)).transpose()?;
        let words = self.words;
        let is_left_out = |line: &Line| {
            left_out.as_ref().is_some_and(|rules| {
                rules.has_text(|at| {
                    let own = line.between(edges[at], edges[at + 1]);
                    own.map(|own| text_of(&own, &(0..own.words.len()), words))
                })
            })
        };
        let (rows, alone) = rows(body, edges, wrapped.as_ref(), is_left_out, self.work)?;
        let spans = |lines: &mut dyn Iterator<Item = &Line>| {
            lines.fold((i64::MAX, i64::MIN), |(top, bottom), line| {
                (top.min(line.top), bottom.max(line.bottom))
            })
        };
        let first = usize::from(head.is_some());
        let mut places: Vec<_> = head.iter().map(|head| spans(&mut head.iter())).collect();
        places.extend(
            rows.iter()
                .map(|row| spans(&mut row.iter().map(|at| &body[*at]))),
        );
        let mut numbers = BTreeMap::new();
        for line in head.into_iter().flatten() {
            numbers.insert(line.number, 0);
        }
        for (at, row) in rows.iter().enumerate() {
            for line in row {
                numbers.insert(body[*line].number, first + at);
            }
        }
        let grid = self.grid(edges, &dividers(&places))?;
        Ok(Shape {
            grid,
            names: Some((names, first)),
            rows: Some(numbers),
            alone: alone.into_iter().map(|row| row + first).collect(),
            is_spaced,
            below: 0,
            is_proposed: false,
        })
    }

    fn grid(&mut self, xs: &[i64], ys: &[i64]) -> Result<Grid> {
        let exact = Exactness {
            intersection: 0,
            ..self.exact
        };
        let grid = Grid::of(&full(xs, ys), exact, self.work)?;
        grid.ok_or_else(|| invalid("a table needs at least two cells"))
    }

    /// Count the lines below a table, unless one is as its rows are.
    fn with_below(&self, (mut shape, edges): (Shape, Vec<i64>), below: &[Line]) -> Result<Shape> {
        if !self.is_open() && below.iter().any(|line| is_row(&edges, &boxes(line))) {
            return Err(invalid("there is a wide gap in the table, and a line below it fits its columns")
                .with_remediation("If it is part of the table, say where the rows are with horizontal_strategy explicit. If it is not, leave it out with crop or outside_bbox."));
        }
        shape.below = below.len();
        Ok(shape)
    }

    /// The tables that texts below each other can be, for a person to look at.
    fn propose(&mut self) -> Result<Vec<Shape>> {
        let lines = std::mem::take(&mut self.lines);
        let rows = self.heading_rows();
        let counts: Vec<usize> = lines.iter().map(|line| line.texts().len()).collect();
        let mut shapes = Vec::new();
        let mut parts = vec![0..lines.len()];
        while let Some(part) = parts.pop() {
            self.work.add(part.len())?;
            let mut usual: BTreeMap<usize, usize> = BTreeMap::new();
            for count in counts[part.clone()].iter().filter(|count| **count > 1) {
                *usual.entry(*count).or_default() += count;
            }
            let most = usual
                .into_iter()
                .max_by_key(|(count, weight)| (*weight, *count));
            let Some((most, _)) = most else { continue };
            // Names on several lines need not have as many texts on any of them.
            let heads = part.clone().filter(|at| rows > 1 || counts[*at] >= most);
            let mut tries = 0;
            for at in heads {
                let found = band_that_ends_at(
                    &lines,
                    part.start,
                    at,
                    rows,
                    &self.names,
                    &self.rules,
                    self.words,
                    self.work,
                )?;
                let Some((band, headings)) = found.filter(|(_, found)| found.len() >= most) else {
                    continue;
                };
                tries += 1;
                if tries > TRIES {
                    break;
                }
                let to = band.end + end(Some(&lines[at]), &lines[band.end..part.end]);
                if to == band.end {
                    continue;
                }
                let start = Start {
                    lines: band.clone(),
                    headings,
                    is_record: false,
                };
                // What makes no table is no proposal. Limits and cancelling are not about that.
                match self.spaced_table(&lines, &start, to) {
                    Ok((mut shape, _)) => {
                        shape.is_proposed = true;
                        shapes.push((band.start, to, shape));
                        parts.push(to..part.end);
                        parts.push(part.start..band.start);
                        break;
                    }
                    Err(error) if error.code == "INVALID_PDF" => {}
                    Err(error) => return Err(error),
                }
            }
        }
        shapes.sort_by_key(|(start, ..)| *start);
        let starts: Vec<usize> = shapes.iter().map(|(start, ..)| *start).collect();
        let ends = starts.into_iter().skip(1).chain([lines.len()]);
        let shapes = shapes.into_iter().zip(ends);
        let shapes = shapes.map(|((_, to, shape), end)| Shape {
            below: end - to,
            ..shape
        });
        self.lines = lines;
        Ok(shapes.collect())
    }

    /// Tables whose rows are between drawn lines, and whose columns are not.
    fn spaced_between_lines(&mut self) -> Result<Vec<Shape>> {
        let lines = std::mem::take(&mut self.lines);
        let mut shapes = Vec::new();
        let mut from = 0;
        while let Some(start) = self.start(&lines, from, None)? {
            let next = match start.is_record {
                true => None,
                false => self.start(&lines, start.lines.end, None)?,
            };
            let last = next.map_or(lines.len(), |next| next.lines.start);
            let table = self.between_lines(&lines[..last], &start, from)?;
            shapes.push(table);
            from = last;
        }
        self.lines = lines;
        Ok(shapes)
    }

    fn between_lines(&mut self, lines: &[Line], start: &Start, from: usize) -> Result<Shape> {
        let head = &lines[start.lines.clone()];
        let middle = |heading: &Heading| heading.from + (heading.to - heading.from) / 2;
        let left = start.headings.first().map_or(0, middle);
        let right = start.headings.last().map_or(0, middle);
        let covers = |rule: &&Rule| rule.is_level && rule.from <= left && rule.to >= right;
        let mut levels: Vec<i64> = self
            .rules
            .iter()
            .filter(covers)
            .map(|rule| rule.place)
            .collect();
        levels.dedup();
        let own = head[head.len() - 1].middle();
        let above = start.lines.start.checked_sub(1).filter(|at| *at >= from);
        let above = above.map_or(i64::MIN, |at| lines[at].middle());
        let end = lines.last().map_or(own, Line::middle);
        // A line below the next table is not of this one. One below the last text is.
        let after = levels.partition_point(|place| *place <= own);
        let top = levels[..after]
            .iter()
            .rev()
            .find(|place| **place < head[0].middle());
        let top = top.filter(|place| **place > above).copied();
        let top = top.unwrap_or(head[0].top);
        let mut below: Vec<i64> = Vec::new();
        for place in &levels[after..] {
            let is_last = *place > end;
            below.push(*place);
            if is_last {
                break;
            }
        }
        let Some(&first) = below.first() else {
            return Err(invalid(
                "there is no line below the headings that goes through the whole table",
            )
            .with_remediation("Take each line of text as a row with horizontal_strategy text."));
        };
        let bottom = *below.last().unwrap_or(&first);
        let rest = &lines[start.lines.end..];
        let between = rest
            .iter()
            .position(|line| line.middle() > first)
            .unwrap_or(rest.len());
        let mut ys = vec![top];
        if !start.is_record && between > 0 {
            // Nothing is drawn between the headings and the first row.
            let gap = (head[head.len() - 1].bottom, rest[0].top);
            ys.push((gap.0 + (gap.1 - gap.0) / 2).clamp(top + 1, first - 1));
        }
        ys.extend(below);
        let inside = rest.partition_point(|line| line.middle() <= bottom);
        let mut body = rest[..inside].to_vec();
        if start.is_record {
            body.insert(0, head[0].clone());
        }
        let edges = edges(&start.headings, &body, self.names.wanted, self.work)?;
        if rest[inside..]
            .iter()
            .any(|line| is_row(&edges, &boxes(line)))
        {
            return Err(invalid("lines are drawn between some rows only: text below the last one fits the columns")
                .with_remediation("Take each line of text as a row with horizontal_strategy text, or leave out what is below the table with crop."));
        }
        let names = self.names_of(start, &edges);
        Ok(Shape {
            grid: self.grid(&edges, &ys)?,
            names: Some((names, usize::from(!start.is_record))),
            rows: None,
            alone: BTreeSet::new(),
            is_spaced: true,
            below: rest.len() - inside,
            is_proposed: false,
        })
    }

    /// The table in rows that the binding gives, whose columns have only space between them.
    fn spaced_in_rows(&mut self) -> Result<Vec<Shape>> {
        let ys = self.level.clone();
        let (top, bottom) = ends(&ys).unwrap_or((0, 0));
        let lines = self.lines.iter();
        let lines = lines.filter(|line| (top..=bottom).contains(&line.middle()));
        let lines: Vec<Line> = lines.cloned().collect();
        let (start, first) = match self.settings.naming {
            Naming::Columns(_) => {
                let Some(start) = self.start(&lines, 0, None)? else {
                    return Ok(Vec::new());
                };
                (start, 0)
            }
            Naming::Header { row, rows } => {
                let last = (row - 1).saturating_add(rows).min(ys.len() - 1);
                let own = (ys[(row - 1).min(last)], ys[last]);
                let from = lines.partition_point(|line| line.middle() < own.0);
                let to = lines.partition_point(|line| line.middle() < own.1);
                if from == to {
                    return Ok(Vec::new());
                }
                let found = headings(
                    &lines[from..to],
                    &self.names,
                    &self.rules,
                    self.words,
                    self.work,
                )?;
                (
                    Start {
                        lines: from..to,
                        headings: found,
                        is_record: false,
                    },
                    last,
                )
            }
        };
        let body = match start.is_record {
            true => &lines[..],
            false => &lines[start.lines.end..],
        };
        let edges = edges(&start.headings, body, self.names.wanted, self.work)?;
        let names = self.names_of(&start, &edges);
        Ok(vec![Shape {
            grid: self.grid(&edges, &ys)?,
            names: Some((names, first)),
            rows: None,
            alone: BTreeSet::new(),
            is_spaced: true,
            below: 0,
            is_proposed: false,
        }])
    }

    /// Tables whose columns are between drawn lines, with a row for each line of text.
    fn rows_between_uprights(&mut self) -> Result<Vec<Shape>> {
        let lines = std::mem::take(&mut self.lines);
        let mut uprights: Vec<Rule> = self
            .rules
            .iter()
            .filter(|rule| !rule.is_level)
            .copied()
            .collect();
        uprights.sort_unstable_by_key(|rule| (rule.from, rule.to, rule.place));
        // Those beside each other at the same height are of one table.
        let mut sets: Vec<(i64, i64, BTreeSet<i64>)> = Vec::new();
        for rule in uprights {
            match sets.last_mut() {
                Some((_, bottom, places)) if rule.from <= *bottom => {
                    *bottom = (*bottom).max(rule.to);
                    places.insert(rule.place);
                }
                _ => sets.push((rule.from, rule.to, BTreeSet::from([rule.place]))),
            }
        }
        let mut shapes = Vec::new();
        for (top, bottom, places) in sets {
            let edges: Vec<i64> = places.into_iter().collect();
            let Some((left, right)) = ends(&edges).filter(|_| edges.len() > 2) else {
                // A box around text, or a line beside it, divides no columns.
                continue;
            };
            let own = lines.iter().filter_map(|line| line.between(left, right));
            let own = own
                .filter(|line| (top..=bottom).contains(&line.middle()))
                .collect();
            shapes.extend(self.rows_in_columns(own, &edges, true)?);
        }
        self.lines = lines;
        Ok(shapes)
    }

    /// The tables that `lines` make in columns between `edges`. All lines are of one when that
    /// `is_whole`.
    fn rows_in_columns(
        &mut self,
        lines: Vec<Line>,
        edges: &[i64],
        is_whole: bool,
    ) -> Result<Vec<Shape>> {
        let mut shapes = Vec::new();
        let mut from = 0;
        while let Some(start) = self.start(&lines, from, Some(edges))? {
            let first = match start.is_record {
                true => start.lines.start,
                false => start.lines.end,
            };
            let next = match start.is_record {
                true => None,
                false => self.start(&lines, first, Some(edges))?,
            };
            let last = next.map_or(lines.len(), |next| next.lines.start);
            let to = match (is_whole, start.is_record) {
                (true, _) => last,
                (false, true) => first + end(None, &lines[first..last]),
                (false, false) => first + end(Some(&lines[first - 1]), &lines[first..last]),
            };
            if start.is_record && !is_whole {
                self.check_above(&lines[from..], &start, from)?;
            }
            let names = self.names_of(&start, edges);
            let head = (!start.is_record).then(|| &lines[start.lines.clone()]);
            let shape = self.text_table(head, &lines[first..to], edges, names, false)?;
            shapes.push(self.with_below((shape, edges.to_vec()), &lines[to..last])?);
            from = last;
        }
        if shapes.is_empty() && !lines.is_empty() && (is_whole || self.is_open()) {
            // It is a table, but not with the names that are read.
            let rows = self.heading_rows().min(lines.len());
            let start = Start {
                lines: 0..rows,
                headings: headings(
                    &lines[..rows],
                    &self.names,
                    &self.rules,
                    self.words,
                    self.work,
                )?,
                is_record: false,
            };
            let names = self.names_of(&start, edges);
            let head = (rows > 0).then(|| &lines[..rows]);
            shapes.push(self.text_table(head, &lines[rows..], edges, names, false)?);
        }
        Ok(shapes)
    }

    /// The table between places that the binding gives, at least in one direction.
    fn guided(&mut self) -> Result<Vec<Shape>> {
        let (xs, ys) = (self.upright.clone(), self.level.clone());
        // What is drawn across the places that are given, cut to where these are.
        let across = |is_level: bool, places: &[i64]| -> Vec<Rule> {
            let Some((from, to)) = ends(places) else {
                return Vec::new();
            };
            let own = self.rules.iter().filter(|rule| rule.is_level == is_level);
            let own = own.map(|rule| Rule {
                from: rule.from.max(from),
                to: rule.to.min(to),
                ..*rule
            });
            own.filter(|rule| rule.from < rule.to).collect()
        };
        let mut rules = match (xs.is_empty(), ys.is_empty()) {
            (false, false) => full(&xs, &ys),
            (false, true) => across(true, &xs),
            _ => across(false, &ys),
        };
        let places: Vec<i64> = rules.iter().map(|rule| rule.place).collect();
        let (Some(first), Some(last)) = (places.iter().min(), places.iter().max()) else {
            return Ok(Vec::new());
        };
        let (mut first, last) = (*first, *last);
        if ys.is_empty() {
            let (left, right) = ends(&xs).unwrap_or((0, 0));
            let lines = self.lines.iter();
            let lines: Vec<_> = lines.filter_map(|line| line.between(left, right)).collect();
            // The names can be above the first line.
            if let Some(start) = self.start(&lines, 0, Some(&xs))?
                && !start.is_record
                && lines[start.lines.end - 1].middle() < first
                && lines
                    .get(start.lines.end)
                    .is_none_or(|next| next.middle() > first)
            {
                first = lines[start.lines.start].top;
                rules.push(rule(true, first, left, right));
            }
            rules.extend(xs.iter().map(|place| rule(false, *place, first, last)));
        } else if xs.is_empty() {
            rules.extend(ys.iter().map(|place| rule(true, *place, first, last)));
            let middles: Vec<_> = Vec::new();
            close_sides(&mut rules, &middles, self.exact);
        }
        let grid = Grid::of(&rules, self.exact, self.work)?;
        Ok(grid.map(Shape::drawn).into_iter().collect())
    }
}

/// The box of each text of a line.
pub(super) fn boxes(line: &Line) -> Vec<Box4> {
    let texts = line.texts().into_iter().map(|text| {
        let (from, to) = line.bounds(&text);
        let own = line.words[text].iter().map(|(_, bounds)| bounds);
        let top = own.clone().map(|bounds| bounds[1]).min();
        let bottom = own.map(|bounds| bounds[3]).max();
        [from, top.unwrap_or(0), to, bottom.unwrap_or(0)]
    });
    texts.collect()
}
