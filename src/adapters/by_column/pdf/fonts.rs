//! How tall the text of a font is. The library that draws a page gives the width of each
//! glyph, but not the font that it is from. So the fonts of the file are read here too, and
//! the one is found that gives the same glyphs for the codes of a text.
use hayro_font::{CharCode, Font, FontCache, FontGlyph, GlyphId, StandardFont};
use hayro_interpret::font::{Glyph, PositionedGlyph};
use hayro_interpret::{InterpreterCache, InterpreterSettings};
use hayro_syntax::Pdf;
use hayro_syntax::object::dict::keys::{
    ASCENT, BASE_FONT, DESCENDANT_FONTS, DESCENT, FONT, FONT_BBOX, FONT_DESC, FONT_MATRIX, FORM,
    RESOURCES, SUBTYPE, TYPE0, TYPE3, XOBJECT,
};
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, Rect, Stream};
use hayro_syntax::page::Page;
use std::collections::HashSet;

/// The fonts of a document.
pub(super) struct Fonts<'a> {
    pdf: &'a Pdf,
    pub(super) settings: InterpreterSettings,
    pub(super) interpreter: InterpreterCache<'a>,
    cache: FontCache<'a>,
    /// Those that the page and the forms on it name.
    of_page: Vec<Known<'a>>,
    /// All of the file, once a page shows text in one that is not among those: a note or a
    /// pattern on the page has fonts of its own.
    of_file: Option<Vec<Known<'a>>>,
}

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
    pub(super) fn new(pdf: &'a Pdf) -> Self {
        Self {
            pdf,
            settings: InterpreterSettings::default(),
            interpreter: InterpreterCache::new(),
            cache: FontCache::new(),
            of_page: Vec::new(),
            of_file: None,
        }
    }

    pub(super) fn start_page(&mut self, page: &Page<'a>) {
        let resources = page.resources();
        let (mut fonts, mut forms) = (Vec::new(), Vec::new());
        self.add_named(&resources.fonts, &mut fonts);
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
                self.add_named(&own.get::<Dict<'a>>(FONT).unwrap_or_default(), &mut fonts);
                forms.push(own.get::<Dict<'a>>(XOBJECT).unwrap_or_default());
            }
        }
        self.of_page = fonts;
    }

    /// Add the fonts that resources have under a name.
    fn add_named(&self, named: &Dict<'a>, fonts: &mut Vec<Known<'a>>) {
        let dicts = named.keys().filter_map(|name| named.get::<Dict<'a>>(name));
        fonts.extend(dicts.filter_map(|dict| self.known(&dict)));
    }

    /// The metrics of the one font that all `glyphs` are from. When several fonts fit, text
    /// is as tall as in the tallest of them, so that no box cuts any of it off.
    pub(super) fn metrics(&mut self, glyphs: &[PositionedGlyph<'a>]) -> Metrics<'a> {
        if let Some(found) = fitting(&self.of_page, glyphs) {
            return found;
        }
        if self.of_file.is_none() {
            let mut found = Vec::new();
            for object in self.pdf.objects() {
                self.find(object, &mut found, 0);
            }
            self.of_file = Some(found);
        }
        let of_file = self.of_file.as_deref().unwrap_or_default();
        fitting(of_file, glyphs).unwrap_or_else(|| {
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

    /// Add the fonts in `object`. What it refers to is an object of its own.
    fn find(&self, object: Object<'a>, found: &mut Vec<Known<'a>>, depth: usize) {
        /// Resources are less deep than this in any object.
        const DEEPEST: usize = 16;
        if depth > DEEPEST {
            return;
        }
        let within: Vec<_> = match object {
            Object::Dict(dict) => {
                if is_font(&dict) {
                    found.extend(self.known(&dict));
                    return;
                }
                dict.entries().map(|(_, value)| value).collect()
            }
            Object::Stream(stream) => stream.dict().entries().map(|(_, value)| value).collect(),
            Object::Array(array) => array.raw_iter().collect(),
            _ => return,
        };
        for value in within {
            if let MaybeRef::NotRef(value) = value {
                self.find(value, found, depth + 1);
            }
        }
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

fn is_font(dict: &Dict<'_>) -> bool {
    let is_named = |key: &[u8], name: &[u8]| {
        let found = dict.get::<Name<'_>>(key);
        found.is_some_and(|found| &*found == name)
    };
    // The part of a composite font is read with that font.
    is_named(b"Type", b"Font") && !dict.contains_key(b"CIDSystemInfo")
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
        let (program, id, advance) = match glyph {
            Glyph::Outline(glyph) => (
                Some(glyph.identifier().font_key()),
                Some(glyph.glyph_id()),
                glyph.advance_width(),
            ),
            Glyph::Type3(glyph) => (None, None, glyph.advance_width()),
        };
        // A simple font has codes of one byte only, and fails for others.
        if program != self.program || !self.is_composite && value > u32::from(u8::MAX) {
            return None;
        }
        let lengths = if self.is_composite { 1..=4 } else { 1..=1 };
        let mut codes = lengths.map(|len| CharCode { value, len });
        codes.find(|code| {
            let own = self.font.code_advance(*code).x;
            let same = (own - f64::from(advance.unwrap_or(0.0))).abs() < 1e-3;
            same && id.is_none_or(|id| self.font.map_code(*code) == id)
        })
    }
}

fn fitting<'a>(fonts: &[Known<'a>], glyphs: &[PositionedGlyph<'a>]) -> Option<Metrics<'a>> {
    let fits = |font: &&Known<'a>| glyphs.iter().all(|glyph| font.code(glyph).is_some());
    let mut fitting = fonts.iter().filter(fits);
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
