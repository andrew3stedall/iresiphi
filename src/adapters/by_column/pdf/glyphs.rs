//! Go through the drawing of a page, and take the glyphs that it shows with their places.
use super::super::super::check_cancel;
use super::fonts::Fonts;
use super::frame::{Frame, snap, snap_point};
use super::unsupported;
use crate::model::*;
use hayro_interpret::font::{Glyph as Drawn, GlyphRun};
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

/// The glyphs of a page with this `content`, in the order they are drawn, without those beside its
/// visible area. The page itself would unpack its content again, and keep it.
pub(super) fn of_page<'a>(
    page: &Page<'a>,
    content: &[u8],
    frame: &Frame,
    fonts: &mut Fonts<'a>,
    cancel: &AtomicBool,
) -> Result<Vec<Glyph>> {
    let visible = frame.visible();
    let settings = fonts.settings.clone();
    let cache = fonts.interpreter.clone();
    let mut context = Context::new(frame.to_page, visible, &cache, page.xref(), settings);
    let mut shown = Shown {
        fonts,
        glyphs: Vec::new(),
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
        None => Ok(shown.glyphs),
    }
}

/// Takes the glyphs of a page, and nothing else that it draws.
struct Shown<'f, 'a> {
    fonts: &'f mut Fonts<'a>,
    glyphs: Vec<Glyph>,
    visible: Rect,
    cancel: &'f AtomicBool,
    error: Option<Error>,
}

impl<'a> Shown<'_, 'a> {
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
            let (bounds, page) = (bottom.union(top), self.visible);
            if bounds.x1 <= page.x0
                || bounds.x0 >= page.x1
                || bounds.y1 <= page.y0
                || bounds.y0 >= page.y1
            {
                continue;
            }
            self.glyphs.push(Glyph {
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
        // Also what only cuts out a shape comes as invisible, so neither is read.
        if self.error.is_some() || matches!(mode, DrawMode::Invisible) {
            return;
        }
        self.error = self.run(run, props.transform).err();
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}
