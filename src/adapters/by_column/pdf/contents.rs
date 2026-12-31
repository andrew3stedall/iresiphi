//! Check that the content of a page can be decoded to its end. The library draws what comes
//! before damage and says nothing, so that the rest of the text would be missing.
use super::invalid;
use crate::model::Result;
use flate2::{Decompress, FlushDecompress, Status};
use hayro_syntax::Filter;
use hayro_syntax::object::dict::keys::CONTENTS;
use hayro_syntax::object::{Object, Stream};
use hayro_syntax::page::Page;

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
