//! Unpack the content of a page, and check how much the library will take to draw the page before
//! it does. It has no limits of its own: a form can draw another one twice, and that one the next,
//! and a font can unpack to any size. What is damaged it leaves out and says nothing, so that is
//! said here too.
use super::super::super::budgets::limit;
use super::super::super::check_cancel;
use super::invalid;
use super::reach::{Reach, Sizes, resolved};
use super::unpacked::{Room, Unpacked, measure, unpack, within};
use crate::model::Result;
use hayro_syntax::content::TypedIter;
use hayro_syntax::content::ops::TypedInstruction as Op;
use hayro_syntax::object::dict::keys::{
    ANNOTS, AP, AS, BBOX, CONTENTS, F, FORM, G, N, RESOURCES, SMASK, SUBTYPE,
};
use hayro_syntax::object::{Array, Dict, Name, Object, Stream};
use hayro_syntax::page::{Page, Resources};
use std::collections::HashMap;

/// The bytes that the library keeps for each step of a path, until the path is drawn.
const PER_STEP: usize = 56;
/// And for each state that is saved, until it is taken back. Drawing a form saves one, and counts
/// as much, as a very short one that is drawn very often would take no bytes but a long time.
const PER_STATE: usize = 1024;
/// What an operator counts for that looks something up in the resources, for the same reason.
const PER_LOOKUP: usize = 256;
/// About those for each letter of a text that cuts out a shape, until the text ends.
const PER_OUTLINE: usize = 2048;
/// How many letters that are only drawn one of those counts as.
const OUTLINED: usize = 16;
/// Forms that are inside of each other. The library draws none that are deeper.
const DEEPEST: usize = 32;

/// A page that can be drawn within the limits.
pub(super) struct Weighed<'a> {
    pub(super) content: Vec<u8>,
    /// All fonts that it can show, and maybe others.
    pub(super) fonts: Vec<Dict<'a>>,
    /// What the fonts and other things that it uses take, which the library keeps.
    pub(super) kept: usize,
}

/// Unpack the content of `page` and check everything that it draws.
pub(super) fn page<'a>(
    page: &Page<'a>,
    room: Room<'_>,
    tokens: usize,
    sizes: &mut Sizes,
) -> Result<Weighed<'a>> {
    let content = content(page, room)?;
    let resources = page.resources();
    let stamps = stamps(page)?;
    let mut reach = Reach::new(page.xref(), room, sizes);
    reach.resources(resources)?;
    for stamp in &stamps {
        reach.drawn(stamp)?;
    }
    reach.all()?;
    let (kept, fonts) = (reach.bytes, std::mem::take(&mut reach.fonts));
    let mut walk = Walk {
        room,
        tokens,
        reach,
        forms: HashMap::new(),
        open: Vec::new(),
    };
    let start = Weight {
        bytes: kept.saturating_add(content.len()),
        ..Weight::default()
    };
    let mut spent = walk.content(&content, resources, false, start)?;
    for stamp in &stamps {
        spent = walk
            .form(stamp, resources, false, start.and(spent))?
            .and(spent);
    }
    Ok(Weighed {
        content,
        fonts,
        kept,
    })
}

fn content(page: &Page<'_>, room: Room<'_>) -> Result<Vec<u8>> {
    let damaged = || invalid("the content of the page cannot be decoded");
    let part = |stream: &Stream<'_>, most| {
        let part = unpack(stream.dict(), &stream.raw_data(), Room { most, ..room })?;
        whole(part).ok_or_else(damaged)
    };
    match page.raw().get::<Object<'_>>(CONTENTS) {
        None if page.raw().contains_key(CONTENTS) => Err(damaged()),
        None | Some(Object::Null(_)) => Ok(Vec::new()),
        Some(Object::Stream(stream)) => part(&stream, room.most),
        Some(Object::Array(parts)) => {
            let mut content = Vec::new();
            for one in parts.raw_iter() {
                let one = resolved(page.xref(), one).and_then(Object::into_stream);
                let one = one.ok_or_else(damaged)?;
                content.extend(part(&one, room.most - content.len())?);
                // An operator never goes on in the next part.
                within(content.len() < room.most)?;
                content.push(b' ');
            }
            Ok(content)
        }
        Some(_) => Err(damaged()),
    }
}

