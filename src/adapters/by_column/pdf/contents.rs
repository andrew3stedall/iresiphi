//! Find what each page takes over from the lists of pages around it, and check that a document has
//! all its pages, and that the content of each can be decoded to its end. The library leaves out
//! a page that it cannot find, draws what comes before damage, and says nothing, so that text
//! would be missing.
use super::frame::Inherited;
use super::invalid;
use crate::model::Result;
use flate2::{Decompress, FlushDecompress, Status};
use hayro_syntax::object::dict::keys::{CONTENTS, KIDS, PAGES, TYPE};
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, Stream};
use hayro_syntax::page::Page;
use hayro_syntax::{Filter, Pdf};
use std::collections::HashSet;

/// What each page takes over from those around it, in the order of the pages. Fails when the
/// document lists a page that is not in the file, as when it was cut off.
pub(super) fn pages(pdf: &Pdf) -> Result<Vec<Inherited<'_>>> {
    let (dicts, inherited): (Vec<_>, Vec<_>) = listed(pdf).unwrap_or_default().into_iter().unzip();
    let read = pdf.pages().iter().map(|page| page.raw());
    // The same pages in the same order. Two can say the same and differ in what is around them,
    // so their numbers have to be the same too.
    let named = |dict| (Dict::obj_id(dict), dict);
    if dicts.is_empty() || !dicts.iter().map(named).eq(read.map(named)) {
        return Err(
            invalid("the PDF is cut off or damaged, because pages of it are missing")
                .with_remediation("Get the whole file again, or save the document again as a PDF."),
        );
    }
    Ok(inherited)
}

/// The pages that the document lists. None when one of them, or the list, cannot be read.
fn listed(pdf: &Pdf) -> Option<Vec<(Dict<'_>, Inherited<'_>)>> {
    let xref = pdf.xref();
    let root = xref
        .get::<Dict<'_>>(xref.root_id())?
        .get::<Dict<'_>>(PAGES)?;
    let mut seen: HashSet<_> = root.obj_id().into_iter().collect();
    let mut nodes = vec![(
        root.get::<Array<'_>>(KIDS)?.raw_iter(),
        Inherited::NOTHING.within(&root),
    )];
    let mut pages = Vec::new();
    while let Some((left, inherited)) = nodes.last_mut() {
        let Some(kid) = left.next() else {
            nodes.pop();
            continue;
        };
        let kid = match kid {
            // The library reads each once too, so a list that has itself ends.
            MaybeRef::Ref(id) if !seen.insert(id.into()) => continue,
            MaybeRef::Ref(id) => xref.get::<Dict<'_>>(id.into())?,
            MaybeRef::NotRef(object) => object.into_dict()?,
        };
        let inherited = inherited.within(&kid);
        match kid.get::<Name<'_>>(TYPE).as_deref() == Some(PAGES) {
            true => nodes.push((kid.get::<Array<'_>>(KIDS)?.raw_iter(), inherited)),
            false => pages.push((kid, inherited)),
        }
    }
    Some(pages)
}

/// Fail when a part of the content of `page` is no stream, or cannot be decoded.
pub(super) fn check(page: &Page<'_>) -> Result<()> {
    let whole = match page.raw().get::<Object<'_>>(CONTENTS) {
        None => !page.raw().contains_key(CONTENTS),
        Some(Object::Null(_)) => true,
        Some(Object::Stream(stream)) => is_whole(&stream),
        Some(Object::Array(parts)) => {
            // A part that is no stream is left out by the first of these.
            let streams = parts.iter::<Stream<'_>>().filter(is_whole).count();
            streams == parts.raw_iter().count()
        }
        Some(_) => false,
    };
    whole
        .then_some(())
        .ok_or_else(|| invalid("the content of the page cannot be decoded"))
}

fn is_whole(stream: &Stream<'_>) -> bool {
    let deflated = stream.filters().first() == Some(&Filter::FlateDecode);
    (!deflated || inflates(&stream.raw_data())) && stream.decoded_data().is_ok()
}

/// Whether `data` is deflated and has its end. Neither a header nor a checksum is needed, as
/// readers of PDF do without them.
fn inflates(data: &[u8]) -> bool {
    let has_header = matches!(data, [method, flags, ..]
        if method & 0x0f == 8 && (u16::from(*method) << 8 | u16::from(*flags)) % 31 == 0);
    let mut rest = if has_header { &data[2..] } else { data };
    let mut inflate = Decompress::new(false);
    let mut thrown_away = [0; 32 * 1024];
    loop {
        let (read, written) = (inflate.total_in(), inflate.total_out());
        let status = inflate.decompress(rest, &mut thrown_away, FlushDecompress::None);
        let read = (inflate.total_in() - read) as usize;
        rest = &rest[read..];
        match status {
            Ok(Status::StreamEnd) => return true,
            Ok(_) if read > 0 || inflate.total_out() > written => {}
            _ => return false,
        }
    }
}
