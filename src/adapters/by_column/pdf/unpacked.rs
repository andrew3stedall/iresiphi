//! Unpack a stream with a limit that is checked before memory is taken for what comes out. The
//! library that reads a PDF unpacks a stream whole, however large it gets. So each stream goes
//! through here first, in the same way as the library does it, or it would find something else.
use super::super::super::budgets::limit;
use super::super::super::check_cancel;
use crate::model::Result;
use flate2::{Decompress, FlushDecompress, Status};
use hayro_syntax::Filter;
use hayro_syntax::object::{Array, Dict, Name, Object};
use std::sync::atomic::AtomicBool;

/// More filters than this on one stream are taken for damage.
const FILTERS: usize = 16;

/// How far back deflated data can refer to what came before.
const WINDOW: usize = 32 * 1024;

pub(super) fn within(fits: bool) -> Result<()> {
    limit(fits, "PDF stream bytes exceed limits.pdf_stream_bytes")
}

/// How much may come out of a stream, and whether to stop.
#[derive(Clone, Copy)]
pub(super) struct Room<'c> {
    pub(super) most: usize,
    pub(super) cancel: &'c AtomicBool,
}

/// What came out of a stream.
pub(super) struct Unpacked {
    /// Empty when it was only measured.
    pub(super) data: Vec<u8>,
    /// How many bytes came out.
    pub(super) bytes: usize,
    /// Whether nothing was wrong with it. The library keeps what comes before some damage.
    pub(super) is_whole: bool,
}

/// Unpack `data`, which is what the stream with this dictionary has in the file.
pub(super) fn unpack(dict: &Dict<'_>, data: &[u8], room: Room<'_>) -> Result<Unpacked> {
    run(dict, data, room, true)
}

/// Find how many bytes come out of `data`, and keep none. It can go on after the end of the
/// stream: then no fewer are counted than there are.
pub(super) fn measure(dict: &Dict<'_>, data: &[u8], room: Room<'_>) -> Result<Unpacked> {
    run(dict, data, room, false)
}

fn run(dict: &Dict<'_>, data: &[u8], room: Room<'_>, keep: bool) -> Result<Unpacked> {
    let damaged = |bytes| Unpacked {
        data: Vec::new(),
        bytes,
        is_whole: false,
    };
    // What another file has is never read.
    let is_elsewhere = matches!(
        dict.get::<Object<'_>>(b"F"),
        Some(Object::String(_) | Object::Dict(_))
    );
    let filters = filters(dict);
    if is_elsewhere || filters.len() > FILTERS {
        return Ok(damaged(0));
    }
    let Some((last, first)) = filters.split_last() else {
        within(data.len() <= room.most)?;
        return Ok(Unpacked {
            data: if keep { data.to_vec() } else { Vec::new() },
            bytes: data.len(),
            is_whole: true,
        });
    };
    let mut held = None;
    for (filter, params) in first {
        let step = step(*filter, params, held.as_deref().unwrap_or(data), room, true)?;
        if !step.is_whole {
            return Ok(damaged(step.bytes));
        }
        held = Some(step.data);
    }
    step(last.0, &last.1, held.as_deref().unwrap_or(data), room, keep)
}

