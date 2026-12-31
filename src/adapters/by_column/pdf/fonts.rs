//! How tall the text of a font is. The library that draws a page gives the width of each
//! glyph, but not the font that it is from. So the fonts that a page can show are read here too, and
//! the one is found that gives the same glyphs for the codes of a text.
use super::super::super::check_cancel;
use crate::model::Result;
use hayro_font::{CharCode, Font, FontCache, FontGlyph, GlyphId, StandardFont};
use hayro_interpret::font::{Glyph, PositionedGlyph};
use hayro_interpret::{InterpreterCache, InterpreterSettings, RenderContent};
use hayro_syntax::object::dict::keys::{
    ASCENT, BASE_FONT, DESCENDANT_FONTS, DESCENT, FONT, FONT_BBOX, FONT_DESC, FONT_MATRIX, FORM,
    RESOURCES, SUBTYPE, TYPE0, TYPE3, XOBJECT,
};
use hayro_syntax::object::{Array, Dict, Name, Rect, Stream};
use hayro_syntax::page::Page;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

/// The fonts of a page, and those of the pages before it that are kept.
pub(super) struct Fonts<'a> {
    pub(super) settings: InterpreterSettings,
    pub(super) interpreter: InterpreterCache<'a>,
    cache: FontCache<'a>,
    /// Those that the page and the forms on it name.
    of_page: Choice<'a>,
    /// All that the page can show, which are only looked at when text is in none of those: a note
    /// or a pattern on the page has fonts of its own.
    others: Vec<Dict<'a>>,
    of_others: Option<Choice<'a>>,
}

/// Fonts of which one is looked for.
#[derive(Default)]
struct Choice<'a> {
    fonts: Vec<Known<'a>>,
    /// Those that are drawn from the same.
    by_program: HashMap<Option<u128>, Vec<usize>>,
    /// Those that have a glyph, for the glyphs that were looked for.
    with_glyph: HashMap<Wanted, Rc<[usize]>>,
}

/// All that can be compared of a glyph: what it is drawn from, its number there, its code and
/// how far the text moves on.
type Wanted = (Option<u128>, Option<GlyphId>, u32, u32);

/// A font, and how far its text rises above the baseline and falls below it, in thousandths
/// of its size.
#[derive(Clone)]
struct Known<'a> {
    font: Font<'a>,
    /// What its glyphs are drawn from. None when each is a drawing of its own.
    program: Option<u128>,
    /// Whether its codes can have several bytes.
    is_composite: bool,
    ascent: f64,
    descent: f64,
}

/// What is known of the font of a text.
pub(super) struct Metrics<'a> {
    font: Option<Known<'a>>,
    pub(super) ascent: f64,
    pub(super) descent: f64,
}

/// How far text in Helvetica rises and falls, as its maker says. A font of which nothing is
/// known is shown in it.
const HELVETICA: (f64, f64) = (718.0, -207.0);

impl<'a> Fonts<'a> {
    pub(super) fn new() -> Self {
        Self {
            settings: InterpreterSettings {
                render_content: RenderContent::ANNOTATIONS,
                ..InterpreterSettings::default()
            },
            interpreter: InterpreterCache::new(),
            cache: FontCache::new(),
            of_page: Choice::default(),
            others: Vec::new(),
            of_others: None,
        }
    }

