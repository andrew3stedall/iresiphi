//! Unpack the content of a page, and check how much the library will take to draw the page before
//! it does. It has no limits of its own: a form can draw another one twice, and that one the next,
//! and a font can unpack to any size. What is damaged it leaves out and says nothing, so that is
//! said here too.
use super::super::super::budgets::limit;
use super::super::super::check_cancel;
use super::invalid;
use super::unpacked::{Room, Unpacked, measure, unpack, within};
use crate::model::Result;
use hayro_syntax::content::TypedIter;
use hayro_syntax::content::ops::TypedInstruction as Op;
use hayro_syntax::object::dict::keys::{
    ANNOTS, AP, AS, BBOX, COLORSPACE, CONTENTS, F, FORM, FUNCTION_TYPE, FUNCTIONS, G, IMAGE, N,
    RESOURCES, SMASK, SUBTYPE, XOBJECT,
};
use hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, ObjRef, Object, ObjectIdentifier, Stream, dict_or_stream,
};
use hayro_syntax::page::{Page, Resources};
use hayro_syntax::xref::XRef;
use std::collections::{HashMap, HashSet};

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
/// Forms that are inside of each other, and functions. The library draws none that are deeper.
const DEEPEST: usize = 32;
/// The parts that a function can have in all, with those of its parts.
const PARTS: usize = 10_000;

/// The sizes of the streams that a thread has measured, which many pages can share.
pub(super) type Sizes = HashMap<ObjectIdentifier, usize>;

