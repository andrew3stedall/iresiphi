//! Check that a document has all its pages, and that the content of each can be decoded to its
//! end. The library leaves out a page that it cannot find, draws what comes before damage, and
//! says nothing, so that text would be missing.
use super::invalid;
use crate::model::Result;
use flate2::{Decompress, FlushDecompress, Status};
use hayro_syntax::object::dict::keys::{CONTENTS, KIDS, PAGES, TYPE};
use hayro_syntax::object::{Array, Dict, Name, Object, Stream};
use hayro_syntax::page::Page;
use hayro_syntax::{Filter, Pdf};
use std::collections::HashSet;

/// Fail when the document lists a page that is not in the file, as when it was cut off.
pub(super) fn check_pages(pdf: &Pdf) -> Result<()> {
    (listed(pdf) == Some(pdf.pages().len()))
        .then_some(())
        .ok_or_else(|| {
            invalid("the PDF is cut off or damaged, because pages of it are missing")
                .with_remediation("Get the whole file again, or save the document again as a PDF.")
        })
}

/// How many pages the document lists. None when one of them, or the list, cannot be read.
fn listed(pdf: &Pdf) -> Option<usize> {
    let catalog = pdf.xref().get::<Dict<'_>>(pdf.xref().root_id())?;
    let mut nodes = vec![catalog.get::<Dict<'_>>(PAGES)?];
    let mut seen: HashSet<_> = nodes[0].obj_id().into_iter().collect();
    let mut pages = 0;
    while let Some(node) = nodes.pop() {
        let kids = node.get::<Array<'_>>(KIDS)?;
        let mut found = 0;
        for kid in kids.iter::<Dict<'_>>() {
            found += 1;
            // The library reads each once too, so a list that has itself ends.
            if kid.obj_id().is_some_and(|id| !seen.insert(id)) {
                continue;
            }
            match kid.get::<Name<'_>>(TYPE).as_deref() == Some(PAGES) {
                true => nodes.push(kid),
                false => pages += 1,
            }
        }
        if found != kids.raw_iter().count() {
            return None;
        }
    }
    (pages > 0).then_some(pages)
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
