//! Go through the drawing of a page, and take the glyphs that it shows with their places. Says also
//! whether it has images, and text that is not to be seen. The lines that it draws are only taken
//! when a source reads tables.
use super::super::super::check_cancel;
use super::fonts::Fonts;
use super::frame::{Frame, snap, snap_point};
use super::rules::{Rule, Rules};
use super::unsupported;
use super::words::is_blank;
use crate::model::*;
use hayro_interpret::font::{Glyph as Drawn, GlyphRun, PositionedGlyph};
use hayro_interpret::hayro_cmap::{BfString, WritingMode};
use hayro_interpret::kurbo::{Affine, BezPath, Point, Rect, Vec2};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, SoftMask,
    interpret, interpret_page,
};
use hayro_syntax::content::TypedIter;
use hayro_syntax::page::Page;
use std::sync::atomic::AtomicBool;

/// Glyphs are drawn in thousandths of the size of their font.
const EM: f64 = 1000.0;

/// A glyph that a page shows, in points from the top left of the page.
pub(super) struct Glyph {
    pub(super) text: String,
    /// Where it starts on its baseline, and where the next one would without extra space.
    pub(super) start: Point,
    pub(super) end: Point,
    /// The direction in which its text is read, of length 1.
    pub(super) along: Vec2,
    /// The size of its font as it is on the page.
    pub(super) size: f64,
    /// The whole width that the text moves on by, and the height of its font.
    pub(super) bounds: Rect,
}

/// What a page shows in its visible area.
pub(super) struct Drawing {
    /// Its glyphs in the order they are drawn.
    pub(super) glyphs: Vec<Glyph>,
    pub(super) has_images: bool,
    /// Whether it has text that is not to be seen, of which nothing else is kept.
    pub(super) has_invisible_text: bool,
    /// Its level and upright lines, when they are asked for.
    pub(super) rules: Vec<Rule>,
}

/// Draw a page with this `content`, and leave out what is beside its visible area. The page itself
/// would unpack its content again, and keep it. Its lines are taken into `rules`, if that is there.
pub(super) fn of_page<'a>(
    page: &Page<'a>,
    content: &[u8],
    frame: &Frame,
    fonts: &mut Fonts<'a>,
    rules: Option<Rules<'_>>,
    cancel: &AtomicBool,
) -> Result<Drawing> {
    let visible = frame.visible();
    let settings = fonts.settings.clone();
    let cache = fonts.interpreter.clone();
    let mut context = Context::new(frame.to_page, visible, &cache, page.xref(), settings);
    let mut shown = Shown {
        fonts,
        drawing: Drawing {
            glyphs: Vec::new(),
            has_images: false,
            has_invisible_text: false,
            rules: Vec::new(),
        },
        rules,
        visible,
        cancel,
        error: None,
    };
    interpret(
        TypedIter::new(content),
        page.resources(),
        &mut context,
        &mut shown,
    );
    // What is left are its annotations.
    interpret_page(page, &mut context, &mut shown);
    match shown.error {
        Some(error) => Err(error),
        None => Ok(Drawing {
            rules: shown.rules.map_or_else(Vec::new, |rules| rules.found),
            ..shown.drawing
        }),
    }
}

/// Takes the glyphs of a page and maybe its lines, and of what else it draws only whether there
/// is any.
struct Shown<'f, 'a> {
    fonts: &'f mut Fonts<'a>,
    drawing: Drawing,
    rules: Option<Rules<'f>>,
    visible: Rect,
    cancel: &'f AtomicBool,
    error: Option<Error>,
}

