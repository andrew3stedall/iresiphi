//! The straight lines that a page draws level or upright, which can be those of a table: from
//! strokes, from thin filled rectangles, and from the sides of filled areas. All are cut to what
//! is to be seen of them.
use super::super::super::{budgets::limit, check_cancel};
use super::frame::{Frame, ticks};
use crate::model::Result;
use hayro_interpret::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use hayro_interpret::{DrawMode, DrawProps, Paint};
use std::sync::atomic::AtomicBool;

/// How far the ends of a line may be from level or upright, in points.
const SLANT: f64 = 0.5;
/// How far the corners of a rectangle may be from square. The file has them in few digits.
const SKEW: f64 = 0.05;
/// How many times longer than that it is at least.
const SLOPE: f64 = 10.0;
/// A filled rectangle up to this thick is a line, in points.
const THICKEST: f64 = 3.0;
/// How much of the page an area may leave free on each side and still be its background.
const MARGIN: f64 = 1.0;

/// A level or upright line in ten-thousandths of a point from the top left of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Rule {
    pub(super) is_level: bool,
    /// How far down a level one is, or how far right an upright one.
    pub(super) place: i64,
    /// Where it starts and ends in its own direction.
    pub(super) from: i64,
    pub(super) to: i64,
    /// Whether it is the side of a filled area, and not drawn as a line.
    pub(super) is_side: bool,
}

/// The lines of a page so far, and what of the page can be drawn on now.
pub(super) struct Rules<'c> {
    pub(super) found: Vec<Rule>,
    visible: Rect,
    /// The part that each clip and those around it leave.
    clips: Vec<Rect>,
    /// Whether each group that is open now is to be seen.
    groups: Vec<bool>,
    /// The most bytes that the lines may take.
    most: usize,
    cancel: &'c AtomicBool,
}

impl<'c> Rules<'c> {
    pub(super) fn new(frame: &Frame, most: usize, cancel: &'c AtomicBool) -> Self {
        Self {
            found: Vec::new(),
            visible: frame.visible(),
            clips: Vec::new(),
            groups: Vec::new(),
            most,
            cancel,
        }
    }

    fn clip(&self) -> Rect {
        self.clips.last().copied().unwrap_or(self.visible)
    }

    /// Draw only within `path` from here on. One that is no rectangle counts as the box around it.
    pub(super) fn push_clip(&mut self, path: &BezPath) {
        self.clips.push(self.clip().intersect(path.bounding_box()));
    }

    pub(super) fn pop_clip(&mut self) {
        self.clips.pop();
    }

    pub(super) fn push_group(&mut self, opacity: f32) {
        let shows = self.groups.last().is_none_or(|shows| *shows);
        self.groups.push(shows && opacity > 0.0);
    }

    pub(super) fn pop_group(&mut self) {
        self.groups.pop();
    }