fn whole(unpacked: Unpacked) -> Option<Vec<u8>> {
    unpacked.is_whole.then_some(unpacked.data)
}

/// What the annotations of a page draw, without those that are hidden.
fn stamps<'a>(page: &Page<'a>) -> Result<Vec<Stream<'a>>> {
    const HIDDEN: u32 = 1 << 1 | 1 << 5;
    let mut stamps = Vec::new();
    let notes = page.raw().get::<Array<'a>>(ANNOTS);
    for note in notes.iter().flat_map(Array::raw_iter) {
        let note = resolved(page.xref(), note).and_then(Object::into_dict);
        let Some(note) = note.filter(|note| note.get::<u32>(F).unwrap_or(0) & HIDDEN == 0) else {
            continue;
        };
        let Some(looks) = note.get::<Dict<'a>>(AP) else {
            continue;
        };
        match looks.get::<Object<'a>>(N) {
            Some(Object::Stream(stamp)) => stamps.push(stamp),
            Some(Object::Dict(states)) => {
                let state = note.get::<Name<'_>>(AS);
                let state = state.and_then(|state| states.get::<Stream<'a>>(state));
                stamps.extend(state.or_else(|| states.get::<Stream<'a>>(b"Off")));
            }
            None if looks.contains_key(N) => return Err(damaged_form()),
            _ => {}
        }
    }
    Ok(stamps)
}

fn damaged_form() -> crate::model::Error {
    invalid("a form on the page is damaged or cyclic")
}

/// What drawing something takes.
#[derive(Clone, Copy, Default)]
struct Weight {
    /// The bytes of the content that is gone through, each time that it is.
    bytes: usize,
    /// The most that it takes beside that at any time.
    most_held: usize,
    tokens: usize,
    /// How many forms are inside of each other in it.
    height: usize,
}

impl Weight {
    /// What both take, one after the other.
    fn and(self, other: Self) -> Self {
        Self {
            bytes: self.bytes.saturating_add(other.bytes),
            most_held: self.most_held.max(other.most_held),
            tokens: self.tokens.saturating_add(other.tokens),
            height: self.height.max(other.height),
        }
    }
}

/// A form in the state in which it is drawn, which is all that what it takes depends on.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Drawn {
    form: Place,
    /// Those of what draws it when it has none.
    resources: Place,
    /// Whether its text starts out to cut out shapes.
    clips: bool,
}

/// Where something is in memory, and how long it is there.
type Place = (*const u8, usize);

fn place(bytes: &[u8]) -> Place {
    (bytes.as_ptr(), bytes.len())
}

/// Goes through what a page draws, and what the forms in it do.
struct Walk<'a, 'c> {
    room: Room<'c>,
    tokens: usize,
    reach: Reach<'a, 'c>,
    /// What was gone through already.
    forms: HashMap<Drawn, Weight>,
    /// What is being drawn now.
    open: Vec<Drawn>,
}

/// What the library holds on to while it draws.
#[derive(Clone, Copy, Default)]
struct Held {
    path: usize,
    /// The shapes that text cuts out, and the pattern of dashed lines. Each saved state has both.
    outlines: usize,
    dashes: usize,
    states: usize,
}

impl Held {
    fn bytes(&self) -> usize {
        let own = self.outlines.saturating_add(self.dashes);
        self.path.saturating_add(self.states).saturating_add(own)
    }
}

