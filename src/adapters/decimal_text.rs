//! Read a decimal from text exactly, with or without an exponent, and write it in its
//! plain form.
use super::err;
use crate::model::*;
use crate::scalar::MAX_PRECISION;
use std::borrow::Cow;

pub(super) fn expand_decimal<'a>(text: &'a str, field_name: &str) -> Result<Cow<'a, str>> {
    // XLSX numeric cells can round to a representable decimal after expansion.
    normalize_decimal_core::<Cow<'a, str>, false>(text)
        .map_err(|cause| decimal_error(field_name, cause))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DecimalError {
    Malformed,
    InvalidExponentMantissa,
    InvalidExponent,
    ExponentOverflow,
    ScaleOverflow,
    PrecisionOverflow,
}

#[cold]
#[inline(never)]
pub(super) fn decimal_error(field_name: &str, cause: DecimalError) -> Error {
    let (code, message) = match cause {
        DecimalError::Malformed => ("INVALID_DECIMAL", "malformed decimal"),
        DecimalError::InvalidExponentMantissa => ("INVALID_DECIMAL", "invalid exponent mantissa"),
        DecimalError::InvalidExponent => ("INVALID_DECIMAL", "invalid exponent"),
        DecimalError::ExponentOverflow => (
            "PRECISION_OVERFLOW",
            "decimal exponent exceeds representable range",
        ),
        DecimalError::ScaleOverflow => {
            ("PRECISION_OVERFLOW", "decimal scale exceeds maximum of 38")
        }
        DecimalError::PrecisionOverflow => (
            "PRECISION_OVERFLOW",
            "decimal exceeds maximum precision of 38 digits",
        ),
    };
    err(code, format!("field {field_name}: {message}"))
}

fn split_decimal_digits(text: &str) -> (&str, &str) {
    let end = text
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(text.len());
    text.split_at(end)
}

/// Classify any syntactically invalid decimal or out-of-range exponent with
/// exact error precedence (doubled leading signs before exponent checks,
/// exponent range before other mantissa errors).
#[cold]
#[inline(never)]
fn classify_syntax_error(text: &str) -> DecimalError {
    let unsigned = match text.as_bytes().first() {
        Some(b'-' | b'+') => &text[1..],
        _ => text,
    };
    let (integer, tail) = split_decimal_digits(unsigned);
    let (fraction, tail) = match tail.strip_prefix('.') {
        Some(tail) => {
            let (fraction, tail) = split_decimal_digits(tail);
            (Some(fraction), tail)
        }
        None => (None, tail),
    };
    let exponent_at = tail.bytes().position(|b| matches!(b, b'e' | b'E'));
    let invalid_mantissa = if exponent_at.is_some() {
        DecimalError::InvalidExponentMantissa
    } else {
        DecimalError::Malformed
    };
    if integer.is_empty() && matches!(unsigned.as_bytes().first(), Some(b'+' | b'-')) {
        return invalid_mantissa;
    }
    if let Some(at) = exponent_at {
        let Ok(shift) = tail[at + 1..].parse::<i32>() else {
            return DecimalError::InvalidExponent;
        };
        if shift.unsigned_abs() > 1024 {
            return DecimalError::ExponentOverflow;
        }
    }
    debug_assert!(
        integer.is_empty() || fraction == Some("") || (!tail.is_empty() && exponent_at != Some(0))
    );
    invalid_mantissa
}

#[cold]
#[inline(never)]
fn parse_long_exponent(
    bytes: &[u8],
    j: usize,
    text: &str,
) -> std::result::Result<u32, DecimalError> {
    if j >= bytes.len() {
        return Err(classify_syntax_error(text));
    }
    let mut exp_abs: u32 = 0;
    for &b in &bytes[j..] {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return Err(classify_syntax_error(text));
        }
        exp_abs = exp_abs * 10 + d as u32;
        if exp_abs > 1024 {
            return Err(classify_syntax_error(text));
        }
    }
    Ok(exp_abs)
}

