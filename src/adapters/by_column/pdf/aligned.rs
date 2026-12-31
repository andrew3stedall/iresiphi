//! Find the tables of a page whose columns or rows are not both divided by drawn lines, but by
//! the space between texts or by places that the binding gives. Each becomes a grid like that of
//! drawn lines, with where its headings are and which lines of text are in each row.
//!
//! Where the columns have no lines, a table starts at the names that are read.
use super::super::super::leave_out::LeaveOut;
use super::super::super::table_settings::{Naming, TableSettings, TableStrategy};
use super::grid::{Exactness, Grid, Work, close_sides, joined};
use super::gutters::{Extent, OVERHANG, edges, is_row};
use super::headings::{Box4, Heading, Line, Names, band_that_ends_at, center, headings};
use super::invalid;
use super::rules::Rule;
use super::text_rows::{Rows, column, dividers, end, rows};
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
    /// Where the names are on the page, when only space divides the columns.
    pub(super) headings: Vec<Heading>,
    /// Where its columns are, for the same.
    pub(super) extent: Extent,
    /// Whether it has no names, but goes on with the table that was given.
    pub(super) goes_on: bool,
    /// Whether text that can go on is above the first row, and above another one.
    pub(super) leads: bool,
    pub(super) has_above: bool,
    /// How many lines are not read, because the table stops at the first of them.
    pub(super) stopped: usize,
    /// How many lines are above it, for one that goes on.
    pub(super) above: usize,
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
            headings: Vec::new(),
            extent: Extent::default(),
            goes_on: false,
            leads: false,
            has_above: false,
            stopped: 0,
            above: 0,
        }
    }
}

/// The table that lines without names can go on with.
pub(super) struct Columns<'a> {
    pub(super) names: &'a [Option<String>],
    /// Where its names are, and its columns.
    pub(super) headings: &'a [Heading],
    pub(super) extent: &'a Extent,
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
    /// The table that the first lines can go on with, until they do, and the same always.
    pub(super) before: Option<&'a Columns<'a>>,
    pub(super) known: Option<&'a Columns<'a>>,
    /// Whether the first table is a part of one that started on a page before.
    pub(super) is_part: bool,
}

