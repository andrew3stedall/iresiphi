//! Look at many bytes of a text at once.

/// Bytes that must follow a text, so that a block can be read wherever a byte of the text
/// is.
pub(super) const PADDING: usize = 64;

/// The 16 bytes of `text` from `at`.
#[inline]
pub(super) fn block(text: &[u8], at: usize) -> &[u8; 16] {
    text[at..at + 16]
        .try_into()
        .expect("the range has 16 bytes")
}

/// Where a string can end or needs a closer look, a bit for each byte: at a quote, a
/// backslash or a control character. And where a character is not ASCII.
#[inline]
pub(super) fn string_stops(block: &[u8; 16]) -> (u32, u32) {
    (crate::json_string::escape_mask(block), foreign(block))
}

#[inline]
#[cfg(target_arch = "x86_64")]
fn foreign(block: &[u8; 16]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86_64. The block has 16 readable bytes, and loadu
    // accepts unaligned addresses.
    unsafe { _mm_movemask_epi8(_mm_loadu_si128(block.as_ptr().cast())) as u32 }
}

#[cfg(not(target_arch = "x86_64"))]
fn foreign(block: &[u8; 16]) -> u32 {
    let bits = block.iter().enumerate();
    bits.fold(0, |mask, (at, byte)| mask | u32::from(byte >> 7) << at)
}