/// Return the index of the first non-ASCII-digit byte in `bytes[start..]`,
/// scanning 8 bytes at a time via SWAR when at least 8 bytes remain.
#[inline(always)]
fn scan_digits(bytes: &[u8], start: usize) -> usize {
    #[inline(always)]
    fn first_non_digit(chunk: &[u8; 8]) -> Option<usize> {
        let word = u64::from_le_bytes(*chunk);
        let a = word.wrapping_add(0x4646_4646_4646_4646);
        let b = word.wrapping_sub(0x3030_3030_3030_3030);
        let bad = (a | b) & 0x8080_8080_8080_8080;
        (bad != 0).then(|| (bad.trailing_zeros() >> 3) as usize)
    }

    let mut i = start;
    let rest = &bytes[start..];
    if rest.len() >= 8 {
        let mut rem = rest;
        while let Some((chunk, next)) = rem.split_first_chunk::<8>() {
            if let Some(offset) = first_non_digit(chunk) {
                return i + offset;
            }
            i += 8;
            rem = next;
        }
        if !rem.is_empty()
            && let Some(chunk) = rest.last_chunk::<8>()
            && let Some(offset) = first_non_digit(chunk)
        {
            return bytes.len() - 8 + offset;
        }
        return bytes.len();
    }
    for &b in rest {
        if !b.is_ascii_digit() {
            break;
        }
        i += 1;
    }
    i
}

/// Single cache-line prefix table: `"-0."` followed by 61 ASCII `'0'` bytes.
/// Offset 0 gives `"-0.00..."`, offset 1 gives `"0.00..."`, offset 3 gives `"00..."`.
const NEG_ZERO_PREFIX: &[u8; 64] =
    b"-0.0000000000000000000000000000000000000000000000000000000000000";

// `BOUNDED` copies assume a validated decimal (sign, `0.` and up to
// `MAX_PRECISION` digits) fits the 48-byte inline copy limit.
const _: () = assert!(MAX_PRECISION as usize + 3 <= 48);

/// Copy `len > 8` bytes from `src` to non-overlapping `dst`, keeping copies up
/// to 48 bytes inline (covering every 38-digit decimal without a `memcpy` call).
///
/// # Safety
/// `len > 8`, `src` and `dst` must be valid for `len` bytes and non-overlapping.
/// When `BOUNDED` is true, `len <= 48`.
#[inline(always)]
unsafe fn copy_bytes_gt8<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len <= 16 {
            let a = src.cast::<u64>().read_unaligned();
            let b = src.add(len - 8).cast::<u64>().read_unaligned();
            dst.cast::<u64>().write_unaligned(a);
            dst.add(len - 8).cast::<u64>().write_unaligned(b);
        } else if BOUNDED || len <= 48 {
            debug_assert!(len <= 48);
            let a = src.cast::<u128>().read_unaligned();
            let b = src.add(len - 16).cast::<u128>().read_unaligned();
            dst.cast::<u128>().write_unaligned(a);
            if len > 32 {
                dst.add(16)
                    .cast::<u128>()
                    .write_unaligned(src.add(16).cast::<u128>().read_unaligned());
            }
            dst.add(len - 16).cast::<u128>().write_unaligned(b);
        } else {
            copy_bytes_long(src, dst, len);
        }
    }
}

pub(super) trait DecimalOutput<'a>: Sized {
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self;
    fn zero() -> Self;
    fn owned(value: String) -> Self;
}

#[inline(always)]
fn finish_unshifted<'a, O: DecimalOutput<'a>, const BOUNDED: bool>(
    text: &'a str,
    negative: bool,
    unsigned_start: usize,
    slice_start: usize,
    end: usize,
) -> O {
    if !negative {
        O::borrowed::<BOUNDED>(text, slice_start, end)
    } else if slice_start == unsigned_start {
        O::borrowed::<BOUNDED>(text, 0, end)
    } else {
        let slice = &text.as_bytes()[slice_start..end];
        let out_len = 1 + slice.len();
        let mut out = Vec::with_capacity(out_len);
        // SAFETY: `out` has capacity `1 + slice.len()`, and `b'-'` plus verified ASCII bytes are UTF-8.
        unsafe {
            let p = out.as_mut_ptr();
            *p = b'-';
            copy_bytes::<BOUNDED>(slice.as_ptr(), p.add(1), slice.len());
            out.set_len(out_len);
            O::owned(String::from_utf8_unchecked(out))
        }
    }
}