/// Where a table starts: the lines with its names, and these.
struct Start {
    lines: Range<usize>,
    headings: Vec<Heading>,
    /// Whether these are the texts of its first row, and the binding has the names.
    is_record: bool,
    /// The names, when it goes on with a table that has them. Then these are also a row.
    goes_on: Option<Vec<Option<String>>>,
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
            (Text, Text) if self.is_open() && self.before.is_none() => self.propose(),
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
        if let Some(before) = self.before
            && cuts.is_none_or(|cuts| are_same(cuts, &before.extent.edges, self.exact.snap))
        {
            let named = self.named_start(lines, from, cuts)?;
            let named = named.filter(|start| !start.is_record);
            let until = named
                .as_ref()
                .map_or(lines.len(), |start| start.lines.start);
            if let Some(at) = self.goes_on_at(&lines[..until], from, before)? {
                self.before = None;
                return Ok(Some(Start {
                    lines: at..at + 1,
                    headings: before.headings.to_vec(),
                    is_record: true,
                    goes_on: Some(before.names.to_vec()),
                }));
            }
        }
        self.named_start(lines, from, cuts)
    }

    /// The first of `lines` that goes on with the table `before`.
    fn goes_on_at(
        &mut self,
        lines: &[Line],
        from: usize,
        before: &Columns<'_>,
    ) -> Result<Option<usize>> {
        self.work.add(lines.len().saturating_sub(from))?;
        let edges = &before.extent.edges;
        let fits = |line: &Line| before.extent.has_row(&boxes(line));
        let Some(first) = (from..lines.len()).find(|at| fits(&lines[*at])) else {
            return Ok(None);
        };
        if self.settings.vertical.is_drawn() {
            // All that is between the lines is of the table.
            return Ok(Some(from));
        }
        let place = |name: &str| (before.names.iter()).position(|own| own.as_deref() == Some(name));
        let own = |line: &Line| {
            let filled = line.words.iter();
            let mut filled = filled.map(|(_, word)| column(edges, center(word)));
            let wrapped = self.settings.wrapped.iter().flatten();
            let wrapped: BTreeSet<_> = wrapped.filter_map(|name| place(name)).collect();
            // Where no text goes on, each line is a row, also one with a single text.
            let is_each = self.settings.wrapped.as_ref().is_some_and(Vec::is_empty);
            is_each
                || filled.all(|column| wrapped.contains(&column))
                || says(
                    &self.settings.leave_out,
                    before.names,
                    edges,
                    line,
                    self.words,
                )
        };
        let mut at = first;
        while at > from {
            let (above, line) = (&lines[at - 1], &lines[at]);
            let height = above.height().min(line.height());
            if line.middle() - above.middle() > 3 * height {
                break;
            }
            if !own(above) {
                return Err(invalid(
                    "text just above the first row that fits the columns of the table before it is not clearly a part of it",
                )
                .with_remediation("If it is not, leave it out with crop. If it is the rest of a text, name its column in wrapped_columns."));
            }
            at -= 1;
        }
        Ok(Some(at))
    }

    /// The next table that starts at its names, or at a row where the binding has those.
    fn named_start(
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
                        goes_on: None,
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
                    goes_on: None,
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
            if start.goes_on.is_some() {
                // What is below its first line and has names is another table.
                next = self.start(&lines, after, None)?;
                next = next.filter(|next| !next.is_record);
                let last = next.as_ref().map_or(lines.len(), |next| next.lines.start);
                let first = start.lines.start;
                let to = first + end(None, &lines[first..last]);
                table = self.spaced_table(&lines, &start, to)?;
                let mut shape = self.with_below(table, &lines[to..last])?;
                shape.above = first;
                shapes.push(shape);
                continue;
            }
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
        let edges = self.edges(start, body)?;
        let names = self.names_of(start, &edges);
        let head = (!start.is_record).then(|| &lines[start.lines.clone()]);
        let mut shape = self.text_table(head, body, &edges, names, true)?;
        shape.headings.clone_from(&start.headings);
        shape.goes_on = start.goes_on.is_some();
        Ok((shape, edges))
    }

    /// The edges of the columns of a table that starts there. One that goes on has those of the
    /// table before, as few rows can leave them open, unless a text goes over them.
    fn edges(&mut self, start: &Start, body: &[Line]) -> Result<Vec<i64>> {
        let before = self.known.filter(|_| start.goes_on.is_some());
        let extent = before.map(|before| before.extent);
        let Some((extent, before)) = extent.map(|extent| (extent, &extent.edges)) else {
            return edges(&start.headings, body, self.names.wanted, self.work);
        };
        let words = || {
            body.iter()
                .flat_map(|line| &line.words)
                .map(|(_, word)| word)
        };
        let is_over = |word: &Box4| {
            let over = (word[3] - word[1]) / OVERHANG;
            let inner = &before[1..before.len() - 1];
            let mut inner = inner.iter();
            inner.any(|edge| word[0] + over < *edge && *edge < word[2] - over)
        };
        if !words().any(is_over) {
            return Ok(before.to_vec());
        }
        let own = edges(&start.headings, body, self.names.wanted, self.work)?;
        // Each text has to be in the column that has texts above it on the page before.
        let is_there = |line: &Line| {
            let mut texts = line.texts().into_iter();
            texts.all(|text| {
                let words = &line.words[text.clone()];
                let (from, to) = line.bounds(&text);
                let place = extent.column(&[from, words[0].1[1], to, words[0].1[3]]);
                place.is_ok_and(|place| {
                    let mut words = words.iter().map(|(_, word)| column(&own, center(word)));
                    place.is_none_or(|place| words.all(|own| own == place))
                })
            })
        };
        match own.len() != before.len() || !body.iter().all(is_there) {
            true => Err(invalid(
                "the texts are not in the columns of the table that they seem to go on with",
            )
            .with_remediation("Say where the columns are with vertical_strategy explicit and explicit_vertical_lines, or leave this page out with pages.")),
            false => Ok(own),
        }
    }

    /// The name of each column between `edges`.
    fn names_of(&self, start: &Start, edges: &[i64]) -> Vec<Option<String>> {
        if let Some(names) = &start.goes_on {
            return names.clone();
        }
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
        let words = self.words;
        // The table ends above the line that says so, whatever else that is.
        let whole = body.len();
        let stops = &self.settings.stop_at;
        let stop = body
            .iter()
            .position(|line| says(stops, &names, edges, line, words));
        let body = &body[..stop.unwrap_or(whole)];
        let wrapped = self.settings.wrapped.as_ref().map(|wrapped| {
            let at = |name: &String| names.iter().position(|own| own.as_ref() == Some(name));
            wrapped.iter().filter_map(at).collect::<BTreeSet<_>>()
        });
        let leave_out = &self.settings.leave_out;
        let is_left_out = |line: &Line| says(leave_out, &names, edges, line, words);
        let is_part = std::mem::take(&mut self.is_part);
        let Rows {
            rows,
            alone,
            leads,
            has_above,
        } = rows(
            body,
            edges,
            wrapped.as_ref(),
            is_left_out,
            is_part,
            self.work,
        )?;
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
        let own = head.into_iter().flatten().chain(body);
        Ok(Shape {
            extent: Extent::new(edges, own, self.repeats(&names)),
            names: Some((names, first)),
            rows: Some(numbers),
            alone: alone.into_iter().map(|row| row + first).collect(),
            is_spaced,
            leads,
            has_above,
            stopped: whole - body.len(),
            ..Shape::drawn(grid)
        })
    }

    /// The columns that take the value above them.
    fn repeats(&self, names: &[Option<String>]) -> BTreeSet<usize> {
        let place = |name: &String| names.iter().position(|own| own.as_ref() == Some(name));
        self.settings.repeated.iter().filter_map(place).collect()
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
        let none = Vec::new();
        let names = shape.names.as_ref().map_or(&none, |(names, _)| names);
        let stops = |line: &&Line| says(&self.settings.stop_at, names, &edges, line, self.words);
        let to = match shape.stopped {
            0 => below
                .iter()
                .position(|line| stops(&line))
                .unwrap_or(below.len()),
            _ => 0,
        };
        let is_row = |line: &Line| shape.extent.has_row(&boxes(line));
        if !self.is_open() && below[..to].iter().any(is_row) {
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
                    goes_on: None,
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
            let next = match start.is_record && start.goes_on.is_none() {
                true => None,
                false => self.start(&lines, start.lines.end, None)?,
            };
            let next = next.filter(|next| !next.is_record);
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
        let edges = self.edges(start, &body)?;
        if rest[inside..]
            .iter()
            .any(|line| is_row(&edges, &boxes(line)))
        {
            return Err(invalid("lines are drawn between some rows only: text below the last one fits the columns")
                .with_remediation("Take each line of text as a row with horizontal_strategy text, or leave out what is below the table with crop."));
        }
        let names = self.names_of(start, &edges);
        Ok(Shape {
            extent: Extent::new(&edges, head.iter().chain(&body), self.repeats(&names)),
            names: Some((names, usize::from(!start.is_record))),
            is_spaced: true,
            below: rest.len() - inside,
            headings: start.headings.clone(),
            goes_on: start.goes_on.is_some(),
            ..Shape::drawn(self.grid(&edges, &ys)?)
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
            _ if self.before.is_some() => {
                let start = self.start(&lines, 0, None)?;
                let Some(mut start) = start.filter(|start| start.goes_on.is_some()) else {
                    return Ok(Vec::new());
                };
                start.lines = 0..1;
                (start, 0)
            }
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
                        goes_on: None,
                    },
                    last,
                )
            }
        };
        let body = match start.is_record {
            true => &lines[..],
            false => &lines[start.lines.end..],
        };
        let edges = self.edges(&start, body)?;
        let names = self.names_of(&start, &edges);
        let head = lines[start.lines.clone()].iter();
        Ok(vec![Shape {
            extent: Extent::new(&edges, head.chain(body), self.repeats(&names)),
            names: Some((names, first)),
            is_spaced: true,
            headings: start.headings.clone(),
            goes_on: start.goes_on.is_some(),
            ..Shape::drawn(self.grid(&edges, &ys)?)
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
            let next = match (start.is_record, &start.goes_on) {
                (true, None) => None,
                (true, Some(_)) => self.start(&lines, start.lines.end, Some(edges))?,
                (false, _) => self.start(&lines, first, Some(edges))?,
            };
            let next = next.filter(|next| !next.is_record);
            let last = next.map_or(lines.len(), |next| next.lines.start);
            let to = match (is_whole, start.is_record) {
                (true, _) => last,
                (false, true) => first + end(None, &lines[first..last]),
                (false, false) => first + end(Some(&lines[first - 1]), &lines[first..last]),
            };
            if start.is_record && !is_whole && start.goes_on.is_none() {
                self.check_above(&lines[from..], &start, from)?;
            }
            let names = self.names_of(&start, edges);
            let head = (!start.is_record).then(|| &lines[start.lines.clone()]);
            let mut shape = self.text_table(head, &lines[first..to], edges, names, false)?;
            shape.goes_on = start.goes_on.is_some();
            shape.above = if shape.goes_on { first } else { 0 };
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
                goes_on: None,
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

/// Whether the places of the columns of two tables are the same, but for so much.
pub(super) fn are_same(some: &[i64], others: &[i64], snap: i64) -> bool {
    let mut pairs = some.iter().zip(others);
    some.len() == others.len() && pairs.all(|(one, other)| (one - other).abs() <= snap)
}

/// Whether `rules` are about a line, by its texts in the columns with these names between these
/// edges. A table that lacks one of the columns has no such line.
pub(super) fn says(
    rules: &LeaveOut,
    names: &[Option<String>],
    edges: &[i64],
    line: &Line,
    words: &[Word],
) -> bool {
    let place = |name: &str| names.iter().position(|own| own.as_deref() == Some(name));
    if rules.is_empty() || !rules.columns().all(|name| place(name).is_some()) {
        return false;
    }
    let rules = rules.locate(place);
    rules.is_ok_and(|rules| {
        rules.has_text(|at| {
            // What is beside the table counts as in the outer column.
            let own = line.words.iter();
            let own = own.filter(|(_, word)| column(edges, center(word)) == at);
            let own: Vec<_> = own.map(|(at, _)| words[*at].text.as_str()).collect();
            (!own.is_empty()).then(|| own.join(" "))
        })
    })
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