    /// Get ready for the text of `page`, which can show no other fonts than `all`.
    pub(super) fn start_page(
        &mut self,
        page: &Page<'a>,
        all: Vec<Dict<'a>>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let resources = page.resources();
        let (mut fonts, mut forms) = (Vec::new(), Vec::new());
        self.add_named(&resources.fonts, &mut fonts, cancel)?;
        forms.push(resources.x_objects.clone());
        // A form can draw others, and itself.
        let mut seen = HashSet::new();
        while let Some(objects) = forms.pop() {
            let streams = objects
                .keys()
                .filter_map(|name| objects.get::<Stream<'a>>(name));
            for form in streams {
                let dict = form.dict();
                let is_form = (dict.get::<Name<'_>>(SUBTYPE)).is_some_and(|kind| &*kind == FORM);
                if !is_form || !seen.insert(form.obj_id()) {
                    continue;
                }
                let own = dict.get::<Dict<'a>>(RESOURCES).unwrap_or_default();
                let named = own.get::<Dict<'a>>(FONT).unwrap_or_default();
                self.add_named(&named, &mut fonts, cancel)?;
                forms.push(own.get::<Dict<'a>>(XOBJECT).unwrap_or_default());
            }
        }
        self.of_page = Choice::of(fonts);
        (self.others, self.of_others) = (all, None);
        Ok(())
    }

    /// Add the fonts that resources have under a name.
    fn add_named(
        &self,
        named: &Dict<'a>,
        fonts: &mut Vec<Known<'a>>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        for name in named.keys() {
            check_cancel(cancel)?;
            let dict = named.get::<Dict<'a>>(name);
            fonts.extend(dict.and_then(|dict| self.known(&dict)));
        }
        Ok(())
    }

    /// The metrics of the one font that all `glyphs` are from. When several fonts fit, text
    /// is as tall as in the tallest of them, so that no box cuts any of it off.
    pub(super) fn metrics(&mut self, glyphs: &[PositionedGlyph<'a>]) -> Metrics<'a> {
        if let Some(found) = self.of_page.fitting(glyphs) {
            return found;
        }
        if self.of_others.is_none() {
            let others = self.others.iter().filter_map(|dict| self.known(dict));
            self.of_others = Some(Choice::of(others.collect()));
        }
        let of_others = self.of_others.as_mut();
        let found = of_others.and_then(|others| others.fitting(glyphs));
        found.unwrap_or_else(|| {
            let standard = StandardFont::Helvetica;
            let font = self
                .cache
                .standard_font(standard, &self.settings.font_resolver);
            let (ascent, descent) = HELVETICA;
            Metrics {
                font: font.map(|font| Known {
                    program: program(&font),
                    font,
                    is_composite: false,
                    ascent,
                    descent,
                }),
                ascent,
                descent,
            }
        })
    }

    fn known(&self, dict: &Dict<'a>) -> Option<Known<'a>> {
        let settings = &self.settings;
        let font = &self.cache;
        let font = font.font(dict, &settings.font_resolver, &settings.cmap_resolver)?;
        let (ascent, descent) = height(dict);
        Some(Known {
            program: program(&font),
            font,
            is_composite: dict
                .get::<Name<'_>>(SUBTYPE)
                .is_some_and(|kind| &*kind == TYPE0),
            ascent,
            descent,
        })
    }
}

fn program(font: &Font<'_>) -> Option<u128> {
    match font.glyph(GlyphId::NOTDEF, CharCode { value: 0, len: 1 }) {
        FontGlyph::Outline(glyph) => Some(glyph.identifier().font_key()),
        FontGlyph::Type3(_) => None,
    }
}

impl Known<'_> {
    /// The code of `glyph`, if the font has the same glyph for it.
    fn code(&self, glyph: &Glyph<'_>) -> Option<CharCode> {
        let value = glyph.char_code();
        let (program, id, advance) = parts(glyph);
        // A simple font has codes of one byte only, and fails for others.
        if program != self.program || !self.is_composite && value > u32::from(u8::MAX) {
            return None;
        }
        let lengths = if self.is_composite { 1..=4 } else { 1..=1 };
        let mut codes = lengths.map(|len| CharCode { value, len });
        codes.find(|code| {
            let own = self.font.code_advance(*code).x;
            let same = (own - f64::from(advance)).abs() < 1e-3;
            same && id.is_none_or(|id| self.font.map_code(*code) == id)
        })
    }
}

impl<'a> Choice<'a> {
    fn of(fonts: Vec<Known<'a>>) -> Self {
        let mut by_program: HashMap<_, Vec<_>> = HashMap::new();
        for (at, font) in fonts.iter().enumerate() {
            by_program.entry(font.program).or_default().push(at);
        }
        Self {
            fonts,
            by_program,
            with_glyph: HashMap::new(),
        }
    }

    /// The fonts that have `glyph` for its code.
    fn with(&mut self, glyph: &Glyph<'a>) -> Rc<[usize]> {
        let (program, id, advance) = parts(glyph);
        let wanted = (program, id, glyph.char_code(), advance.to_bits());
        let (fonts, by_program) = (&self.fonts, &self.by_program);
        let found = self.with_glyph.entry(wanted).or_insert_with(|| {
            let same = by_program.get(&program).into_iter().flatten().copied();
            same.filter(|at| fonts[*at].code(glyph).is_some()).collect()
        });
        Rc::clone(found)
    }

    fn fitting(&mut self, glyphs: &[PositionedGlyph<'a>]) -> Option<Metrics<'a>> {
        let mut glyphs = glyphs.iter();
        let fitting = match glyphs.next() {
            Some(first) => self.with(first),
            None => (0..self.fonts.len()).collect(),
        };
        let mut fitting = fitting.to_vec();
        for glyph in glyphs {
            if fitting.is_empty() {
                break;
            }
            let with = self.with(glyph);
            // Both go up.
            fitting.retain(|at| with.binary_search(at).is_ok());
        }
        let mut fitting = fitting.into_iter().map(|at| &self.fonts[at]);
        let first = fitting.next()?;
        let (mut ascent, mut descent) = (first.ascent, first.descent);
        for other in fitting {
            ascent = ascent.max(other.ascent);
            descent = descent.min(other.descent);
        }
        Some(Metrics {
            font: Some(first.clone()),
            ascent,
            descent,
        })
    }
}

/// What `glyph` is drawn from, its number there, and how far the text moves on.
fn parts(glyph: &Glyph<'_>) -> (Option<u128>, Option<GlyphId>, f32) {
    match glyph {
        Glyph::Outline(glyph) => (
            Some(glyph.identifier().font_key()),
            Some(glyph.glyph_id()),
            glyph.advance_width().unwrap_or(0.0),
        ),
        Glyph::Type3(glyph) => (None, None, glyph.advance_width().unwrap_or(0.0)),
    }
}

impl Metrics<'_> {
    /// By how much the outline of `glyph` is made wider than its font has it.
    pub(super) fn stretch(&self, glyph: &Glyph<'_>) -> f64 {
        let (Glyph::Outline(outline), Some(known)) = (glyph, &self.font) else {
            return 1.0;
        };
        let Some(code) = known.code(glyph) else {
            return 1.0;
        };
        match known.font.glyph_stretch(outline.glyph_id(), code) {
            stretch if stretch.is_finite() && stretch > 0.0 => stretch,
            _ => 1.0,
        }
    }
}

/// How far the text of a font rises and falls: as its descriptor says, or as far as the box
/// around all its glyphs, or as a standard font with such a name does.
fn height(dict: &Dict<'_>) -> (f64, f64) {
    let part = dict.get::<Array<'_>>(DESCENDANT_FONTS);
    let part = part.and_then(|parts| parts.iter::<Dict<'_>>().next());
    let described = part.as_ref().unwrap_or(dict);
    let descriptor = described.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
    let is_height = |(ascent, descent): &(f64, f64)| {
        ascent.is_finite() && descent.is_finite() && *ascent > 0.0 && *descent <= 0.0
    };
    if dict
        .get::<Name<'_>>(SUBTYPE)
        .is_some_and(|kind| &*kind == TYPE3)
    {
        // Its glyphs have units of their own.
        let scale = dict
            .get::<[f64; 6]>(FONT_MATRIX)
            .map_or(1.0, |matrix| matrix[3] * 1000.0);
        let bounds = dict.get::<Rect>(FONT_BBOX);
        let height = bounds.map(|bounds| {
            let (one, other) = (bounds.y0 * scale, bounds.y1 * scale);
            (one.max(other), one.min(other).min(0.0))
        });
        return height.filter(is_height).unwrap_or(HELVETICA);
    }
    let stated = || {
        let ascent = descriptor.get::<f64>(ASCENT)?;
        // Some files leave out the sign.
        Some((ascent, -descriptor.get::<f64>(DESCENT)?.abs()))
    };
    let bounds = || {
        let bounds = descriptor.get::<Rect>(FONT_BBOX)?;
        Some((bounds.y1, bounds.y0.min(0.0)))
    };
    let found = stated().filter(is_height);
    let found = found.or_else(|| bounds().filter(is_height));
    found.unwrap_or_else(|| {
        let name = dict.get::<Name<'_>>(BASE_FONT);
        standard_height(name.as_ref().map_or("", |name| name.as_str()))
    })
}

/// The heights of the standard fonts, from the metrics that Adobe publishes for them. The two
/// with symbols only have a box around all glyphs.
fn standard_height(name: &str) -> (f64, f64) {
    let name = name.to_ascii_lowercase();
    let known = [
        ("courier", (629.0, -157.0)),
        ("times", (683.0, -217.0)),
        ("symbol", (1010.0, -293.0)),
        ("dingbats", (820.0, -143.0)),
    ];
    let found = known.iter().find(|(part, _)| name.contains(part));
    found.map_or(HELVETICA, |(_, height)| *height)
}