#[inline]
fn format_shifted_decimal<const BOUNDED: bool>(
    negative: bool,
    sig_int: &[u8],
    sig_frac: &[u8],
    scale: usize,
    digits: usize,
    trailing_zeros: usize,
) -> String {
    let neg = usize::from(negative);
    let out_len = if scale == 0 {
        neg + digits
    } else if digits <= scale {
        neg + 2 + scale
    } else {
        neg + digits + 1
    };
    let mut out = Vec::with_capacity(out_len);
    // SAFETY: `out` has exact capacity `out_len >= 1`, and every branch writes
    // exactly `out_len` verified ASCII bytes.
    unsafe {
        let mut p = out.as_mut_ptr();
        if scale == 0 {
            *p = b'-';
            p = p.add(neg);
            write_slice::<BOUNDED>(&mut p, sig_int);
            write_slice::<BOUNDED>(&mut p, sig_frac);
            if trailing_zeros != 0 {
                fill_zeros::<BOUNDED>(p, trailing_zeros);
            }
        } else if digits <= scale {
            let pad = scale - digits;
            let prefix_len = neg + 2 + pad;
            if BOUNDED || prefix_len <= 48 {
                let src = NEG_ZERO_PREFIX.as_ptr().add(usize::from(!negative));
                copy_bytes::<true>(src, p, prefix_len);
                p = p.add(prefix_len);
            } else {
                *p = b'-';
                p = p.add(neg);
                p.cast::<u16>()
                    .write_unaligned(u16::from_ne_bytes([b'0', b'.']));
                p = p.add(2);
                fill_zeros_long(p, pad);
                p = p.add(pad);
            }
            write_slice::<BOUNDED>(&mut p, sig_int);
            write_slice::<BOUNDED>(&mut p, sig_frac);
        } else {
            *p = b'-';
            p = p.add(neg);
            let point = digits - scale;
            if point < sig_int.len() {
                write_slice::<BOUNDED>(&mut p, &sig_int[..point]);
                *p = b'.';
                p = p.add(1);
                write_slice::<BOUNDED>(&mut p, &sig_int[point..]);
                write_slice::<BOUNDED>(&mut p, sig_frac);
            } else {
                let rest = point - sig_int.len();
                write_slice::<BOUNDED>(&mut p, sig_int);
                write_slice::<BOUNDED>(&mut p, &sig_frac[..rest]);
                *p = b'.';
                p = p.add(1);
                write_slice::<BOUNDED>(&mut p, &sig_frac[rest..]);
            }
        }
        out.set_len(out_len);
        String::from_utf8_unchecked(out)
    }
}

/// Validate decimal text and write its fixed-point form, preserving the scale
/// of nonzero values and of zeros written without an exponent.
#[inline]
pub(super) fn normalize_decimal_core<'a, O: DecimalOutput<'a>, const CHECK_PRECISION: bool>(
    text: &'a str,
) -> std::result::Result<O, DecimalError> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return Err(classify_syntax_error(text));
    }
    let first = bytes[0];
    let negative = first == b'-';
    let unsigned_start = usize::from(negative || first == b'+');
    if unsigned_start >= len {
        return Err(classify_syntax_error(text));
    }

    let mut i = unsigned_start;
    let int_sig_start = if bytes[i] == b'0' {
        i += 1;
        for &b in &bytes[i..] {
            if b != b'0' {
                break;
            }
            i += 1;
        }
        i
    } else {
        i
    };
    i = scan_digits(bytes, i);
    let int_end = i;
    if int_end == unsigned_start {
        return Err(classify_syntax_error(text));
    }

    // Plain integer without fractional part or exponent.
    if i == len {
        let sig_int_len = int_end - int_sig_start;
        if CHECK_PRECISION && sig_int_len > usize::from(MAX_PRECISION) {
            return Err(DecimalError::PrecisionOverflow);
        }
        if sig_int_len == 0 {
            return Ok(O::zero());
        }
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative,
            unsigned_start,
            int_sig_start,
            len,
        ));
    }

    let (frac_start, frac_sig_start, frac_end) = if bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        let frac_sig_start = if int_sig_start == int_end {
            for &b in &bytes[i..] {
                if b != b'0' {
                    break;
                }
                i += 1;
            }
            i
        } else {
            i
        };
        i = scan_digits(bytes, i);
        if i == frac_start {
            return Err(classify_syntax_error(text));
        }
        (frac_start, frac_sig_start, i)
    } else {
        (i, i, i)
    };

    // Plain fixed-point decimal without exponent.
    if i == len {
        let frac_len = frac_end - frac_start;
        let digits = (int_end - int_sig_start) + (frac_end - frac_sig_start);
        if CHECK_PRECISION && frac_len.max(digits) > usize::from(MAX_PRECISION) {
            return Err(if frac_len > usize::from(MAX_PRECISION) {
                DecimalError::ScaleOverflow
            } else {
                DecimalError::PrecisionOverflow
            });
        }
        let slice_start = int_sig_start.min(int_end - 1);
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative && digits != 0,
            unsigned_start,
            slice_start,
            len,
        ));
    }

    if (bytes[i] | 0x20) != b'e' {
        return Err(classify_syntax_error(text));
    }
    let mut j = i + 1;
    if j >= len {
        return Err(classify_syntax_error(text));
    }
    let exp_first = bytes[j];
    let exp_neg = exp_first == b'-';
    j += usize::from(exp_neg || exp_first == b'+');
    let exp_abs = match len - j {
        1 => {
            let d0 = bytes[j].wrapping_sub(b'0');
            if d0 > 9 {
                return Err(classify_syntax_error(text));
            }
            d0 as u32
        }
        2 => {
            let d0 = bytes[j].wrapping_sub(b'0');
            let d1 = bytes[j + 1].wrapping_sub(b'0');
            if d0.max(d1) > 9 {
                return Err(classify_syntax_error(text));
            }
            (d0 as u32) * 10 + (d1 as u32)
        }
        _ => parse_long_exponent(bytes, j, text)?,
    };

    let sig_int = &bytes[int_sig_start..int_end];
    let sig_frac = &bytes[frac_sig_start..frac_end];
    let raw_digits = sig_int.len() + sig_frac.len();
    if raw_digits == 0 {
        return Ok(O::zero());
    }

    let frac_len = frac_end - frac_start;
    let exp = exp_abs as usize;
    let (scale, trailing_zeros) = if exp_neg {
        (frac_len + exp, 0)
    } else {
        (frac_len.saturating_sub(exp), exp.saturating_sub(frac_len))
    };
    let digits = raw_digits + trailing_zeros;
    if CHECK_PRECISION && scale.max(digits) > usize::from(MAX_PRECISION) {
        return Err(if scale > usize::from(MAX_PRECISION) {
            DecimalError::ScaleOverflow
        } else {
            DecimalError::PrecisionOverflow
        });
    }

    if exp_abs == 0 {
        let slice_start = int_sig_start.min(int_end - 1);
        return Ok(finish_unshifted::<O, CHECK_PRECISION>(
            text,
            negative,
            unsigned_start,
            slice_start,
            i,
        ));
    }

    Ok(O::owned(format_shifted_decimal::<CHECK_PRECISION>(
        negative,
        sig_int,
        sig_frac,
        scale,
        digits,
        trailing_zeros,
    )))
}

