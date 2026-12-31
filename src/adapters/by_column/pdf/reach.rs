//! What a page can use of its document: fonts, colors, patterns and the functions in those. Adds up
//! what the library takes for them, which can be far more than they unpack to. It keeps most of it
//! for as long as it draws, and the fonts for some pages more. What several of these have in common
//! it often unpacks again for each, so that counts each time here too.
use super::super::super::check_cancel;
use super::unpacked::{Room, measure, within};
use crate::model::Result;
use hayro_interpret::CacheKey;
use hayro_syntax::object::dict::keys::{
    BITS_PER_COMPONENT, BITS_PER_COORDINATE, BITS_PER_FLAG, BITS_PER_SAMPLE, COLORSPACE, DECODE,
    ENCODING, FONT_FILE, FONT_FILE2, FONT_FILE3, FORM, FUNCTION, FUNCTION_TYPE, FUNCTIONS,
    ICC_BASED, RESOURCES, SHADING, SHADING_TYPE, SMASK, SUBTYPE, TO_UNICODE, TR, TR2, USE_CMAP,
};
use hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, ObjRef, Object, ObjectIdentifier, Stream, dict_or_stream,
};
use hayro_syntax::page::Resources;
use hayro_syntax::xref::XRef;
use std::collections::{HashMap, HashSet};

/// About the bytes of an object that has others in it.
const PER_OBJECT: usize = 64;
/// And of a function, which the library makes again for each other one that has it.
const PER_FUNCTION: usize = 1024;
/// How many functions can be inside of each other. The library makes none that are deeper.
const DEEPEST: usize = 32;
/// How many bytes a table of codes takes for each that it unpacks to, and a function that is a
/// program. Both have very short entries.
const PER_CODE: usize = 12;
const PER_STEP: usize = 32;
/// How often a table of codes is read that names itself as the one it goes on from.
const LONGEST_CHAIN: usize = 16;
/// About the bytes for one more point of a mesh, and for each color that it has.
const PER_POINT: usize = 512;
const PER_COLOR: usize = 48;

/// The sizes of the streams that a thread has measured, which many pages can share.
pub(super) type Sizes = HashMap<ObjectIdentifier, usize>;

/// Goes through all that a page can use, however it is reached.
pub(super) struct Reach<'a, 'c> {
    xref: &'a XRef,
    room: Room<'c>,
    sizes: &'c mut Sizes,
    pub(super) bytes: usize,
    pub(super) fonts: Vec<Dict<'a>>,
    /// The fonts and other things that are to be gone through, each by itself.
    left: Vec<Object<'a>>,
    /// What was one of those, by what is in it: the library finds the same again in this way too.
    seen: HashSet<u128>,
    seen_refs: HashSet<ObjRef>,
    /// The same for resources, and for what is drawn. A damaged file can use one object for all.
    resources_left: Vec<Dict<'a>>,
    resources_seen: HashSet<u128>,
    drawn_seen: HashSet<ObjRef>,
    /// The streams that the library unpacks once for all that have them.
    shared: HashSet<ObjectIdentifier>,
    /// What a function takes, as deep inside of others as it is.
    functions: HashMap<(ObjRef, usize), usize>,
    /// What it takes to use a shading or a state once more.
    shadings: HashMap<u128, usize>,
    states: HashMap<u128, usize>,
}

impl<'a, 'c> Reach<'a, 'c> {
    pub(super) fn new(xref: &'a XRef, room: Room<'c>, sizes: &'c mut Sizes) -> Self {
        Self {
            xref,
            room,
            sizes,
            bytes: 0,
            fonts: Vec::new(),
            left: Vec::new(),
            seen: HashSet::new(),
            seen_refs: HashSet::new(),
            resources_left: Vec::new(),
            resources_seen: HashSet::new(),
            drawn_seen: HashSet::new(),
            shared: HashSet::new(),
            functions: HashMap::new(),
            shadings: HashMap::new(),
            states: HashMap::new(),
        }
    }