/// The bytes of a block that are one of `wanted`, a bit for each.
#[inline]
#[cfg(target_arch = "x86_64")]
pub(super) fn any_of<const N: usize>(block: &[u8; 16], wanted: [u8; N]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86_64. The block has 16 readable bytes, and loadu
    // accepts unaligned addresses.
    unsafe {
        let bytes = _mm_loadu_si128(block.as_ptr().cast());
        let mut found = _mm_setzero_si128();
        for byte in wanted {
            found = _mm_or_si128(found, _mm_cmpeq_epi8(bytes, _mm_set1_epi8(byte as i8)));
        }
        _mm_movemask_epi8(found) as u32
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn any_of<const N: usize>(block: &[u8; 16], wanted: [u8; N]) -> u32 {
    let bits = block.iter().enumerate();
    bits.fold(0, |mask, (at, byte)| {
        mask | u32::from(wanted.contains(byte)) << at
    })
}

/// The bytes of a block at which a text of a workbook may end or not stand for themselves,
/// a bit for each: those that XML or a workbook gives a meaning, and control characters.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
pub(super) fn cell_stops(block: &[u8; 16]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86_64. The block has 16 readable bytes, and loadu
    // accepts unaligned addresses.
    let control = unsafe {
        let bytes = _mm_loadu_si128(block.as_ptr().cast());
        let least = _mm_min_epu8(bytes, _mm_set1_epi8(0x1f));
        _mm_movemask_epi8(_mm_cmpeq_epi8(bytes, least)) as u32
    };
    control | any_of(block, [b'<', b'>', b'&', b'_'])
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn cell_stops(block: &[u8; 16]) -> u32 {
    let bits = block.iter().enumerate();
    let control = bits.fold(0, |mask, (at, byte)| mask | u32::from(*byte < b' ') << at);
    control | any_of(block, [b'<', b'>', b'&', b'_'])
}

/// The bytes of the 64 of `text` from `at` that are one of `wanted`, a bit for each.
#[inline(always)]
pub(super) fn any_of_64<const N: usize>(text: &[u8], at: usize, wanted: [u8; N]) -> u64 {
    let text = &text[at..at + 64];
    let bits = |at: usize| u64::from(any_of(block(text, at), wanted));
    bits(0) | bits(16) << 16 | bits(32) << 32 | bits(48) << 48
}

/// Where each of `wanted` stands in the 64 bytes of `text` from `at`, a bit for each byte.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
pub(super) fn each_of_64<const N: usize>(text: &[u8], at: usize, wanted: [u8; N]) -> [u64; N] {
    use std::arch::x86_64::*;
    let text: &[u8; 64] = text[at..at + 64].try_into().expect("64 bytes");
    // SAFETY: SSE2 is baseline on x86_64. The text has 64 readable bytes, and loadu accepts
    // unaligned addresses.
    unsafe {
        let load = |at: usize| _mm_loadu_si128(text.as_ptr().add(at).cast());
        let blocks = [load(0), load(16), load(32), load(48)];
        wanted.map(|byte| {
            let byte = _mm_set1_epi8(byte as i8);
            let bits = blocks.map(|block| _mm_movemask_epi8(_mm_cmpeq_epi8(block, byte)) as u32);
            let [a, b, c, d] = bits;
            u64::from(a | b << 16) | u64::from(c | d << 16) << 32
        })
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn each_of_64<const N: usize>(text: &[u8], at: usize, wanted: [u8; N]) -> [u64; N] {
    wanted.map(|byte| any_of_64(text, at, [byte]))
}

/// Goes from one marked byte of a text to the next.
pub(super) struct Marks<'t, const N: usize> {
    text: &'t [u8],
    /// The bytes that are marked, none of them zero.
    wanted: [u8; N],
    /// Where the text ends. [`PADDING`] zeros follow.
    end: usize,
    /// The 64 bytes being looked at, and the marks in them that are still to come.
    block: usize,
    bits: u64,
}

impl<'t, const N: usize> Marks<'t, N> {
    pub(super) fn new(text: &'t [u8], from: usize, end: usize, wanted: [u8; N]) -> Self {
        Self {
            text,
            wanted,
            end,
            block: from,
            bits: any_of_64(text, from, wanted),
        }
    }

    /// The place of the next marked byte, or the end of the text when none is left.
    #[inline(always)]
    pub(super) fn next(&mut self) -> usize {
        while self.bits == 0 {
            if self.end - self.block <= 64 {
                return self.end;
            }
            self.block += 64;
            self.bits = any_of_64(self.text, self.block, self.wanted);
        }
        let at = self.block + self.bits.trailing_zeros() as usize;
        self.bits &= self.bits - 1;
        at
    }
}

/// The bytes at which two blocks are the same, a bit for each.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
pub(super) fn same(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86_64. Each block has 32 readable bytes, and loadu
    // accepts unaligned addresses.
    unsafe {
        let half = |at: usize| {
            let a = _mm_loadu_si128(a.as_ptr().add(at).cast());
            let b = _mm_loadu_si128(b.as_ptr().add(at).cast());
            _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u32
        };
        half(0) | half(16) << 16
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn same(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    let bits = a.iter().zip(b).enumerate();
    bits.fold(0, |mask, (at, (a, b))| mask | u32::from(a == b) << at)
}

/// The bits of a block's bytes from `len` on.
pub(super) fn from_byte(len: usize) -> u32 {
    u32::MAX.checked_shl(len as u32).unwrap_or(0)
}

/// The eight bytes of `text` from `at`, the first of them lowest.
#[inline(always)]
pub(super) fn word(text: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(text[at..at + 8].try_into().expect("eight bytes"))
}

/// Eight bytes that start with a short number, looked at without a branch: how many digits
/// it has is hard to foresee.
#[derive(Clone, Copy)]
pub(super) struct Digits {
    word: u64,
    /// How many bits the digits take before the first byte that is none. 64 when all are.
    bits: u32,
}

impl Digits {
    #[inline(always)]
    pub(super) fn of(word: u64) -> Self {
        let digit = word ^ 0x3030_3030_3030_3030;
        // The high bit of each byte that is above nine.
        let other = (digit.wrapping_add(0x7676_7676_7676_7676) | digit) & 0x8080_8080_8080_8080;
        // A carry can only reach the bytes after one that is no digit.
        let bits = other.trailing_zeros() & !7;
        Self { word, bits }
    }

    /// How many digits there are.
    #[inline(always)]
    pub(super) fn count(self) -> usize {
        (self.bits / 8) as usize
    }

    /// Whether they are a number as JSON writes it, with `after` as the next byte. A number
    /// of eight digits is left to others.
    #[inline(always)]
    pub(super) fn end_before(self, after: u8) -> bool {
        // Of eight digits this is the first, which is not `after`.
        let next = self.word.wrapping_shr(self.bits) as u8;
        // Only a zero that stands alone starts with one.
        let first = (self.word as u8).wrapping_sub(b'1');
        (next == after) & ((self.bits == 8) | (first < 9))
    }

    /// The number they are, of one digit to seven.
    #[inline(always)]
    pub(super) fn value(self) -> u32 {
        // As though zeros stood before it.
        let digits = (self.word ^ 0x3030_3030_3030_3030) << (64 - self.bits);
        let pairs = digits.wrapping_mul(10).wrapping_add(digits >> 8);
        let hundreds = (pairs & 0x0000_00ff_0000_00ff).wrapping_mul(0x000f_4240_0000_0064);
        let ones = (pairs >> 16 & 0x0000_00ff_0000_00ff).wrapping_mul(0x0000_2710_0000_0001);
        (hundreds.wrapping_add(ones) >> 32) as u32
    }
}

/// How many digits a block starts with, up to 15. How many a number has is hard to foresee,
/// so nothing branches on it.
#[inline(always)]
pub(super) fn digits(block: &[u8; 16]) -> usize {
    (others_than_digits(block) | 1 << 15).trailing_zeros() as usize
}

/// Whether the first `len` bytes of a block, which are digits, are a number as JSON writes
/// it: only a zero that stands alone starts with one. This takes some numbers of ten digits
/// or more for wrong ones, and leaves them to others. When the block starts with a comma,
/// it says no.
#[inline(always)]
pub(super) fn is_whole(block: &[u8; 16], len: usize) -> bool {
    let most = i32::from(block[0]) * 8 - 8 * i32::from(b'0') + 1;
    len as i32 <= most
}

/// How long the value is that a block starts with, when it is a number before a closing
/// brace, or `true`, `false` or `null` before that or a comma. The block starts with
/// `digits` digits.
#[inline]
pub(super) fn other_short_value(block: &[u8; 16], digits: usize) -> Option<usize> {
    if digits > 0 {
        return (block[digits] == b'}' && is_whole(block, digits)).then_some(digits);
    }
    let word = u64::from_le_bytes(*block.first_chunk().expect("eight bytes"));
    let no = word & 0xff_ffff_ffff == u64::from_le_bytes(*b"false\0\0\0");
    let other = [*b"true", *b"null"].map(u32::from_le_bytes);
    let len = 4 + usize::from(no);
    let found = (no || other.contains(&(word as u32))) && matches!(block[len], b',' | b'}');
    found.then_some(len)
}

/// The bytes of a block that are no digits, a bit for each.
#[inline(always)]
#[cfg(target_arch = "x86_64")]
fn others_than_digits(block: &[u8; 16]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86_64. The block has 16 readable bytes, and loadu
    // accepts unaligned addresses.
    unsafe {
        let bytes = _mm_loadu_si128(block.as_ptr().cast());
        // The digits become the ten lowest signed numbers.
        let moved = _mm_add_epi8(bytes, _mm_set1_epi8(0x50));
        _mm_movemask_epi8(_mm_cmpgt_epi8(moved, _mm_set1_epi8(-119))) as u32
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn others_than_digits(block: &[u8; 16]) -> u32 {
    let bits = block.iter().enumerate();
    bits.fold(0, |mask, (at, byte)| {
        mask | u32::from(!byte.is_ascii_digit()) << at
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_end_at_the_first_other_byte() {
        for byte in 0..=u8::MAX {
            for first in [b'0', b'7'] {
                for place in 0..8 {
                    let mut text = *b"01928374";
                    text[0] = first;
                    text[place] = byte;
                    let count = text.iter().take_while(|b| b.is_ascii_digit()).count();
                    let digits = Digits::of(word(&text, 0));
                    assert_eq!(digits.count(), count, "{byte} at {place}");
                    let whole = count == 1 || count > 1 && text[0] != b'0';
                    let after = text.get(count).copied();
                    for other in [b',', b'}', byte] {
                        // It is never asked for digits that end before another digit.
                        if !other.is_ascii_digit() {
                            let ends = whole && after == Some(other);
                            assert_eq!(digits.end_before(other), ends, "{byte} at {place}");
                        }
                    }
                    if (1..8).contains(&count) {
                        let value = std::str::from_utf8(&text[..count]).unwrap();
                        assert_eq!(digits.value(), value.parse::<u32>().unwrap());
                    }
                }
            }
        }
    }

    #[test]
    fn a_short_value_ends_before_a_comma_or_brace() {
        let long = "12345678901234567890";
        let numbers = (0..=long.len()).map(|len| long[..len].to_owned());
        let zeros = (0..=16).map(|len| "0".repeat(len));
        let others = [
            "true", "false", "null", "01", "007", "10", "100", "-1", "1.5", "1e5",
        ];
        let others = others
            .into_iter()
            .chain(["", "tru", "nulll", "\"a\"", "1 "]);
        for value in numbers.chain(zeros).chain(others.map(str::to_owned)) {
            for after in [
                ",", "}", "]", " ,", "", ",,", "},", ",\"a\":1", ":", "0", "9,",
            ] {
                let mut text = format!("{value}{after}").into_bytes();
                let ends = text.iter().position(|byte| b",}".contains(byte));
                let before = &text[..ends.unwrap_or(0)];
                let known: [&[u8]; 3] = [b"true", b"false", b"null"];
                let number = !before.is_empty() && before.iter().all(u8::is_ascii_digit);
                let whole = number && (before.len() == 1 || before[0] != b'0');
                let len = before.len();
                let valid = known.contains(&before) || whole;
                text.resize(text.len() + PADDING, 0);
                let block = block(&text, 0);
                let count = digits(block);
                let found = match block[count] == b',' && is_whole(block, count) {
                    true => Some(count),
                    false => other_short_value(block, count),
                };
                // A long number may be left to others.
                match found {
                    Some(found) => assert!(valid && found == len, "{value}{after}"),
                    None => assert!(!valid || len > 9, "{value}{after}"),
                }
            }
        }
    }

    #[test]
    fn a_block_marks_the_bytes_that_were_asked_for() {
        let block = b"a,\"\n\\\x01\xffz,,;01234";
        assert_eq!(any_of(block, [b',', b';']), 0b0000_0111_0000_0010);
        assert_eq!(string_stops(block), (0b0011_1100, 0b0100_0000));
    }

    #[test]
    fn each_byte_that_was_asked_for_is_marked_by_itself() {
        let text: Vec<u8> = (0..200u8).chain(0..200).collect();
        for at in [0, 1, 17, 150, 336] {
            let wanted = [10, 13, 34, 44, 199];
            let marks = each_of_64(&text, at, wanted);
            for (marks, byte) in marks.into_iter().zip(wanted) {
                for (nth, own) in text[at..at + 64].iter().enumerate() {
                    assert_eq!(marks >> nth & 1 == 1, *own == byte, "{byte} at {at}");
                }
            }
        }
    }

    #[test]
    fn plain_text_of_a_cell_ends_at_any_other_byte() {
        for byte in 0..=u8::MAX {
            let mut block = *b"plain text of 16";
            block[9] = byte;
            let plain = byte >= b' ' && !b"<>&_".contains(&byte);
            let expected = if plain { 0 } else { 1 << 9 };
            assert_eq!(cell_stops(&block), expected, "{byte}");
        }
    }

    #[test]
    fn marks_come_in_order_and_end_with_the_text() {
        for len in [0, 1, 15, 63, 64, 65, 127, 128, 200] {
            let marked = |at: usize| at % 7 == 3 || at % 64 == 63 || at % 41 == 0;
            let bytes = (0..len).map(|at| match marked(at) {
                true => [b',', b'\n'][at % 2],
                false => b'a',
            });
            let mut text: Vec<u8> = bytes.collect();
            text.resize(len + PADDING, 0);
            for from in 0..=len {
                let mut marks = Marks::new(&text, from, len, [b',', b'\n']);
                let expected = (from..len).filter(|at| marked(*at));
                for at in expected.chain([len, len]) {
                    assert_eq!(marks.next(), at, "from {from} of {len}");
                }
            }
        }
    }

    #[test]
    fn blocks_are_the_same_where_no_byte_differs() {
        let a = *b"0123456789abcdefghijklmnopqrstuv";
        for at in 0..32 {
            let mut b = a;
            b[at] = b'-';
            assert_eq!(same(&a, &b), !(1 << at));
            for len in 0..=32 {
                let start = same(&a, &b) | from_byte(len) == u32::MAX;
                assert_eq!(start, len <= at);
            }
        }
    }
}
