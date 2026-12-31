//! Where a page shows its content: the visible part of the paper, how it is turned and scaled,
//! and how a place on it becomes the edges of a record. The library has this too, but in `f32`,
//! without the user unit, and with a guess in place of a box that is missing or broken.
use super::invalid;
use crate::columns::PageUnits;
use crate::model::Result;
use hayro_interpret::kurbo::{Affine, Point, Rect};
use hayro_syntax::object::dict::keys::{CROP_BOX, MEDIA_BOX, ROTATE, USER_UNIT};
use hayro_syntax::object::{Array, Dict, Object};

/// Places are kept to a ten-thousandth of a point. The library has the size of text in `f32`,
/// and pages that look the same can reach a place by different calculations, so without this
/// the last digit that a record has, and which text comes first, could differ between them.
const TICKS: f64 = 10_000.0;
/// Ticks in a hundredth of a point, which is what an edge in points counts.
const TICKS_OF_HUNDREDTH: i64 = 100;
/// What an edge counts as a part of the page: one side is a million.
const PARTS: i64 = 1_000_000;

/// `value` at the nearest place that is kept.
pub(super) fn snap(value: f64) -> f64 {
    let snapped = (value * TICKS).round() / TICKS;
    // What is too large for this stays as it is, and so does what is no number. Adding zero
    // makes a negative zero positive, so that both are in the same order.
    if snapped.is_finite() {
        snapped + 0.0
    } else {
        value
    }
}

pub(super) fn snap_point(point: Point) -> Point {
    Point::new(snap(point.x), snap(point.y))
}

/// What the dictionary of a page, or of those around it, says under one key.
#[derive(Clone)]
enum Entry<'a> {
    Absent,
    /// It refers to something that is not in the file.
    Lost,
    Is(Object<'a>),
}

impl<'a> Entry<'a> {
    fn of(dict: &Dict<'a>, key: &[u8]) -> Self {
        match dict.get::<Object<'a>>(key) {
            None if dict.contains_key(key) => Self::Lost,
            None | Some(Object::Null(_)) => Self::Absent,
            Some(object) => Self::Is(object),
        }
    }

    fn or(self, around: &Self) -> Self {
        match self {
            Self::Absent => around.clone(),
            own => own,
        }
    }

    /// The number it is. None when it is anything else.
    fn number(&self) -> Option<f64> {
        match self {
            Self::Is(Object::Number(number)) => Some(number.as_f64()).filter(|n| n.is_finite()),
            _ => None,
        }
    }

    /// The box it is, whichever two opposite corners it has.
    fn corners(&self) -> Option<Rect> {
        let Self::Is(Object::Array(array)) = self else {
            return None;
        };
        let [x0, y0, x1, y1] = four_numbers(array)?;
        Some(Rect::from_points((x0, y0), (x1, y1)))
    }
}

fn four_numbers(array: &Array<'_>) -> Option<[f64; 4]> {
    // The one that resolves references ends at the first that is lost.
    let numbers: Vec<f64> = array.iter::<f64>().filter(|n| n.is_finite()).collect();
    (array.raw_iter().count() == numbers.len())
        .then(|| numbers.try_into().ok())
        .flatten()
}

/// The entries of a page that it takes over from those around it.
#[derive(Clone)]
pub(super) struct Inherited<'a> {
    media_box: Entry<'a>,
    crop_box: Entry<'a>,
    rotate: Entry<'a>,
}

impl<'a> Inherited<'a> {
    pub(super) const NOTHING: Self = Self {
        media_box: Entry::Absent,
        crop_box: Entry::Absent,
        rotate: Entry::Absent,
    };

    /// What holds in `dict`, which is directly inside of what has these.
    pub(super) fn within(&self, dict: &Dict<'a>) -> Self {
        Self {
            media_box: Entry::of(dict, MEDIA_BOX).or(&self.media_box),
            crop_box: Entry::of(dict, CROP_BOX).or(&self.crop_box),
            rotate: Entry::of(dict, ROTATE).or(&self.rotate),
        }
    }
}