#[cold]
#[inline(never)]
unsafe fn copy_bytes_gt8_cold<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        copy_bytes_gt8::<BOUNDED>(src, dst, len);
    }
}

/// Copy `len <= 8` bytes from `src` to non-overlapping `dst`.
///
/// # Safety
/// `len <= 8`, `src` and `dst` must be valid for `len` bytes and non-overlapping.
#[inline(always)]
unsafe fn copy_bytes_le8(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len >= 4 {
            let a = src.cast::<u32>().read_unaligned();
            let b = src.add(len - 4).cast::<u32>().read_unaligned();
            dst.cast::<u32>().write_unaligned(a);
            dst.add(len - 4).cast::<u32>().write_unaligned(b);
        } else if len >= 2 {
            let a = src.cast::<u16>().read_unaligned();
            let b = src.add(len - 2).cast::<u16>().read_unaligned();
            dst.cast::<u16>().write_unaligned(a);
            dst.add(len - 2).cast::<u16>().write_unaligned(b);
        } else if len == 1 {
            *dst = *src;
        }
    }
}

/// Copy `len` bytes from `src` to non-overlapping `dst`, keeping copies up to
/// 48 bytes inline.
///
/// # Safety
/// `src` and `dst` must be valid for `len` bytes and non-overlapping.
/// When `BOUNDED` is true, `len <= 48`.
#[inline(always)]
unsafe fn copy_bytes<const BOUNDED: bool>(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        if len <= 8 {
            copy_bytes_le8(src, dst, len);
        } else {
            copy_bytes_gt8::<BOUNDED>(src, dst, len);
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn copy_bytes_long(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        std::ptr::copy_nonoverlapping(src, dst, len);
    }
}

/// Fill `len` bytes at `dst` with ASCII `'0'`.
///
/// # Safety
/// `dst` must be valid for writes of `len` bytes. When `BOUNDED` is true,
/// `len <= 48`.
#[inline(always)]
unsafe fn fill_zeros<const BOUNDED: bool>(dst: *mut u8, len: usize) {
    unsafe {
        if BOUNDED || len <= 48 {
            copy_bytes::<true>(NEG_ZERO_PREFIX.as_ptr().add(3), dst, len);
        } else {
            fill_zeros_long(dst, len);
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn fill_zeros_long(dst: *mut u8, len: usize) {
    unsafe {
        std::ptr::write_bytes(dst, b'0', len);
    }
}

/// Copy `src` into `*p` and advance `*p`, keeping the common `<= 8` byte
/// mantissa slices inline and outlining longer slices to keep code compact.
///
/// # Safety
/// `*p` must be valid for writes of `src.len()` bytes non-overlapping with `src`.
/// When `BOUNDED` is true, `src.len() <= 48`.
#[inline(always)]
unsafe fn write_slice<const BOUNDED: bool>(p: &mut *mut u8, src: &[u8]) {
    let len = src.len();
    unsafe {
        if len <= 8 {
            copy_bytes_le8(src.as_ptr(), *p, len);
        } else {
            copy_bytes_gt8_cold::<BOUNDED>(src.as_ptr(), *p, len);
        }
        *p = p.add(len);
    }
}

impl<'a> DecimalOutput<'a> for String {
    #[inline(always)]
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self {
        let slice = &text.as_bytes()[start..end];
        let mut out = Vec::with_capacity(slice.len());
        // SAFETY: `out` has capacity `slice.len()`, and `slice` is verified ASCII.
        unsafe {
            copy_bytes::<BOUNDED>(slice.as_ptr(), out.as_mut_ptr(), slice.len());
            out.set_len(slice.len());
            String::from_utf8_unchecked(out)
        }
    }

    #[inline(always)]
    fn zero() -> Self {
        let mut out = Vec::with_capacity(1);
        // SAFETY: capacity is 1, and b'0' is valid ASCII/UTF-8.
        unsafe {
            *out.as_mut_ptr() = b'0';
            out.set_len(1);
            String::from_utf8_unchecked(out)
        }
    }

    #[inline(always)]
    fn owned(value: String) -> Self {
        value
    }
}

impl<'a> DecimalOutput<'a> for Cow<'a, str> {
    #[inline(always)]
    fn borrowed<const BOUNDED: bool>(text: &'a str, start: usize, end: usize) -> Self {
        // SAFETY: `start..end` spans verified ASCII decimal bytes inside `text`.
        Cow::Borrowed(unsafe { text.get_unchecked(start..end) })
    }

    #[inline(always)]
    fn zero() -> Self {
        Cow::Borrowed("0")
    }

    #[inline(always)]
    fn owned(value: String) -> Self {
        Cow::Owned(value)
    }
}

#[cfg(test)]
mod tests {
    use super::super::values::value_from_text;
    use super::*;

    fn decimal_field() -> Field {
        Field {
            path: "amt".into(),
            data_type: Type::Decimal,
            nullable: false,
            header: false,
        }
    }

    fn decimal_cell(text: &str) -> Result<Value> {
        value_from_text(Some(text), "amt", &decimal_field())
    }

    fn decimal_text(text: &str) -> String {
        match decimal_cell(text).unwrap() {
            Value::Decimal { value } => value,
            other => panic!("expected decimal, got {other:?}"),
        }
    }

    #[test]
    fn exponent_decimal_rejects_doubled_or_mixed_signs() {
        let plain = decimal_cell("+-5").unwrap_err();
        for text in ["+-5e0", "+-1.5E2", "--5e0", "-+5e0", "++5e0", "-+1.5e-2"] {
            let error = decimal_cell(text).unwrap_err();
            assert_eq!(error.code, plain.code, "{text}: {error:?}");
            assert!(error.message.contains("amt"), "{text}: {error:?}");
            assert!(!error.message.contains(text), "{text}: {error:?}");
            assert!(expand_decimal(text, "amt").is_err(), "{text}");
        }
    }

    #[test]
    fn exponent_decimal_keeps_single_sign_values() {
        assert_eq!(expand_decimal("-1.5e2", "amt").unwrap(), "-150");
        assert_eq!(expand_decimal("+1.5e2", "amt").unwrap(), "150");
        assert_eq!(expand_decimal("1e-3", "amt").unwrap(), "0.001");
        assert_eq!(expand_decimal("12.5", "amt").unwrap(), "12.5");
        assert_eq!(decimal_text("-1.5e2"), "-150");
        assert_eq!(decimal_text("+1.5e2"), "150");
        assert_eq!(decimal_text("1e-3"), "0.001");
        assert_eq!(decimal_text("-2.50E-1"), "-0.250");
        assert_eq!(
            decimal_cell("1e-60").unwrap_err().code,
            "PRECISION_OVERFLOW"
        );
    }

    #[test]
    fn exponent_decimal_zero_is_zero_at_any_exponent() {
        for text in [
            "0e-60",
            "0E-60",
            "0.000e-100",
            "-0e-60",
            "+0e-60",
            "0e60",
            "00.0e-1024",
        ] {
            assert_eq!(decimal_text(text), decimal_text("0"), "{text}");
        }
    }

    #[test]
    fn exponent_decimal_preserves_precision_and_scale_boundaries() {
        for (text, expected) in [
            ("-000.00", "0.00"),
            ("-0012.30e-1", "-1.230"),
            ("000.00120e+2", "0.120"),
            ("0.00000120e7", "12.0"),
        ] {
            assert_eq!(decimal_text(text), expected, "{text}");
        }
        assert_eq!(decimal_text("1e37"), format!("1{}", "0".repeat(37)));
        assert_eq!(decimal_text("1e-38"), format!("0.{}1", "0".repeat(37)));
        for text in ["1e38", "1e-39", "0e1025", "0e-1025"] {
            assert_eq!(decimal_cell(text).unwrap_err().code, "PRECISION_OVERFLOW");
        }
        for text in ["0.e-60", "0.0.0e-60", "0e--60", "+-0e1025"] {
            assert_eq!(decimal_cell(text).unwrap_err().code, "INVALID_DECIMAL");
        }
    }

    /// Exact round-1 (`3670217`) reference used by the differential parity test.
    fn reference_normalize_decimal<'a>(
        text: &'a str,
        field_name: &str,
        max_precision: Option<usize>,
    ) -> Result<Cow<'a, str>> {
        let (negative, unsigned) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let (integer, tail) = split_decimal_digits(unsigned);
        let (fraction, tail) = match tail.strip_prefix('.') {
            Some(tail) => {
                let (fraction, tail) = split_decimal_digits(tail);
                (Some(fraction), tail)
            }
            None => (None, tail),
        };
        let exponent_at = tail.bytes().position(|b| matches!(b, b'e' | b'E'));
        let invalid_mantissa = || {
            let cause = if exponent_at.is_some() {
                "invalid exponent mantissa"
            } else {
                "malformed decimal"
            };
            err("INVALID_DECIMAL", format!("field {field_name}: {cause}"))
        };
        if integer.is_empty() && matches!(unsigned.as_bytes().first(), Some(b'+' | b'-')) {
            return Err(invalid_mantissa());
        }
        let shift = if let Some(at) = exponent_at {
            let shift = tail[at + 1..].parse::<i32>().map_err(|_| {
                err(
                    "INVALID_DECIMAL",
                    format!("field {field_name}: invalid exponent"),
                )
            })?;
            if shift.unsigned_abs() > 1024 {
                return Err(err(
                    "PRECISION_OVERFLOW",
                    format!("field {field_name}: decimal exponent exceeds representable range"),
                ));
            }
            shift as isize
        } else {
            0
        };
        if integer.is_empty()
            || fraction == Some("")
            || (!tail.is_empty() && exponent_at != Some(0))
        {
            return Err(invalid_mantissa());
        }
        let fraction = fraction.unwrap_or("");
        let significant_integer = integer.trim_start_matches('0');
        let significant_fraction = if significant_integer.is_empty() {
            fraction.trim_start_matches('0')
        } else {
            fraction
        };
        let digits = significant_integer.len() + significant_fraction.len();
        if digits == 0 && exponent_at.is_some() {
            return Ok(Cow::Borrowed("0"));
        }
        let scale = fraction.len().saturating_add_signed(-shift);
        let trailing_zeros = (shift.max(0) as usize).saturating_sub(fraction.len());
        let digits = digits + trailing_zeros;
        if let Some(max) = max_precision {
            let cause = if scale > max {
                Some("decimal scale exceeds maximum of 38")
            } else if digits > max {
                Some("decimal exceeds maximum precision of 38 digits")
            } else {
                None
            };
            if let Some(cause) = cause {
                return Err(err(
                    "PRECISION_OVERFLOW",
                    format!("field {field_name}: {cause}"),
                ));
            }
        }
        if shift == 0 {
            let leading_zeros = integer.len() - significant_integer.len().max(1);
            if !negative || digits == 0 {
                return Ok(Cow::Borrowed(
                    &unsigned[leading_zeros..unsigned.len() - tail.len()],
                ));
            }
            if leading_zeros == 0 {
                return Ok(Cow::Borrowed(&text[..text.len() - tail.len()]));
            }
        }
        let mut fixed = String::with_capacity(
            digits.max(scale + 1) + usize::from(negative) + usize::from(scale > 0),
        );
        if negative {
            fixed.push('-');
        }
        if scale == 0 {
            fixed.push_str(significant_integer);
            fixed.push_str(significant_fraction);
            fixed.extend(std::iter::repeat_n('0', trailing_zeros));
        } else if digits <= scale {
            fixed.push_str("0.");
            fixed.extend(std::iter::repeat_n('0', scale - digits));
            fixed.push_str(significant_integer);
            fixed.push_str(significant_fraction);
        } else {
            let point = digits - scale;
            if point < significant_integer.len() {
                let (whole, rest) = significant_integer.split_at(point);
                fixed.push_str(whole);
                fixed.push('.');
                fixed.push_str(rest);
                fixed.push_str(significant_fraction);
            } else {
                let (rest, fractional) =
                    significant_fraction.split_at(point - significant_integer.len());
                fixed.push_str(significant_integer);
                fixed.push_str(rest);
                fixed.push('.');
                fixed.push_str(fractional);
            }
        }
        Ok(Cow::Owned(fixed))
    }

    #[test]
    fn exponent_decimal_matches_round1_reference() {
        let field = decimal_field();
        let int38 = "12345678901234567890123456789012345678";
        let int39 = "123456789012345678901234567890123456789";
        let zeros40_1 = format!("{}1", "0".repeat(40));
        let frac38 = format!(".{}", "0".repeat(38));
        let frac39 = format!(".{}", "0".repeat(39));
        let frac38_1 = format!(".{}1", "0".repeat(37));

        let check = |text: &str| {
            let actual_bounded = value_from_text(Some(text), "amt", &field).map(|v| match v {
                Value::Decimal { value } => value,
                other => panic!("unexpected value {other:?}"),
            });
            let expected_bounded =
                reference_normalize_decimal(text, "amt", Some(usize::from(MAX_PRECISION)))
                    .map(Cow::into_owned);
            match (actual_bounded, expected_bounded) {
                (Ok(a), Ok(e)) => assert_eq!(a, e, "bounded Ok mismatch for {text:?}"),
                (Err(a), Err(e)) => {
                    assert_eq!(a.code, e.code, "bounded Err code mismatch for {text:?}");
                    // A run names the format it expects, and not which part is malformed.
                    if e.code != "INVALID_DECIMAL" {
                        assert_eq!(
                            a.message, e.message,
                            "bounded Err message mismatch for {text:?}"
                        );
                    }
                }
                (a, e) => panic!("bounded outcome mismatch for {text:?}: {a:?} vs {e:?}"),
            }

            let actual_open = expand_decimal(text, "amt");
            let expected_open = reference_normalize_decimal(text, "amt", None);
            match (actual_open, expected_open) {
                (Ok(a), Ok(e)) => {
                    assert_eq!(a.as_ref(), e.as_ref(), "open Ok mismatch for {text:?}")
                }
                (Err(a), Err(e)) => {
                    assert_eq!(a.code, e.code, "open Err code mismatch for {text:?}");
                    assert_eq!(
                        a.message, e.message,
                        "open Err message mismatch for {text:?}"
                    );
                }
                (a, e) => panic!("open outcome mismatch for {text:?}: {a:?} vs {e:?}"),
            }
        };

        let signs = ["", "+", "-", "++", "--", "+-", "-+", " ", "x", "€"];
        let ints = [
            "",
            "0",
            "00",
            "000",
            "1",
            "01",
            "0012",
            "12345",
            "0000000123456789",
            int38,
            int39,
            zeros40_1.as_str(),
            "1x",
        ];
        let fracs = [
            "",
            ".",
            ".0",
            ".00",
            ".05",
            ".00120",
            ".34",
            frac38.as_str(),
            frac39.as_str(),
            frac38_1.as_str(),
            ".1.2",
            ".x",
        ];
        let exps = [
            "",
            "e",
            "E",
            "e+",
            "e-",
            "e0",
            "E-0",
            "e+0",
            "e1",
            "e-1",
            "e2",
            "e-2",
            "e-4",
            "e+4",
            "e-10",
            "e+10",
            "e-27",
            "e+30",
            "e37",
            "e38",
            "e-38",
            "e-39",
            "e-60",
            "e60",
            "e000000001024",
            "e-1024",
            "e1024",
            "e1025",
            "e-1025",
            "e2000",
            "e-2147483648",
            "e-2147483649",
            "e2147483647",
            "e2147483648",
            "e99999999999",
            "e--5",
            "e+-5",
            "e1x",
            "e2000x",
            "e1e2",
            "x",
            "xe5",
            "xe2000",
            "€",
            "€e2000",
        ];

        // Full cross-product on representative subsets plus targeted boundary shapes.
        let mut buf = String::new();
        for &s in &signs {
            for &i in &ints[..8] {
                for &f in &fracs[..7] {
                    for &e in &exps[..14] {
                        buf.clear();
                        buf.push_str(s);
                        buf.push_str(i);
                        buf.push_str(f);
                        buf.push_str(e);
                        check(&buf);
                    }
                }
            }
        }
        for &s in &["", "+", "-", "+-", "--", "x", "€"] {
            for &i in &ints {
                for &f in &[
                    "",
                    ".",
                    ".0",
                    ".00120",
                    frac38.as_str(),
                    frac39.as_str(),
                    frac38_1.as_str(),
                    ".1.2",
                ] {
                    for &e in &exps {
                        buf.clear();
                        buf.push_str(s);
                        buf.push_str(i);
                        buf.push_str(f);
                        buf.push_str(e);
                        check(&buf);
                    }
                }
            }
        }
        for f in [
            0.0f64,
            -0.0,
            1.0,
            -12.34,
            1e-308,
            5e-324,
            f64::MIN_POSITIVE,
            f64::MAX,
            1e20,
            -1e-20,
        ] {
            check(&f.to_string());
        }
        // Lengths 1..=65 plus long exponents to exercise SWAR, inline copy, and fallback thresholds.
        let long_digits = "1234567890".repeat(7);
        for n in 1..=65usize {
            check(&long_digits[..n]);
            check(&format!("-{}", &long_digits[..n]));
            check(&format!("-00{}", &long_digits[..n]));
            check(&format!("0.{}", &long_digits[..n]));
            check(&format!("-0.{}", &long_digits[..n]));
            check(&format!("1.{}e+{}", &long_digits[..n.min(12)], n));
            check(&format!("-1.{}e-{}", &long_digits[..n.min(12)], n));
            check(&format!(
                "{}.{}e-{}",
                &long_digits[..n.min(12)],
                &long_digits[..n.min(12)],
                n
            ));
        }
        // Representative shapes from the council benchmarks.
        for i in 0..200u64 {
            check(&format!("{}.{:02}", i * 37 % 100_000, i % 100));
            check(&format!("-{}.{}e{}", i % 1000, i % 97, (i % 9) as i64 - 4));
            check(&format!("-{:06}.{:04}", i % 100_000, i % 10_000));
            check(&format!("{}{:018}", 12345678901234567890u128, i));
            check(&format!("{}.{}e-{}", i % 1000, i % 97, 10 + i % 25));
            check(&format!("-12.34e-{}", 10 + i % 17));
            check(&format!("1.2300e+{}", 10 + i % 20));
        }
        // Also verify no error message leaks the offending input value.
        for bad in [
            "+-5e2000",
            "1.e1025",
            "x5e2000",
            "12.34e99999999999",
            "0.0.0e-60",
            "1e-60",
        ] {
            let err = decimal_cell(bad).unwrap_err();
            assert!(err.message.contains("amt"), "{bad}: {err:?}");
            assert!(!err.message.contains(bad), "{bad}: {err:?}");
        }
    }

    #[test]
    #[ignore]
    fn council_bench_decimal_extra() {
        let field = decimal_field();
        let mut mixed = Vec::new();
        let mut exps = Vec::new();
        for i in 0..100_000u64 {
            mixed.push(format!("-{:06}.{:04}", i % 100_000, i % 10_000));
            mixed.push(format!("{}{:018}", 12345678901234567890u128, i));
            mixed.push(format!("{}.{}e-{}", i % 1000, i % 97, 10 + i % 25));
            mixed.push(["0.00", "-0", "0e-5"][(i % 3) as usize].to_string());
            exps.push("-12.34e-27".to_string());
            exps.push("1.2300e+30".to_string());
            exps.push(format!("-12.34e-{}", 10 + i % 17));
            exps.push(format!("1.2300e+{}", 10 + i % 20));
        }
        for (name, inputs) in [("mixed_shapes", &mixed), ("long_exponents", &exps)] {
            for _ in 0..2 {
                let start = std::time::Instant::now();
                let mut checksum = 0usize;
                for text in inputs.iter() {
                    if let Ok(Value::Decimal { value }) = value_from_text(Some(text), "amt", &field)
                    {
                        checksum += value.len();
                    }
                }
                println!(
                    "COUNCIL_BENCH {name} {} cells {:.3} ms (checksum {checksum})",
                    inputs.len(),
                    start.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }

    /// Timing harness for the decimal text path: `cargo test --release --lib
    /// council_bench_decimal_text -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn council_bench_decimal_text() {
        let field = decimal_field();
        let mut inputs = Vec::new();
        for i in 0..200_000u64 {
            inputs.push(format!("{}.{:02}", i * 37 % 100_000, i % 100));
            inputs.push(format!("-{}.{}e{}", i % 1000, i % 97, (i % 9) as i64 - 4));
        }
        for _ in 0..2 {
            let start = std::time::Instant::now();
            let mut checksum = 0usize;
            for text in &inputs {
                if let Ok(Value::Decimal { value }) = value_from_text(Some(text), "amt", &field) {
                    checksum += value.len();
                }
            }
            println!(
                "COUNCIL_BENCH decimal_text {} cells {:.3} ms (checksum {checksum})",
                inputs.len(),
                start.elapsed().as_secs_f64() * 1e3
            );
        }
    }
}
