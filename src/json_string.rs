//! JSON string escaping shared by key encoding and evidence sizing.

pub(crate) fn needs_escape(byte: u8) -> bool {
    byte < 0x20 || byte == b'"' || byte == b'\\'
}

/// Each set bit marks the corresponding byte as requiring a JSON escape.
#[inline]
#[cfg(target_arch = "x86_64")]
pub(crate) fn escape_mask(block: &[u8; 16]) -> u32 {
    use std::arch::x86_64::*;

    // SAFETY: SSE2 is baseline on x86_64. The block has 16 readable bytes,
    // and loadu accepts unaligned addresses.
    unsafe {
        let bytes = _mm_loadu_si128(block.as_ptr().cast());
        // Unsigned minimum leaves each control byte (0x00..=0x1f) unchanged.
        let control = _mm_cmpeq_epi8(_mm_min_epu8(bytes, _mm_set1_epi8(0x1f)), bytes);
        let quote = _mm_cmpeq_epi8(bytes, _mm_set1_epi8(b'"' as i8));
        let backslash = _mm_cmpeq_epi8(bytes, _mm_set1_epi8(b'\\' as i8));
        _mm_movemask_epi8(_mm_or_si128(control, _mm_or_si128(quote, backslash))) as u32
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn escape_mask(block: &[u8; 16]) -> u32 {
    block.iter().enumerate().fold(0, |mask, (index, &byte)| {
        mask | (u32::from(needs_escape(byte)) << index)
    })
}

fn first_escape(bytes: &[u8]) -> Option<usize> {
    let (blocks, tail) = bytes.as_chunks::<16>();
    for (index, block) in blocks.iter().enumerate() {
        let mask = escape_mask(block);
        if mask != 0 {
            return Some(index * 16 + mask.trailing_zeros() as usize);
        }
    }
    tail.iter()
        .position(|&byte| needs_escape(byte))
        .map(|index| blocks.len() * 16 + index)
}

/// Append a JSON string's contents, with the same escapes as `serde_json`.
#[inline]
pub(crate) fn push_contents(output: &mut String, text: &str) {
    if text.len() < 16 && !text.bytes().any(needs_escape) {
        output.push_str(text);
    } else {
        push_escaped_contents(output, text);
    }
}

fn push_escaped_contents(output: &mut String, mut text: &str) {
    while let Some(index) = first_escape(text.as_bytes()) {
        // Only ASCII bytes require escaping, so both slice boundaries are UTF-8 boundaries.
        output.push_str(&text[..index]);
        let (escape, len) = escaped(text.as_bytes()[index]);
        output.extend(escape[..len].iter().copied().map(char::from));
        text = &text[index + 1..];
    }
    output.push_str(text);
}

/// The escape of a byte that needs one, as `serde_json` writes it, and how long it is.
pub(crate) fn escaped(byte: u8) -> ([u8; 6], usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let letter = match byte {
        b'"' | b'\\' => byte,
        b'\x08' => b'b',
        b'\t' => b't',
        b'\n' => b'n',
        b'\x0c' => b'f',
        b'\r' => b'r',
        control => {
            let digits = [control >> 4, control & 0xf].map(|digit| HEX[usize::from(digit)]);
            return ([b'\\', b'u', b'0', b'0', digits[0], digits[1]], 6);
        }
    };
    ([b'\\', letter, 0, 0, 0, 0], 2)
}