/// The filters of a stream with their parameters. A name that is no filter is passed over.
fn filters<'a>(dict: &Dict<'a>) -> Vec<(Filter, Dict<'a>)> {
    let name = dict.get::<Name<'_>>(b"F");
    let name = name.or_else(|| dict.get::<Name<'_>>(b"Filter"));
    let mut filters = Vec::new();
    if let Some(filter) = name.as_deref().and_then(named) {
        let params = dict.get::<Dict<'_>>(b"DP");
        let params = params.or_else(|| dict.get::<Dict<'_>>(b"DecodeParms"));
        filters.push((filter, params.unwrap_or_default()));
    } else {
        let list = |short: &[u8], long: &[u8]| {
            let list = dict.get::<Array<'a>>(short);
            list.or_else(|| dict.get::<Array<'a>>(long))
        };
        let params = list(b"DP", b"DecodeParms");
        let mut params = params.map(|params| params.iter::<Object<'a>>());
        let names = list(b"F", b"Filter");
        for name in names.iter().flat_map(|names| names.iter::<Name<'a>>()) {
            let own = params.as_mut().and_then(Iterator::next);
            if let Some(filter) = named(&name) {
                let own = own.and_then(Object::into_dict).unwrap_or_default();
                filters.push((filter, own));
            }
            // One more than is taken says as much as all of them.
            if filters.len() > FILTERS {
                break;
            }
        }
    }
    // The file is not encrypted, so the first of these does nothing.
    if matches!(filters.first(), Some((Filter::Crypt, _))) {
        filters.remove(0);
    }
    filters
}

fn named(name: &[u8]) -> Option<Filter> {
    Some(match name {
        b"ASCIIHexDecode" | b"AHx" => Filter::AsciiHexDecode,
        b"ASCII85Decode" | b"A85" => Filter::Ascii85Decode,
        b"LZWDecode" | b"LZW" => Filter::LzwDecode,
        b"FlateDecode" | b"Fl" => Filter::FlateDecode,
        b"RunLengthDecode" | b"RL" => Filter::RunLengthDecode,
        b"CCITTFaxDecode" | b"CCF" => Filter::CcittFaxDecode,
        b"JBIG2Decode" => Filter::Jbig2Decode,
        b"DCTDecode" | b"DCT" => Filter::DctDecode,
        b"JPXDecode" => Filter::JpxDecode,
        b"Crypt" => Filter::Crypt,
        _ => return None,
    })
}

/// What one filter gives.
fn step(
    filter: Filter,
    params: &Dict<'_>,
    data: &[u8],
    room: Room<'_>,
    keep: bool,
) -> Result<Unpacked> {
    let mut out = Out {
        data: Vec::new(),
        bytes: 0,
        room,
        keep,
    };
    let undone = match filter {
        Filter::FlateDecode => inflate(data, &mut out)?,
        Filter::LzwDecode => {
            let is_early = params.get::<u8>(b"EarlyChange") != Some(0);
            unpack_lzw(data, is_early, &mut out)?
        }
        Filter::RunLengthDecode => repeat_runs(data, &mut out)?,
        Filter::Ascii85Decode => from_ascii85(data, &mut out)?,
        Filter::AsciiHexDecode => from_hex(data, &mut out)?,
        // Those of images give no text.
        _ => None,
    };
    let is_predicted = matches!(filter, Filter::FlateDecode | Filter::LzwDecode);
    let predicted = is_predicted.then(|| Prediction::of(params));
    let mut data = out.data;
    let is_possible = match predicted {
        Some(Prediction::Unknown) => false,
        Some(Prediction::Png { pixel, row }) if keep => {
            undo_png(&mut data, pixel, row);
            true
        }
        Some(Prediction::Tiff { colors, row }) if keep => {
            for row in data.chunks_mut(row) {
                for at in colors..row.len() {
                    row[at] = row[at].wrapping_add(row[at - colors]);
                }
            }
            true
        }
        _ => true,
    };
    Ok(Unpacked {
        data,
        bytes: out.bytes,
        is_whole: undone.is_some() && is_possible,
    })
}

/// Where the bytes go that a filter gives.
struct Out<'c> {
    data: Vec<u8>,
    bytes: usize,
    room: Room<'c>,
    keep: bool,
}

impl Out<'_> {
    fn put(&mut self, more: &[u8]) -> Result<()> {
        check_cancel(self.room.cancel)?;
        within(more.len() <= self.room.most - self.bytes)?;
        self.bytes += more.len();
        if self.keep {
            self.data.extend_from_slice(more);
        }
        Ok(())
    }
}

/// None when something is wrong, as with the others below. Neither a header nor a checksum is
/// needed, as readers of PDF do without them.
fn inflate(data: &[u8], out: &mut Out<'_>) -> Result<Option<()>> {
    let has_header = matches!(data, [method, flags, _, ..]
        if method & 0x0f == 8
            && (u16::from(*method) << 8 | u16::from(*flags)) % 31 == 0
            && flags & 0x20 == 0);
    let mut inflate = Decompress::new(false);
    let mut chunk = vec![0; WINDOW];
    // The library takes what is before the start for zeros when data refers to it. A block of
    // them that is not packed, before all others, does the same.
    let mut zeros = vec![0; 5 + WINDOW];
    zeros[..5].copy_from_slice(&[0, 0x00, 0x80, 0xff, 0x7f]);
    if inflate
        .decompress(&zeros, &mut chunk, FlushDecompress::None)
        .is_err()
    {
        return Ok(None);
    }
    let mut rest = if has_header { &data[2..] } else { data };
    // How many zeros are still to come out.
    let mut before = WINDOW - inflate.total_out() as usize;
    let mut left = &zeros[inflate.total_in() as usize..];
    loop {
        let input = if left.is_empty() {
            &mut rest
        } else {
            &mut left
        };
        let (read, written) = (inflate.total_in(), inflate.total_out());
        let status = inflate.decompress(input, &mut chunk, FlushDecompress::None);
        let read = (inflate.total_in() - read) as usize;
        let written = (inflate.total_out() - written) as usize;
        *input = &input[read..];
        let is_before = written.min(before);
        before -= is_before;
        out.put(&chunk[is_before..written])?;
        match status {
            Ok(Status::StreamEnd) => return Ok(Some(())),
            Ok(_) if read > 0 || written > 0 => {}
            _ => return Ok(None),
        }
    }
}

const LZW_CLEAR: usize = 256;
const LZW_END: usize = 257;
const LZW_ENTRIES: usize = 4096;

fn unpack_lzw(data: &[u8], is_early: bool, out: &mut Out<'_>) -> Result<Option<()>> {
    // Each entry is another with one byte more: that other, the byte and the whole length.
    let mut entries: Vec<(u16, u8, u16)> = (0..=255).map(|byte| (0, byte, 1)).collect();
    entries.extend([(0, 0, 0); 2]);
    let (mut bits, mut held, mut bytes) = (0u32, 0, data.iter());
    let mut previous: Option<usize> = None;
    let mut text = Vec::new();
    loop {
        let width = match entries.len() + usize::from(is_early) {
            2048.. => 12,
            1024.. => 11,
            512.. => 10,
            _ => 9,
        };
        while held < width {
            let Some(byte) = bytes.next() else {
                return Ok(Some(()));
            };
            bits = bits << 8 | u32::from(*byte);
            held += 8;
        }
        held -= width;
        let code = (bits >> held & ((1 << width) - 1)) as usize;
        match code {
            LZW_CLEAR => {
                entries.truncate(258);
                previous = None;
                continue;
            }
            LZW_END => return Ok(Some(())),
            _ => {}
        }
        let is_next = code == entries.len();
        // One that is not there yet is the one before it with its own first byte again.
        let known = if is_next { previous } else { Some(code) };
        let Some(mut entry) = known.and_then(|at| entries.get(at).copied()) else {
            return Ok(None);
        };
        text.clear();
        loop {
            text.push(entry.1);
            if entry.2 <= 1 {
                break;
            }
            entry = entries[usize::from(entry.0)];
        }
        text.reverse();
        let first = text[0];
        if is_next {
            text.push(first);
        }
        if let Some(previous) = previous.filter(|_| entries.len() < LZW_ENTRIES) {
            let length = entries[previous].2 + 1;
            entries.push((previous as u16, first, length));
        }
        out.put(&text)?;
        previous = Some(code);
    }
}

fn repeat_runs(mut data: &[u8], out: &mut Out<'_>) -> Result<Option<()>> {
    loop {
        let Some((length, rest)) = data.split_first() else {
            return Ok(None);
        };
        let length = usize::from(*length);
        data = match length {
            128 => return Ok(Some(())),
            0..128 => {
                let Some((bytes, rest)) = rest.split_at_checked(length + 1) else {
                    return Ok(Some(()));
                };
                out.put(bytes)?;
                rest
            }
            _ => {
                let Some((byte, rest)) = rest.split_first() else {
                    return Ok(None);
                };
                out.put(&[*byte; 128][..257 - length])?;
                rest
            }
        }
    }
}

/// Whether a PDF takes `byte` for a space.
pub(super) fn is_space(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn from_ascii85(data: &[u8], out: &mut Out<'_>) -> Result<Option<()>> {
    let mut group = [0; 5];
    let mut digits = 0;
    // The bytes of the digits so far, for which the others count as the highest.
    let bytes = |group: &[u8; 5], digits: usize| {
        let each = (0..5).map(|at| if at < digits { group[at] } else { 84 });
        let value = each.fold(0, |value, digit| value * 85 + u64::from(digit));
        u32::try_from(value).ok().map(u32::to_be_bytes)
    };
    for byte in data.iter().copied().filter(|byte| !is_space(*byte)) {
        match byte {
            b'!'..=b'u' => {
                group[digits] = byte - b'!';
                digits += 1;
            }
            b'z' | b'~' => {}
            _ => return Ok(None),
        }
        if digits == 5 || digits > 0 && matches!(byte, b'z' | b'~') {
            let Some(bytes) = bytes(&group, digits).filter(|_| digits > 1) else {
                return Ok(None);
            };
            out.put(&bytes[..digits - 1])?;
            digits = 0;
        }
        match byte {
            b'z' => out.put(&[0; 4])?,
            b'~' => return Ok(Some(())),
            _ => {}
        }
    }
    if digits > 0 {
        let Some(bytes) = bytes(&group, digits).filter(|_| digits > 1) else {
            return Ok(None);
        };
        out.put(&bytes[..digits - 1])?;
    }
    Ok(Some(()))
}

fn from_hex(data: &[u8], out: &mut Out<'_>) -> Result<Option<()>> {
    let mut high = None;
    let digits = data.iter().take_while(|byte| **byte != b'>');
    for byte in digits.copied().filter(|byte| !is_space(*byte)) {
        let Some(digit) = char::from(byte).to_digit(16) else {
            return Ok(None);
        };
        let digit = digit as u8;
        match high.take() {
            None => high = Some(digit),
            Some(high) => out.put(&[high << 4 | digit])?,
        }
    }
    if let Some(high) = high {
        out.put(&[high << 4])?;
    }
    Ok(Some(()))
}

/// How bytes were predicted from those before them.
enum Prediction {
    None,
    /// Each row of so many bytes has one before it that says how, for pixels of so many bytes.
    Png {
        pixel: usize,
        row: usize,
    },
    /// From the pixel before, which has so many bytes.
    Tiff {
        colors: usize,
        row: usize,
    },
    /// One that is not undone here.
    Unknown,
}

impl Prediction {
    fn of(params: &Dict<'_>) -> Self {
        let kind = params.get::<u32>(b"Predictor").unwrap_or(1);
        if kind == 1 {
            return Self::None;
        }
        let number = |key: &[u8], usual| params.get::<usize>(key).unwrap_or(usual);
        let bits = number(b"BitsPerComponent", 8);
        let colors = number(b"Colors", 1);
        let pixel = colors.checked_mul(bits);
        let row = pixel.and_then(|pixel| pixel.checked_mul(number(b"Columns", 1)));
        let (Some(pixel), Some(row)) = (pixel, row.map(|row| row.div_ceil(8))) else {
            return Self::Unknown;
        };
        match kind {
            _ if row == 0 || !matches!(bits, 1 | 2 | 4 | 8 | 16) => Self::Unknown,
            2 if bits == 8 => Self::Tiff { colors, row },
            10..=15 => Self::Png {
                pixel: pixel.div_ceil(8),
                row,
            },
            _ => Self::Unknown,
        }
    }
}

fn undo_png(data: &mut Vec<u8>, pixel: usize, row: usize) {
    let (mut from, mut to) = (0, 0);
    while from < data.len() {
        let kind = data[from];
        let length = row.min(data.len() - from - 1);
        for at in 0..length {
            let before = |back: usize| if back <= to { data[to - back] } else { 0 };
            let left = if at >= pixel { before(pixel) } else { 0 };
            let up = before(row);
            let corner = if at >= pixel {
                before(row.saturating_add(pixel))
            } else {
                0
            };
            let guess = match kind {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => closest(left, up, corner),
                _ => 0,
            };
            data[to] = data[from + 1 + at].wrapping_add(guess);
            to += 1;
        }
        from = from.saturating_add(row).saturating_add(1);
    }
    data.truncate(to);
}

/// The one of the three that is closest to what a slope through them gives.
fn closest(left: u8, up: u8, corner: u8) -> u8 {
    let [a, b, c] = [left, up, corner].map(i16::from);
    let slope = a + b - c;
    let [to_a, to_b, to_c] = [a, b, c].map(|each| (slope - each).abs());
    if to_a <= to_b && to_a <= to_c {
        left
    } else if to_b <= to_c {
        up
    } else {
        corner
    }
}
