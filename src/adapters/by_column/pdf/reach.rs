//! What a page can use of its document: fonts, colors, patterns and the functions in those. Adds up
//! what the library takes for them, which can be far more than they unpack to. It keeps most of it
//! for as long as it draws, and the fonts for some pages more. What several of these have in common
//! it often unpacks again for each, so that counts each time here too.
use super::super::super::check_cancel;
use super::unpacked::{Room, measure, unpack, within};
use crate::model::Result;
use hayro_interpret::CacheKey;
use hayro_syntax::object::dict::keys::{
    BITS_PER_COMPONENT, BITS_PER_COORDINATE, BITS_PER_FLAG, BITS_PER_SAMPLE, COLORSPACE, DECODE,
    ENCODING, FONT_FILE, FONT_FILE2, FONT_FILE3, FORM, FUNCTION, FUNCTION_TYPE, FUNCTIONS,
    ICC_BASED, RESOURCES, SHADING_TYPE, SUBTYPE, TO_UNICODE, TR, TR2, USE_CMAP, W, W2, WIDTHS,
};
use hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, ObjRef, Object, ObjectIdentifier, Stream, dict_or_stream,
};
use hayro_syntax::page::Resources;
use hayro_syntax::xref::XRef;
use std::collections::{HashMap, HashSet};

/// About the bytes of an object that has others in it, and for each byte that it has in the file.
/// Those of a list can be very short, and most of a dictionary is names that are not kept.
const PER_OBJECT: usize = 64;
const PER_BYTE: usize = 2;
const PER_LISTED_BYTE: usize = 8;
/// How many bytes of an object the library can go over in the time in which one is unpacked.
const GONE_OVER: usize = 4;
/// About the bytes for each width in the list of a font, which can be a single digit. The
/// library keeps them once to draw text, and once more to say how tall it is.
const PER_WIDTH: usize = 56;
/// And of a function, which the library makes again for each other one that has it.
const PER_FUNCTION: usize = 1024;
/// How many functions can be inside of each other. The library makes none that are deeper.
const DEEPEST_FUNCTION: usize = 32;
/// How many bytes a function takes that is a program, for each that it unpacks to.
const PER_PROGRAM_BYTE: usize = 32;
/// And a table of codes, for each code or text in it.
const PER_CODE: usize = 56;
/// How often a table of codes is read that names itself as the one it goes on from.
const LONGEST_CHAIN: usize = 16;
/// About the bytes for one more point of a mesh that has a triangle for each, for one in rows,
/// which is in two, and for a patch.
const PER_POINT: usize = 216;
const PER_POINT_IN_ROWS: usize = 480;
const PER_PATCH: usize = 576;
/// And for each color that one of those has, when there are more than fit in it.
const PER_COLOR: usize = 48;
const COLORS: usize = 4;

/// What the streams that a thread has measured take, which many pages can share, and whether
/// that is as a table of codes.
pub(super) type Sizes = HashMap<(ObjectIdentifier, bool), usize>;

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
    no_functions: HashSet<ObjRef>,
    /// How many widths a list has that others name.
    widths: HashMap<ObjRef, usize>,
}

/// What something in the resources is used for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Usage {
    /// A font is found without going over what is in it.
    Font,
    /// A color space, a pattern or a shading, which the library reads once.
    Color,
    /// A form, or an image, whose colors are read each time.
    Drawn,
    /// A graphics state, of which all is read each time, with its functions and the form of its
    /// mask.
    State,
}