    /// Take the lines of what is drawn.
    pub(super) fn draw(
        &mut self,
        path: &BezPath,
        props: &DrawProps<'_>,
        mode: &DrawMode,
    ) -> Result<()> {
        check_cancel(self.cancel)?;
        let shows = self.groups.last().is_none_or(|shows| *shows);
        // White counts too, as it often divides cells that are filled with a color.
        let (has_color, is_opaque) = match &props.paint {
            Paint::Color(color) => (true, color.to_rgba().components()[3] > 0.0),
            Paint::Pattern(_) => (false, true),
        };
        let clip = self.clip();
        if !shows || !is_opaque || clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
            return Ok(());
        }
        let (fills, stroke) = match mode {
            DrawMode::Fill(_) => (true, None),
            DrawMode::Stroke(stroke) => (false, Some(stroke)),
            DrawMode::FillAndStroke(_, stroke) => (true, Some(stroke)),
            DrawMode::Invisible => (false, None),
        };
        if let Some(stroke) = stroke {
            let scale = props.transform.determinant().abs().sqrt();
            // Half of a line on the edge of a clip is still to be seen.
            let half = (f64::from(stroke.line_width) * scale / 2.0).max(SLANT);
            self.strokes(path, props.transform, half)?;
        }
        if fills {
            self.areas(path, props.transform, has_color)?;
        }
        Ok(())
    }

    fn strokes(&mut self, path: &BezPath, to_page: Affine, half: f64) -> Result<()> {
        let (mut start, mut last) = (Point::ZERO, Point::ZERO);
        for element in path.elements() {
            let next = match element {
                PathEl::MoveTo(point) => {
                    start = *point;
                    *point
                }
                PathEl::LineTo(point) => {
                    self.line(to_page * last, to_page * *point, half, false)?;
                    *point
                }
                PathEl::ClosePath => {
                    self.line(to_page * last, to_page * start, half, false)?;
                    start
                }
                // A round corner is no line.
                PathEl::QuadTo(_, point) | PathEl::CurveTo(_, _, point) => *point,
            };
            last = next;
        }
        Ok(())
    }

    /// Take the rectangles among the parts of a filled path.
    fn areas(&mut self, path: &BezPath, to_page: Affine, has_color: bool) -> Result<()> {
        let mut corners: Vec<Point> = Vec::with_capacity(5);
        let mut is_straight = true;
        for element in path.elements() {
            match element {
                PathEl::MoveTo(point) => {
                    self.area(&corners, is_straight, has_color)?;
                    (corners, is_straight) = (vec![to_page * *point], true);
                }
                // More corners than this are no rectangle, and are not kept.
                PathEl::LineTo(point) if corners.len() < 6 => corners.push(to_page * *point),
                PathEl::LineTo(_) | PathEl::QuadTo(..) | PathEl::CurveTo(..) => is_straight = false,
                PathEl::ClosePath => {}
            }
        }
        self.area(&corners, is_straight, has_color)
    }

    fn area(&mut self, corners: &[Point], is_straight: bool, has_color: bool) -> Result<()> {
        let corners = match corners {
            [all @ .., last] if all.len() == 4 && last.distance(all[0]) <= SLANT => all,
            all => all,
        };
        if !is_straight || corners.len() != 4 || !corners.iter().all(|corner| corner.is_finite()) {
            return Ok(());
        }
        let turned = |from: usize| {
            let [a, b, c, d] = [0, 1, 2, 3].map(|at| corners[(from + at) % 4]);
            let is_level = |a: Point, b: Point| (a.y - b.y).abs() <= SKEW;
            let is_upright = |a: Point, b: Point| (a.x - b.x).abs() <= SKEW;
            is_level(a, b) && is_upright(b, c) && is_level(c, d) && is_upright(d, a)
        };
        if !turned(0) && !turned(1) {
            return Ok(());
        }
        let whole = Rect::from_points(corners[0], corners[2]);
        let clip = self.clip();
        let area = Rect::new(
            whole.x0.max(clip.x0),
            whole.y0.max(clip.y0),
            whole.x1.min(clip.x1),
            whole.y1.min(clip.y1),
        );
        let (width, height) = (area.x1 - area.x0, area.y1 - area.y0);
        if width < 0.0 || height < 0.0 {
            return Ok(());
        }
        let middle = area.center();
        if height <= THICKEST && height < width {
            let (from, to) = (Point::new(area.x0, middle.y), Point::new(area.x1, middle.y));
            return self.line(from, to, SLANT, false);
        }
        if width <= THICKEST && width < height {
            let (from, to) = (Point::new(middle.x, area.y0), Point::new(middle.x, area.y1));
            return self.line(from, to, SLANT, false);
        }
        let page = self.visible.inset(-MARGIN);
        let is_background =
            area.x0 <= page.x0 && area.y0 <= page.y0 && area.x1 >= page.x1 && area.y1 >= page.y1;
        if !has_color || is_background {
            return Ok(());
        }
        let [top_left, top_right] = [area.x0, area.x1].map(|x| Point::new(x, area.y0));
        let [bottom_left, bottom_right] = [area.x0, area.x1].map(|x| Point::new(x, area.y1));
        let sides = [
            (top_left, top_right),
            (bottom_left, bottom_right),
            (top_left, bottom_left),
            (top_right, bottom_right),
        ];
        for (from, to) in sides {
            self.line(from, to, SLANT, true)?;
        }
        Ok(())
    }

    /// Take a line that goes `half` its thickness to each side, when it is level or upright.
    fn line(&mut self, a: Point, b: Point, half: f64, is_side: bool) -> Result<()> {
        if !a.is_finite() || !b.is_finite() {
            return Ok(());
        }
        let (across, down) = ((a.x - b.x).abs(), (a.y - b.y).abs());
        let is_level = down <= SLANT && down * SLOPE <= across && across > 0.0;
        let is_upright = across <= SLANT && across * SLOPE <= down && down > 0.0;
        if !is_level && !is_upright {
            return Ok(());
        }
        let clip = self.clip();
        let (place, ends, sides, range) = match is_level {
            true => (
                a.midpoint(b).y,
                (a.x, b.x),
                (clip.y0, clip.y1),
                (clip.x0, clip.x1),
            ),
            false => (
                a.midpoint(b).x,
                (a.y, b.y),
                (clip.x0, clip.x1),
                (clip.y0, clip.y1),
            ),
        };
        if place + half < sides.0 || place - half > sides.1 {
            return Ok(());
        }
        let place = ticks(place.clamp(sides.0, sides.1));
        let from = ticks(ends.0.min(ends.1).max(range.0));
        let to = ticks(ends.0.max(ends.1).min(range.1));
        if from >= to {
            return Ok(());
        }
        let bytes = (self.found.len() + 1).saturating_mul(size_of::<Rule>());
        limit(
            bytes <= self.most,
            "PDF stream bytes of the lines on a page",
        )?;
        self.found.push(Rule {
            is_level,
            place,
            from,
            to,
            is_side,
        });
        Ok(())
    }
}
