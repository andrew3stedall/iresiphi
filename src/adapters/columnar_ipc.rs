//! Check IPC message ranges and expansion sizes before the Arrow reader allocates.
use super::{budgets::limit, check_cancel, columnar::invalid};
use crate::model::{Adapter, Result};
use datafusion::arrow::{
    datatypes::Schema,
    ipc::{
        Footer, convert::fb_to_schema, reader::read_footer_length, root_as_footer, root_as_message,
    },
};
use std::sync::atomic::AtomicBool;

fn footer(bytes: &[u8]) -> Result<(usize, Footer<'_>)> {
    let bad = || invalid(Adapter::Arrow);
    let trailer = bytes.len().checked_sub(10).ok_or_else(bad)?;
    let length = read_footer_length(bytes[trailer..].try_into().unwrap()).map_err(|_| bad())?;
    let start = trailer.checked_sub(length).ok_or_else(bad)?;
    let footer = root_as_footer(&bytes[start..trailer]).map_err(|_| bad())?;
    Ok((start, footer))
}

pub(super) fn schema(bytes: &[u8]) -> Result<Schema> {
    let bad = || invalid(Adapter::Arrow);
    let schema = if bytes.starts_with(b"ARROW1") {
        let (_, footer) = footer(bytes)?;
        footer.schema().ok_or_else(bad)?
    } else {
        let (metadata, _) = prefix(bytes).ok_or_else(bad)?;
        root_as_message(metadata)
            .map_err(|_| bad())?
            .header_as_schema()
            .ok_or_else(bad)?
    };
    if !schema.endianness().equals_to_target_endianness() {
        return Err(bad());
    }
    Ok(fb_to_schema(schema))
}

pub(super) fn preflight(bytes: &[u8], max: usize, cancel: &AtomicBool) -> Result<()> {
    let bad = || invalid(Adapter::Arrow);
    let mut dictionaries = 0usize;
    if bytes.starts_with(b"ARROW1") {
        let (start, footer) = footer(bytes)?;
        for blocks in [footer.dictionaries(), footer.recordBatches()]
            .into_iter()
            .flatten()
        {
            for block in blocks {
                check_cancel(cancel)?;
                let offset = usize::try_from(block.offset()).map_err(|_| bad())?;
                let meta = usize::try_from(block.metaDataLength()).map_err(|_| bad())?;
                let body = usize::try_from(block.bodyLength()).map_err(|_| bad())?;
                let length = meta.checked_add(body).ok_or_else(bad)?;
                let message = bytes[..start]
                    .get(offset..)
                    .and_then(|bytes| bytes.get(..length))
                    .ok_or_else(bad)?;
                let (metadata, content) = prefix(message).ok_or_else(bad)?;
                if metadata.is_empty()
                    || content.len() != body
                    || message.len() - content.len() != meta
                {
                    return Err(bad());
                }
                if check_message(metadata, content, max, &mut dictionaries)? != body {
                    return Err(bad());
                }
            }
        }
    } else {
        let mut rest = bytes;
        while !rest.is_empty() {
            check_cancel(cancel)?;
            let (metadata, content) = prefix(rest).ok_or_else(bad)?;
            if metadata.is_empty() {
                break;
            }
            let body = check_message(metadata, content, max, &mut dictionaries)?;
            rest = &content[body..];
        }
    }
    Ok(())
}

/// Split the length-prefixed metadata from the bytes that follow it.
fn prefix(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let bytes = bytes.strip_prefix(&[0xff; 4]).unwrap_or(bytes);
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    let length = usize::try_from(i32::from_le_bytes(*length)).ok()?;
    rest.split_at_checked(length)
}

fn check_message(
    metadata: &[u8],
    content: &[u8],
    max: usize,
    dictionaries: &mut usize,
) -> Result<usize> {
    let bad = || invalid(Adapter::Arrow);
    let message = root_as_message(metadata).map_err(|_| bad())?;
    let length = usize::try_from(message.bodyLength()).map_err(|_| bad())?;
    let body = content.get(..length).ok_or_else(bad)?;
    limit(length <= max, "Arrow IPC message bytes")?;
    let dictionary = message.header_as_dictionary_batch();
    let batch = message
        .header_as_record_batch()
        .or_else(|| dictionary?.data());
    if let Some(batch) = batch {
        let mut decoded = 0usize;
        for buffer in batch.buffers().ok_or_else(bad)? {
            let offset = usize::try_from(buffer.offset()).map_err(|_| bad())?;
            let length = usize::try_from(buffer.length()).map_err(|_| bad())?;
            let bytes = body
                .get(offset..)
                .and_then(|body| body.get(..length))
                .ok_or_else(bad)?;
            let size = if batch.compression().is_some() && !bytes.is_empty() {
                let (size, remaining) = bytes.split_first_chunk::<8>().ok_or_else(bad)?;
                match i64::from_le_bytes(*size) {
                    -1 => remaining.len(),
                    size => usize::try_from(size).map_err(|_| bad())?,
                }
            } else {
                length
            };
            decoded = decoded.saturating_add(size);
        }
        limit(decoded <= max, "decoded Arrow IPC message bytes")?;
        if dictionary.is_some() {
            *dictionaries = dictionaries.saturating_add(decoded);
            limit(*dictionaries <= max, "decoded Arrow IPC dictionary bytes")?;
        }
    }
    Ok(length)
}