    pub(super) fn resources(&mut self, resources: &Resources<'a>) -> Result<()> {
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
            for (_, value) in dict.entries() {
                self.add(value);
            }
        }
        for (_, value) in x_objects.entries() {
            let is_new = match &value {
                MaybeRef::Ref(id) => self.drawn_seen.insert(*id),
                MaybeRef::NotRef(_) => true,
            };
            let drawn = is_new.then(|| resolved(self.xref, value)).flatten();
            if let Some(Object::Stream(drawn)) = drawn {
                self.drawn(&drawn)?;
            }
        }
        Ok(())
    }

    /// Add what a form or an image uses. Neither is unpacked here: an image never is, and a form
    /// counts when it is drawn.
    pub(super) fn drawn(&mut self, stream: &Stream<'a>) -> Result<()> {
        let dict = stream.dict();
        self.spend(PER_OBJECT)?;
        if dict.get::<Name<'_>>(SUBTYPE).as_deref() == Some(FORM) {
            if let Some(own) = dict.get_raw::<Object<'a>>(RESOURCES) {
                self.add_resources(own);
            }
        } else if let Some(colors) = dict.get_raw::<Object<'a>>(COLORSPACE) {
            // The library looks at its colors when it is drawn.
            self.add(colors);
        }
        Ok(())
    }

    /// Go through all that was added, and all that is found on the way.
    pub(super) fn all(&mut self) -> Result<()> {
        loop {
            check_cancel(self.room.cancel)?;
            if let Some(dict) = self.resources_left.pop() {
                self.spend(PER_OBJECT)?;
                self.resources(&Resources::new(dict))?;
            } else if let Some(object) = self.left.pop() {
                let bytes = self.takes(object)?;
                self.spend(bytes)?;
            } else {
                return Ok(());
            }
        }
    }

    /// What it takes to fill with the shading `object` once more, which the library reads again.
    pub(super) fn shading(&mut self, object: Object<'a>) -> Result<usize> {
        let object = match &object {
            Object::Dict(pattern) => match pattern.get::<Object<'a>>(SHADING) {
                Some(shading) => shading,
                None => object,
            },
            // A pattern that is drawn like a page is only unpacked when it is needed.
            Object::Stream(stream) if !stream.dict().contains_key(SHADING_TYPE) => return Ok(0),
            _ => object,
        };
        let key = object.cache_key();
        if let Some(bytes) = self.shadings.get(&key) {
            return Ok(*bytes);
        }
        let bytes = self.takes(object)?;
        self.shadings.insert(key, bytes);
        Ok(bytes)
    }

    /// What it takes to set a graphics state once more, without the form of its mask. The library
    /// reads its functions again.
    pub(super) fn state(&mut self, state: &Dict<'a>) -> Result<usize> {
        let key = state.cache_key();
        if let Some(bytes) = self.states.get(&key) {
            return Ok(*bytes);
        }
        let mask = state.get::<Dict<'a>>(SMASK);
        let named = [
            state.get_raw::<Object<'a>>(TR),
            state.get_raw(TR2),
            mask.and_then(|mask| mask.get_raw(TR)),
        ];
        let mut bytes = 0usize;
        for named in named.into_iter().flatten() {
            // Each of the first two is looked at for both, and one can have four functions.
            let functions = match resolved(self.xref, named) {
                Some(Object::Array(four)) => four.raw_iter().take(4).collect(),
                Some(one) => vec![MaybeRef::NotRef(one)],
                None => Vec::new(),
            };
            for function in functions {
                bytes = bytes.saturating_add(self.function(function, 0)?.saturating_mul(2));
            }
        }
        self.states.insert(key, bytes);
        Ok(bytes)
    }

    fn spend(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        within(self.bytes <= self.room.most)
    }

    fn add(&mut self, value: MaybeRef<Object<'a>>) {
        if let MaybeRef::Ref(id) = &value
            && !self.seen_refs.insert(*id)
        {
            return;
        }
        if let Some(object) = resolved(self.xref, value)
            && self.seen.insert(object.cache_key())
        {
            self.left.push(object);
        }
    }

    fn add_resources(&mut self, value: MaybeRef<Object<'a>>) {
        if let Some(Object::Dict(dict)) = resolved(self.xref, value)
            && self.resources_seen.insert(dict.cache_key())
        {
            self.resources_left.push(dict);
        }
    }

    /// What the library takes for a font, a color space or something like it, with all that is in
    /// it. What it has in common with others is added to the page instead.
    fn takes(&mut self, object: Object<'a>) -> Result<usize> {
        let mut bytes = 0usize;
        let mut seen = HashSet::new();
        // With how much a stream takes for each byte.
        let mut left = vec![(object, 1)];
        let mut is_first = true;
        while let Some((object, scale)) = left.pop() {
            check_cancel(self.room.cancel)?;
            let is_first = std::mem::take(&mut is_first);
            bytes = bytes.saturating_add(PER_OBJECT);
            let mut next = Vec::new();
            match &object {
                Object::Array(array) => {
                    let mut values: Vec<_> = array.raw_iter().collect();
                    if let Some(MaybeRef::NotRef(Object::Name(name))) = values.first()
                        && &**name == ICC_BASED
                        && values.len() > 1
                    {
                        self.shared(values.remove(1))?;
                    }
                    next.extend(values.into_iter().map(|value| (value, 1)));
                }
                object => {
                    let Some((dict, stream)) = dict_or_stream(object) else {
                        continue;
                    };
                    if !is_first && is_font(dict) {
                        self.add(MaybeRef::NotRef(object.clone()));
                        continue;
                    }
                    if is_first && is_font(dict) {
                        self.fonts.push(dict.clone());
                    }
                    if let Some(stream) = stream {
                        let own = self.stream(stream)?;
                        let own = own.saturating_add(mesh(dict, own)).saturating_mul(scale);
                        let times = if dict.contains_key(USE_CMAP) {
                            LONGEST_CHAIN
                        } else {
                            1
                        };
                        let own = own.saturating_mul(times);
                        bytes = bytes.saturating_add(own);
                    }
                    for (key, value) in dict.entries() {
                        match &*key {
                            // These lead to other pages, or to what is not drawn.
                            b"Parent" | b"P" | b"Metadata" | b"Properties" | b"OC" | b"AF"
                            | b"PieceInfo" => {}
                            RESOURCES => self.add_resources(value),
                            FONT_FILE | FONT_FILE2 | FONT_FILE3 => self.shared(value)?,
                            TO_UNICODE | ENCODING | USE_CMAP => {
                                next.push((value, PER_CODE));
                            }
                            _ => next.push((value, 1)),
                        }
                    }
                }
            }
            for (value, scale) in next {
                // A function counts each time, and all others once.
                if self.is_function(&value) {
                    bytes = bytes.saturating_add(self.function(value, 0)?);
                    continue;
                }
                if let MaybeRef::Ref(id) = &value
                    && !seen.insert(*id)
                {
                    continue;
                }
                if let Some(object) = resolved(self.xref, value)
                    && matches!(
                        object,
                        Object::Array(_) | Object::Dict(_) | Object::Stream(_)
                    )
                {
                    left.push((object, scale));
                }
            }
            within(bytes <= self.room.most)?;
        }
        Ok(bytes)
    }

    fn shared(&mut self, value: MaybeRef<Object<'a>>) -> Result<()> {
        if let Some(Object::Stream(stream)) = resolved(self.xref, value)
            && self.shared.insert(stream.obj_id())
        {
            let bytes = self.stream(&stream)?;
            self.spend(bytes.saturating_add(PER_OBJECT))?;
        }
        Ok(())
    }

    /// How many bytes `stream` unpacks to. What is damaged is left out by the library, up to where
    /// the damage is.
    fn stream(&mut self, stream: &Stream<'a>) -> Result<usize> {
        let id = stream.obj_id();
        if let Some(bytes) = self.sizes.get(&id) {
            return Ok(*bytes);
        }
        let bytes = measure(stream.dict(), &stream.raw_data(), self.room)?.bytes;
        self.sizes.insert(id, bytes);
        Ok(bytes)
    }

    fn is_function(&self, value: &MaybeRef<Object<'a>>) -> bool {
        let is_one = |object: &Object<'a>| {
            dict_or_stream(object).is_some_and(|(dict, _)| dict.contains_key(FUNCTION_TYPE))
        };
        match value {
            MaybeRef::Ref(id) => {
                self.functions.contains_key(&(*id, 0))
                    || self
                        .xref
                        .get::<Object<'a>>((*id).into())
                        .is_some_and(|object| is_one(&object))
            }
            MaybeRef::NotRef(object) => is_one(object),
        }
    }

    /// What a function takes, with all that it is put together from. One that several have is made
    /// again for each.
    fn function(&mut self, value: MaybeRef<Object<'a>>, depth: usize) -> Result<usize> {
        let known = match &value {
            MaybeRef::Ref(id) => Some((*id, depth)),
            MaybeRef::NotRef(_) => None,
        };
        if let Some(bytes) = known.and_then(|known| self.functions.get(&known)) {
            return Ok(*bytes);
        }
        check_cancel(self.room.cancel)?;
        let mut bytes = PER_FUNCTION;
        let object = resolved(self.xref, value).filter(|_| depth < DEEPEST);
        if let Some((dict, stream)) = object.as_ref().and_then(dict_or_stream) {
            let kind = dict.get::<u8>(FUNCTION_TYPE);
            if let Some(stream) = stream {
                let own = self.stream(stream)?;
                let more = match kind {
                    // Each sample takes four bytes, also when it has one bit.
                    Some(0) => own.saturating_mul(32) / samples_bits(dict),
                    Some(4) => own.saturating_mul(PER_STEP),
                    _ => 0,
                };
                bytes = bytes.saturating_add(own).saturating_add(more);
            }
            if kind == Some(3)
                && let Some(parts) = dict.get::<Array<'a>>(FUNCTIONS)
            {
                for part in parts.raw_iter() {
                    bytes = bytes.saturating_add(self.function(part, depth + 1)?);
                }
            }
        }
        if let Some(known) = known {
            self.functions.insert(known, bytes);
        }
        Ok(bytes)
    }
}

