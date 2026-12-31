//! Find what each page takes over from the lists of pages around it, and check that a document has
//! all its pages. The library leaves out a page that it cannot find and says nothing, so that text
//! would be missing.
use super::frame::Inherited;
use super::invalid;
use crate::model::{Error, Result};
use hayro_syntax::Pdf;
use hayro_syntax::object::dict::keys::{KIDS, PAGES, TYPE};
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, ObjectIdentifier};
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
        return Err(missing());
    }
    Ok(inherited)
}

pub(super) fn missing() -> Error {
    invalid("the PDF is cut off or damaged, because pages of it are missing")
        .with_remediation("Get the whole file again, or save the document again as a PDF.")
}

/// The pages that the document lists. None when one of them, or the list, cannot be read.
fn listed(pdf: &Pdf) -> Option<Vec<(Dict<'_>, Inherited<'_>)>> {
    let mut pages = Vec::new();
    let read = walk(pdf, pdf.xref().root_id(), |kid| {
        if let Kid::Page(page, inherited) = kid {
            pages.push((page, inherited));
        }
        Ok(())
    });
    read.ok()?.map(|()| pages)
}

/// What a list of pages has.
pub(super) enum Kid<'a> {
    Page(Dict<'a>, Inherited<'a>),
    /// Another list.
    Pages,
}

/// Give `each` everything that is in the lists of pages of the catalog `root`, in order. None
/// when something of it cannot be read.
pub(super) fn walk<'a>(
    pdf: &'a Pdf,
    root: ObjectIdentifier,
    mut each: impl FnMut(Kid<'a>) -> Result<()>,
) -> Result<Option<()>> {
    let xref = pdf.xref();
    let start = || {
        let root = xref.get::<Dict<'_>>(root)?.get::<Dict<'_>>(PAGES)?;
        let kids = root.get::<Array<'_>>(KIDS)?;
        Some((root, kids))
    };
    let Some((root, kids)) = start() else {
        return Ok(None);
    };
    let mut seen: HashSet<_> = root.obj_id().into_iter().collect();
    let mut lists = vec![(kids.raw_iter(), Inherited::NOTHING.within(&root))];
    while let Some((left, inherited)) = lists.last_mut() {
        let Some(kid) = left.next() else {
            lists.pop();
            continue;
        };
        let kid = match kid {
            // The library reads each once too, so a list that has itself ends.
            MaybeRef::Ref(id) if !seen.insert(id.into()) => continue,
            MaybeRef::Ref(id) => xref.get::<Dict<'_>>(id.into()),
            MaybeRef::NotRef(object) => object.into_dict(),
        };
        let Some(kid) = kid else {
            return Ok(None);
        };
        let inherited = inherited.within(&kid);
        if kid.get::<Name<'_>>(TYPE).as_deref() == Some(PAGES) {
            let Some(kids) = kid.get::<Array<'_>>(KIDS) else {
                return Ok(None);
            };
            each(Kid::Pages)?;
            lists.push((kids.raw_iter(), inherited));
        } else {
            each(Kid::Page(kid, inherited))?;
        }
    }
    Ok(Some(()))
}