/// What something takes so far, and what is still to be gone through of it.
struct Taken<'a> {
    bytes: usize,
    /// Whether each is a table of codes.
    left: Vec<(Object<'a>, bool)>,
    seen: HashSet<ObjRef>,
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
            no_functions: HashSet::new(),
            widths: HashMap::new(),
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

    /// What it takes to use an object once more that the library knows. It goes over it again to
    /// see that, and over what it has right in it.
    pub(super) fn again(&mut self, object: &Object<'a>, usage: Usage) -> Result<usize> {
        let depth = match usage {
            Usage::Font => 0,
            Usage::Color | Usage::Drawn => 2,
            // With the resources of the form of its mask.
            Usage::State => 4,
        };
        let known = self.length(object, depth)? / GONE_OVER;
        let Some((dict, _)) = dict_or_stream(object) else {
            return Ok(known);
        };
        let read = match usage {
            Usage::Font | Usage::Color => 0,
            Usage::Drawn if dict.get::<Name<'_>>(SUBTYPE).as_deref() == Some(FORM) => 0,
            Usage::Drawn => {
                let colors = dict.get::<Object<'a>>(COLORSPACE);
                colors.map_or(Ok(0), |colors| self.takes(colors))?
            }
            Usage::State => {
                // Each of the two is looked at for both.
                let times = 1 + usize::from(dict.contains_key(TR) && dict.contains_key(TR2));
                self.takes(object.clone())?.saturating_mul(times)
            }
        };
        Ok(known.saturating_add(read))
    }

    /// How many bytes `object` has in the file, with those of the objects that it names, as deep
    /// as `depth`. A stream counts without its data.
    fn length(&self, object: &Object<'a>, depth: usize) -> Result<usize> {
        let mut length = own_length(object);
        self.add_named(object, depth, &mut length)?;
        Ok(length)
    }

    fn add_named(&self, object: &Object<'a>, depth: usize, length: &mut usize) -> Result<()> {
        let Some((dict, _)) = dict_or_stream(object).filter(|_| depth > 0) else {
            return Ok(());
        };
        check_cancel(self.room.cancel)?;
        for (_, value) in dict.entries().filter(|(key, _)| !leads_away(key)) {
            let is_direct = matches!(value, MaybeRef::NotRef(_));
            let Some(object) = resolved(self.xref, value) else {
                continue;
            };
            if !is_direct {
                // There can be very many of these too, and each has to be found.
                *length = length.saturating_add(PER_OBJECT + own_length(&object));
                within(*length <= self.room.most)?;
            }
            self.add_named(&object, depth - 1, length)?;
        }
        Ok(())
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
        let mut taken = Taken {
            bytes: in_file(&object),
            left: vec![(object, false)],
            seen: HashSet::new(),
        };
        let mut is_first = true;
        while let Some((object, is_codes)) = taken.left.pop() {
            check_cancel(self.room.cancel)?;
            let is_first = std::mem::take(&mut is_first);
            taken.bytes = taken.bytes.saturating_add(PER_OBJECT);
            if let Object::Array(array) = &object {
                let mut has_profile = false;
                for (at, value) in array.raw_iter().enumerate() {
                    if at == 1 && has_profile {
                        self.shared(value)?;
                        continue;
                    }
                    has_profile |= at == 0
                        && matches!(&value, MaybeRef::NotRef(Object::Name(name)) if &**name == ICC_BASED);
                    self.part(value, false, &mut taken)?;
                }
                continue;
            }
            let Some((dict, stream)) = dict_or_stream(&object) else {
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
                let own = match is_codes {
                    true => self.codes(stream)?,
                    false => self.stream(stream)?,
                };
                let own = own.saturating_add(mesh(dict, own));
                let times = match dict.contains_key(USE_CMAP) {
                    true => LONGEST_CHAIN,
                    false => 1,
                };
                taken.bytes = taken.bytes.saturating_add(own.saturating_mul(times));
            }
            for (key, value) in dict.entries() {
                match &*key {
                    key if leads_away(key) => {}
                    RESOURCES => self.add_resources(value),
                    FONT_FILE | FONT_FILE2 | FONT_FILE3 => self.shared(value)?,
                    W | W2 | WIDTHS => {
                        let widths = self.widths(value)?.saturating_mul(PER_WIDTH);
                        taken.bytes = taken.bytes.saturating_add(widths);
                    }
                    key => {
                        let is_codes = matches!(key, TO_UNICODE | ENCODING | USE_CMAP);
                        self.part(value, is_codes, &mut taken)?;
                    }
                }
            }
            within(taken.bytes <= self.room.most)?;
        }
        Ok(taken.bytes)
    }

    /// Add what is in something else: a function each time, and all others once.
    fn part(
        &mut self,
        value: MaybeRef<Object<'a>>,
        is_codes: bool,
        taken: &mut Taken<'a>,
    ) -> Result<()> {
        let mut more = 0;
        let is_named = matches!(value, MaybeRef::Ref(_));
        if self.is_function(&value) {
            more = self.function(value, 0)?;
        } else if let MaybeRef::Ref(id) = &value
            && !taken.seen.insert(*id)
        {
            return Ok(());
        } else if let Some(object) = resolved(self.xref, value)
            && matches!(
                object,
                Object::Array(_) | Object::Dict(_) | Object::Stream(_)
            )
        {
            if is_named {
                more = in_file(&object);
            }
            taken.left.push((object, is_codes));
        }
        // Those that are left take room here too.
        taken.bytes = taken.bytes.saturating_add(more);
        let left = taken.left.len().saturating_mul(PER_OBJECT);
        within(taken.bytes.saturating_add(left) <= self.room.most)
    }

    /// How many numbers there can be in the list of the widths of a font, and in those that it
    /// names, which are read each time.
    fn widths(&mut self, value: MaybeRef<Object<'a>>) -> Result<usize> {
        // Nothing but numbers can be so short, and each ends with something else.
        let ends = |list: &Array<'a>| {
            let ends = list.data().iter().filter(|byte| !byte.is_ascii_digit());
            ends.count()
        };
        let Some(Object::Array(list)) = resolved(self.xref, value) else {
            return Ok(0);
        };
        let mut count = ends(&list);
        within(count.saturating_mul(PER_WIDTH) <= self.room.most)?;
        for part in list.raw_iter() {
            let MaybeRef::Ref(id) = part else {
                continue;
            };
            let named = self.widths.entry(id).or_insert_with(|| {
                let named = self.xref.get::<Array<'a>>(id.into());
                named.as_ref().map_or(0, ends)
            });
            count = count.saturating_add(*named);
        }
        Ok(count)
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
        let id = (stream.obj_id(), false);
        if let Some(bytes) = self.sizes.get(&id) {
            return Ok(*bytes);
        }
        let bytes = measure(stream.dict(), &stream.raw_data(), self.room)?.bytes;
        self.sizes.insert(id, bytes);
        Ok(bytes)
    }

    /// The same for a table of codes, with what the library makes of it.
    fn codes(&mut self, stream: &Stream<'a>) -> Result<usize> {
        let id = (stream.obj_id(), true);
        if let Some(bytes) = self.sizes.get(&id) {
            return Ok(*bytes);
        }
        let data = unpack(stream.dict(), &stream.raw_data(), self.room)?.data;
        // Each code, and what it stands for, starts with one of these.
        let codes = data
            .iter()
            .filter(|byte| matches!(byte, b'<' | b'(' | b'['));
        let bytes = codes.count().saturating_mul(PER_CODE);
        let bytes = bytes.saturating_add(data.len());
        self.sizes.insert(id, bytes);
        Ok(bytes)
    }

    fn is_function(&mut self, value: &MaybeRef<Object<'a>>) -> bool {
        let is_one = |object: &Object<'a>| {
            dict_or_stream(object).is_some_and(|(dict, _)| dict.contains_key(FUNCTION_TYPE))
        };
        match value {
            MaybeRef::Ref(id) => {
                if self.no_functions.contains(id) {
                    return false;
                }
                let is_known = self.functions.contains_key(&(*id, 0));
                let object = || self.xref.get::<Object<'a>>((*id).into());
                let is_one = is_known || object().is_some_and(|object| is_one(&object));
                if !is_one {
                    self.no_functions.insert(*id);
                }
                is_one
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
        let object = resolved(self.xref, value).filter(|_| depth < DEEPEST_FUNCTION);
        if let Some(object) = &object {
            let lists = self.length(object, 1)?.saturating_mul(PER_LISTED_BYTE);
            bytes = bytes.saturating_add(lists);
        }
        if let Some((dict, stream)) = object.as_ref().and_then(dict_or_stream) {
            let kind = dict.get::<u8>(FUNCTION_TYPE);
            if let Some(stream) = stream {
                let own = self.stream(stream)?;
                let more = match kind {
                    // Each sample takes four bytes, also when it has one bit.
                    Some(0) => own.saturating_mul(32) / samples_bits(dict),
                    Some(4) => own.saturating_mul(PER_PROGRAM_BYTE),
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

/// How many bytes an object has in the file, without what it names and the data of a stream.
fn own_length(object: &Object<'_>) -> usize {
    match object {
        Object::Array(array) => array.data().len(),
        object => dict_or_stream(object).map_or(0, |(dict, _)| dict.data().len()),
    }
}

/// What the library takes for those bytes.
fn in_file(object: &Object<'_>) -> usize {
    let each = match object {
        Object::Array(_) => PER_LISTED_BYTE,
        _ => PER_BYTE,
    };
    own_length(object).saturating_mul(each)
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

/// What the library takes beside the `bytes` of a mesh for its points. Each can be packed in
/// one byte.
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
    // A patch has at least so many points and colors of its own.
    let (points, corners, takes) = match kind {
        4 => (1, 1, PER_POINT),
        5 => (1, 1, PER_POINT_IN_ROWS),
        _ => (8, 2, PER_PATCH),
    };
    let each = bits(BITS_PER_FLAG)
        + 2 * points * bits(BITS_PER_COORDINATE)
        + corners * colors * bits(BITS_PER_COMPONENT);
    let count = bytes.saturating_mul(8) / each.max(8);
    let colors = if colors > COLORS { colors } else { 0 };
    count.saturating_mul(takes.saturating_add(colors.saturating_mul(PER_COLOR)))
}

/// Whether an entry leads to other pages, or to what is not drawn.
fn leads_away(key: &[u8]) -> bool {
    matches!(
        key,
        b"Parent" | b"P" | b"Metadata" | b"Properties" | b"OC" | b"AF" | b"PieceInfo"
    )
}

fn is_font(dict: &Dict<'_>) -> bool {
    let is_named = |key: &[u8], name: &[u8]| dict.get::<Name<'_>>(key).as_deref() == Some(name);
    // The part of a composite font is read with that font.
    is_named(b"Type", b"Font") && !dict.contains_key(b"CIDSystemInfo")
}