pub(super) fn resolved<'a>(xref: &'a XRef, object: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
    match object {
        MaybeRef::Ref(id) => xref.get(id.into()),
        MaybeRef::NotRef(object) => Some(object),
    }
}

fn samples_bits(function: &Dict<'_>) -> usize {
    usize::from(function.get::<u8>(BITS_PER_SAMPLE).unwrap_or(1).max(1))
}

/// What the library takes beside the `bytes` of a mesh for its points. Each is in several
/// triangles, and can be packed in one byte.
fn mesh(shading: &Dict<'_>, bytes: usize) -> usize {
    let kind = shading.get::<u8>(SHADING_TYPE).unwrap_or(0);
    if !(4..=7).contains(&kind) {
        return 0;
    }
    let bits = |key: &[u8]| usize::from(shading.get::<u8>(key).unwrap_or(0));
    let decode = shading.get::<Array<'_>>(DECODE);
    let decode = decode.map_or(0, |decode| decode.raw_iter().count());
    let colors = match shading.contains_key(FUNCTION) {
        true => 1,
        false => decode.saturating_sub(4) / 2,
    };
    // A patch has at least so many points and colors of its own, and is as large as one point.
    let (points, corners) = if kind >= 6 { (8, 2) } else { (1, 1) };
    let each = bits(BITS_PER_FLAG)
        + 2 * points * bits(BITS_PER_COORDINATE)
        + corners * colors * bits(BITS_PER_COMPONENT);
    let count = bytes.saturating_mul(8) / each.max(8);
    count.saturating_mul(PER_POINT.saturating_add(colors.saturating_mul(PER_COLOR)))
}

fn is_font(dict: &Dict<'_>) -> bool {
    let is_named = |key: &[u8], name: &[u8]| dict.get::<Name<'_>>(key).as_deref() == Some(name);
    // The part of a composite font is read with that font.
    is_named(b"Type", b"Font") && !dict.contains_key(b"CIDSystemInfo")
}