impl<'a> Walk<'a, '_> {
    /// Go through `content`, when `before` was spent on the page so far.
    fn content(
        &mut self,
        content: &[u8],
        resources: &Resources<'a>,
        clips: bool,
        before: Weight,
    ) -> Result<Weight> {
        let mut clips = clips;
        let mut spent = Weight::default();
        let mut held = Held::default();
        let mut states = Vec::new();
        let mut ops = TypedIter::new(content);
        while let Some(op) = ops.next() {
            check_cancel(self.room.cancel)?;
            let mut shown = 0;
            if looks_up(&op) {
                spent.bytes = spent.bytes.saturating_add(PER_LOOKUP);
            }
            match op {
                Op::SaveState(_) => {
                    states.push((clips, held));
                    let state = PER_STATE + held.outlines + held.dashes;
                    held.states = held.states.saturating_add(state);
                }
                Op::RestoreState(_) => {
                    if let Some((had_clips, had)) = states.pop() {
                        let path = held.path;
                        (clips, held) = (had_clips, Held { path, ..had });
                    }
                }
                Op::MoveTo(_)
                | Op::LineTo(_)
                | Op::CubicTo(_)
                | Op::CubicStartTo(_)
                | Op::CubicEndTo(_)
                | Op::ClosePath(_) => held.path = held.path.saturating_add(PER_STEP),
                Op::RectPath(_) => held.path = held.path.saturating_add(5 * PER_STEP),
                Op::FillPathEvenOdd(_)
                | Op::FillPathNonZero(_)
                | Op::FillPathNonZeroCompatibility(_)
                | Op::FillAndStrokeEvenOdd(_)
                | Op::FillAndStrokeNonZero(_)
                | Op::CloseAndStrokePath(_)
                | Op::CloseFillAndStrokeEvenOdd(_)
                | Op::CloseFillAndStrokeNonZero(_)
                | Op::StrokePath(_)
                | Op::EndPath(_) => held.path = 0,
                Op::DashPattern(dashes) => held.dashes = dashes.0.data().len().saturating_mul(4),
                Op::TextRenderingMode(mode) => clips = (4..=7).contains(&mode.0.as_i64()),
                Op::EndText(_) => held.outlines = 0,
                Op::ShowText(text) => shown = text.0.len(),
                Op::NextLineAndShowText(text) => shown = text.0.len(),
                Op::ShowTextWithParameters(text) => shown = text.2.len(),
                Op::ShowTexts(texts) => {
                    let texts = texts.0.iter::<Object<'_>>();
                    let lengths = texts.map(|text| text.into_string().map_or(0, |text| text.len()));
                    shown = lengths.sum();
                }
                Op::Shading(name) => {
                    let shading = resources.get_shading(name.0);
                    spent.bytes = spent.bytes.saturating_add(self.shading(shading)?);
                }
                Op::StrokeColorNamed(color) => {
                    let pattern = color.1.and_then(|name| resources.get_pattern(name));
                    spent.bytes = spent.bytes.saturating_add(self.shading(pattern)?);
                }
                Op::NonStrokeColorNamed(color) => {
                    let pattern = color.1.and_then(|name| resources.get_pattern(name));
                    spent.bytes = spent.bytes.saturating_add(self.shading(pattern)?);
                }
                Op::SetGraphicsState(state) => {
                    let mask = self.state(state.0, resources, before.and(spent), &held)?;
                    spent.bytes = spent.bytes.saturating_add(mask);
                }
                Op::XObject(name) => {
                    let mut before = before.and(spent);
                    before.bytes = before.bytes.saturating_add(held.bytes());
                    if let Some(form) = self.object(name.0, resources, clips, before)? {
                        let most_held = form.most_held.saturating_add(held.bytes());
                        spent = spent.and(Weight { most_held, ..form });
                    }
                }
                _ => {}
            }
            if shown > 0 {
                let each = if clips { OUTLINED } else { 1 };
                spent.tokens = spent.tokens.saturating_add(shown.saturating_mul(each));
                if clips {
                    let outlines = shown.saturating_mul(PER_OUTLINE);
                    held.outlines = held.outlines.saturating_add(outlines);
                }
            }
            spent.most_held = spent.most_held.max(held.bytes());
            self.check(before.and(spent))?;
        }
        Ok(spent)
    }

    fn shading(&mut self, object: Option<Object<'a>>) -> Result<usize> {
        object.map_or(Ok(0), |object| self.reach.shading(object))
    }

    /// The bytes of the functions and of the form of a mask in a graphics state. All are unpacked
    /// each time that the state is set, also when nothing is drawn with it.
    fn state(
        &mut self,
        state: &Name<'_>,
        resources: &Resources<'a>,
        before: Weight,
        held: &Held,
    ) -> Result<usize> {
        let Some(state) = resources.get_ext_g_state(state) else {
            return Ok(0);
        };
        let functions = self.reach.state(&state)?;
        let mask = state.get::<Dict<'_>>(SMASK);
        let Some(form) = mask.and_then(|mask| mask.get::<Stream<'_>>(G)) else {
            return Ok(functions);
        };
        let most = self.left(before, held)?;
        let room = Room { most, ..self.room };
        let mask = measure(form.dict(), &form.raw_data(), room)?.bytes;
        Ok(functions.saturating_add(mask))
    }

    /// Go through what the resources have under a name to draw. None when that is no form.
    fn object(
        &mut self,
        name: &Name<'_>,
        resources: &Resources<'a>,
        clips: bool,
        before: Weight,
    ) -> Result<Option<Weight>> {
        match resources.get_x_object(name) {
            Some(form) if is_form(&form)? => self.form(&form, resources, clips, before).map(Some),
            None if resources.x_objects.contains_key(name) => Err(damaged_form()),
            _ => Ok(None),
        }
    }

    fn check(&self, spent: Weight) -> Result<()> {
        limit(
            spent.tokens <= self.tokens,
            "PDF text tokens exceed limits.pdf_tokens",
        )?;
        within(spent.bytes.saturating_add(spent.most_held) <= self.room.most)
    }

    /// How many bytes can still be spent.
    fn left(&self, spent: Weight, held: &Held) -> Result<usize> {
        let spent = spent.bytes.saturating_add(held.bytes());
        within(spent <= self.room.most)?;
        Ok(self.room.most - spent)
    }

    fn form(
        &mut self,
        form: &Stream<'a>,
        around: &Resources<'a>,
        clips: bool,
        before: Weight,
    ) -> Result<Weight> {
        let dict = form.dict();
        let own = dict.get::<Dict<'a>>(RESOURCES);
        let used = own
            .as_ref()
            .map_or_else(|| place(around.x_objects.data()), |own| place(own.data()));
        let drawn = Drawn {
            form: place(dict.data()),
            resources: used,
            clips,
        };
        let weight = match self.forms.get(&drawn) {
            Some(weight) => {
                // It can be drawn deeper inside of others now.
                if self.open.len() + weight.height > DEEPEST {
                    return Err(damaged_form());
                }
                *weight
            }
            None => {
                let is_boxed = dict.get::<[f32; 4]>(BBOX).is_some();
                let is_cyclic = self.open.contains(&drawn) || self.open.len() >= DEEPEST;
                if !is_boxed || is_cyclic {
                    return Err(damaged_form());
                }
                let most = self.left(before, &Held::default())?;
                let room = Room { most, ..self.room };
                let content =
                    whole(unpack(dict, &form.raw_data(), room)?).ok_or_else(damaged_form)?;
                let itself = Weight {
                    bytes: content.len().saturating_add(PER_STATE),
                    ..Weight::default()
                };
                let own = own.map(Resources::new);
                self.open.push(drawn);
                let inside = self.content(
                    &content,
                    own.as_ref().unwrap_or(around),
                    clips,
                    before.and(itself),
                )?;
                self.open.pop();
                let mut weight = itself.and(inside);
                weight.height += 1;
                self.forms.insert(drawn, weight);
                weight
            }
        };
        self.check(before.and(weight))?;
        Ok(weight)
    }
}

fn looks_up(op: &Op<'_, '_>) -> bool {
    matches!(
        op,
        Op::XObject(_)
            | Op::SetGraphicsState(_)
            | Op::Shading(_)
            | Op::TextFont(_)
            | Op::ColorSpaceStroke(_)
            | Op::ColorSpaceNonStroke(_)
            | Op::InlineImage(_)
            | Op::StrokeColorNamed(_)
            | Op::NonStrokeColorNamed(_)
    )
}

/// Whether `object` is a form, and not an image. The library draws nothing that does not say it.
fn is_form(object: &Stream<'_>) -> Result<bool> {
    let kind = object.dict().get::<Name<'_>>(SUBTYPE);
    Ok(&*kind.ok_or_else(damaged_form)? == FORM)
}