/// A page that can be drawn within the limits.
pub(super) struct Weighed<'a> {
    pub(super) content: Vec<u8>,
    /// All fonts that it can show, and maybe others.
    pub(super) fonts: Vec<Dict<'a>>,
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
    let mut reach = Reach {
        xref: page.xref(),
        room,
        bytes: content.len(),
        seen: HashSet::new(),
        left: Vec::new(),
        sizes,
        parts: HashMap::new(),
        fonts: Vec::new(),
    };
    reach.resources(resources);
    for stamp in &stamps {
        reach.left.push((Object::Dict(stamp.dict().clone()), false));
    }
    reach.all()?;
    let mut walk = Walk {
        room,
        tokens,
        forms: HashMap::new(),
        open: Vec::new(),
    };
    let start = Weight {
        bytes: reach.bytes,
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
        fonts: reach.fonts,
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

fn resolved<'a>(xref: &'a XRef, object: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
    match object {
        MaybeRef::Ref(id) => xref.get(id.into()),
        MaybeRef::NotRef(object) => Some(object),
    }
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

/// Goes through all that a page can use, however it is reached, and adds up what it unpacks to.
/// The library keeps most of that for as long as it draws, and the fonts for some pages more.
struct Reach<'a, 'c> {
    xref: &'a XRef,
    room: Room<'c>,
    bytes: usize,
    /// What was gone through, and whether that was as something to draw.
    seen: HashSet<(ObjRef, bool)>,
    /// What is still to be gone through. Something to draw is a form or an image, which are not
    /// unpacked here: an image never is, and a form counts when it is drawn.
    left: Vec<(Object<'a>, bool)>,
    sizes: &'c mut Sizes,
    parts: HashMap<(ObjRef, usize), usize>,
    fonts: Vec<Dict<'a>>,
}

impl<'a> Reach<'a, '_> {
    fn resources(&mut self, resources: &Resources<'a>) {
        let Resources {
            ext_g_states,
            fonts,
            color_spaces,
            x_objects,
            patterns,
            shadings,
            ..
        } = resources;
        for dict in [ext_g_states, fonts, color_spaces, patterns, shadings] {
            self.values(dict, false);
        }
        self.values(x_objects, true);
    }

    fn values(&mut self, dict: &Dict<'a>, is_drawn: bool) {
        for (_, value) in dict.entries() {
            self.add(value, is_drawn);
        }
    }

    fn add(&mut self, value: MaybeRef<Object<'a>>, is_drawn: bool) {
        if let MaybeRef::Ref(id) = &value
            && !self.seen.insert((*id, is_drawn))
        {
            return;
        }
        if let Some(object) = resolved(self.xref, value) {
            self.left.push((object, is_drawn));
        }
    }

    fn all(&mut self) -> Result<()> {
        while let Some((object, is_drawn)) = self.left.pop() {
            check_cancel(self.room.cancel)?;
            match object {
                Object::Dict(dict) => self.dict(&dict)?,
                Object::Array(array) => {
                    for value in array.raw_iter() {
                        self.add(value, false);
                    }
                }
                Object::Stream(stream) => {
                    let dict = stream.dict();
                    let kind = dict.get::<Name<'_>>(SUBTYPE);
                    if is_drawn && kind.as_deref() == Some(IMAGE) {
                        // The library looks at its colors when it is drawn.
                        if let Some(colors) = dict.get_raw::<Object<'a>>(COLORSPACE) {
                            self.add(colors, false);
                        }
                        continue;
                    }
                    if !is_drawn {
                        self.stream(&stream)?;
                    }
                    self.dict(dict)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn stream(&mut self, stream: &Stream<'a>) -> Result<()> {
        let id = stream.obj_id();
        let bytes = match self.sizes.get(&id) {
            Some(bytes) => *bytes,
            None => {
                // What is damaged is left out by the library, up to where the damage is.
                let bytes = measure(stream.dict(), &stream.raw_data(), self.room)?.bytes;
                self.sizes.insert(id, bytes);
                bytes
            }
        };
        self.bytes = self.bytes.saturating_add(bytes);
        within(self.bytes <= self.room.most)
    }

    fn dict(&mut self, dict: &Dict<'a>) -> Result<()> {
        if is_font(dict) {
            self.fonts.push(dict.clone());
        }
        if dict.get::<u8>(FUNCTION_TYPE) == Some(3) {
            within(self.parts_of(dict, 0) <= PARTS)?;
        }
        for (key, value) in dict.entries() {
            match &*key {
                // These lead to other pages, or to what is not drawn.
                b"Parent" | b"P" | b"Metadata" | b"Properties" | b"OC" | b"AF" | b"PieceInfo" => {}
                XOBJECT => {
                    if let MaybeRef::Ref(id) = &value
                        && !self.seen.insert((*id, true))
                    {
                        continue;
                    }
                    if let Some(Object::Dict(objects)) = resolved(self.xref, value) {
                        self.values(&objects, true);
                    }
                }
                _ => self.add(value, false),
            }
        }
        Ok(())
    }

    /// How many functions the library makes of one that is put together from others. It makes one
    /// that several have again for each.
    fn parts_of(&mut self, function: &Dict<'a>, depth: usize) -> usize {
        let parts = function.get::<Array<'a>>(FUNCTIONS);
        let is_joined = function.get::<u8>(FUNCTION_TYPE) == Some(3);
        let Some(parts) = parts.filter(|_| is_joined && depth < DEEPEST) else {
            return 1;
        };
        let mut sum = 1usize;
        for part in parts.raw_iter() {
            let known = match &part {
                MaybeRef::Ref(id) => Some((*id, depth)),
                MaybeRef::NotRef(_) => None,
            };
            let count = known.and_then(|known| self.parts.get(&known).copied());
            let count = count.unwrap_or_else(|| {
                let part = resolved(self.xref, part);
                let part = part.as_ref().and_then(dict_or_stream);
                part.map_or(1, |(dict, _)| self.parts_of(dict, depth + 1))
            });
            if let Some(known) = known {
                self.parts.insert(known, count);
            }
            sum = sum.saturating_add(count);
        }
        sum
    }
}

fn is_font(dict: &Dict<'_>) -> bool {
    let is_named = |key: &[u8], name: &[u8]| dict.get::<Name<'_>>(key).as_deref() == Some(name);
    // The part of a composite font is read with that font.
    is_named(b"Type", b"Font") && !dict.contains_key(b"CIDSystemInfo")
}

/// What drawing something takes.
#[derive(Clone, Copy, Default)]
struct Weight {
    /// The bytes of the content that is gone through, each time that it is.
    bytes: usize,
    /// The most that it takes beside that at any time.
    most_held: usize,
    tokens: usize,
}

impl Weight {
    /// What both take, one after the other.
    fn and(self, other: Self) -> Self {
        Self {
            bytes: self.bytes.saturating_add(other.bytes),
            most_held: self.most_held.max(other.most_held),
            tokens: self.tokens.saturating_add(other.tokens),
        }
    }
}

/// A form with the resources it uses, which are those of what draws it when it has none, and
/// whether its text starts out to cut out shapes.
type Drawn = (Place, Place, bool);

/// Where something is in memory, and how long it is there.
type Place = (*const u8, usize);

fn place(bytes: &[u8]) -> Place {
    (bytes.as_ptr(), bytes.len())
}

/// Goes through what a page draws, and what the forms in it do.
struct Walk<'c> {
    room: Room<'c>,
    tokens: usize,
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

impl Walk<'_> {
    /// Go through `content`, when `before` was spent on the page so far.
    fn content(
        &mut self,
        content: &[u8],
        resources: &Resources<'_>,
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
            if matches!(
                op,
                Op::XObject(_)
                    | Op::SetGraphicsState(_)
                    | Op::Shading(_)
                    | Op::TextFont(_)
                    | Op::InlineImage(_)
                    | Op::StrokeColorNamed(_)
                    | Op::NonStrokeColorNamed(_)
            ) {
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
                Op::SetGraphicsState(state) => {
                    // The form of a mask is unpacked each time, also when nothing is drawn with it.
                    let state = resources.get_ext_g_state(state.0);
                    let mask = state.and_then(|state| state.get::<Dict<'_>>(SMASK));
                    if let Some(form) = mask.and_then(|mask| mask.get::<Stream<'_>>(G)) {
                        let left = self.left(before.and(spent), &held)?;
                        let room = Room {
                            most: left,
                            ..self.room
                        };
                        let form = measure(form.dict(), &form.raw_data(), room)?;
                        spent.bytes = spent.bytes.saturating_add(form.bytes);
                    }
                }
                Op::XObject(name) => {
                    let object = resources.get_x_object(name.0);
                    if object.is_none() && resources.x_objects.contains_key(name.0) {
                        return Err(damaged_form());
                    }
                    if let Some(form) = object
                        && is_form(&form)?
                    {
                        let mut before = before.and(spent);
                        before.bytes = before.bytes.saturating_add(held.bytes());
                        let form = self.form(&form, resources, clips, before)?;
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
        form: &Stream<'_>,
        around: &Resources<'_>,
        clips: bool,
        before: Weight,
    ) -> Result<Weight> {
        let dict = form.dict();
        let own = dict.get::<Dict<'_>>(RESOURCES);
        let used = own
            .as_ref()
            .map_or_else(|| place(around.x_objects.data()), |own| place(own.data()));
        let drawn = (place(dict.data()), used, clips);
        let weight = match self.forms.get(&drawn) {
            Some(weight) => *weight,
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
                let weight = itself.and(inside);
                self.forms.insert(drawn, weight);
                weight
            }
        };
        self.check(before.and(weight))?;
        Ok(weight)
    }
}

/// Whether `object` is a form, and not an image. The library draws nothing that does not say it.
fn is_form(object: &Stream<'_>) -> Result<bool> {
    let kind = object.dict().get::<Name<'_>>(SUBTYPE);
    Ok(&*kind.ok_or_else(damaged_form)? == FORM)
}