impl<'a> Shown<'_, 'a> {
    /// Whether some of `bounds` is in the visible area. What is no number is, so that it is not
    /// left out in silence.
    fn shows(&self, bounds: Rect) -> bool {
        let page = self.visible;
        !(bounds.x1 <= page.x0
            || bounds.x0 >= page.x1
            || bounds.y1 <= page.y0
            || bounds.y0 >= page.y1)
    }

    /// Look whether any glyph would be on the page if it could be seen.
    fn invisible(&mut self, run: &GlyphRun<'_, 'a>, to_page: Affine) -> Result<()> {
        check_cancel(self.cancel)?;
        let is_there = |drawn: &PositionedGlyph<'a>| {
            let start = to_page * drawn.transform() * Point::ZERO;
            // One without a known text can be a letter too.
            let is_blank = match drawn.as_unicode() {
                Some(BfString::Char(char)) => is_blank(char.encode_utf8(&mut [0; 4])),
                Some(BfString::String(text)) => is_blank(&text),
                None => false,
            };
            !is_blank && self.visible.contains(start)
        };
        if !self.drawing.has_invisible_text {
            self.drawing.has_invisible_text = run.glyphs().iter().any(is_there);
        }
        Ok(())
    }

    fn run(&mut self, run: &GlyphRun<'_, 'a>, to_page: Affine) -> Result<()> {
        check_cancel(self.cancel)?;
        if run.writing_mode() != WritingMode::Horizontal {
            return Err(unsupported("vertical text is not supported"));
        }
        let metrics = self.fonts.metrics(run.glyphs());
        for drawn in run.glyphs() {
            let place = to_page * drawn.transform();
            let advance = match &**drawn {
                Drawn::Outline(glyph) => glyph.advance_width(),
                Drawn::Type3(glyph) => glyph.advance_width(),
            };
            // The outline of a stand-in for a font is stretched to the width of the glyph.
            let stretch = metrics.stretch(drawn);
            let [_, _, up_x, up_y, _, _] = place.as_coeffs();
            let up = Vec2::new(up_x, up_y);
            let width = f64::from(advance.unwrap_or(0.0)) / stretch;
            let corner = |x, y| snap_point(place * Point::new(x, y));
            let (start, end) = (corner(0.0, 0.0), corner(width, 0.0));
            let bottom =
                Rect::from_points(corner(0.0, metrics.descent), corner(width, metrics.descent));
            let top = Rect::from_points(corner(0.0, metrics.ascent), corner(width, metrics.ascent));
            let bounds = bottom.union(top);
            if !self.shows(bounds) {
                continue;
            }
            self.drawing.glyphs.push(Glyph {
                text: match drawn.as_unicode() {
                    Some(BfString::Char(char)) => letters(char),
                    Some(BfString::String(text)) => text.chars().map(letters).collect(),
                    // Something is there, and nothing says what.
                    None => char::REPLACEMENT_CHARACTER.into(),
                },
                start,
                end,
                along: unit(corner(EM, 0.0) - start),
                // From the matrix alone, so that it does not depend on the place.
                size: snap(length(up * EM)),
                bounds,
            });
        }
        Ok(())
    }
}

/// The letters of a glyph that joins several, so that a word is the same as in other data.
fn letters(char: char) -> String {
    match char {
        '\u{fb00}' => "ff".into(),
        '\u{fb01}' => "fi".into(),
        '\u{fb02}' => "fl".into(),
        '\u{fb03}' => "ffi".into(),
        '\u{fb04}' => "ffl".into(),
        // The first of these has a long s, which is an s now.
        '\u{fb05}' | '\u{fb06}' => "st".into(),
        other => other.into(),
    }
}

/// `hypot` can differ between systems in its last digit, and this does not.
fn length(vector: Vec2) -> f64 {
    (vector.x * vector.x + vector.y * vector.y).sqrt()
}

fn unit(vector: Vec2) -> Vec2 {
    match length(vector) {
        0.0 => Vec2::new(1.0, 0.0),
        length => vector / length,
    }
}

impl<'a> Device<'a> for Shown<'_, 'a> {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if self.error.is_some() {
            return;
        }
        let taken = match mode {
            // Also what only cuts out a shape comes as invisible, so neither is read.
            DrawMode::Invisible => self.invisible(run, props.transform),
            _ => self.run(run, props.transform),
        };
        self.error = taken.err();
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if let Some(rules) = self.rules.as_mut().filter(|_| self.error.is_none()) {
            self.error = rules.draw(path, &props, mode).err();
        }
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        if let Some(rules) = &mut self.rules {
            rules.push_clip(&clip.path);
        }
    }
    fn push_transparency_group(
        &mut self,
        opacity: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
        if let Some(rules) = &mut self.rules {
            rules.push_group(opacity);
        }
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        if self.error.is_none() {
            self.error = check_cancel(self.cancel).err();
        }
        if self.drawing.has_images {
            return;
        }
        // It is drawn with one unit for each of its points, which it says without being unpacked.
        let whole = Rect::new(0.0, 0.0, image.width().into(), image.height().into());
        let place = props.transform.transform_rect_bbox(whole);
        // One that is made flat covers nothing.
        let is_flat = props.transform.determinant() == 0.0;
        self.drawing.has_images = place.is_finite() && !is_flat && self.shows(place);
    }
    fn pop_clip(&mut self) {
        if let Some(rules) = &mut self.rules {
            rules.pop_clip();
        }
    }
    fn pop_transparency_group(&mut self) {
        if let Some(rules) = &mut self.rules {
            rules.pop_group();
        }
    }
}