/// By how much a page is turned clockwise to be read.
#[derive(Clone, Copy)]
enum Rotation {
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Rotation {
    fn of(entry: &Entry<'_>) -> Option<Self> {
        if matches!(entry, Entry::Absent) {
            return Some(Self::None);
        }
        match entry.number()?.rem_euclid(360.0) {
            0.0 => Some(Self::None),
            90.0 => Some(Self::Quarter),
            180.0 => Some(Self::Half),
            270.0 => Some(Self::ThreeQuarters),
            _ => None,
        }
    }
}

/// The visible part of a page as a person sees it, from its top left.
pub(super) struct Frame {
    /// From the coordinates of the content to points on the visible page.
    pub(super) to_page: Affine,
    /// Its width and height in ticks.
    sides: [i64; 2],
}

impl Frame {
    /// The frame of the page `dict`, for which these entries hold.
    pub(super) fn of(dict: &Dict<'_>, entries: &Inherited<'_>) -> Result<Self> {
        let not_a_box = |name: &str| invalid(&format!("the {name} is not a box of four numbers"));
        if matches!(entries.media_box, Entry::Absent) {
            return Err(invalid(
                "the page has no MediaBox, so its size is not known",
            ));
        }
        let media = (entries.media_box.corners()).ok_or_else(|| not_a_box("MediaBox"))?;
        let crop = match &entries.crop_box {
            Entry::Absent => media,
            entry => entry.corners().ok_or_else(|| not_a_box("CropBox"))?,
        };
        let rotation = Rotation::of(&entries.rotate)
            .ok_or_else(|| invalid("Rotate is not a multiple of 90 degrees"))?;
        // Unlike the others, this is never taken over from around the page.
        let unit = match Entry::of(dict, USER_UNIT) {
            Entry::Absent => Some(1.0),
            entry => entry.number().filter(|unit| *unit > 0.0),
        };
        let unit = unit.ok_or_else(|| invalid("UserUnit is not a number above 0"))?;
        let shown = media.intersect(crop);
        let (left, bottom, right, top) = (shown.x0, shown.y0, shown.x1, shown.y1);
        let (width, height) = (shown.width() * unit, shown.height() * unit);
        let [a, b, c, d, e, f] = match rotation {
            Rotation::None => [1.0, 0.0, 0.0, -1.0, -left, top],
            Rotation::Quarter => [0.0, 1.0, 1.0, 0.0, -bottom, -left],
            Rotation::Half => [-1.0, 0.0, 0.0, 1.0, right, -bottom],
            Rotation::ThreeQuarters => [0.0, -1.0, -1.0, 0.0, top, right],
        };
        let sides = match rotation {
            Rotation::None | Rotation::Half => [width, height],
            Rotation::Quarter | Rotation::ThreeQuarters => [height, width],
        };
        // So that every edge fits what a record has for it.
        let largest = f64::from(i32::MAX) / 100.0;
        if sides
            .iter()
            .any(|side| !(side * TICKS).is_finite() || *side > largest)
        {
            return Err(invalid("the page is too large"));
        }
        let sides = sides.map(|side| (side * TICKS).round() as i64);
        if sides.iter().any(|side| *side <= 0) {
            return Err(invalid("the page has no visible area"));
        }
        Ok(Self {
            to_page: Affine::new([a, b, c, d, e, f].map(|each| each * unit)),
            sides,
        })
    }

    /// The visible area in points.
    pub(super) fn visible(&self) -> Rect {
        let [width, height] = self.sides.map(|side| side as f64 / TICKS);
        Rect::new(0.0, 0.0, width, height)
    }

    /// The left, top, right and bottom edges of the visible part of `bounds`, each rounded
    /// once, with halves away from zero.
    pub(super) fn edges(&self, bounds: Rect, units: PageUnits) -> [i32; 4] {
        let [width, height] = self.sides;
        let edge = |value: f64, side: i64| {
            let tick = ((value * TICKS).round() as i64).clamp(0, side);
            let counted = match units {
                PageUnits::Points => (tick + TICKS_OF_HUNDREDTH / 2) / TICKS_OF_HUNDREDTH,
                PageUnits::Normalized => (2 * tick * PARTS + side) / (2 * side),
            };
            // The largest side was chosen so that this fits.
            counted as i32
        };
        [
            edge(bounds.x0, width),
            edge(bounds.y0, height),
            edge(bounds.x1, width),
            edge(bounds.y1, height),
        ]
    }
}
